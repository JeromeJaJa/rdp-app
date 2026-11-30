mod api;
mod bulk;
mod certs;
#[cfg(windows)]
mod clipboard;
#[cfg(target_os = "macos")]
#[path = "clipboard_mac.rs"]
mod clipboard;
mod companion;
mod companion_link;
mod core;
mod dpapi;
#[cfg(windows)]
mod file_drop;
#[cfg(windows)]
mod frames;
mod frames_host;
mod frames_pull;
mod keys;
#[cfg(any(windows, target_os = "macos"))]
mod material;
mod profile;
#[cfg(windows)]
mod size_move;
mod store;
mod tearoff;

use std::sync::Arc;
use std::time::Duration;

use rdp_engine::{Engine, EngineEvent, EngineSettings, InputEvent, Viewport};
use serde_json::{Map, Value};
use tauri::{Emitter as _, Manager as _, State};

use crate::core::{ApiInfo, Core, ImportResult, Origin, ReplaceResult, UiState};
use store::{
    Connection, ConnectionPatch, ExportOptions, GroupInput, ImportOptions, ImportPreview, ImportSource, Library,
    NewConnection, OrderEntry, Store,
};

struct AppState {
    core: Arc<Core>,
    surfaces: Arc<dyn frames_host::FrameHost>,
    tearoff: tearoff::Tearoff,
}

type CmdResult<T> = Result<T, String>;

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

// ── Library ─────────────────────────────────────────────────────────────────

#[tauri::command]
fn load_library(state: State<'_, AppState>) -> Library {
    state.core.library()
}

#[tauri::command]
fn add_connections(state: State<'_, AppState>, items: Vec<NewConnection>) -> CmdResult<Vec<Connection>> {
    state.core.add_connections(items, Origin::Ui).map_err(err)
}

/// A connection's saved password, shown on request in its edit form. Not on the REST API.
#[tauri::command]
fn reveal_password(state: State<'_, AppState>, id: String) -> CmdResult<Option<String>> {
    state.core.reveal_password(&id).map_err(err)
}

#[tauri::command]
fn update_connection(state: State<'_, AppState>, id: String, patch: ConnectionPatch) -> CmdResult<Connection> {
    state.core.update_connection(&id, patch, Origin::Ui).map_err(err)
}

#[tauri::command]
fn set_connection_settings(
    state: State<'_, AppState>,
    id: String,
    settings: serde_json::Map<String, Value>,
) -> CmdResult<bool> {
    state
        .core
        .set_connection_settings(&id, settings, Origin::Ui)
        .map_err(err)
}

#[tauri::command]
fn set_group_settings(
    state: State<'_, AppState>,
    id: String,
    settings: serde_json::Map<String, Value>,
) -> CmdResult<store::Group> {
    state.core.set_group_settings(&id, settings, Origin::Ui).map_err(err)
}

#[tauri::command]
fn delete_connections(state: State<'_, AppState>, ids: Vec<String>) -> CmdResult<()> {
    state.core.delete_connections(&ids, Origin::Ui).map_err(err)
}

#[tauri::command]
fn reorder_connections(state: State<'_, AppState>, order: Vec<OrderEntry>) -> CmdResult<()> {
    state.core.reorder(order, Origin::Ui).map_err(err)
}

#[tauri::command]
fn save_groups(state: State<'_, AppState>, groups: Vec<GroupInput>) -> CmdResult<Library> {
    state.core.save_groups(groups, Origin::Ui).map_err(err)
}

#[tauri::command]
fn replace_group(state: State<'_, AppState>, group_id: String, items: Vec<NewConnection>) -> CmdResult<ReplaceResult> {
    state.core.replace_group(&group_id, items, Origin::Ui).map_err(err)
}

#[tauri::command]
fn save_settings(state: State<'_, AppState>, settings: Map<String, Value>) -> CmdResult<()> {
    state.core.save_settings(settings, Origin::Ui).map_err(err)
}

#[tauri::command]
fn export_data(state: State<'_, AppState>, options: ExportOptions) -> CmdResult<String> {
    state.core.export(&options).map_err(err)
}

