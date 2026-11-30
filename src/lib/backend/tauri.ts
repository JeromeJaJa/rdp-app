import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { open, save } from "@tauri-apps/plugin-dialog";
import { getVersion } from "@tauri-apps/api/app";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import type { UpdateInfo } from "../types";
import type { Backend, ClipboardNotice, Unsubscribe } from "./types";
import {
  DEFAULT_SETTINGS,
  type AppAction,
  type AppOutcome,
  type ApiInfo,
  type Connection,
  type ConnectionId,
  type ConnectionPatch,
  type ExportOptions,
  type Group,
  type GroupId,
  type GroupInput,
  type ImportOptions,
  type ImportPreview,
  type ImportResult,
  type ImportSource,
  type Library,
  type NewConnection,
  type ReplaceResult,
  type SettingOverrides,
  type SessionEvent,
  type Settings,
  type TrustedCertificate,
  type CompanionStatus,
  type FileDrag,
  type HostStats,
  type RemoteDrag,
  type Transfer,
  type UiCommand,
  type UiState,
  type ContinueDrag,
  type TabGrab,
  type WindowLayout,
} from "../types";

/** Library as sent by Rust: settings are null until first saved. */
interface RawLibrary extends Omit<Library, "settings"> {
  settings: Partial<Settings> | null;
}

/** Engine events as emitted by Rust (`rdp_engine::EngineEvent`). */
type RawEvent = SessionEvent | { type: "cursor"; id: ConnectionId; cursor: string };

function normalize(raw: RawLibrary): Library {
  return { ...raw, settings: { ...DEFAULT_SETTINGS, ...(raw.settings ?? {}) } };
}

/** Subscribes to a Tauri event, handling unsubscribe-before-ready. */
function subscribe<T>(event: string, cb: (payload: T) => void, onReady?: () => void): Unsubscribe {
  let disposed = false;
  let unlisten: UnlistenFn | null = null;
  listen<T>(event, (e) => cb(e.payload)).then((fn) => {
    if (disposed) fn();
    else {
      unlisten = fn;
      onReady?.();
    }
  });
  return () => {
    disposed = true;
    unlisten?.();
  };
}

/** Like `subscribe`, but for events sent to this one window only (`emit_to`). */
function subscribeThisWindow<T>(event: string, cb: (payload: T) => void): Unsubscribe {
  let disposed = false;
  let unlisten: UnlistenFn | null = null;
  getCurrentWebviewWindow()
    .listen<T>(event, (e) => cb(e.payload))
    .then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
  return () => {
    disposed = true;
    unlisten?.();
  };
}

export class TauriBackend implements Backend {
  readonly kind = "tauri" as const;

  async loadLibrary(): Promise<Library> {
    return normalize(await invoke<RawLibrary>("load_library"));
  }

  addConnections(items: NewConnection[]): Promise<Connection[]> {
    return invoke("add_connections", { items });
  }

  updateConnection(id: ConnectionId, patch: ConnectionPatch): Promise<Connection> {
    return invoke("update_connection", { id, patch });
  }

  revealPassword(id: ConnectionId): Promise<string | null> {
    return invoke("reveal_password", { id });
  }

  setConnectionSettings(id: ConnectionId, settings: SettingOverrides): Promise<boolean> {
    return invoke("set_connection_settings", { id, settings });
  }

  setGroupSettings(id: GroupId, settings: SettingOverrides): Promise<Group> {
    return invoke("set_group_settings", { id, settings });
  }

  deleteConnections(ids: ConnectionId[]): Promise<void> {
    return invoke("delete_connections", { ids });
  }

  reorderConnections(order: { id: ConnectionId; groupId: GroupId }[]): Promise<void> {
    return invoke("reorder_connections", { order });
  }

  async saveGroups(groups: GroupInput[]): Promise<Library> {
    return normalize(await invoke<RawLibrary>("save_groups", { groups }));
  }

  async replaceGroup(groupId: GroupId, items: NewConnection[]): Promise<ReplaceResult> {
    const r = await invoke<Omit<ReplaceResult, "library"> & { library: RawLibrary }>("replace_group", {
      groupId,
      items,
    });
    return { ...r, library: normalize(r.library) };
  }

  saveSettings(settings: Settings): Promise<void> {
    return invoke("save_settings", { settings });
  }

  exportData(options: ExportOptions): Promise<string> {
    return invoke("export_data", { options });
  }

  previewImport(source: ImportSource, options: ImportOptions): Promise<ImportPreview> {
    return invoke("preview_import", { source, options });
  }

  async applyImport(source: ImportSource, options: ImportOptions): Promise<ImportResult> {
    const r = await invoke<Omit<ImportResult, "library"> & { library: RawLibrary }>("apply_import", {
      source,
      options,
    });
    return { ...r, library: normalize(r.library) };
  }

