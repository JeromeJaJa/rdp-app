//! The clipboard on a Mac: text and files, both ways, through the general pasteboard.
//!
//! - **Here → remote.** One thread watches the pasteboard's change count (reading it isn't
//!   reading the clipboard, so macOS doesn't flag it). A change is offered to the sessions on
//!   screen, and to the rest when they come on screen. Text is read only when a remote pastes
//!   it. Files are listed when offered (the channel needs the list up front: folders are
//!   walked), and their contents read only as the remote pastes them, a range at a time.
//! - **Remote → here.** What a session on screen copies is fetched at once and put on the
//!   pasteboard. Sessions off screen are ignored: nobody is copying in them, and each one's
//!   remote announces its clipboard as it connects, which would overwrite yours dozens of times.
//!   Files are fetched into a cache folder and put on the pasteboard as files, so Finder pastes
//!   them like any others. Finder can't fetch them when pasted instead (it doesn't take file
//!   promises from the clipboard), so only copies up to [`FETCH_LIMIT`] are fetched: a copy
//!   to paste within the remote shouldn't pull gigabytes here. A larger one says so.
//!
//! Images in other formats stay on Windows for now (`rdp-clipboard`).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ironrdp_cliprdr::backend::{ClipboardMessage, ClipboardMessageProxy as _, CliprdrBackend, CliprdrBackendFactory};
use ironrdp_cliprdr::pdu::{
    ClipboardFileAttributes, ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsFlags,
    FileContentsRequest, FileContentsResponse, FileDescriptor, FormatDataRequest, FormatDataResponse, LockDataId,
    OwnedFormatDataResponse,
};
use ironrdp_core::{IntoOwned as _, impl_as_any};
use parking_lot::Mutex;
use rdp_engine::{ClipboardHost, SessionClipboard};
use tauri::{AppHandle, Emitter as _, Manager as _};

/// How often the pasteboard's change count is checked.
const WATCH_EVERY: Duration = Duration::from_millis(250);
/// The most a remote's copy may hold to be fetched here (see the module docs).
const FETCH_LIMIT: u64 = 128 * 1024 * 1024;
/// The most entries (files and folders) one copy may hold, either way.
const MAX_ENTRIES: usize = 10_000;
/// Asked for per file-contents request when fetching a remote's files.
const FETCH_CHUNK: u32 = 1024 * 1024;
/// A fetch this big tells the user it's on its way (smaller ones are ready almost at once).
const ANNOUNCE_OVER: u64 = 8 * 1024 * 1024;
/// The name every remote gives its file list format.
const FILE_LIST_FORMAT: &str = "FileGroupDescriptorW";

#[allow(unused_unsafe)] // some of these bindings are safe, some not, depending on the version
mod pasteboard {
    //! The general pasteboard. Safe to use from any thread.
    use std::path::{Path, PathBuf};

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypeString, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSString, NSURL};

    /// Bumped by every change to the pasteboard (ours too).
    pub fn change_count() -> isize {
        autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount())
    }

    /// What the pasteboard holds (without reading it): (text, files).
    pub fn kinds() -> (bool, bool) {
        autoreleasepool(|_| {
            let board = NSPasteboard::generalPasteboard();
            let Some(types) = board.types() else {
                return (false, false);
            };
            unsafe {
                (
                    types.containsObject(NSPasteboardTypeString),
                    types.containsObject(NSPasteboardTypeFileURL),
                )
            }
        })
    }

    pub fn text() -> Option<String> {
        autoreleasepool(|_| {
            let board = NSPasteboard::generalPasteboard();
            board
                .stringForType(unsafe { NSPasteboardTypeString })
                .map(|s| s.to_string())
        })
    }

    /// The files on the pasteboard (file reference URLs resolved to paths).
    pub fn files() -> Vec<PathBuf> {
        autoreleasepool(|_| {
            let board = NSPasteboard::generalPasteboard();
            let Some(items) = board.pasteboardItems() else {
                return Vec::new();
            };
            items
                .iter()
                .filter_map(|item| {
                    let text = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
                    let url = unsafe { NSURL::URLWithString(&text) }?;
                    let url = unsafe { url.filePathURL() }.unwrap_or(url);
                    let path = unsafe { url.path() }?;
                    Some(PathBuf::from(path.to_string()))
                })
                .collect()
        })
    }

    /// Replaces the pasteboard's contents with `text`; returns the change count it now has.
    pub fn set_text(text: &str) -> isize {
        autoreleasepool(|_| {
            let board = NSPasteboard::generalPasteboard();
            board.clearContents();
            board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
            board.changeCount()
        })
    }

    /// Replaces the pasteboard's contents with these files; returns the change count it now has.
    pub fn set_files(paths: &[&Path]) -> isize {
        autoreleasepool(|_| {
            let board = NSPasteboard::generalPasteboard();
            board.clearContents();
            let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = paths
                .iter()
                .map(|path| {
                    let url = unsafe { NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy())) };
                    ProtocolObject::from_retained(url)
                })
                .collect();
            board.writeObjects(&NSArray::from_retained_slice(&urls));
            board.changeCount()
        })
    }
}