#[tauri::command]
fn preview_import(
    state: State<'_, AppState>,
    source: ImportSource,
    options: ImportOptions,
) -> CmdResult<ImportPreview> {
    state.core.preview_import(&source, &options).map_err(err)
}

#[tauri::command]
fn apply_import(state: State<'_, AppState>, source: ImportSource, options: ImportOptions) -> CmdResult<ImportResult> {
    state.core.apply_import(&source, &options, Origin::Ui).map_err(err)
}

/// Reads a file picked in an open dialog (imports).
#[tauri::command]
fn read_text_file(path: String) -> CmdResult<String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err("file is too large".into());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Writes a file chosen in a save dialog (exports).
#[tauri::command]
fn write_text_file(path: String, content: String) -> CmdResult<()> {
    std::fs::write(&path, content).map_err(|e| format!("{path}: {e}"))
}

// ── Sessions ────────────────────────────────────────────────────────────────

#[tauri::command]
fn connect(state: State<'_, AppState>, ids: Vec<String>) {
    state.core.connect(&ids);
}

#[tauri::command]
fn disconnect(state: State<'_, AppState>, ids: Vec<String>) {
    state.core.disconnect(&ids);
}

#[tauri::command]
fn reconnect(state: State<'_, AppState>, ids: Vec<String>) {
    state.core.reconnect(&ids);
}

#[tauri::command]
fn running_sessions(state: State<'_, AppState>) -> Vec<String> {
    state.core.engine.running()
}

/// Current state of every live session (replayed by the UI after it loads).
#[tauri::command]
fn session_snapshot(state: State<'_, AppState>) -> Vec<EngineEvent> {
    state.core.engine.snapshot()
}

/// The calling window's session area was resized.
#[tauri::command]
fn engine_set_viewport(window: tauri::Window, state: State<'_, AppState>, width: u32, height: u32, scale: u32) {
    state.tearoff.set_viewport(
        window.label(),
        Viewport {
            width: width.clamp(200, 8192) as u16,
            height: height.clamp(200, 8192) as u16,
            scale: scale.clamp(100, 500),
        },
    );
}

/// What the calling window shows: its full-size session and (main window) grid thumbnails.
#[tauri::command]
fn engine_set_visibility(
    window: tauri::Window,
    state: State<'_, AppState>,
    active: Option<String>,
    thumbnails: Vec<String>,
) {
    state.tearoff.set_visibility(window.label(), active, thumbnails);
}

// ── Windows (tabs torn out of the main window) ──────────────────────────────

#[tauri::command]
fn window_layout(state: State<'_, AppState>) -> tearoff::Layout {
    state.tearoff.layout()
}

/// Moves a tab into a window ("main" or a detached window's label).
#[tauri::command]
fn window_move_tab(state: State<'_, AppState>, id: String, target: String, index: Option<usize>) -> CmdResult<()> {
    state.tearoff.move_tab(&id, &target, index).map_err(err)
}

/// Runs a blocking tear-off step off the UI thread and the async workers (building a
/// window waits on the UI thread; a drag runs until the button is released).
async fn tearoff_blocking<T: Send + 'static>(
    app: tauri::AppHandle,
    f: impl FnOnce(&tearoff::Tearoff) -> anyhow::Result<T> + Send + 'static,
) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(move || f(&app.state::<AppState>().tearoff))
        .await
        .map_err(|e| e.to_string())?
        .map_err(err)
}

/// A tab drag started: has a window ready in case the tab is torn off.
#[tauri::command]
async fn window_prepare(app: tauri::AppHandle) -> CmdResult<()> {
    tearoff_blocking(app, |t| t.prepare()).await
}

/// Tears a tab (held `grab_x` CSS px into its `tab_w` width) out of the calling window
/// mid-drag; its window follows the pointer until the button is released.
///
/// Replies once the window is open, not when the drag ends: by then the calling window may
/// be gone (a tab dragged into another window empties and closes its own), and a reply to a
/// closed webview is dropped (wry's "PostMessage failed … Invalid window handle").
#[tauri::command]
async fn window_tear_tab(
    app: tauri::AppHandle,
    window: tauri::Window,
    id: String,
    grab_x: f64,
    tab_w: f64,
) -> CmdResult<()> {
    let source = window.label().to_owned();
    let grab = tearoff::Grab { x: grab_x, w: tab_w };
    let label = tearoff_blocking(app.clone(), move |t| t.tear(&id, &source, grab)).await?;
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().tearoff.follow_torn(&label, grab));
    Ok(())
}