  async saveFile(content: string, suggestedName: string, kind: "json" | "text"): Promise<boolean> {
    const path = await save({
      defaultPath: suggestedName,
      filters:
        kind === "json"
          ? [{ name: "RDP App export", extensions: ["json"] }]
          : [{ name: "Text", extensions: ["txt"] }],
    });
    if (!path) return false;
    await invoke("write_text_file", { path, content });
    return true;
  }

  async pickFolder(): Promise<string | null> {
    const path = await open({ multiple: false, directory: true });
    return typeof path === "string" ? path : null;
  }

  async openFile(): Promise<{ name: string; text: string } | null> {
    const path = await open({
      multiple: false,
      directory: false,
      filters: [{ name: "Connections", extensions: ["json", "txt", "csv"] }],
    });
    if (!path || Array.isArray(path)) return null;
    const text = await invoke<string>("read_text_file", { path });
    const name = path.split(/[\\/]/).pop() ?? path;
    return { name, text };
  }

  connect(ids: ConnectionId[]): Promise<void> {
    return invoke("connect", { ids });
  }

  reconnect(ids: ConnectionId[]): Promise<void> {
    return invoke("reconnect", { ids });
  }

  disconnect(ids: ConnectionId[]): Promise<void> {
    return invoke("disconnect", { ids });
  }

  trustCertificate(endpoint: string, fingerprint: string): Promise<void> {
    return invoke("trust_certificate", { endpoint, fingerprint });
  }

  listCertificates(): Promise<TrustedCertificate[]> {
    return invoke("list_certificates");
  }

  forgetCertificate(endpoint: string): Promise<void> {
    return invoke("forget_certificate", { endpoint });
  }

  apiInfo(): Promise<ApiInfo> {
    return invoke("api_info");
  }

  regenerateApiToken(): Promise<ApiInfo> {
    return invoke("regenerate_api_token");
  }

  onSessionEvent(cb: (e: SessionEvent) => void): Unsubscribe {
    let disposed = false;
    const unsub = subscribe<RawEvent>(
      "session-event",
      (e) => {
        // Cursor updates are consumed by the engine module, not the app state.
        if (e.type !== "cursor") cb(e);
      },
      async () => {
        // Sessions may already be running (e.g. after a reload): catch up.
        const snapshot = await invoke<RawEvent[]>("session_snapshot").catch(() => []);
        for (const e of snapshot) if (!disposed && e.type !== "cursor") cb(e);
      },
    );
    return () => {
      disposed = true;
      unsub();
    };
  }

  onLibraryChanged(cb: (library: Library) => void): Unsubscribe {
    return subscribe<RawLibrary>("library-changed", (raw) => cb(normalize(raw)));
  }

  onUiCommand(cb: (command: UiCommand) => void): Unsubscribe {
    return subscribe<UiCommand>("ui-command", cb);
  }

  onCompanionStatus(cb: (status: CompanionStatus) => void): Unsubscribe {
    return subscribe<CompanionStatus>("companion-status", cb);
  }

  companionTrustHost(id: ConnectionId, host: string): Promise<string> {
    return invoke("companion_trust_host", { id, host });
  }

  companionInstallInSession(id: ConnectionId): Promise<void> {
    return invoke("companion_install_in_session", { id });
  }

  hostStats(): Promise<Record<ConnectionId, HostStats[]>> {
    return invoke("host_stats");
  }

  onHostStats(cb: (id: ConnectionId, samples: HostStats[] | null) => void): Unsubscribe {
    return subscribe<{ id: ConnectionId; samples: HostStats[] | null }>("host-stats", (e) => cb(e.id, e.samples));
  }

  sendFiles(ids: ConnectionId[], paths: string[], folder: string): Promise<number[]> {
    return invoke("send_files", { ids, paths, folder });
  }

  controlApp(ids: ConnectionId[], action: AppAction, path: string): Promise<AppOutcome[]> {
    return invoke("control_app", { ids, action, path });
  }

  cancelTransfer(id: number): Promise<void> {
    return invoke("cancel_transfer", { id });
  }

  clearTransfers(): Promise<void> {
    return invoke("clear_transfers");
  }

  transfers(): Promise<Transfer[]> {
    return invoke("transfers");
  }

  onClipboardNotice(cb: (notice: ClipboardNotice) => void): Unsubscribe {
    return subscribeThisWindow<ClipboardNotice>("clipboard-notice", cb);
  }

  onTransfer(cb: (transfer: Transfer) => void): Unsubscribe {
    return subscribe<Transfer>("transfer", cb);
  }

  onFileDrag(cb: (drag: FileDrag) => void): Unsubscribe {
    return subscribeThisWindow<FileDrag>("file-drag", cb);
  }

  setDropEffect(copy: boolean): void {
    void invoke("drop_effect", { copy }).catch(() => {});
  }

