//! Application core shared by the window (Tauri commands) and the REST API, so
//! both behave identically: every operation a user can perform lives here.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use parking_lot::Mutex;
use rdp_engine::{
    AudioMode, CertPolicy, CodecPreference, ConnectParams, DecoderPreference, DeviceRedirection, Engine, EngineEvent,
    EngineSettings, GatewayParams, SessionStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tauri::{AppHandle, Emitter as _, Manager as _};
use tokio::sync::broadcast;

use crate::certs::CertStore;
use crate::profile::Overrides;
use crate::store::{
    self, Connection, ConnectionPatch, ExportOptions, GatewayInput, Group, GroupInput, ImportOptions, ImportPreview,
    ImportSource, Library, NewConnection, OrderEntry, Store,
};

/// Who asked for a change: the window already applied UI-originated changes
/// optimistically, so only API-originated ones are pushed back to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Ui,
    Api,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UiState {
    pub selected_id: Option<String>,
    #[serde(default = "default_view")]
    pub view: String,
    #[serde(default)]
    pub fullscreen: bool,
}

fn default_view() -> String {
    "session".into()
}

/// Replace / import outcome as returned to callers.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceResult {
    pub kept: usize,
    pub added: usize,
    pub removed: usize,
    pub library: Library,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub groups_created: usize,
    pub library: Library,
}

/// One session's state, for API callers.
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ApiInfo {
    pub enabled: bool,
    pub url: String,
    pub token: String,
    pub docs_url: String,
    pub llms_url: String,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Default)]