/// Drags the calling (detached) window by its only tab, held `grab_x` CSS px into its
/// `tab_w` width. Replies at once; the drag runs until release (see `window_tear_tab`).
#[tauri::command]
fn window_drag(app: tauri::AppHandle, window: tauri::Window, grab_x: f64, tab_w: f64) {
    let label = window.label().to_owned();
    let grab = tearoff::Grab { x: grab_x, w: tab_w };
    tauri::async_runtime::spawn_blocking(move || {
        let _ = app.state::<AppState>().tearoff.drag(&label, grab);
    });
}

/// Opens a new window holding the tab, next to the calling window.
#[tauri::command]
async fn window_detach_tab(app: tauri::AppHandle, window: tauri::Window, id: String) -> CmdResult<String> {
    let source = window.label().to_owned();
    tearoff_blocking(app, move |t| t.detach(&id, &source)).await
}

/// The calling window's material: solid, or the acrylic backdrop (experimental).
#[tauri::command]
fn window_set_material(window: tauri::WebviewWindow, acrylic: bool, dark: bool) {
    #[cfg(any(windows, target_os = "macos"))]
    material::apply(&window, acrylic, dark);
    let _ = (window, acrylic, dark);
}

/// Where the calling window shows its tabs (CSS px): `areas` are drop targets (title bar,
/// sidebar), `slots` the individual top-strip tabs in order (for the live insertion point).
#[tauri::command]
fn window_set_tab_area(
    window: tauri::Window,
    state: State<'_, AppState>,
    areas: Vec<tearoff::Rect>,
    slots: Vec<tearoff::Rect>,
) {
    state.tearoff.set_tab_area(window.label(), areas, slots);
}

#[tauri::command]
fn window_reorder_tabs(window: tauri::Window, state: State<'_, AppState>, tabs: Vec<String>) {
    state.tearoff.reorder(window.label(), tabs);
}

#[tauri::command]
fn window_focus(state: State<'_, AppState>, label: String) {
    state.tearoff.focus(&label);
}

/// Focuses the window holding the tab and selects it there.
#[tauri::command]
fn window_show_tab(state: State<'_, AppState>, id: String) {
    state.tearoff.show_tab(&id);
}

/// Opens a connection as a tab in the main window (or focuses it if already open).
#[tauri::command]
fn window_open_tab(state: State<'_, AppState>, id: String, select: bool) {
    state.tearoff.open_tab(&id, select);
}

/// Replaces the main window's open tabs (restoring them on launch).
#[tauri::command]
fn window_set_main_tabs(state: State<'_, AppState>, tabs: Vec<String>) {
    state.tearoff.set_main_tabs(tabs);
}

/// Closes a connection's tab (the session is disconnected separately).
#[tauri::command]
fn window_close_tab(state: State<'_, AppState>, id: String) {
    state.tearoff.close_tab(&id);
}

/// Opens tabs for sessions that just became active (those not open anywhere yet), in one go.
#[tauri::command]
fn window_open_tabs(state: State<'_, AppState>, ids: Vec<String>) {
    state.tearoff.open_tabs(&ids);
}

/// Closes several tabs in one go (sessions that ended, when tabs are only for active ones).
#[tauri::command]
fn window_close_tabs(state: State<'_, AppState>, ids: Vec<String>) {
    state.tearoff.close_tabs(&ids);
}

/// Sends files and folders to connections, into `folder` on each remote (see
/// `Core::send_files`). Returns the transfer ids; progress arrives as `transfer` events.
#[tauri::command]
async fn send_files(
    state: State<'_, AppState>,
    ids: Vec<String>,
    paths: Vec<String>,
    folder: String,
) -> CmdResult<Vec<u64>> {
    let core = std::sync::Arc::clone(&state.core);
    let paths: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
    tauri::async_runtime::spawn_blocking(move || core.send_files(&ids, &paths, &folder))
        .await
        .map_err(|e| e.to_string())?
        .map_err(err)
}