/// The app (for notices and the cache folder), set at startup by [`init`].
static APP: OnceLock<AppHandle> = OnceLock::new();

/// Gives the clipboard the app, and clears what the last run fetched.
pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
    if let Some(dir) = fetch_root() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Where a remote's files are fetched to.
fn fetch_root() -> Option<PathBuf> {
    Some(APP.get()?.path().app_cache_dir().ok()?.join("clipboard"))
}

/// Tells the main window something about the clipboard (a toast).
fn notice(tone: &'static str, title: String, message: String) {
    if let Some(app) = APP.get() {
        let _ = app.emit_to(
            crate::frames_host::MAIN_WINDOW,
            "clipboard-notice",
            serde_json::json!({ "tone": tone, "title": title, "message": message }),
        );
    }
}

struct Session {
    proxy: SessionClipboard,
    state: Mutex<SessionState>,
}

#[derive(Default)]
struct SessionState {
    /// The channel is set up: copies can be offered.
    ready: bool,
    /// The remote takes files (both sides streaming file contents).
    files_ok: bool,
    /// The pasteboard change last offered to this session.
    offered: Option<isize>,
    /// A paste of the remote's text is on its way.
    fetching_text: bool,
    /// The files offered to this remote, by the index it asks for them by.
    outgoing: Vec<PathBuf>,
    /// The file being read for it: (index, open file).
    reading: Option<(usize, File)>,
    /// The remote's copy of files being fetched here.
    incoming: Option<Incoming>,
}

/// A remote's files on their way here, one range at a time.
struct Incoming {
    /// A new copy (here or there) replaces this one: replies for an older one are dropped.
    stream: u32,
    clip_data: Option<u32>,
    /// Waiting for the list, then fetching it.
    list: Option<Vec<Entry>>,
    dir: PathBuf,
    /// The entry being fetched, and how much of it is here.
    at: usize,
    position: u64,
    file: Option<File>,
    total: u64,
    announced: bool,
}

/// One entry of a remote's copy, where it goes here.
struct Entry {
    path: PathBuf,
    size: u64,
    folder: bool,
    /// Directly in what was copied (what goes on the pasteboard).
    top: bool,
}

static STREAMS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

fn next_stream() -> u32 {
    STREAMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Session {
    /// Tells the remote what the pasteboard holds now (text, files or nothing), unless it knows.
    fn offer(&self, change: isize, force: bool) {
        let mut state = self.state.lock();
        if !force && (!state.ready || state.offered == Some(change)) {
            return;
        }
        state.offered = Some(change);
        let (text, files) = pasteboard::kinds();
        // Files need the channel set up (and the remote taking them); during setup, text is
        // offered, and the files follow once it's ready.
        if files && state.ready && state.files_ok {
            let (descriptors, paths) = list_local(&pasteboard::files());
            if !descriptors.is_empty() {
                state.outgoing = paths;
                state.reading = None;
                drop(state);
                self.proxy
                    .send_clipboard_message(ClipboardMessage::SendInitiateFileCopy(descriptors));
                return;
            }
        }
        drop(state);
        let formats = if text {
            vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]
        } else {
            Vec::new()
        };
        self.proxy
            .send_clipboard_message(ClipboardMessage::SendInitiateCopy(formats));
    }

    fn send(&self, message: ClipboardMessage) {
        self.proxy.send_clipboard_message(message);
    }
}

/// Windows file time (100 ns since 1601) for a modification time.
fn file_time(time: SystemTime) -> Option<u64> {
    let since_unix = time.duration_since(UNIX_EPOCH).ok()?;
    Some((since_unix.as_secs() + 11_644_473_600) * 10_000_000 + u64::from(since_unix.subsec_nanos() / 100))
}