pub struct ApiRuntime {
    pub port: u16,
    pub running: bool,
    pub error: Option<String>,
    pub shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

/// Backend defaults for settings the UI hasn't saved yet (mirror of DEFAULT_SETTINGS in `src/lib/types.ts`).
pub fn default_settings() -> Map<String, Value> {
    let v = json!({
        "theme": "dark",
        "windowMaterial": "solid",
        "topTabs": "active",
        "sidebarWidth": 248,
        "gridTileWidth": 320,
        "gridCollapsed": [],
        "autoCheckUpdates": true,
        "gridFilter": "all",
        "connectOnSelect": false,
        "maxConcurrentConnects": 6,
        "pauseHiddenSessions": true,
        "codec": "auto",
        "h264Quality": "sharp",
        "videoDecoder": "auto",
        "remoteWallpaper": true,
        "autoReconnect": true,
        "companion": false,
        "hostStatsInterval": 30,
        "directTransfers": true,
        "remoteCommands": false,
        "tabStats": "cpu",
        "clipboardSync": true,
        "audio": "active",
        "microphone": false,
        "driveRedirection": "none",
        "drivePaths": [],
        "printerRedirection": false,
        "smartcardRedirection": false,
        "certificatePolicy": "tofu",
        "apiEnabled": true,
        "apiPort": 47123
    });
    match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

/// Rejects wrongly typed or out-of-range values for known settings keys.
/// Unknown keys (UI layout values) pass through untouched.
pub fn validate_settings(settings: &Map<String, Value>) -> anyhow::Result<()> {
    const CHOICES: &[(&str, &[&str])] = &[
        ("theme", &["dark", "light", "system"]),
        ("windowMaterial", &["solid", "acrylic"]),
        ("topTabs", &["active", "opened"]),
        ("tabStats", &["cpu", "memory", "network", "disk", "off"]),
        ("codec", &["auto", "h264", "remotefx"]),
        ("h264Quality", &["balanced", "sharp"]),
        ("videoDecoder", &["auto", "hardware", "software"]),
        ("audio", &["off", "active", "all"]),
        ("driveRedirection", &["none", "all", "custom"]),
        ("certificatePolicy", &["tofu", "prompt", "ignore"]),
    ];
    const RANGES: &[(&str, u64, u64)] = &[
        ("maxConcurrentConnects", 1, 32),
        ("apiPort", 1024, 65535),
        ("hostStatsInterval", 0, 3600),
    ];
    // Layout sizes from pointer drags may be fractional.
    const SIZES: &[&str] = &["sidebarWidth", "gridTileWidth"];
    let defaults = default_settings();
    for (key, value) in settings {
        let Some(default) = defaults.get(key) else { continue };
        if let Some((_, allowed)) = CHOICES.iter().find(|(k, _)| k == key) {
            match value.as_str() {
                Some(v) if allowed.contains(&v) => {}
                _ => bail!("{key} must be one of {}", allowed.join(", ")),
            }
        } else if let Some(&(_, lo, hi)) = RANGES.iter().find(|(k, ..)| k == key) {
            match value.as_u64() {
                Some(v) if (lo..=hi).contains(&v) => {}
                _ => bail!("{key} must be an integer from {lo} to {hi}"),
            }
        } else if SIZES.contains(&key.as_str()) {
            if !value.as_f64().is_some_and(|v| (0.0..=4096.0).contains(&v)) {
                bail!("{key} must be a number from 0 to 4096");
            }
        } else if default.is_boolean() && !value.is_boolean() {
            bail!("{key} must be true or false");
        } else if default.is_string() && !value.is_string() {
            bail!("{key} must be a string");
        } else if default.is_array() && !value.as_array().is_some_and(|a| a.iter().all(Value::is_string)) {
            bail!("{key} must be an array of strings");
        }
    }
    Ok(())
}

/// After a companion-enabled session connects, how long to wait for an already-installed
/// companion to attach on its own before installing one.
const COMPANION_INSTALL_DELAY: u64 = 8;

pub struct Core {
    store: Mutex<Store>,
    pub engine: Engine,
    app: AppHandle,
    pub certs: Arc<CertStore>,
    ui: Mutex<UiState>,
    bus: broadcast::Sender<Value>,
    pub api: Mutex<ApiRuntime>,
    /// Sessions with a companion attached, and sessions whose auto-install we've already
    /// kicked off this connection. Ephemeral — we never persist "installed"; each connect
    /// re-checks by whether the companion attaches (hosts get reset, IPs change).
    companion: Mutex<CompanionState>,
    /// Attached companions: host stats, file sends, fast clipboard copies.
    pub companions: Arc<crate::companion_link::Companions>,
}

/// What an app control did on one connection.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppOutcome {
    pub id: String,
    pub error: Option<String>,
    pub was_running: bool,
}

/// What a command did on one connection (see [`rdp_companion_proto::RunResult`]), or why
/// it couldn't run (`error`).
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunOutcome {
    pub id: String,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RunOutcome {
    fn new(id: String, result: Result<rdp_companion_proto::RunResult, String>) -> Self {
        match result {
            Ok(r) => Self {
                id,
                pid: Some(r.pid),
                exit_code: r.exit_code,
                stdout: r.stdout,
                stderr: r.stderr,
                truncated: r.truncated,
                timed_out: r.timed_out,
                error: None,
            },
            Err(error) => Self {
                id,
                error: Some(error),
                ..Default::default()
            },
        }
    }
}

#[derive(Default)]
struct CompanionState {
    attached: std::collections::HashSet<String>,
    pending: std::collections::HashSet<String>,
    /// Sessions with an install under way (an auto-install or an update): one at a time,
    /// or the second's copy hits the companion the first just started.
    installing: std::collections::HashSet<String>,
    /// Sessions whose outdated companion we've tried replacing (once per connection).
    updated: std::collections::HashSet<String>,
    /// Sessions we installed the companion on this connection.
    installed: std::collections::HashSet<String>,
    /// Sessions whose companion install failed this connection, and why: what waits for
    /// their companion (a program control, a send) gives up at once with that reason.
    failed: std::collections::HashMap<String, String>,
}

/// Why waiting for a companion is pointless after its install ended `outcome`, if it is.
/// Why the companion isn't there when WinRM can't install it (or this isn't Windows).
const WINRM_UNAVAILABLE: &str = "the companion isn't installed: WinRM isn't available on that host (port 5985 is blocked, \
     or WinRM is off), or this isn't Windows; install it through the session (the tab's menu)";

fn install_failure(outcome: &anyhow::Result<crate::companion::Outcome>) -> Option<String> {
    use crate::companion::Outcome;
    match outcome {
        Ok(Outcome::Installed) => None,
        Ok(Outcome::NeedsTrust) => {
            Some("the companion isn't installed yet: this PC has to trust the host first (Set up the companion)".into())
        }
        Ok(Outcome::WinrmUnavailable) => Some(WINRM_UNAVAILABLE.into()),
        Err(e) => {
            let detail = format!("{e:#}");
            let detail = detail.lines().next().unwrap_or("").trim();
            Some(format!(
                "the companion couldn't be installed: {}",
                detail.chars().take(160).collect::<String>()
            ))
        }
    }
}

/// "the companion …" → "The companion …", for messages shown on their own.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

impl Core {
    pub fn new(
        store: Store,
        engine: Engine,
        app: AppHandle,
        certs: Arc<CertStore>,
        bus: broadcast::Sender<Value>,
    ) -> Self {
        let companions = crate::companion_link::Companions::new(app.clone(), engine.clone());
        engine.set_companion_host(Some(Arc::clone(&companions) as Arc<dyn rdp_engine::CompanionHost>));
        Self {
            store: Mutex::new(store),
            engine,
            app,
            companions,
            certs,
            ui: Mutex::new(UiState {
                view: default_view(),
                ..Default::default()
            }),
            bus,
            api: Mutex::new(ApiRuntime::default()),
            companion: Mutex::new(CompanionState::default()),
        }
    }

    /// Observes engine events for the companion: tracks attach state and, when a
    /// companion-enabled connection comes up without one attaching shortly, installs it.
    pub fn on_engine_event(self: &Arc<Self>, event: &EngineEvent) {
        match event {
            EngineEvent::CompanionConnected { id, build, .. } => {
                {
                    let mut c = self.companion.lock();
                    c.attached.insert(id.clone());
                    c.failed.remove(id);
                }
                self.maybe_update_companion(id.clone(), build);
            }
            EngineEvent::CompanionDisconnected { id } => {
                self.companion.lock().attached.remove(id);
            }
            EngineEvent::CompanionRefused { id, protocol } => {
                // Refused again after installing ours: what this app carries is out of date
                // (a dev build whose companion wasn't rebuilt), so installing won't help.
                if self.companion.lock().installed.contains(id) {
                    let exe = crate::companion::companion_exe().map(|p| p.display().to_string());
                    tracing::warn!(
                        session = %id,
                        protocol,
                        ours = rdp_companion_proto::PROTOCOL_VERSION,
                        exe = ?exe,
                        "the companion this app carries speaks another protocol; rebuild it (cargo build -p rdp-companion)"
                    );
                }
            }
            EngineEvent::Status { id, status, .. } => match status {
                SessionStatus::Connected => self.maybe_install_companion(id.clone()),
                // Session ended: forget it, so a later connect re-checks from scratch.
                SessionStatus::Idle | SessionStatus::Error => {
                    let mut c = self.companion.lock();
                    c.attached.remove(id);
                    c.pending.remove(id);
                    c.installing.remove(id);
                    c.updated.remove(id);
                    c.installed.remove(id);
                    c.failed.remove(id);
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// If the connection wants a companion, wait briefly for one (an already-installed
    /// companion self-starts), then install over WinRM if none attached.
    fn maybe_install_companion(self: &Arc<Self>, id: String) {
        let enabled = self.effective_settings(&id).get("companion").and_then(Value::as_bool) == Some(true);
        if !enabled {
            return;
        }
        if !self.companion.lock().pending.insert(id.clone()) {
            return; // already handling this session
        }
        let core = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(COMPANION_INSTALL_DELAY)).await;
            if !core.engine.running().contains(&id) {
                return; // gone already
            }
            {
                let mut c = core.companion.lock();
                // The resident companion attached on its own, or another install (an update)
                // is under way or already ran: nothing to do.
                if c.attached.contains(&id) || c.installed.contains(&id) || !c.installing.insert(id.clone()) {
                    return;
                }
            }
            if !cfg!(windows) {
                {
                    let mut c = core.companion.lock();
                    c.installing.remove(&id);
                    // Callers waiting for it (POST /run) hear why at once.
                    c.failed.insert(id.clone(), WINRM_UNAVAILABLE.into());
                }
                core.emit_companion("winrm-unavailable", &id, None);
                return;
            }
            core.emit_companion("installing", &id, None);
            let outcome = {
                let core = Arc::clone(&core);
                let id = id.clone();
                tauri::async_runtime::spawn_blocking(move || core.install_companion(&id)).await
            };
            {
                let mut c = core.companion.lock();
                c.installing.remove(&id);
                match outcome.as_ref().ok().and_then(install_failure) {
                    Some(reason) => c.failed.insert(id.clone(), reason),
                    None => c.failed.remove(&id),
                };
            }
            match outcome {
                Ok(Ok(crate::companion::Outcome::Installed)) => {
                    // The attach event will follow.
                    core.companion.lock().installed.insert(id.clone());
                }
                Ok(Ok(crate::companion::Outcome::NeedsTrust)) => {
                    let host = core.store.lock().credentials(&id).map(|c| c.host).unwrap_or_default();
                    core.emit_companion("needs-trust", &id, Some(&host));
                }
                Ok(Ok(crate::companion::Outcome::WinrmUnavailable)) => {
                    core.emit_companion("winrm-unavailable", &id, None)
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %format!("{e:#}"), "companion auto-install failed");
                    core.emit_companion("failed", &id, None);
                }
                Err(_) => {}
            }
        });
    }

    /// A companion attached that isn't the build this app carries (an older one left on the
    /// host, say): replace it over WinRM, once per connection. It keeps working meanwhile
    /// (it speaks the same protocol), and the new one attaches in its place.
    fn maybe_update_companion(self: &Arc<Self>, id: String, build: &str) {
        let Some(bundled) = crate::companion::bundled_build() else {
            return;
        };
        if build == bundled {
            return;
        }
        if self.effective_settings(&id).get("companion").and_then(Value::as_bool) != Some(true) {
            return;
        }
        {
            let mut c = self.companion.lock();
            // Once per connection, and not while another install runs (it deploys this
            // build anyway).
            if c.installing.contains(&id) || !c.updated.insert(id.clone()) {
                return;
            }
            c.installing.insert(id.clone());
        }
        tracing::info!(session = %id, running = %build, bundled = %bundled, "replacing an outdated companion");
        let core = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let outcome = {
                let core = Arc::clone(&core);
                let id = id.clone();
                tauri::async_runtime::spawn_blocking(move || core.install_companion(&id)).await
            };
            {
                let mut c = core.companion.lock();
                c.installing.remove(&id);
                if matches!(outcome, Ok(Ok(crate::companion::Outcome::Installed))) {
                    c.installed.insert(id.clone());
                }
            }
            match outcome {
                Ok(Ok(outcome)) => tracing::info!(session = %id, ?outcome, "companion update"),
                Ok(Err(e)) => tracing::warn!(session = %id, error = %format!("{e:#}"), "companion update failed"),
                Err(_) => {}
            }
        });
    }