/// What dropping the dragged files at the pointer would do in this window (the page decides).
#[tauri::command]
fn drop_effect(window: tauri::WebviewWindow, copy: bool) {
    #[cfg(windows)]
    file_drop::set_effect(window.label(), copy);
    #[cfg(not(windows))]
    let _ = (window, copy);
}

/// Starts dragging files onto a session at a point (remote pixels). Resolves once the
/// remote drag is under way; `remote-drag` events say what the remote would do.
#[tauri::command]
async fn remote_drag_start(
    state: State<'_, AppState>,
    id: String,
    paths: Vec<String>,
    x: u16,
    y: u16,
) -> CmdResult<u64> {
    let core = std::sync::Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        let paths: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
        let listing = rdp_companion_proto::transfer::list(&paths);
        anyhow::ensure!(!listing.entries.is_empty(), "nothing to drag");
        core.companions.drag_in(&id, listing, x, y)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(err)
}

#[tauri::command]
fn remote_drag_move(state: State<'_, AppState>, id: String, x: u16, y: u16) {
    state.core.companions.drag_move(&id, x, y);
}

#[tauri::command]
fn remote_drag_drop(state: State<'_, AppState>, id: String, x: u16, y: u16) {
    state.core.companions.drag_drop(&id, x, y);
}

#[tauri::command]
fn remote_drag_cancel(state: State<'_, AppState>, id: String) {
    state.core.companions.drag_cancel(&id);
}

/// The pointer left a session with the button held (at the edge, remote pixels): if files
/// are being dragged there, the drag carries on on this PC.
#[tauri::command]
fn drag_out_probe(state: State<'_, AppState>, id: String, x: u16, y: u16) {
    state.core.companions.drag_out_probe(&id, x, y);
}

/// Stops a send.
#[tauri::command]
fn cancel_transfer(state: State<'_, AppState>, id: u64) {
    state.core.companions.cancel(id);
}

/// Forgets finished sends.
#[tauri::command]
fn clear_transfers(state: State<'_, AppState>) {
    state.core.companions.clear_finished();
}

/// Sends in progress or recently finished (for a UI that just loaded).
#[tauri::command]
fn transfers(state: State<'_, AppState>) -> Vec<companion_link::TransferView> {
    state.core.companions.transfers()
}

/// Recent host stats per session, oldest first (for a window that just loaded).
#[tauri::command]
fn host_stats(state: State<'_, AppState>) -> std::collections::HashMap<String, Vec<companion_link::StatsView>> {
    state.core.companions.stats_history()
}

/// Launches, restarts or closes a program on each connection's host through its companion
/// (connecting first where needed). Replies once every host has answered.
#[tauri::command]
async fn control_app(
    state: State<'_, AppState>,
    ids: Vec<String>,
    action: rdp_companion_proto::AppAction,
    path: String,
) -> CmdResult<Vec<core::AppOutcome>> {
    let core = Arc::clone(&state.core);
    Ok(core.control_app(ids, action, path).await)
}

/// Installs the companion on a connection's host over WinRM (experimental, manual trigger).
#[tauri::command]
async fn companion_install(state: State<'_, AppState>, id: String) -> CmdResult<String> {
    let core = std::sync::Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || core.install_companion(&id))
        .await
        .map_err(|e| e.to_string())?
        .map(|outcome| format!("{outcome:?}"))
        .map_err(err)
}

/// Installs the companion through the session (no WinRM): types the install command there.
#[tauri::command]
async fn companion_install_in_session(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let core = std::sync::Arc::clone(&state.core);
    core.install_companion_in_session(&id).await.map_err(err)
}

