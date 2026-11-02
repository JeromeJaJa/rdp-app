# Working on RDP App

A high-performance, minimal RDP manager for Windows (and macOS) built to run 50–100+ sessions at once.
This file is for anyone (human or agent) changing the code. The [README](README.md) covers
what the app does, the file layout, and how to build and run; read it first. This file is the
part that isn't obvious from the code: the invariants, the performance rules, the Windows
gotchas, and the conventions.

## The bar: performance is the point

This app exists to be faster and lighter than every other RDP client while holding dozens of
live sessions. Treat performance as a correctness requirement, not a nice-to-have. Before
adding anything on a hot path, know its cost.

- **Per-frame work is sacred.** Frames go Rust → a WebView2 shared buffer → the page, with no
  per-frame IPC and no extra copies (see the README's "How frames reach the screen"). Only
  changed rectangles are converted and copied. Don't add a per-frame allocation, serialization,
  event, or React render. The page repaints by polling a buffer header, not by state updates.
- **Hidden sessions cost almost nothing.** Sessions you aren't looking at are paused server-side
  (SUPPRESS_OUTPUT). Visibility drives this (`engine.set_visibility`); keep it accurate and cheap.
- **One thread per session, isolated.** Each session runs its own Tokio task and is wrapped in
  `catch_unwind` so one crash can't take down the others. Don't share locks across sessions on
  hot paths; prefer per-session state and message passing (`Command`).
- **Measure, don't guess.** `cargo run -p rdp-engine --bin rdp-probe` connects headlessly and
  prints frame rates and per-session CPU (`RDP_LOG=rdp_engine::session=debug`). The test server
  (`crates/rdp-testserver`) generates load locally. Kill load-test servers and dev instances as
  soon as you're done — this is a shared machine.
- **The UI is a thin, fast shell.** zustand with narrow selectors; `useShallow` for object/array
  selects; memoized components. A store update must not cascade into every tab. The remote
  surface element never re-renders from React state.

If a change trades performance for convenience, it needs an explicit reason and ideally a number.

## Architecture invariants

- **`src-tauri/src/core.rs` is the single chokepoint.** Everything the UI and the REST API can do
  goes through `Core`. New capabilities get a `Core` method, then a thin Tauri command and/or API
  endpoint on top. Don't let the UI reach into the store or engine directly.
- **The backend contract is `src/lib/backend/types.ts`.** `tauri.ts` implements it against Rust;
  `mock.ts` implements it in-browser (fake sessions) so the whole UI runs in a plain browser with
  `bun run dev`. Every backend method must exist in both. Keep the mock honest.
- **The engine (`crates/rdp-engine`) has no UI dependencies.** It talks to the shell through
  `EngineEvent` (out) and `Command`/method calls (in), plus a `SurfaceProvider` for frame memory.
  It must stay reusable and headless (that's what `rdp-probe` relies on).
- **Settings are layered: app → group → connection.** `src-tauri/src/profile.rs` resolves them
  (`resolve`/`clean`); `OVERRIDABLE` lists the keys a group or connection may override. To add a
  layered setting: add it to `default_settings()` (core.rs), to `OVERRIDABLE` (profile.rs) and the
  frontend `OVERRIDABLE` (types.ts), consume it in `connect_params`, and give it a row in
  `OverridesEditor.tsx` and `SettingsDialog.tsx`. Validation is automatic from the default's type.
- **Windows beyond `main`.** Tabs can tear off into their own windows (`src-tauri/src/tearoff.rs`,
  `src/DetachedApp.tsx`). The main window drives the REST API and grid; detached windows show one
  session each. `tearoff` tracks which window hosts each tab and routes that session's full-size
  frames there. See "Tear-off windows" below.

## Working on the code

Build/run/test basics are in the README. Beyond those:

```sh
bunx tsc --noEmit -p tsconfig.json          # typecheck the UI (do this after every TS change)
cargo clippy --workspace --all-targets      # lint Rust (keep it clean; no new warnings)
cargo fmt                                    # rustfmt (rustfmt.toml sets max_width = 120)
cargo test --workspace                       # all Rust tests
```

### Seeing a change actually work (the real app, not just the mock)

The mock backend (`bun run dev`) is great for UI layout, but anything touching the engine, frames,
windows, or the OS needs the real Tauri app. Drive it over the WebView2 DevTools protocol:

```sh
# Launch dev with remote debugging on port 9222 and a separate identity so it can't clobber a
# real install's data, token, or API port:
WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222 \
  bun run tauri dev --no-watch --config '{"identifier":"com.jeromejaja.rdpapp.dev"}'
```

Then connect a CDP client (puppeteer-core) to `http://127.0.0.1:9222` and find the page whose URL
contains `localhost:1420`. You can call Tauri commands from the page with
`window.__TAURI_INTERNALS__.invoke("cmd", args)`, read the DOM, and screenshot. A working harness
lives under `scratch/uitest/` (not committed): `drive.mjs` for the main window, `tear.mjs` for
multi-window flows. For windowed/visual things, screenshot each webview separately (iterate
`browser.pages()` filtered to `localhost:1420`).

- The window starts hidden and is revealed after first paint; detached windows are shown by the
  backend once they hold a tab.
- **CDP captures only the webview, not the OS compositor** — it re-renders the frame, so DWM
  acrylic and on-screen compositing bugs are invisible to it. To see the true on-screen pixels,
  capture the window with `PrintWindow(hwnd, hdc, PW_RENDERFULLCONTENT)` (works while the window is
  covered), and launch with `--disable-features=CalculateNativeWinOcclusion` added to the WebView2
  args, or Chromium stops rendering a fully covered window and you get a stale frame. Native drags
  (the OS cursor) still need a human.
- After dev runs, delete the dev data so it doesn't linger:
  `AppData/{Local,Roaming}/com.jeromejaja.rdpapp.dev`, and any scratch token/host files.

### A note on editing files

The Bash tool mangles backslashes (`\\` collapses) and chokes on big heredocs. For anything with
backslashes (Windows paths in Rust/TS) or multi-line content, use the Write/Edit tools or write a
small Python patch script with the Write tool and run it. Re-read a file after `cargo fmt` before
pattern-matching against it.

## Windows gotchas (hard-won — don't relearn these)

- **Never emit a Tauri event or call back into the app inside a `with_webview` closure.** That
  closure runs on the UI thread holding the webview's lock, and emitting evaluates script in every
  listening webview (including that one) → deadlock. `frames.rs` defers such emits with
  `emit_later` (spawns onto the async runtime). This cost a frozen-on-tab-close bug.
- **Tauri event targeting.** `listen()` in JS receives an event for *any* target. For an event
  meant for one window (`emit_to`), listen with `getCurrentWebviewWindow().listen(...)`, or every
  window reacts. See `onSelectTab` and the `surface-released` listener.
- **Blocking native work goes off the UI thread.** The tab drag is our own loop (`SetWindowPos`
  each tick, `GetAsyncKeyState` for the release), not the system move loop: `WM_SYSCOMMAND SC_MOVE`
  freezes the event loop, so no other window could react mid-drag. It blocks until release, so it
  runs via `spawn_blocking`, and `ReleaseCapture` is marshalled to the main thread with
  `run_on_main_thread`. Don't block the event loop.
- **Backdrop blur leaks over see-through content.** On screen, WebView2 leaves the unblurred
  backdrop visible under a `backdrop-filter` wherever the page is translucent (the acrylic
  material's surfaces), so text reads crisply through glass. Over opaque content it's fine, and
  CDP screenshots don't show the leak (see above). So in acrylic, every glass surface calls
  `useGlassUnderlay(ref)`: an opaque patch at the very bottom of the page, under just that
  surface, which the surface itself hides. New glass surfaces must use it too. Glass must also
  not sit inside a "backdrop root" (an ancestor with `backdrop-filter`, `filter`, `opacity` < 1,
  a mask…), or it blurs only that ancestor: put such effects on a pseudo-element (`.glass`,
  `.dialog-backdrop`, `.palette-backdrop`). An opacity fade on the surface or an ancestor counts
  too: the blur would stay off until the fade ended, then snap on. So glass enters by moving
  (its own keyframes) plus `glass-shadow-in`, while its `::before` and children run
  `glass-fade-in` (base.css). Tooltips are one glass element per window (`Tooltips.tsx`), driven
  by `data-tip` / `data-tip-side`; don't reintroduce `::after` tooltips.
- **Acrylic needs a transparent window.** The backdrop can't show through an opaque webview, so
  windows are created `transparent: true` and solid mode fills an opaque `--bg`. The material is
  applied with `window-vibrancy` (a tauri dependency), not hand-rolled DWM calls (those returned
  E_INVALIDARG). It's experimental and off by default (`material.rs`, `windowMaterial` setting).
- **rustls needs a crypto provider installed.** The dep tree carries both `ring` and `aws-lc-rs`,
  so rustls can't auto-pick. Install one explicitly at startup
  (`rustls::crypto::ring::default_provider().install_default()`) — the engine and test server both
  do. A new binary that does TLS must too.
- **Dynamic resize can be silently dropped.** A monitor-layout PDU sent while the server is still
  applying the previous one is ignored. `session.rs` verifies the size took effect and re-sends a
  few times (`RESIZE_VERIFY`). This is why a session resizes correctly after a window closes.
- **File drops need our own OLE drop target** (`file_drop.rs`): WebView2 only gives the page
  `File` objects, no paths. Like wry, revoke and re-register on every child of the window. Don't
  try to keep WebView2's target via the `OleDropTargetInterface` window property: it isn't a plain
  interface pointer, and calling it crashed the app at start.
- **`tauri dev` fails to link with LNK2019 "unresolved external symbol" for std generics**
  (`JoinInner::join`, `Builder::spawn_unchecked`, …) after many rebuilds in a row: rustc's
  incremental cache for the app crate went stale. `cargo clean -p rdp-app` fixes it (a full
  rebuild, ~1 min). Turning incremental off for the crate prevents it but makes every rebuild
  ~45 s instead of ~7 s, so it stays on.
- **Getting a native stack on Windows.** `lldb` here needs `python310.dll` on `PATH`/`PYTHONHOME`
  (the embeddable Python zip works); its output is buried in debug-info noise — filter for
  `frame #`. This is how the tab-close deadlock was found.

## IronRDP and vendored crates

- IronRDP is pinned to a **git rev** in the root `Cargo.toml` (`[workspace.dependencies]`), not a
  crates.io release — the releases lag important EGFX/AVC420 fixes. Bumping the rev means bumping
  it in every `ironrdp-*` line (and in each vendored crate's `Cargo.toml`, if there are any).
  Before vendoring a fix, check IronRDP master and its issues: it moves fast, and the three
  crates we used to vendor (SRL decoding, folder roots for drives, chunked static channel PDUs)
  were all fixed upstream within weeks.
- **Vendoring, when a fix isn't upstream yet** (none are vendored now): copy the crate from the
  IronRDP checkout into `third_party/`, point its deps at the git rev, add a `[patch]` entry in the
  root `Cargo.toml` and an `exclude` line, and document the change in `third_party/README.md`.
  Drop the copy as soon as the rev includes the fix upstream.
- **Dynamic virtual channels (DVC).** The client registers channels/listeners on
  `DrdynvcClient` in `connect.rs`. A server-initiated channel (audio input, the companion) uses a
  `DvcChannelListener` whose `create()` returns a processor; the processor's `process()` return
  value is sent automatically, and off-thread sends go through `Command::SendDvc`. The microphone
  (`audio.rs`) and companion (`companion.rs`) are the two patterns to copy.
- Don't paste FreeRDP-derived code. Base protocol work on the MS-RDP spec and IronRDP.

## Subsystems, briefly

- **Tear-off windows** (`tearoff.rs`, `DetachedApp.tsx`, `useTabsDnd.ts`, `WindowTabStrip.tsx`):
  Chrome-style. Dragging a tab out hands it to a window that follows the pointer (our own drag
  loop); a prepared hidden window makes it instant; a window sized so the session keeps its size
  avoids a mid-drag resize (`held`); size changes apply on drop. Over another window's strip the
  tab moves into that window and the drag carries on there as an ordinary dnd-kit drag
  (`continue-drag`: the strip presses the tab with a synthetic `pointerdown`; `drag-release` ends
  it if the page never sees the button come up). Drop targets are found z-order aware (a
  `GW_HWNDNEXT` walk). Each window reports its strip region and tab rects so a drag can target it.
- **Frames** (`frames.rs`): the `SurfaceProvider` for Windows — WebView2 shared buffers, one host
  window per full-size session, re-posted/released as tabs move between windows.
- **Clipboard** (`crates/rdp-clipboard`): CLIPRDR file streaming over OLE `IDataObject`/`IStream`
  on an STA thread, with a direct paste channel. Large transfers are the slow part on a single TCP
  stream — the companion is the real fix.
  - **Each session's monitor has a thread of its own** (`ClipboardMonitor`, named
    `clipboard-<session>`), never the UI thread. Windows serves a paste of a remote's copy by sending
    the owner's window `WM_RENDERFORMAT` and waiting while it fetches from the remote; on the UI
    thread a slow or dead remote froze the whole app (68 sessions plus Windows clipboard history,
    which reads every copy at once, did it for tens of seconds at a time).
  - **Copies go at once only to sessions on screen** (`clipboard::set_on_screen`, fed by
    `tearoff::apply_visibility`); the rest get the latest when they come on screen. Offering every
    copy to every session put it on dozens of hosts, whose clipboards changed and read it back. The
    channel's own setup (`RemoteRequestsFormatList`) is answered either way.
  - **A gone copy fails at once**: when the companion says the remote clipboard holds our own copy
    (`rdp_companion_proto::OWN_COPY`, `RemoteFormat::Gone`), the channel can't have it either, so
    the paste gets nothing instead of waiting. The channel fallback waits at most 10 s.
- **Companion** (`crates/rdp-companion*`, `rdp-engine/src/companion.rs`, `src-tauri/src/companion.rs`
  for installing, `src-tauri/src/companion_link.rs` for everything once attached): a remote-side
  binary opens a DVC back to the client for what pure RDP can't do: host stats, fast copies,
  drags, sends. The engine hands each attached companion to a `CompanionHost` with a
  `CompanionLink`; its traffic rides a bulk lane the session drains after input and server data.
  - **Transfers** (`rdp-companion-proto::transfer`) stream against a window sized to the link
    (delivery rate x min RTT x 1.5), all on the one connection: not parallel TCP connections
    (the clipboard channel is slow because it asks for one chunk per round trip, not because of
    TCP). The sink fetches, the source streams that entry and what follows (or just that entry,
    `single`, for clipboard formats); reads elsewhere refetch. Chunks are zstd-compressed when
    that shrinks them (a source backs off on data that doesn't); windows and acks count the
    uncompressed bytes. Both ends log a transfer's `Throughput` (MiB/s, share on the wire): an
    upload that doesn't compress runs at the link's upload speed, whatever the protocol does.
    `rdp-vfiles` turns a transfer into an OLE data object for Explorer.
  - **Clipboard**: once CLIPRDR is set up, the client's clipboard monitor offers every local copy
    to the companion instead: files as a listing, anything else as its plain-memory formats
    (`ClipFormat::is_memory`; registered formats go by name), which the companion puts on the
    remote clipboard with delayed rendering and fetches from the client when pasted. It marks what
    it puts there (`CLIPBOARD_MARKER`) so the client ignores the remote's echo. The other way,
    the companion watches the remote clipboard and announces each copy (`RemoteCopy`: its
    formats, and whether it holds files); while one that watches is attached (`Hello`'s
    `watches_clipboard`), rdpclip's CLIPRDR announcements are ignored, so a copy isn't offered
    twice. Pasting a remote copy here asks the companion first (`ClipboardRead`: it streams the
    format straight away); files are read as `CF_HDROP` paths. If the companion can't serve it,
    CLIPRDR does. The
    companion's clipboard test runs on a private window station, so it never touches yours.
  - **Direct link** (`crates/rdp-direct`): Windows' RDP listener keeps its TCP receive window at
    64 KiB whatever the host's TCP tuning (measured: `server_window=62KiB`, auto-tuning `normal`),
    so anything sent to the remote over RDP tops out near 64 KiB per round trip. Transfers
    therefore ride a QUIC link of their own when one can be made, set up Tailscale/WebRTC-style:
    both sides bind UDP, list their addresses (interfaces, plus the public one a STUN server
    reports) and a per-link certificate fingerprint, and swap them over the companion channel
    (`DirectOffer`/`DirectAnswer`); the companion sends openers so the client's packets pass its
    firewall and NAT, and the client tries every address at once. Nothing listens for strangers,
    and each side accepts only the pinned certificate. While it's up, every companion message
    rides it (`rides_direct`: all but the handshake, keepalive and the link's own setup): the
    companion's `Channel::send` and the client's `Attached::send` try it first. If it drops,
    the source forgets what was in flight (`Pump::rewind`), the sink asks again from where its
    data ends (`Inflow::resume`), and requests awaiting an answer give up so callers fall back,
    all over RDP. Layered setting `directTransfers` (on).
    Verified over loopback (including losing the link mid-transfer); NAT traversal needs a
    real host.
  - **Program controls** (`AppControl`, `rdp-companion/src/apps.rs`): launch, restart or close a
    program in the session by path (environment variables expand on the remote); closing posts
    WM_CLOSE to its windows and ends it after 5 s. The UI's programs are `src/lib/remoteApps.ts`.
  - **Commands** (`Run`/`RunDone`, `rdp-companion/src/run.rs`, `POST /run`): a PowerShell script (written
    to a temp file and run with `-File`), a `cmd /c` line, or a program, as the signed-in user. Hidden runs
    capture output (1 MiB a stream) in a job object, so a timeout ends what they started; visible runs open
    on the desktop and capture nothing. Never log the command (it can hold a password). Layered setting
    `remoteCommands`, off by default: it turns the API token into a remote shell.
  - **Drag in**: the companion shows a near-invisible window under the pointer, the client presses
    the button there through the session, and the window's `DoDragDrop` follows the client's
    moves. **Drag out**: the companion puts a drop target under the remote pointer when the client
    reports leaving the session with the button held; the client then runs a local `DoDragDrop`
    (only if its button is still physically down). The remote drop is always refused (no deletes).
    That local drag runs on its own thread while the button is held in the webview's: it joins
    that thread's input, follows the physical button, and a watchdog ends it once the button
    is up (a drag that never saw the release held the mouse until the app quit:
    `rdp-vfiles/tests/drag_ends.rs`). Files dropped on a window bring it to the front
    (`file_drop::bring_to_front`, without Tauri's `set_focus`, which presses Alt).
  The channel, WinRM install, auto-install, stats, fast copies (over the direct link too), sends
  and drags both ways have been used against a live host, but on **few setups so far** (NAT
  traversal between unrelated networks in particular).
  Release builds bundle `rdp-companion.exe` next to the app, and releases publish it on its own.
  - **Without WinRM** (blocked port, or the Mac app, which has no WinRM client), it's installed
    **through the session** when the user asks (toast, or the tab's menu):
    `Core::install_companion_in_session` presses Win+R there, starts PowerShell and types the
    one-line `companion::session_install_script`, which downloads this version's companion from
    its release, checks its SHA-256 (the bundled copy's, else the release's `SHA256SUMS.txt`),
    and starts it as the user (no admin). Its failures stay on screen in that window. Dev builds
    have no release to download from.
  Enabled by the layered `companion` setting (off by default); `hostStatsInterval` (s) too: the
  companion samples every 5 s and sends the batch at that interval, so the hover card's trend lines
  have detail without a message every few seconds. `tabStats` picks the one stat sidebar rows and
  tiles show (top tabs show none; hovering one opens the card).

## Conventions and constraints

- **Commits are conventional and scoped per change.** `feat(...)`, `fix(...)`, `style(...)`, etc.
  Keep pure-formatting changes in their own `style:` commit. Commit per feature/fix, not in one
  lump. Don't push unless asked. Commit subjects are the release notes (`scripts/release-notes.mjs`
  groups them by type), so write them for the people using the app.
- **Releases are cut when asked, not per push.** CI doesn't run on pushes to `main`; it runs as a
  release's first job, on pull requests, and by hand. The steps are in `docs/ARCHITECTURE.md`
  ("CI and releases"). Installed apps update themselves from releases, so a release reaches every
  user within hours: only cut one that's been checked.
- **The updater's signing key never goes in the repo.** Releases are signed with the
  `TAURI_SIGNING_PRIVATE_KEY` secret; `tauri.conf.json` holds only the public key. Don't change
  `plugins.updater.pubkey` unless the key is being rotated on purpose: every installed app trusts only
  that key, and a mismatch strands them on their current version.
- **This repo will be open-sourced.** Keep secrets, real hostnames, tokens, screen captures of real
  sessions, and personal data out of the code and out of git history. Real test hosts go in
  `test-hosts.txt` (gitignored) and are never printed.
- **Passwords are DPAPI-encrypted** (tied to the Windows account) in the library and never reach
  the UI. Exports intentionally include plain-text passwords (a deliberate user choice) — treat an
  export file like the passwords themselves.
- **The REST API is loopback-only with token auth.** Keep it that way; it's meant for local scripts
  and agents, not the network.
- **Security boundaries.** No system-wide keyboard hook and no OS key-injection. Never log
  keystrokes. Send special keys (Win, Ctrl+Alt+Del, …) through the session, not by faking input.
- **Connecting to the user's own live machine takes over their session.** Only do it when asked,
  keep it brief, tell them, and don't touch their apps.
- **UI direction: dark glass.** New floating UI (menus, popovers, palette, toasts, toolbars) uses
  the dark-glass tokens (`--glass-*`, `.glass`). Mica was rejected; acrylic is an opt-in experiment.

## macOS

The Mac app (Apple silicon) shares everything above the OS layer. Where they differ:

- **Frames are pulled, not shared.** WKWebView has no shared buffers, so the page fetches each surface's changed
  rectangles from the `rdpframe://` scheme (`frames_pull.rs`, the pull half of `bridge.ts`), long-polled, into a local
  buffer with the same layout. `FrameHost` (`frames_host.rs`) is what tear-off and repost use on both platforms.
  `RDP_FRAMES=pull` makes Windows pull too, to test that path there.
- **Passwords**: AES-256-GCM under a key in the login Keychain (`dpapi.rs`), one item per app identifier, readable by
  the user's programs without a prompt (as DPAPI is). An item only the app may read would prompt after every update,
  since an ad-hoc signed app's signature changes with each build. Never make a new key when reading one fails.
- **Window chrome**: the native traffic lights over our title bar (`tauri.macos.conf.json`, `titleBarStyle: Overlay`;
  the tear-off builder matches it). `WindowControls` hides on a Mac, and `[data-platform="mac"]` makes room.
- **Keys**: `isMac`/`keys()` in `src/lib/env.ts` show ⌘ for Ctrl. In a session, Cmd is sent as Ctrl, and a key
  pressed with Cmd held is released at once: WebKit never reports its keyup.
- **Clipboard** (`clipboard_mac.rs`): plain text. It watches the pasteboard's change count and reads the text only
  when a remote pastes (reading on a timer would trip macOS's paste warnings). Only sessions on screen may set it.
- **File drops** come from Tauri's own handler (`dragDropEnabled` on a Mac), forwarded as the same `file-drag` event.
- **Testing on a Mac**: WKWebView has no DevTools protocol, so drive a dev build through the REST API: dev builds
  accept the token in `RDPAPP_DEV_API_TOKEN`. Window screenshots (`screencapture -l`) need Screen Recording
  permission for whatever runs them. Dev builds keep their webview data in `~/Library/WebKit/rdp-app` and
  `~/Library/Caches/rdp-app`; delete those with the rest of the dev data.
- Windows-only code compiles to nothing elsewhere (`#![cfg(windows)]` crates, their dependencies under
  `[target.'cfg(windows)'.dependencies]`); helpers only Windows uses carry
  `#[cfg_attr(not(windows), allow(dead_code))]`. CI lints and tests the Mac build too.

## What still needs a real Windows host to verify

Unit tests and the test server cover a lot, but these can only be confirmed against real hardware:
the companion's trust prompt (UAC), RDPDR drive/folder sharing against a Windows host, AVC444 packed
by a Windows server (vs. the test server), and the native tab-drag move-loop (needs a real mouse).