  remoteDragStart(id: ConnectionId, paths: string[], x: number, y: number): Promise<number> {
    return invoke("remote_drag_start", { id, paths, x, y });
  }

  remoteDragMove(id: ConnectionId, x: number, y: number): void {
    void invoke("remote_drag_move", { id, x, y }).catch(() => {});
  }

  remoteDragDrop(id: ConnectionId, x: number, y: number): void {
    void invoke("remote_drag_drop", { id, x, y }).catch(() => {});
  }

  remoteDragCancel(id: ConnectionId): void {
    void invoke("remote_drag_cancel", { id }).catch(() => {});
  }

  onRemoteDrag(cb: (drag: RemoteDrag) => void): Unsubscribe {
    return subscribe<RemoteDrag>("remote-drag", cb);
  }

  async pickPaths(kind: "files" | "folder"): Promise<string[] | null> {
    const picked = await open({ multiple: kind === "files", directory: kind === "folder" });
    if (!picked) return null;
    return Array.isArray(picked) ? picked : [picked];
  }

  windowLayout(): Promise<WindowLayout> {
    return invoke<WindowLayout>("window_layout");
  }

  onWindowLayout(cb: (layout: WindowLayout) => void): Unsubscribe {
    return subscribe<WindowLayout>("window-layout", cb);
  }

  openTab(id: ConnectionId, select: boolean): Promise<void> {
    return invoke("window_open_tab", { id, select });
  }

  closeTab(id: ConnectionId): Promise<void> {
    return invoke("window_close_tab", { id });
  }

  openTabs(ids: ConnectionId[]): Promise<void> {
    return invoke("window_open_tabs", { ids });
  }

  closeTabs(ids: ConnectionId[]): Promise<void> {
    return invoke("window_close_tabs", { ids });
  }

  setMainTabs(ids: ConnectionId[]): Promise<void> {
    return invoke("window_set_main_tabs", { tabs: ids });
  }

  onSelectTab(cb: (id: ConnectionId) => void): Unsubscribe {
    return subscribeThisWindow<ConnectionId>("select-tab", cb);
  }

  onContinueDrag(cb: (drag: ContinueDrag) => void): Unsubscribe {
    return subscribeThisWindow<ContinueDrag>("continue-drag", cb);
  }

  onDragRelease(cb: () => void): Unsubscribe {
    return subscribeThisWindow<null>("drag-release", () => cb());
  }

  moveTab(id: ConnectionId, target: string, index?: number): Promise<void> {
    return invoke("window_move_tab", { id, target, index: index ?? null });
  }

  prepareWindow(): Promise<void> {
    return invoke("window_prepare");
  }

  tearTab(id: ConnectionId, grab: TabGrab): Promise<void> {
    return invoke("window_tear_tab", { id, grabX: grab.x, tabW: grab.w });
  }

  dragWindow(grab: TabGrab): Promise<void> {
    return invoke("window_drag", { grabX: grab.x, tabW: grab.w });
  }

  setWindowMaterial(acrylic: boolean, dark: boolean): Promise<void> {
    return invoke("window_set_material", { acrylic, dark });
  }

  setTabArea(areas: number[][], slots: number[][]): Promise<void> {
    return invoke("window_set_tab_area", { areas, slots });
  }

  detachTab(id: ConnectionId): Promise<string> {
    return invoke("window_detach_tab", { id });
  }

  reorderWindowTabs(tabs: ConnectionId[]): Promise<void> {
    return invoke("window_reorder_tabs", { tabs });
  }

  showTab(id: ConnectionId): Promise<void> {
    return invoke("window_show_tab", { id });
  }

  openExternal(url: string): Promise<void> {
    return invoke("open_url", { url });
  }

  /** The update the last check found, downloaded or not. */
  private update: Update | null = null;

  appVersion(): Promise<string> {
    return getVersion();
  }

  async checkForUpdate(): Promise<UpdateInfo | null> {
    // A stalled check would leave "Checking…" up and hold back every later one.
    const update = await check({ timeout: 30_000 });
    this.update = update;
    return update ? { version: update.version, notes: update.body ?? "", date: update.date ?? null } : null;
  }

  async downloadUpdate(onProgress: (done: number, total: number | null) => void): Promise<void> {
    if (!this.update) throw new Error("there's no update to download");
    let done = 0;
    let total: number | null = null;
    await this.update.download((event) => {
      if (event.event === "Started") total = event.data.contentLength ?? null;
      else if (event.event === "Progress") {
        done += event.data.chunkLength;
        onProgress(done, total);
      }
    });
  }

  async installUpdate(): Promise<void> {
    if (!this.update) throw new Error("there's no update to install");
    // The installer replaces the app (it closes it); relaunching covers the case it doesn't.
    await this.update.install();
    await relaunch();
  }

  reportUiState(state: UiState): void {
    invoke("report_ui_state", { state }).catch(() => {});
  }
}