#[tauri::command]
async fn companion_uninstall(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let core = std::sync::Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || core.uninstall_companion(&id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(err)
}

/// Adds a host to the WinRM client's TrustedHosts (raises a UAC prompt), then retries the
/// companion install for that connection.
#[tauri::command]
async fn companion_trust_host(state: State<'_, AppState>, id: String, host: String) -> CmdResult<String> {
    let core = std::sync::Arc::clone(&state.core);
    tauri::async_runtime::spawn_blocking(move || {
        core.trust_host(&host)?;
        core.install_companion(&id).map(|outcome| format!("{outcome:?}"))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(err)
}

#[tauri::command]
fn engine_set_thumbnail_width(state: State<'_, AppState>, width: u32) {
    let current = state.core.engine.settings();
    // Bucket to 64px steps so slider drags don't reallocate every surface on each pixel.
    let width = width.clamp(160, 1920).div_ceil(64) * 64;
    if current.thumbnail_width != width {
        state.core.engine.update_settings(EngineSettings {
            thumbnail_width: width,
            ..current
        });
    }
}

#[tauri::command]
fn engine_input(state: State<'_, AppState>, id: String, events: Vec<InputEvent>) {
    state.core.engine.input(&id, events);
}

/// Sends a key combination (scancodes pressed in order, released in reverse).
#[tauri::command]
fn engine_send_keys(state: State<'_, AppState>, id: String, scancodes: Vec<u16>) {
    let mut events: Vec<InputEvent> = scancodes
        .iter()
        .map(|&code| InputEvent::Key { code, down: true })
        .collect();
    events.extend(
        scancodes
            .iter()
            .rev()
            .map(|&code| InputEvent::Key { code, down: false }),
    );
    state.core.engine.input(&id, events);
}

#[tauri::command]
fn engine_ctrl_alt_del(state: State<'_, AppState>, id: String) {
    state.core.engine.ctrl_alt_del(&id);
}

#[tauri::command]
fn engine_repost_surfaces(window: tauri::Window, state: State<'_, AppState>) -> CmdResult<()> {
    state.surfaces.repost_all(window.label()).map_err(err)
}

// ── Certificates, API, UI ───────────────────────────────────────────────────

#[tauri::command]
fn trust_certificate(state: State<'_, AppState>, endpoint: String, fingerprint: String) {
    state.core.trust_certificate(&endpoint, &fingerprint);
}

#[tauri::command]
fn list_certificates(state: State<'_, AppState>) -> Vec<certs::TrustedCertificate> {
    state.core.certs.list()
}

#[tauri::command]
fn forget_certificate(state: State<'_, AppState>, endpoint: String) {
    state.core.certs.forget(&endpoint);
}

#[tauri::command]
fn api_info(state: State<'_, AppState>) -> ApiInfo {
    state.core.api_info()
}

#[tauri::command]
fn regenerate_api_token(state: State<'_, AppState>) -> CmdResult<ApiInfo> {
    state.core.regenerate_api_token().map_err(err)
}

/// Opens an http(s) link in the default browser (the WebView cannot open windows).
#[tauri::command]
fn open_url(url: String) -> CmdResult<()> {
    let ok = (url.starts_with("http://") || url.starts_with("https://"))
        && !url.chars().any(|c| c.is_whitespace() || c == '"' || c.is_control());
    if !ok {
        return Err("only http(s) links can be opened".into());
    }
    #[cfg(windows)]
    std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", &url])
        .spawn()
        .map_err(|e| format!("open browser: {e}"))?;
    #[cfg(not(windows))]
    std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" })
        .arg(&url)
        .spawn()
        .map_err(|e| format!("open browser: {e}"))?;
    Ok(())
}

/// What the window shows (answers GET /api/v1/ui).
#[tauri::command]
fn report_ui_state(app_state: State<'_, AppState>, state: UiState) {
    app_state.core.set_ui_state(state);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// Logs to the console and to `<app log dir>/rdp-app.log` (rotated at startup), so
/// problems in release builds can be looked at afterwards.
fn init_logging(log_dir: Option<std::path::PathBuf>) {
    use tracing_subscriber::prelude::*;

    let filter = || {
        tracing_subscriber::EnvFilter::try_from_env("RDP_LOG")
            .unwrap_or_else(|_| "warn,rdp_engine=info,rdp_app_lib=info,rdp_clipboard=info".into())
    };
    let file = log_dir.and_then(|dir| {
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join("rdp-app.log");
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 10 * 1024 * 1024) {
            let _ = std::fs::rename(&path, dir.join("rdp-app.old.log"));
        }
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok()
    });
    let file_layer = file.map(|f| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
            .with_filter(filter())
    });
    let _ = tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().compact().with_filter(filter()))
        .with(file_layer)
        .try_init();
}

pub fn run() {
    tauri::Builder::default()
        // A second launch focuses the running window instead of starting a new app.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        // Frames for pages that pull them (see frames_pull.rs); unused where WebView2 shares them.
        .register_asynchronous_uri_scheme_protocol(frames_pull::SCHEME, |_ctx, request, responder| {
            tauri::async_runtime::spawn(async move { responder.respond(frames_pull::serve(request).await) });
        })
        // Updates: checked, downloaded and installed from the UI (the release's latest.json on
        // GitHub, signed with the key whose public half is in tauri.conf.json).
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .on_window_event(|window, event| match event {
            // Closing the main window quits, taking any detached windows with it.
            tauri::WindowEvent::CloseRequested { .. } if window.label() == frames_host::MAIN_WINDOW => {
                window.app_handle().exit(0);
            }
            // A detached window closed: its tabs go back to the main window. Done off the
            // event loop's dispatch of this event: it talks to webviews and emits events.
            tauri::WindowEvent::Destroyed if window.label().starts_with(tearoff::PREFIX) => {
                #[cfg(windows)]
                file_drop::forget(window.label());
                let app = window.app_handle().clone();
                let label = window.label().to_owned();
                std::thread::spawn(move || {
                    if let Some(state) = app.try_state::<AppState>() {
                        state.tearoff.window_closed(&label);
                    }
                });
            }
            #[cfg(target_os = "macos")]
            tauri::WindowEvent::DragDrop(drop) => mac_file_drag(window, drop),
            _ => {}
        })
        .setup(|app| {
            init_logging(app.path().app_log_dir().ok());
            tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");
            let dir = app.path().app_data_dir()?;
            dpapi::set_app_id(&app.config().identifier);
            #[cfg(target_os = "macos")]
            clipboard::init(app.handle());
            let store = Store::open(&dir)?;
            let certs = Arc::new(certs::CertStore::open(&dir));

            let (bus, _) = tokio::sync::broadcast::channel::<Value>(1024);
            let handle = app.handle().clone();
            let sink_bus = bus.clone();
            let events: rdp_engine::EventSink = Arc::new(move |event: EngineEvent| {
                let _ = handle.emit("session-event", &event);
                if let Ok(v) = serde_json::to_value(&event) {
                    let _ = sink_bus.send(v);
                }
                // Drive the companion auto-install off the same event stream.
                if let Some(state) = handle.try_state::<AppState>() {
                    state.core.on_engine_event(&event);
                }
            });

            // WebView2 shares buffers with the page (Windows); elsewhere pages pull frames.
            // RDP_FRAMES=pull makes Windows pull too, to test that path.
            let pull = !cfg!(windows) || std::env::var("RDP_FRAMES").is_ok_and(|v| v == "pull");
            let (surfaces, provider): (Arc<dyn frames_host::FrameHost>, Arc<dyn rdp_engine::SurfaceProvider>) = if pull
            {
                let pulled = frames_pull::PulledSurfaces::install(app.handle().clone());
                (pulled.clone(), pulled)
            } else {
                #[cfg(windows)]
                {
                    let shared = frames::WebviewSurfaces::new(app.handle().clone());
                    (shared.clone(), shared)
                }
                #[cfg(not(windows))]
                unreachable!("pages always pull frames off Windows")
            };

            let engine = Engine::new(provider, events, EngineSettings::default());
            engine.set_certificate_store(Some(certs.clone() as Arc<dyn rdp_engine::CertificateStore>));
            let core = Arc::new(Core::new(store, engine, app.handle().clone(), certs, bus));
            let weak = Arc::downgrade(&core);
            core.companions.set_prefs_source(Arc::new(move |id: &str| {
                weak.upgrade().map(|c| c.companion_prefs(id)).unwrap_or_default()
            }));
            core.apply_settings();

            let tearoff = tearoff::Tearoff::new(app.handle().clone(), core.engine.clone(), surfaces.clone());
            app.manage(AppState {
                core,
                surfaces,
                tearoff,
            });

            #[cfg(windows)]
            if let Some(window) = app.get_webview_window(frames_host::MAIN_WINDOW) {
                configure_webview(&window);
            }

            // The window starts hidden to avoid a white flash; the UI shows it after
            // its first paint. Fall back in case the UI fails to load.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(4));
                if let Some(w) = handle.get_webview_window("main")
                    && !w.is_visible().unwrap_or(true)
                {
                    let _ = w.show();
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_library,
            add_connections,
            update_connection,
            reveal_password,
            set_connection_settings,
            set_group_settings,
            delete_connections,
            reorder_connections,
            save_groups,
            replace_group,
            save_settings,
            export_data,
            preview_import,
            apply_import,
            read_text_file,
            write_text_file,
            connect,
            disconnect,
            reconnect,
            running_sessions,
            session_snapshot,
            engine_set_viewport,
            engine_set_visibility,
            engine_set_thumbnail_width,
            engine_input,
            engine_ctrl_alt_del,
            engine_repost_surfaces,
            window_layout,
            window_move_tab,
            window_prepare,
            window_tear_tab,
            window_drag,
            window_detach_tab,
            window_set_tab_area,
            window_set_material,
            window_reorder_tabs,
            window_focus,
            window_show_tab,
            window_open_tab,
            window_set_main_tabs,
            window_close_tab,
            window_open_tabs,
            window_close_tabs,
            companion_install,
            drop_effect,
            remote_drag_start,
            remote_drag_move,
            remote_drag_drop,
            remote_drag_cancel,
            drag_out_probe,
            send_files,
            cancel_transfer,
            clear_transfers,
            transfers,
            host_stats,
            companion_uninstall,
            companion_install_in_session,
            companion_trust_host,
            engine_send_keys,
            trust_certificate,
            list_certificates,
            forget_certificate,
            api_info,
            regenerate_api_token,
            report_ui_state,
            open_url,
            control_app,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { .. } = event
                && let Some(state) = app.try_state::<AppState>()
            {
                state.core.engine.disconnect_all();
                // Let sessions close their sockets cleanly.
                std::thread::sleep(Duration::from_millis(250));
            }
        });
}

/// Browser accelerators (F5 reload, Ctrl+P print, Ctrl+F find, …) make no sense in
/// a desktop app and would steal keystrokes meant for remote sessions.
#[cfg(windows)]
pub(crate) fn configure_webview(window: &tauri::WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings3;
    use windows_core::Interface as _;

    // Files dragged in from other apps come to us (with their paths), not the page.
    file_drop::install(window);
    // Remote resizes wait until a title-bar or edge drag is let go.
    size_move::watch(window);
    if cfg!(debug_assertions) {
        return; // keep reload/devtools while developing
    }
    let _ = window.with_webview(|pw| unsafe {
        if let Ok(core) = pw.controller().CoreWebView2()
            && let Ok(settings) = core.Settings()
        {
            if let Ok(s3) = settings.cast::<ICoreWebView2Settings3>() {
                let _ = s3.SetAreBrowserAcceleratorKeysEnabled(false);
            }
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
        }
    });
}

/// Files dragged in from other apps, on a Mac (Tauri's own handler has their paths): told to
/// the window's page as `file-drag`, as `file_drop.rs` does on Windows.
#[cfg(target_os = "macos")]
fn mac_file_drag(window: &tauri::Window, drop: &tauri::DragDropEvent) {
    use tauri::{DragDropEvent, Emitter as _};
    let scale = window.scale_factor().unwrap_or(1.0);
    let (phase, at, paths) = match drop {
        DragDropEvent::Enter { paths, position } => ("enter", Some(position), Some(paths)),
        DragDropEvent::Over { position } => ("over", Some(position), None),
        DragDropEvent::Drop { paths, position } => ("drop", Some(position), Some(paths)),
        DragDropEvent::Leave => ("leave", None, None),
        _ => return,
    };
    let (x, y) = at.map_or((0.0, 0.0), |p| (p.x / scale, p.y / scale));
    let mut drag = serde_json::json!({ "phase": phase, "x": x, "y": y });
    if let Some(paths) = paths {
        drag["paths"] = paths.iter().map(|p| p.display().to_string()).collect();
    }
    let _ = window.emit_to(tauri::EventTarget::webview_window(window.label()), "file-drag", drag);
}