/// The files copied here, as the channel describes them (folders walked, each entry named by its
/// path within what was copied), and each entry's path here, by the same index.
fn list_local(roots: &[PathBuf]) -> (Vec<FileDescriptor>, Vec<PathBuf>) {
    let mut descriptors = Vec::new();
    let mut paths = Vec::new();
    // (path here, its folder within the copy: None at the top)
    let mut pending: Vec<(PathBuf, Option<String>)> = roots.iter().rev().map(|p| (p.clone(), None)).collect();
    while let Some((path, parent)) = pending.pop() {
        if descriptors.len() >= MAX_ENTRIES {
            tracing::warn!(max = MAX_ENTRIES, "too many files copied: offering the first ones");
            break;
        }
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        let mut descriptor = FileDescriptor::new(name.clone());
        if let Some(parent) = &parent {
            descriptor = descriptor.with_relative_path(parent.clone());
        }
        if let Some(time) = meta.modified().ok().and_then(file_time) {
            descriptor = descriptor.with_last_write_time(time);
        }
        if meta.is_dir() {
            descriptors.push(descriptor.with_attributes(ClipboardFileAttributes::DIRECTORY));
            paths.push(path.clone());
            let inner = match &parent {
                Some(parent) => format!("{parent}\\{name}"),
                None => name,
            };
            if let Ok(children) = std::fs::read_dir(&path) {
                let mut children: Vec<PathBuf> = children.filter_map(|c| c.ok().map(|c| c.path())).collect();
                children.sort();
                for child in children.into_iter().rev() {
                    pending.push((child, Some(inner.clone())));
                }
            }
        } else if meta.is_file() {
            descriptors.push(
                descriptor
                    .with_attributes(ClipboardFileAttributes::ARCHIVE)
                    .with_file_size(meta.len()),
            );
            paths.push(path);
        }
    }
    (descriptors, paths)
}

/// A remote's name for a file as a path inside `dir`, or None if it would land outside it.
fn safe_path(dir: &Path, relative: Option<&str>, name: &str) -> Option<PathBuf> {
    let mut path = dir.to_path_buf();
    for part in relative.unwrap_or("").split('\\').chain(std::iter::once(name)) {
        if part.is_empty() {
            continue;
        }
        let piece = Path::new(part);
        let mut components = piece.components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(_)), None) if !part.contains(['/', '\0', ':']) => path.push(part),
            _ => return None,
        }
    }
    (path != dir).then_some(path)
}

#[derive(Default)]
struct Registry {
    sessions: HashMap<String, Arc<Session>>,
    /// Sessions on screen: shown full-size in some window.
    on_screen: HashSet<String>,
    /// The pasteboard change last seen.
    change: isize,
    watching: bool,
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

fn with_registry<T>(f: impl FnOnce(&mut Registry) -> T) -> T {
    f(REGISTRY.lock().get_or_insert_with(Registry::default))
}

/// Offers each pasteboard change to the sessions on screen. Runs while any session has the
/// clipboard.
fn watch() {
    loop {
        std::thread::sleep(WATCH_EVERY);
        let change = pasteboard::change_count();
        let targets: Vec<Arc<Session>> = {
            let mut guard = REGISTRY.lock();
            let Some(registry) = guard.as_mut() else { return };
            if registry.sessions.is_empty() {
                registry.watching = false;
                return;
            }
            if registry.change == change {
                continue;
            }
            registry.change = change;
            registry
                .on_screen
                .iter()
                .filter_map(|id| registry.sessions.get(id).cloned())
                .collect()
        };
        for session in targets {
            session.offer(change, false);
        }
    }
}

/// The sessions now shown full-size (in any window). Copies are offered to them as they
/// happen; a session joining the set gets the latest copy then.
pub fn set_on_screen(sessions: &[String]) {
    let (joined, change) = with_registry(|registry| {
        let now: HashSet<String> = sessions.iter().cloned().collect();
        let joined: Vec<Arc<Session>> = now
            .difference(&registry.on_screen)
            .filter_map(|id| registry.sessions.get(id).cloned())
            .collect();
        registry.on_screen = now;
        (joined, registry.change)
    });
    for session in joined {
        session.offer(change, false);
    }
}

pub struct NativeClipboard;

impl NativeClipboard {
    /// The companion's clipboard (faster file copies) is Windows-only for now.
    pub fn new(_companions: Arc<crate::companion_link::Companions>) -> Self {
        Self
    }
}

impl ClipboardHost for NativeClipboard {
    fn attach(&self, session: &str, proxy: SessionClipboard) -> Option<Box<dyn CliprdrBackendFactory + Send>> {
        let entry = Arc::new(Session {
            proxy,
            state: Mutex::new(SessionState::default()),
        });
        let start = with_registry(|registry| {
            registry.sessions.insert(session.to_owned(), Arc::clone(&entry));
            if registry.watching {
                return false;
            }
            registry.watching = true;
            registry.change = pasteboard::change_count();
            true
        });
        if start && let Err(e) = std::thread::Builder::new().name("clipboard-watch".into()).spawn(watch) {
            tracing::warn!(error = %e, "can't watch the clipboard");
            with_registry(|registry| registry.watching = false);
        }
        Some(Box::new(Factory {
            id: session.to_owned(),
            session: entry,
        }))
    }