    fn emit_companion(&self, status: &str, id: &str, host: Option<&str>) {
        let _ = self
            .app
            .emit("companion-status", json!({ "id": id, "status": status, "host": host }));
    }

    /// Adds a host to the WinRM client's TrustedHosts (elevated). Blocking.
    pub fn trust_host(&self, host: &str) -> anyhow::Result<()> {
        crate::companion::trust_host(host)
    }

    /// Event stream for API subscribers (session events, library changes, UI state).
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.bus.subscribe()
    }

    pub fn publish(&self, event: Value) {
        let _ = self.bus.send(event);
    }

    fn changed(&self, origin: Origin) {
        // The window that made a UI change already shows it; other windows don't.
        if origin == Origin::Api || self.app.webview_windows().len() > 1 {
            let _ = self.app.emit("library-changed", self.library());
        }
        self.publish(json!({ "type": "libraryChanged" }));
    }

    // ── Library ─────────────────────────────────────────────────────────────

    pub fn library(&self) -> Library {
        self.store.lock().library()
    }

    pub fn connection(&self, id: &str) -> anyhow::Result<Connection> {
        self.store.lock().connection(id).context("connection not found")
    }

    /// A connection's saved password, for the edit form's show-password button (None if it
    /// has none). Only the app's own window asks; the REST API has no way to read passwords.
    pub fn reveal_password(&self, id: &str) -> anyhow::Result<Option<String>> {
        let password = self.store.lock().credentials(id)?.password;
        Ok((!password.is_empty()).then_some(password))
    }

    pub fn group(&self, id: &str) -> anyhow::Result<Group> {
        self.store.lock().group(id).context("group not found")
    }

    pub fn add_connections(&self, items: Vec<NewConnection>, origin: Origin) -> anyhow::Result<Vec<Connection>> {
        let added = self.store.lock().add(items)?;
        self.changed(origin);
        Ok(added)
    }

    pub fn update_connection(&self, id: &str, patch: ConnectionPatch, origin: Origin) -> anyhow::Result<Connection> {
        let audio_changed = patch.settings.is_some() || patch.group_id.is_some();
        let c = self.store.lock().update(id, patch)?;
        if audio_changed {
            self.apply_audio(id);
            self.companions.refresh_intervals();
        }
        self.changed(origin);
        Ok(c)
    }

    /// Replaces a connection's setting overrides and applies what can change live (sound).
    /// Returns false when its session must reconnect to hear it (it connected with sound
    /// off, so has no audio channel).
    pub fn set_connection_settings(&self, id: &str, settings: Overrides, origin: Origin) -> anyhow::Result<bool> {
        self.store.lock().update(
            id,
            ConnectionPatch {
                settings: Some(settings),
                ..Default::default()
            },
        )?;
        let live = self.apply_audio(id);
        self.companions.refresh_intervals();
        self.changed(origin);
        Ok(live)
    }

    /// Replaces a group's setting overrides; running sessions pick up what can change live.
    pub fn set_group_settings(&self, id: &str, settings: Overrides, origin: Origin) -> anyhow::Result<Group> {
        let group = self.store.lock().set_group_settings(id, settings)?;
        for session in self.engine.running() {
            self.apply_audio(&session);
        }
        self.companions.refresh_intervals();
        self.changed(origin);
        Ok(group)
    }

    /// A connection's settings: the app's, overridden by its group's, then its own.
    pub fn effective_settings(&self, id: &str) -> Map<String, Value> {
        let app = self.settings();
        match self.store.lock().layers(id) {
            Some((group, conn)) => crate::profile::resolve(&app, &[&group, &conn]),
            None => app,
        }
    }

    /// A connection's host stats interval in seconds (0: off), from its settings.
    /// What a session's settings ask of its companion.
    pub fn companion_prefs(&self, id: &str) -> crate::companion_link::CompanionPrefs {
        let s = self.effective_settings(id);
        let on = s.get("companion").and_then(Value::as_bool) == Some(true);
        crate::companion_link::CompanionPrefs {
            stats_interval: self.stats_interval(id),
            direct: on && s.get("directTransfers").and_then(Value::as_bool) != Some(false),
            host: self.store.lock().connection(id).map(|c| c.host).unwrap_or_default(),
        }
    }

    pub fn stats_interval(&self, id: &str) -> u32 {
        let s = self.effective_settings(id);
        let on = s.get("companion").and_then(Value::as_bool) == Some(true);
        let secs = s.get("hostStatsInterval").and_then(Value::as_u64).unwrap_or(30);
        if on { u32::try_from(secs).unwrap_or(u32::MAX) } else { 0 }
    }

    /// Sends files and folders to connections, saving them into `folder` on each remote
    /// (`Desktop`, `Downloads`, `Documents`, optionally with a subfolder, or a full path).
    /// A connection that isn't connected is connected first; each send starts once its
    /// companion attaches. Progress arrives as `transfer` events. Blocking (lists the
    /// files).
    pub fn send_files(
        self: &Arc<Self>,
        ids: &[String],
        paths: &[std::path::PathBuf],
        folder: &str,
    ) -> anyhow::Result<Vec<u64>> {
        use rdp_companion_proto::Entry;

        anyhow::ensure!(!ids.is_empty(), "no connections to send to");
        let listing = rdp_companion_proto::transfer::list(paths);
        anyhow::ensure!(!listing.entries.is_empty(), "nothing to send");
        let entries: Arc<[Entry]> = listing.entries.clone().into();
        let folder = if folder.trim().is_empty() {
            "Desktop"
        } else {
            folder.trim()
        };
        let mut started = Vec::new();
        for id in ids {
            self.connection(id)?;
            let transfer = self.companions.register(id, &listing, folder);
            started.push(transfer);
            if self.effective_settings(id).get("companion").and_then(Value::as_bool) != Some(true) {
                self.companions.fail(
                    transfer,
                    "Turn on the companion for this connection to send files to it",
                );
                continue;
            }
            if self.companions.is_attached(id) {
                if let Err(e) = self
                    .companions
                    .start(transfer, Arc::clone(&entries), listing.paths.clone(), folder)
                {
                    self.companions.fail(transfer, &e.to_string());
                }
                continue;
            }
            if !self.engine.running().contains(id) {
                self.connect(std::slice::from_ref(id));
            }
            let (core, id, entries, paths, folder) = (
                Arc::clone(self),
                id.clone(),
                Arc::clone(&entries),
                listing.paths.clone(),
                folder.to_owned(),
            );
            tauri::async_runtime::spawn(async move {
                // Connecting can include installing the companion; give it a while.
                let deadline = tokio::time::Instant::now() + Duration::from_secs(150);
                loop {
                    if core.companions.state(transfer) != Some(crate::companion_link::TransferState::Waiting) {
                        return; // cancelled meanwhile
                    }
                    if core.companions.is_attached(&id) {
                        if let Err(e) = core.companions.start(transfer, entries, paths, &folder) {
                            core.companions.fail(transfer, &e.to_string());
                        }
                        return;
                    }
                    let failed = core.companion.lock().failed.get(&id).cloned();
                    if let Some(reason) = failed {
                        core.companions.fail(transfer, &sentence(&reason));
                        return;
                    }
                    if tokio::time::Instant::now() >= deadline || !core.engine.running().contains(&id) {
                        core.companions
                            .fail(transfer, "The companion didn't attach (is it installed on that host?)");
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            });
        }
        Ok(started)
    }

    /// Launches, restarts or closes the program at `path` on each connection's host,
    /// through its companion, connecting first where needed. One outcome per connection.
    pub async fn control_app(
        self: &Arc<Self>,
        ids: Vec<String>,
        action: rdp_companion_proto::AppAction,
        path: String,
    ) -> Vec<AppOutcome> {
        let tasks: Vec<_> = ids
            .into_iter()
            .map(|id| {
                let (core, path) = (Arc::clone(self), path.clone());
                tauri::async_runtime::spawn(async move {
                    let result = core.control_app_on(&id, action, &path).await;
                    AppOutcome {
                        id,
                        was_running: *result.as_ref().unwrap_or(&false),
                        error: result.err(),
                    }
                })
            })
            .collect();
        let mut out = Vec::with_capacity(tasks.len());
        for task in tasks {
            if let Ok(outcome) = task.await {
                out.push(outcome);
            }
        }
        out
    }

    async fn control_app_on(
        self: &Arc<Self>,
        id: &str,
        action: rdp_companion_proto::AppAction,
        path: &str,
    ) -> Result<bool, String> {
        self.connection(id).map_err(|e| e.to_string())?;
        self.companion_ready(id).await?;
        self.companions.control_app(id, action, path).await
    }

    /// Runs a command on each connection's host, through its companion, connecting first
    /// where needed. One outcome per connection.
    pub async fn run_command(
        self: &Arc<Self>,
        ids: Vec<String>,
        spec: rdp_companion_proto::RunSpec,
    ) -> Vec<RunOutcome> {
        let tasks: Vec<_> = ids
            .into_iter()
            .map(|id| {
                let (core, spec, key) = (Arc::clone(self), spec.clone(), id.clone());
                let task = tauri::async_runtime::spawn(async move {
                    let result = core.run_command_on(&id, spec).await;
                    RunOutcome::new(id, result)
                });
                (key, task)
            })
            .collect();
        let mut out = Vec::with_capacity(tasks.len());
        for (id, task) in tasks {
            // Every connection asked about gets an answer, even one whose task failed.
            out.push(task.await.unwrap_or_else(|e| {
                tracing::warn!(session = %id, error = %e, "running a command failed");
                RunOutcome::new(id, Err("running it failed in this app (see its log)".into()))
            }));
        }
        out
    }

    async fn run_command_on(
        self: &Arc<Self>,
        id: &str,
        spec: rdp_companion_proto::RunSpec,
    ) -> Result<rdp_companion_proto::RunResult, String> {
        self.connection(id).map_err(|e| e.to_string())?;
        if self
            .effective_settings(id)
            .get("remoteCommands")
            .and_then(Value::as_bool)
            != Some(true)
        {
            return Err("turn on remote commands for this connection".into());
        }
        self.companion_ready(id).await?;
        self.companions.run(id, spec).await
    }

    /// Waits for a connection's companion to attach, connecting it first if it isn't.
    async fn companion_ready(self: &Arc<Self>, id: &str) -> Result<(), String> {
        if self.effective_settings(id).get("companion").and_then(Value::as_bool) != Some(true) {
            return Err("turn on the companion for this connection".into());
        }
        if !self.companions.is_attached(id) {
            if !self.engine.running().iter().any(|r| r == id) {
                self.connect(&[id.to_owned()]);
            }
            // Connecting can include installing the companion; give it a while, unless its
            // install already failed.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(150);
            while !self.companions.is_attached(id) {
                let failed = self.companion.lock().failed.get(id).cloned();
                if let Some(reason) = failed {
                    return Err(reason);
                }
                if tokio::time::Instant::now() >= deadline || !self.engine.running().iter().any(|r| r == id) {
                    return Err("the companion didn't attach (is it installed on that host?)".into());
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
        }
        Ok(())
    }

    /// Installs the companion on a connection's host over WinRM (experimental). Blocking.
    pub fn install_companion(&self, id: &str) -> anyhow::Result<crate::companion::Outcome> {
        let creds = self.store.lock().credentials(id)?;
        let target = crate::companion::Target {
            host: creds.host,
            username: creds.username,
            domain: creds.domain,
            password: creds.password,
        };
        let exe = crate::companion::companion_exe()?;
        tracing::info!(
            exe = %exe.display(),
            build = ?crate::companion::bundled_build(),
            "installing the companion"
        );
        crate::companion::install_over_winrm(&target, &exe)
    }

    /// Installs the companion through the session itself (no WinRM): opens Run there and types
    /// the install line into a PowerShell window (`companion::session_install_script`). Returns
    /// once it's typed; the companion attaching (or the window showing why not) follows.
    pub async fn install_companion_in_session(self: &Arc<Self>, id: &str) -> anyhow::Result<()> {
        if self.effective_settings(id).get("companion").and_then(Value::as_bool) != Some(true) {
            bail!("turn the companion on for this connection first (Edit → Companion)");
        }
        if !self.engine.running().iter().any(|r| r == id) {
            bail!("connect to it first");
        }
        if self.companion.lock().attached.contains(id) {
            bail!("its companion is already running");
        }
        let version = self.app.package_info().version.to_string();
        let sha256 = tauri::async_runtime::spawn_blocking(crate::companion::bundled_sha256)
            .await
            .ok()
            .flatten();
        let script = crate::companion::session_install_script(&version, sha256.as_deref())?;
        tracing::info!(session = %id, version, "installing the companion through the session");
        let keys = |spec: &str| crate::keys::combo(spec).expect("a known key");
        self.engine.input(id, keys("win+r"));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        self.engine.input(
            id,
            crate::keys::text("powershell -NoProfile -NoExit -ExecutionPolicy Bypass"),
        );
        self.engine.input(id, keys("enter"));
        // The console takes keys as soon as its window is up, even before PowerShell is.
        tokio::time::sleep(Duration::from_millis(3000)).await;
        for chunk in script.as_bytes().chunks(200) {
            let chunk = std::str::from_utf8(chunk).expect("the script is ASCII");
            self.engine.input(id, crate::keys::text(chunk));
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        self.engine.input(id, keys("enter"));

        // Say so when it attaches (within a couple of minutes: the download).
        let core = Arc::clone(self);
        let id = id.to_owned();
        tauri::async_runtime::spawn(async move {
            for _ in 0..120 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if core.companion.lock().attached.contains(&id) {
                    core.companion.lock().failed.remove(&id);
                    core.emit_companion("installed", &id, None);
                    return;
                }
            }
            core.emit_companion("session-install-silent", &id, None);
        });
        Ok(())
    }

    /// Removes the companion from a connection's host over WinRM. Blocking.
    pub fn uninstall_companion(&self, id: &str) -> anyhow::Result<()> {
        let creds = self.store.lock().credentials(id)?;
        let target = crate::companion::Target {
            host: creds.host,
            username: creds.username,
            domain: creds.domain,
            password: creds.password,
        };
        crate::companion::uninstall_over_winrm(&target)
    }

    /// The audio mode a connection should use.
    fn audio_mode(&self, id: &str) -> AudioMode {
        match self.effective_settings(id).get("audio").and_then(Value::as_str) {
            Some("off") => AudioMode::Off,
            Some("all") => AudioMode::All,
            _ => AudioMode::Active,
        }
    }

    fn apply_audio(&self, id: &str) -> bool {
        self.engine.set_audio(id, self.audio_mode(id))
    }

    pub fn delete_connections(&self, ids: &[String], origin: Origin) -> anyhow::Result<()> {
        for id in ids {
            self.engine.disconnect(id);
        }
        self.store.lock().delete(ids)?;
        self.changed(origin);
        Ok(())
    }

    pub fn reorder(&self, order: Vec<OrderEntry>, origin: Origin) -> anyhow::Result<()> {
        self.store.lock().reorder(order)?;
        self.changed(origin);
        Ok(())
    }

    pub fn save_groups(&self, groups: Vec<GroupInput>, origin: Origin) -> anyhow::Result<Library> {
        let lib = {
            let mut store = self.store.lock();
            store.save_groups(groups)?;
            store.library()
        };
        self.changed(origin);
        Ok(lib)
    }

    pub fn create_group(&self, name: &str, gateway: Option<GatewayInput>, origin: Origin) -> anyhow::Result<Group> {
        let g = self.store.lock().create_group(name, gateway)?;
        self.changed(origin);
        Ok(g)
    }

    /// Updates one group (name / collapsed / gateway) without touching the others.
    pub fn update_group(
        &self,
        id: &str,
        name: Option<String>,
        collapsed: Option<bool>,
        gateway: Option<Option<GatewayInput>>,
        origin: Origin,
    ) -> anyhow::Result<Group> {
        let group = {
            let mut store = self.store.lock();
            let lib = store.library();
            let Some(current) = lib.groups.iter().find(|g| g.id == id) else {
                bail!("group not found");
            };
            if current.builtin && name.as_deref().is_some_and(|n| n.trim() != current.name) {
                bail!("the built-in \"All\" group cannot be renamed");
            }
            let inputs = lib
                .groups
                .iter()
                .map(|g| {
                    if g.id == id {
                        GroupInput {
                            id: g.id.clone(),
                            name: name.clone().unwrap_or_else(|| g.name.clone()),
                            collapsed: collapsed.unwrap_or(g.collapsed),
                            gateway: gateway.clone(),
                            settings: None,
                        }
                    } else {
                        GroupInput {
                            id: g.id.clone(),
                            name: g.name.clone(),
                            collapsed: g.collapsed,
                            gateway: None,
                            settings: None,
                        }
                    }
                })
                .collect();
            store.save_groups(inputs)?;
            store.group(id).context("group not found")?
        };
        self.changed(origin);
        Ok(group)
    }

    /// Deletes a custom group; its connections move to "All" or are deleted.
    pub fn delete_group(&self, id: &str, delete_connections: bool, origin: Origin) -> anyhow::Result<()> {
        if id == store::DEFAULT_GROUP {
            bail!("the built-in \"All\" group cannot be deleted");
        }
        {
            let mut store = self.store.lock();
            let lib = store.library();
            if !lib.groups.iter().any(|g| g.id == id) {
                bail!("group not found");
            }
            if delete_connections {
                let ids = store.connection_ids_in(id);
                for cid in &ids {
                    self.engine.disconnect(cid);
                }
                store.delete(&ids)?;
            }
            let inputs = lib
                .groups
                .iter()
                .filter(|g| g.id != id)
                .map(|g| GroupInput {
                    id: g.id.clone(),
                    name: g.name.clone(),
                    collapsed: g.collapsed,
                    gateway: None,
                    settings: None,
                })
                .collect();
            store.save_groups(inputs)?;
        }
        self.changed(origin);
        Ok(())
    }

    /// Reorders groups (the built-in group stays first).
    pub fn reorder_groups(&self, ids: &[String], origin: Origin) -> anyhow::Result<Library> {
        let lib = self.library();
        let mut ordered: Vec<&Group> = ids
            .iter()
            .filter_map(|id| lib.groups.iter().find(|g| &g.id == id))
            .collect();
        for g in &lib.groups {
            if !ordered.iter().any(|o| o.id == g.id) {
                ordered.push(g);
            }
        }
        let inputs = ordered
            .into_iter()
            .map(|g| GroupInput {
                id: g.id.clone(),
                name: g.name.clone(),
                collapsed: g.collapsed,
                gateway: None,
                settings: None,
            })
            .collect();
        self.save_groups(inputs, origin)
    }

    pub fn replace_group(&self, id: &str, items: Vec<NewConnection>, origin: Origin) -> anyhow::Result<ReplaceResult> {
        let (outcome, library) = {
            let mut store = self.store.lock();
            let outcome = store.replace_group(id, items)?;
            (outcome, store.library())
        };
        for removed in &outcome.removed {
            self.engine.disconnect(removed);
        }
        self.changed(origin);
        Ok(ReplaceResult {
            kept: outcome.kept,
            added: outcome.added,
            removed: outcome.removed.len(),
            library,
        })
    }

    pub fn export(&self, options: &ExportOptions) -> anyhow::Result<String> {
        self.store.lock().export(options)
    }

    pub fn preview_import(&self, source: &ImportSource, options: &ImportOptions) -> anyhow::Result<ImportPreview> {
        self.store.lock().preview_import(source, options)
    }

    pub fn apply_import(
        &self,
        source: &ImportSource,
        options: &ImportOptions,
        origin: Origin,
    ) -> anyhow::Result<ImportResult> {
        let (result, library) = {
            let mut store = self.store.lock();
            let result = store.apply_import(source, options)?;
            (result, store.library())
        };
        for removed in &result.removed {
            self.engine.disconnect(removed);
        }
        self.changed(origin);
        Ok(ImportResult {
            added: result.added,
            updated: result.updated,
            removed: result.removed.len(),
            groups_created: result.groups_created,
            library,
        })
    }

    // ── Settings ────────────────────────────────────────────────────────────

    /// Effective settings: valid stored values over backend defaults.
    pub fn settings(&self) -> Map<String, Value> {
        let mut out = default_settings();
        for (k, v) in self.store.lock().settings() {
            let single = Map::from_iter([(k.clone(), v.clone())]);
            if validate_settings(&single).is_ok() {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }

    pub fn save_settings(self: &Arc<Self>, settings: Map<String, Value>, origin: Origin) -> anyhow::Result<()> {
        validate_settings(&settings)?;
        self.store.lock().save_settings(settings)?;
        self.apply_settings();
        self.changed(origin);
        Ok(())
    }

    /// The effective settings with `patch` applied (null resets a key), validated but not saved.
    pub fn merged_settings(&self, patch: Map<String, Value>) -> anyhow::Result<Map<String, Value>> {
        // Start from the effective settings so a first API patch doesn't drop UI defaults.
        let mut next = self.settings();
        let defaults = default_settings();
        for (k, v) in patch {
            match (v.is_null(), defaults.get(&k)) {
                (true, Some(d)) => next.insert(k, d.clone()),
                (true, None) => next.remove(&k),
                (false, _) => next.insert(k, v),
            };
        }
        validate_settings(&next)?;
        Ok(next)
    }

    pub fn patch_settings(
        self: &Arc<Self>,
        patch: Map<String, Value>,
        origin: Origin,
    ) -> anyhow::Result<Map<String, Value>> {
        let next = self.merged_settings(patch)?;
        self.save_settings(next, origin)?;
        Ok(self.settings())
    }

    /// Pushes settings into the engine, clipboard and API server.
    pub fn apply_settings(self: &Arc<Self>) {
        let s = self.settings();
        let current = self.engine.settings();
        self.engine.update_settings(EngineSettings {
            max_concurrent_connects: s
                .get("maxConcurrentConnects")
                .and_then(Value::as_u64)
                .map(|v| v.clamp(1, 64) as usize)
                .unwrap_or(current.max_concurrent_connects),
            pause_hidden: s.get("pauseHiddenSessions").and_then(Value::as_bool).unwrap_or(true),
            ..current
        });
        // The app-wide audio setting may have changed: running sessions follow it live.
        for id in self.engine.running() {
            self.apply_audio(&id);
        }

        let clipboard = s.get("clipboardSync").and_then(Value::as_bool).unwrap_or(true);
        #[cfg(any(windows, target_os = "macos"))]
        self.engine.set_clipboard_host(clipboard.then(|| {
            Arc::new(crate::clipboard::NativeClipboard::new(Arc::clone(&self.companions)))
                as Arc<dyn rdp_engine::ClipboardHost>
        }));
        self.companions.refresh_intervals();
        #[cfg(not(any(windows, target_os = "macos")))]
        let _ = clipboard;

        crate::api::ensure_running(self);
    }

    // ── Sessions ────────────────────────────────────────────────────────────

    fn connect_params(&self, id: &str) -> anyhow::Result<ConnectParams> {
        let creds = self.store.lock().credentials(id)?;
        let s = crate::profile::resolve(&self.settings(), &[&creds.group_settings, &creds.settings]);
        let str_of = |k: &str| s.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let bool_of = |k: &str, d: bool| s.get(k).and_then(Value::as_bool).unwrap_or(d);

        let drives = match str_of("driveRedirection").as_str() {
            "all" => local_drives(),
            "custom" => s
                .get("drivePaths")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(std::path::PathBuf::from)
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        Ok(ConnectParams {
            host: creds.host,
            port: creds.port,
            username: creds.username,
            password: creds.password,
            domain: Some(creds.domain).filter(|d| !d.is_empty()),
            codec: match str_of("codec").as_str() {
                "h264" => CodecPreference::H264,
                "remotefx" => CodecPreference::RemoteFx,
                _ => CodecPreference::Auto,
            },
            h264_444: str_of("h264Quality") != "balanced",
            decoder: match str_of("videoDecoder").as_str() {
                "hardware" => DecoderPreference::Hardware,
                "software" => DecoderPreference::Software,
                _ => DecoderPreference::Auto,
            },
            auto_reconnect: bool_of("autoReconnect", true),
            gateway: creds.gateway.map(|g| GatewayParams {
                host: g.host,
                username: g.username,
                domain: Some(g.domain).filter(|d| !d.is_empty()),
                password: g.password,
            }),
            cert_policy: match str_of("certificatePolicy").as_str() {
                "prompt" => CertPolicy::Prompt,
                "ignore" => CertPolicy::Ignore,
                _ => CertPolicy::TrustOnFirstUse,
            },
            clipboard: bool_of("clipboardSync", true),
            audio: match str_of("audio").as_str() {
                "off" => AudioMode::Off,
                "all" => AudioMode::All,
                _ => AudioMode::Active,
            },
            microphone: bool_of("microphone", false),
            companion: bool_of("companion", false),
            wallpaper: bool_of("remoteWallpaper", true),
            devices: DeviceRedirection {
                drives,
                printer: bool_of("printerRedirection", false),
                smartcard: bool_of("smartcardRedirection", false),
            },
        })
    }

    pub fn connect(&self, ids: &[String]) {
        for id in ids {
            match self.connect_params(id) {
                Ok(params) => self.engine.connect(id, params),
                Err(e) => self.emit_session(EngineEvent::Status {
                    id: id.clone(),
                    status: SessionStatus::Error,
                    message: Some(format!("{e:#}")),
                }),
            }
        }
    }

    pub fn disconnect(&self, ids: &[String]) {
        for id in ids {
            self.engine.disconnect(id);
        }
    }

    /// Connects again (after the current session, if any, has fully stopped).
    pub fn reconnect(&self, ids: &[String]) {
        for id in ids {
            match self.connect_params(id) {
                Ok(params) => self.engine.reconnect(id, params),
                Err(e) => self.emit_session(EngineEvent::Status {
                    id: id.clone(),
                    status: SessionStatus::Error,
                    message: Some(format!("{e:#}")),
                }),
            }
        }
    }

    pub fn all_connection_ids(&self) -> Vec<String> {
        self.store.lock().all_connection_ids()
    }

    pub fn connection_ids_in(&self, group: &str) -> anyhow::Result<Vec<String>> {
        let store = self.store.lock();
        if store.group(group).is_none() {
            bail!("group not found");
        }
        Ok(store.connection_ids_in(group))
    }

    /// Session state of every connection (idle ones included).
    pub fn sessions(&self) -> Vec<SessionInfo> {
        let mut infos: Vec<SessionInfo> = self
            .all_connection_ids()
            .into_iter()
            .map(|id| SessionInfo {
                id,
                status: "idle".into(),
                ..Default::default()
            })
            .collect();
        for event in self.engine.snapshot() {
            type Apply = Box<dyn Fn(&mut SessionInfo)>;
            let (id, apply): (&str, Apply) = match &event {
                EngineEvent::Status { id, status, message } => {
                    let status = serde_json::to_value(status)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default();
                    let message = message.clone();
                    (
                        id,
                        Box::new(move |i| {
                            i.status = status.clone();
                            i.message = message.clone();
                        }),
                    )
                }
                EngineEvent::Resolution { id, width, height } => {
                    let (w, h) = (*width, *height);
                    (
                        id,
                        Box::new(move |i| {
                            i.width = Some(w);
                            i.height = Some(h);
                        }),
                    )
                }
                EngineEvent::Codec { id, codec } => {
                    let codec = codec.clone();
                    (id, Box::new(move |i| i.codec = Some(codec.clone())))
                }
                _ => continue,
            };
            if let Some(info) = infos.iter_mut().find(|i| i.id == id) {
                apply(info);
            }
        }
        infos
    }

    pub fn session(&self, id: &str) -> anyhow::Result<SessionInfo> {
        self.connection(id)?;
        Ok(self.sessions().into_iter().find(|s| s.id == id).unwrap_or_default())
    }

    /// Waits until each session is connected or failed (or `timeout` passes).
    pub async fn wait_settled(&self, ids: &[String], timeout: Duration) -> Vec<SessionInfo> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let all = self.sessions();
            let mine: Vec<SessionInfo> = all.into_iter().filter(|s| ids.contains(&s.id)).collect();
            let settled = mine
                .iter()
                .all(|s| matches!(s.status.as_str(), "connected" | "error" | "idle"));
            if settled || tokio::time::Instant::now() >= deadline {
                return mine;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn emit_session(&self, event: EngineEvent) {
        let _ = self.app.emit("session-event", &event);
        if let Ok(v) = serde_json::to_value(&event) {
            self.publish(v);
        }
    }

    // ── Certificates ────────────────────────────────────────────────────────

    pub fn trust_certificate(&self, endpoint: &str, fingerprint: &str) {
        self.certs.set(endpoint, fingerprint, "");
        self.publish(json!({ "type": "certificateTrusted", "endpoint": endpoint }));
    }

    // ── UI ──────────────────────────────────────────────────────────────────

    pub fn ui_state(&self) -> UiState {
        self.ui.lock().clone()
    }

    pub fn set_ui_state(&self, state: UiState) {
        *self.ui.lock() = state.clone();
        if let Ok(Value::Object(mut v)) = serde_json::to_value(&state) {
            v.insert("type".into(), "uiState".into());
            self.publish(Value::Object(v));
        }
    }

    /// Sends a command to the window (select a tab, switch view, …).
    pub fn ui_command(&self, command: Value) {
        let _ = self.app.emit("ui-command", command);
    }

    pub fn api_info(&self) -> ApiInfo {
        let s = self.settings();
        let enabled = s.get("apiEnabled").and_then(Value::as_bool).unwrap_or(true);
        let port = s.get("apiPort").and_then(Value::as_u64).unwrap_or(47123);
        let rt = self.api.lock();
        let url = format!("http://127.0.0.1:{port}");
        ApiInfo {
            enabled,
            docs_url: format!("{url}/docs"),
            llms_url: format!("{url}/llms.txt"),
            url,
            token: self.store.lock().api_token(),
            running: rt.running,
            error: rt.error.clone(),
        }
    }

    pub fn api_token(&self) -> String {
        self.store.lock().api_token()
    }

    pub fn regenerate_api_token(&self) -> anyhow::Result<ApiInfo> {
        self.store.lock().regenerate_api_token()?;
        Ok(self.api_info())
    }
}

/// Fixed and removable local drives (`C:\`, `D:\`, …).
fn local_drives() -> Vec<std::path::PathBuf> {
    #[cfg(windows)]
    {
        use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
        use windows::core::PCWSTR;
        const DRIVE_REMOVABLE: u32 = 2;
        const DRIVE_FIXED: u32 = 3;
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| format!("{}:\\", (b'A' + i) as char))
            .filter(|root| {
                let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
                let kind = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
                kind == DRIVE_FIXED || kind == DRIVE_REMOVABLE
            })
            .map(std::path::PathBuf::from)
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_install_says_why_and_a_good_one_says_nothing() {
        use crate::companion::Outcome;
        assert_eq!(install_failure(&Ok(Outcome::Installed)), None);
        assert!(
            install_failure(&Ok(Outcome::WinrmUnavailable))
                .unwrap()
                .contains("port 5985")
        );
        assert!(
            install_failure(&Ok(Outcome::NeedsTrust))
                .unwrap()
                .contains("trust the host")
        );
        let failed = install_failure(&Err(anyhow::anyhow!("companion binary not found\nmore detail"))).unwrap();
        assert_eq!(
            failed,
            "the companion couldn't be installed: companion binary not found"
        );
        assert_eq!(
            sentence(&failed),
            "The companion couldn't be installed: companion binary not found"
        );
    }

    fn check(v: Value) -> anyhow::Result<()> {
        validate_settings(v.as_object().unwrap())
    }

    #[test]
    fn settings_validation() {
        assert!(validate_settings(&default_settings()).is_ok());
        assert!(check(json!({"maxConcurrentConnects": 12, "theme": "light", "sidebarWidth": 231.5})).is_ok());
        assert!(
            check(json!({"someUiValue": {"anything": true}})).is_ok(),
            "unknown keys pass through"
        );
        assert!(check(json!({"maxConcurrentConnects": "lots"})).is_err());
        assert!(check(json!({"maxConcurrentConnects": 0})).is_err());
        assert!(check(json!({"apiPort": 80})).is_err());
        assert!(check(json!({"theme": "blue"})).is_err());
        assert!(check(json!({"microphone": "yes"})).is_err());
        assert!(check(json!({"drivePaths": ["C:\\", 3]})).is_err());
    }
}