    fn detach(&self, session: &str) {
        with_registry(|registry| registry.sessions.remove(session));
    }
}

struct Factory {
    id: String,
    session: Arc<Session>,
}

impl CliprdrBackendFactory for Factory {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(Backend {
            id: self.id.clone(),
            session: Arc::clone(&self.session),
        })
    }
}

struct Backend {
    id: String,
    session: Arc<Session>,
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacClipboard").field("session", &self.id).finish()
    }
}

impl_as_any!(Backend);

impl Backend {
    /// The connection's name, for notices.
    fn name(&self) -> String {
        APP.get()
            .and_then(|app| {
                let state = app.try_state::<crate::AppState>()?;
                let c = state.core.connection(&self.id).ok()?;
                Some(if c.name.is_empty() { c.host } else { c.name })
            })
            .unwrap_or_else(|| "the remote".into())
    }

    /// Serves a range (or the size) of a file offered to the remote.
    fn serve(&self, request: &FileContentsRequest) -> FileContentsResponse<'static> {
        let mut state = self.state();
        let Some(path) = usize::try_from(request.index)
            .ok()
            .and_then(|i| state.outgoing.get(i))
            .cloned()
        else {
            return FileContentsResponse::new_error(request.stream_id);
        };
        if request.flags.contains(FileContentsFlags::SIZE) {
            return match std::fs::metadata(&path) {
                Ok(meta) => FileContentsResponse::new_size_response(request.stream_id, meta.len()),
                Err(_) => FileContentsResponse::new_error(request.stream_id),
            };
        }
        let index = request.index as usize;
        if state.reading.as_ref().is_none_or(|(at, _)| *at != index) {
            match File::open(&path) {
                Ok(file) => state.reading = Some((index, file)),
                Err(e) => {
                    tracing::warn!(error = %e, "can't read a copied file for the remote");
                    return FileContentsResponse::new_error(request.stream_id);
                }
            }
        }
        let (_, file) = state.reading.as_mut().expect("opened above");
        let mut data = vec![0u8; request.requested_size as usize];
        let read = file
            .seek(SeekFrom::Start(request.position))
            .and_then(|_| read_up_to(file, &mut data));
        match read {
            Ok(n) => {
                data.truncate(n);
                FileContentsResponse::new_data_response(request.stream_id, data)
            }
            Err(_) => FileContentsResponse::new_error(request.stream_id),
        }
    }

    fn state(&self) -> parking_lot::MutexGuard<'_, SessionState> {
        self.session.state.lock()
    }

    /// Asks for the next range of the remote's files, or finishes the fetch.
    fn fetch_next(&self) {
        let mut state = self.state();
        loop {
            let Some(incoming) = state.incoming.as_mut() else {
                return;
            };
            let Some(list) = incoming.list.as_ref() else { return };
            let Some(entry) = list.get(incoming.at) else { break };
            let (path, size, folder) = (entry.path.clone(), entry.size, entry.folder);
            if folder {
                let _ = std::fs::create_dir_all(&path);
            } else if incoming.position < size {
                if incoming.file.is_none() {
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    match File::create(&path) {
                        Ok(file) => incoming.file = Some(file),
                        Err(e) => {
                            tracing::warn!(error = %e, "can't save a file the remote copied");
                            state.incoming = None;
                            return;
                        }
                    }
                }
                let left = u32::try_from(size - incoming.position).unwrap_or(u32::MAX);
                let request = FileContentsRequest {
                    stream_id: incoming.stream,
                    index: incoming.at as i32,
                    flags: FileContentsFlags::RANGE,
                    position: incoming.position,
                    requested_size: FETCH_CHUNK.min(left),
                    data_id: incoming.clip_data,
                };
                drop(state);
                self.session.send(ClipboardMessage::SendFileContentsRequest(request));
                return;
            } else {
                // Empty (or already complete): nothing to ask for.
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if incoming.file.is_none() {
                    let _ = File::create(&path);
                }
            }
            incoming.at += 1;
            incoming.position = 0;
            incoming.file = None;
        }
        // All here: on the pasteboard, as files.
        let Some(incoming) = state.incoming.take() else { return };
        let list = incoming.list.unwrap_or_default();
        let tops: Vec<&Path> = list.iter().filter(|e| e.top).map(|e| e.path.as_path()).collect();
        let change = pasteboard::set_files(&tops);
        // The remote that copied them has them: don't offer them back there.
        state.offered = Some(change);
        drop(state);
        if incoming.announced {
            notice(
                "success",
                "Ready to paste".into(),
                format!("Copied from {}.", self.name()),
            );
        }
        // Earlier copies' files go (Finder copied them when they were pasted).
        if let Some(root) = fetch_root()
            && let Ok(old) = std::fs::read_dir(&root)
        {
            for dir in old.flatten().map(|d| d.path()).filter(|d| *d != incoming.dir) {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

/// Reads until `buf` is full or the file ends.
fn read_up_to(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

fn size_text(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MB;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

impl CliprdrBackend for Backend {
    fn temporary_directory(&self) -> &str {
        ".cliprdr"
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        // Files are offered as a list of relative names and streamed on request.
        ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED
            | ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS
            | ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED
    }

    fn on_ready(&mut self) {
        let change = with_registry(|registry| registry.change);
        let files = {
            let mut state = self.state();
            state.ready = true;
            state.files_ok && pasteboard::kinds().1
        };
        // Setup offered text: files on the pasteboard now follow.
        if files {
            self.session.offer(change, true);
        }
    }

    /// The channel's setup (and a server asking again): answered with what's here now.
    fn on_request_format_list(&mut self) {
        let change = with_registry(|registry| registry.change);
        self.session.offer(change, true);
    }

    fn on_process_negotiated_capabilities(&mut self, capabilities: ClipboardGeneralCapabilityFlags) {
        self.state().files_ok = capabilities.contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED);
    }

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        let on_screen = with_registry(|registry| registry.on_screen.contains(&self.id));
        // A new copy there replaces one still on its way here.
        self.state().incoming = None;
        if !on_screen {
            return;
        }
        let files = available_formats
            .iter()
            .find(|f| f.name.as_ref().is_some_and(|n| n.value() == FILE_LIST_FORMAT));
        if let Some(format) = files
            && self.state().files_ok
            && let Some(root) = fetch_root()
        {
            let stream = next_stream();
            self.state().incoming = Some(Incoming {
                stream,
                clip_data: None,
                list: None,
                dir: root.join(stream.to_string()),
                at: 0,
                position: 0,
                file: None,
                total: 0,
                announced: false,
            });
            self.session.send(ClipboardMessage::SendInitiatePaste(format.id));
            return;
        }
        if available_formats
            .iter()
            .any(|f| f.id == ClipboardFormatId::CF_UNICODETEXT)
        {
            self.state().fetching_text = true;
            self.session
                .send(ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT));
        }
    }

    fn on_remote_file_list(&mut self, files: &[FileDescriptor], clip_data_id: Option<u32>) {
        let mut state = self.state();
        let Some(incoming) = state.incoming.as_mut().filter(|i| i.list.is_none()) else {
            return;
        };
        let total: u64 = files.iter().filter_map(|f| f.file_size).sum();
        if files.len() > MAX_ENTRIES || total > FETCH_LIMIT {
            state.incoming = None;
            drop(state);
            notice(
                "info",
                "Too big to paste on this Mac".into(),
                format!(
                    "{} copied {} ({}). Copies up to {} paste here; paste larger ones within the remote.",
                    self.name(),
                    if files.len() == 1 {
                        "a file".to_owned()
                    } else {
                        format!("{} files", files.len())
                    },
                    size_text(total),
                    size_text(FETCH_LIMIT),
                ),
            );
            return;
        }
        let mut list = Vec::with_capacity(files.len());
        for file in files {
            let Some(path) = safe_path(&incoming.dir, file.relative_path.as_deref(), &file.name) else {
                tracing::warn!(name = %file.name, "skipping a copied file with an unsafe name");
                continue;
            };
            let folder = file
                .attributes
                .is_some_and(|a| a.contains(ClipboardFileAttributes::DIRECTORY));
            list.push(Entry {
                path,
                size: if folder { 0 } else { file.file_size.unwrap_or(0) },
                folder,
                top: file.relative_path.as_deref().is_none_or(str::is_empty),
            });
        }
        if std::fs::create_dir_all(&incoming.dir).is_err() {
            state.incoming = None;
            return;
        }
        incoming.clip_data = clip_data_id;
        incoming.total = total;
        incoming.announced = total > ANNOUNCE_OVER;
        incoming.list = Some(list);
        let announce = incoming.announced;
        drop(state);
        if announce {
            notice(
                "info",
                "Copying here…".into(),
                format!("{} from {}. It pastes once it's here.", size_text(total), self.name()),
            );
        }
        self.fetch_next();
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let text = (request.format == ClipboardFormatId::CF_UNICODETEXT)
            .then(pasteboard::text)
            .flatten();
        let response: OwnedFormatDataResponse = match text {
            Some(text) => FormatDataResponse::new_unicode_string(&text).into_owned(),
            None => FormatDataResponse::new_error().into_owned(),
        };
        self.session.send(ClipboardMessage::SendFormatData(response));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if !std::mem::take(&mut self.state().fetching_text) || response.is_error() {
            return;
        }
        let Ok(text) = response.to_unicode_string() else {
            return;
        };
        let change = pasteboard::set_text(&text);
        // The remote that copied it has it: don't offer it back there.
        self.state().offered = Some(change);
    }

    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        let response = self.serve(&request);
        self.session.send(ClipboardMessage::SendFileContentsResponse(response));
    }

    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        let mut state = self.state();
        let Some(incoming) = state.incoming.as_mut().filter(|i| i.stream == response.stream_id()) else {
            return;
        };
        let data = response.data();
        let written = !response.is_error()
            && !data.is_empty()
            && incoming.file.as_mut().is_some_and(|f| f.write_all(data).is_ok());
        if !written {
            tracing::warn!("fetching the remote's files failed");
            let dir = incoming.dir.clone();
            state.incoming = None;
            drop(state);
            let _ = std::fs::remove_dir_all(dir);
            notice(
                "error",
                "Couldn't paste the files".into(),
                format!("{} stopped sending them.", self.name()),
            );
            return;
        }
        incoming.position += data.len() as u64;
        drop(state);
        self.fetch_next();
    }

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_names_stay_inside_the_folder() {
        let dir = Path::new("/tmp/clip/1");
        assert_eq!(safe_path(dir, None, "a.txt"), Some(dir.join("a.txt")));
        assert_eq!(
            safe_path(dir, Some("Docs\\Sub"), "b.txt"),
            Some(dir.join("Docs/Sub/b.txt"))
        );
        assert_eq!(safe_path(dir, Some("..\\up"), "c"), None);
        assert_eq!(safe_path(dir, None, ".."), None);
        assert_eq!(safe_path(dir, None, "/etc/passwd"), None);
        assert_eq!(safe_path(dir, None, "a/b"), None);
        assert_eq!(safe_path(dir, None, "C:x"), None);
        assert_eq!(safe_path(dir, None, ""), None);
    }

    #[test]
    fn folders_are_listed_with_their_paths_inside_the_copy() {
        let root = std::env::temp_dir().join(format!("rdp-clip-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Top/Sub")).unwrap();
        std::fs::write(root.join("Top/a.txt"), b"hello").unwrap();
        std::fs::write(root.join("Top/Sub/b.txt"), b"hi").unwrap();
        std::fs::write(root.join("single.txt"), b"x").unwrap();
        let (descriptors, paths) = list_local(&[root.join("Top"), root.join("single.txt")]);
        let names: Vec<String> = descriptors
            .iter()
            .map(|d| match &d.relative_path {
                Some(p) => format!("{p}\\{}", d.name),
                None => d.name.clone(),
            })
            .collect();
        assert_eq!(
            names,
            ["Top", "Top\\Sub", "Top\\Sub\\b.txt", "Top\\a.txt", "single.txt"]
        );
        assert_eq!(paths.len(), descriptors.len());
        assert_eq!(descriptors[3].file_size, Some(5));
        assert!(
            descriptors[0]
                .attributes
                .unwrap()
                .contains(ClipboardFileAttributes::DIRECTORY)
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
