<div align="center">

<img src="docs/images/logo.svg" width="88" height="88" alt="">

# RDP App

**A fast, minimal Remote Desktop client for Windows and macOS, built to run 50–100+ sessions at once.**

[![CI](https://github.com/JeromeJaJa/rdp-app/actions/workflows/ci.yml/badge.svg)](https://github.com/JeromeJaJa/rdp-app/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/JeromeJaJa/rdp-app?color=7b6bff)](https://github.com/JeromeJaJa/rdp-app/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![Windows 10 | 11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6)
![macOS 11+ (Apple silicon)](https://img.shields.io/badge/macOS-11%2B%20(Apple%20silicon)-555555)

[Download](#download) · [Features](#features) · [Getting started](#getting-started) · [How it works](docs/ARCHITECTURE.md)

<br>

<img src="docs/images/hero.jpg" alt="RDP App's grid view: fourteen live sessions in three groups, each showing its host's CPU load, with a file send to one host part-way through">

</div>

<br>

Most Remote Desktop clients are built around one session at a time. RDP App is built around a whole fleet of them.
Every session runs on its own thread, the ones you aren't looking at are paused on the server so they cost almost
nothing, and a live grid shows them all at once. Everything else stays out of the way: one window, dark glass, a
command palette, and keyboard shortcuts for all of it.

## Features

**Built for many sessions**

- Run **50–100+ sessions** side by side. Hidden sessions stop sending frames until you look at them again.
- A **live grid** of every session: watch them all, click one to open it, drag to reorder.
- **Groups** that connect, disconnect, import, export or receive files as a whole.
- **Bulk add** from a pasted list (`host:user:pass`, `host:port:user:pass`, `DOMAIN\user`, `user@domain`,
  `[ipv6]:port:…`), or **replace** a group's list in one go; connections that stay keep their live sessions.

**Sharp, fast graphics**

- H.264 through the graphics pipeline, including **AVC444** (full 4:4:4 color, so small colored text stays crisp).
- Decoded on the **GPU** (Media Foundation / DXVA), or in software. Also RemoteFX, ClearCodec and Planar.
- Only the regions that changed are converted and copied to the screen, with no per-frame messages in between.

**Tabs and windows your way**

- Tabs on top or on the left, drag to reorder, `Ctrl+K` to jump anywhere.
- **Tear tabs off** into windows of their own, Chrome-style, and drag them between windows. Sessions stay connected
  and resize to fit the window they're in.
- A session toolbar on the top edge sends Win, Ctrl+Alt+Del, Alt+Tab and friends, mutes, reconnects or goes
  fullscreen.

**Everything you expect from RDP**

- Clipboard both ways: text, images, and files (copy in Explorer on one side, paste on the other).
- Audio playback and microphone, drive, printer and smart card redirection, dynamic resolution, auto-reconnect.
- Server certificates pinned on first use, with a warning if one ever changes.

**The companion** (experimental, off by default): a small helper inside each remote session that adds what plain RDP
can't do. [More below](#the-companion).

- **Fast copies**: copy and paste files or text between here and there, streamed and compressed.
- **Drag and drop files** between this PC and a session, both ways, like a normal Windows drag.
- **Send files** to one host, a group, or a selection: drop them on a tab, a group or a grid tile.
- **Host stats** on every row and tile: CPU, memory, network or disk, with recent history on hover.
- **Program controls**: launch, restart or close a program across a selection of hosts.

**Scriptable**

- A **local REST API** (with interactive docs and an `llms.txt`) lets scripts and AI agents do everything you can
  do in the window. [More below](#automation).

## Download

From the latest [**Release**](https://github.com/JeromeJaJa/rdp-app/releases/latest):

- **Windows 10 and 11 (x64)**: run `RDP-App_<version>_x64-setup.exe`. It installs per user (no admin needed) to
  `%LOCALAPPDATA%\RDP App`, and installs WebView2 if it's missing.
- **macOS 11 or later (Apple silicon)**: open `RDP-App_<version>_aarch64.dmg` and drag the app to Applications. The
  Mac app is newer: see [Status](#status) for what's still Windows-only.

After that it **updates itself**: it checks for new versions every few hours, and an **Update** button appears in the
title bar when one is out. Updating is always your call, since it restarts the app and disconnects your sessions:
it then downloads the newest version, installs it, and restarts. **Settings → About** shows your version and what's
new, and lets you check by hand or turn the automatic checks off.

The builds aren't code-signed yet. On Windows, SmartScreen may warn the first time: choose **More info → Run
anyway**. On a Mac, the first open is blocked: open **System Settings → Privacy & Security** and choose **Open
Anyway** (updates after that open normally). `SHA256SUMS.txt` on each release lists each file's checksum.

## Getting started

1. **Add connections.** **+ New** (or `Ctrl+N`) adds one; `Ctrl+Shift+N` pastes a whole list.
2. **Connect.** Double-click a connection, or select it and press `Enter`. Right-click a group for **Connect all**.
   Nothing connects until you ask.
3. **See them all.** `Ctrl+G` switches to the grid.

<details>
<summary><b>All shortcuts</b></summary>
<br>

| Action | How |
| --- | --- |
| Jump to a connection or run a command | `Ctrl+K`, or **Search** in the title bar |
| Add one / many | `Ctrl+N` / `Ctrl+Shift+N`, or **+ New** |
| Connect | Double-click, or select and press `Enter` |
| Pick several connections | `Ctrl`+click / `Shift`+click in the sidebar, then right-click one of them |
| Group actions (connect, replace list, import / export, rename) | Right-click the group header |
| Grid view | `Ctrl+G`, or the grid toggle |
| Next / previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+1…9`, or `Shift`+scroll over the top tabs |
| Open a tab in its own window | Drag it out of the tab strip, or right-click → **Open in new window** |
| Move a tab back to the main window | Its ×, `Ctrl+W`, or close its window |
| Session toolbar | Rest the pointer on the top edge of a session |
| Send Win, Win+R, Alt+Tab, Task Manager… | Session toolbar → keyboard button |
| Release the keyboard from a session | Click outside it, or `Ctrl+Alt+Home` |

While a session has focus, every key goes to it, and the app's shortcuts come back when it loses focus. Windows keeps
a few combinations for itself (Win, Alt+Tab, Ctrl+Alt+Del): send those from the session toolbar.

On a Mac, the shortcuts above use `Cmd` in place of `Ctrl`, and in a session `Cmd` works as `Ctrl` (`Cmd+C` copies
on the remote).

</details>

Your library lives in `%APPDATA%\com.jeromejaja.rdpapp\library.json`, with pinned certificates in `certs.json` next
to it. **Import / export** (from the sidebar, or per group) moves it between machines as JSON or as a plain list.

## The companion

Some things plain RDP can't do well. Uploads are the clearest case: Windows' RDP listener keeps its receive window
at 64 KiB, so a copy to a distant host crawls whatever your bandwidth. The companion is a small program that runs
inside the remote session and opens a channel back to the app, and that's what makes fast copies, drag and drop,
sends, host stats and program controls possible.

- **Off by default.** Turn it on in Settings, for all connections, a group, or a single one. The app installs it
  over WinRM where the host allows that, and keeps it up to date. Where it doesn't (or from a Mac), it offers to
  install it **through the session**: it opens Run there and types a command that downloads the companion from this
  release, checks its checksum, and starts it as you. No admin rights or open ports, but the host needs internet
  access.
- **A direct link when it can.** File transfers and the companion's messages take a direct, encrypted QUIC link
  beside the session, set up the way Tailscale does it: both sides reach out and meet in the middle (with a public
  STUN server's help to find their addresses), so **no port is opened** anywhere. Each side accepts only the other's
  certificate, swapped over the RDP session. If the link can't be made, or drops, everything carries on over RDP.
- **It stays in its lane.** It runs as the signed-in user, drags only ever copy (never move), and program controls
  only touch programs in that user's session.
- **Commands for scripts and agents**, when you allow them (the `remoteCommands` setting, off by default): the
  local API's `POST /run` runs a PowerShell script, a `cmd` line or a program on many hosts at once and returns
  each one's output and exit code, or opens an installer on the remote desktop. No WinRM needed.

The companion is newer than the rest of the app and has seen fewer setups.
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#the-companion) has the details.

## Automation

The app runs a REST API for scripts and AI agents. It listens on `127.0.0.1:47123` only, and every request needs the
token shown in **Settings → Automation**:

```sh
curl -H "Authorization: Bearer <token>" http://127.0.0.1:47123/api/v1/state
```

It covers groups and connections (bulk add and group replace included), sessions (connect, wait, disconnect,
reconnect), screenshots, keyboard, mouse and text input, certificates, settings, import / export, and a live stream
of status changes.

- `http://127.0.0.1:47123/docs`: an interactive reference
- `http://127.0.0.1:47123/llms.txt`: the same reference as plain text, to hand to an agent
- `http://127.0.0.1:47123/openapi.json`: the OpenAPI 3 description

## Privacy and security

- **Passwords are encrypted** and never reach the interface: with Windows DPAPI, tied to your Windows account, or
  on a Mac with a key kept in your login Keychain.
- **No accounts, no cloud, no telemetry.** The app talks to your hosts, and when the companion sets up a direct
  link, to a public STUN server to learn its own address.
- **The REST API is loopback-only** and needs a token.
- **No system-wide keyboard hook and no injected input.** Special keys go through the session, and keystrokes are
  never logged.
- **Exports include passwords in plain text**, by design, so a backup restores everything. Treat an export file like
  the passwords themselves.

## Building from source

You'll need Rust (MSVC toolchain), [Bun](https://bun.sh), the Visual Studio C++ build tools, and
[NASM](https://www.nasm.us) on your `PATH` (without it the H.264 decoder quietly builds without its assembly and
decodes much slower).

On a Mac: Rust, [Bun](https://bun.sh) and the Xcode command line tools (`xcode-select --install`); no NASM needed.
`bun run tauri build` puts the app and a disk image in `target/release/bundle/`.

```sh
bun install
bun run tauri dev      # the full app
bun run dev            # just the UI, in a browser, with a mock backend and fake sessions
bun run build:release  # a release build, with the installer, in target/release/bundle/nsis/
```

`cargo test --workspace` runs the Rust tests. `crates/rdp-testserver` runs local RDP servers with animated content,
so you can load-test without real hosts; [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#testing-without-real-hosts)
shows how.

## Documentation

- [**How it works**](docs/ARCHITECTURE.md): the code layout, how frames reach the screen, the companion and its
  direct link, testing, releases, and current limitations.
- [**Contributing rules**](AGENTS.md): the invariants, performance rules and Windows gotchas to know before changing
  the code, for people and coding agents alike.
- [**Changelog**](CHANGELOG.md): what changed in each release.

## Status

RDP App is young (0.x), and its core (sessions, graphics, clipboard, tabs and windows) is tested against real
Windows hosts. A few parts are built but not yet tested against real hardware: audio, microphone, drive / printer /
smart card redirection, RD Gateway, and AVC444 from a Windows server. The companion works on the hosts it has met,
but those are few so far. See [current limitations](docs/ARCHITECTURE.md#current-limitations).

**The Mac app** connects, shows sessions, and shares text through the clipboard and files dropped from Finder. Still
Windows-only for now: audio and the microphone, sharing drives and folders, copying files and images through the
clipboard, a torn-off tab's window following the pointer as you drag, and installing the companion (one already on a
host works from a Mac too).

Issues and pull requests are welcome. Please read [AGENTS.md](AGENTS.md) first: performance is treated as a
correctness requirement here.

## Acknowledgements

Built on [IronRDP](https://github.com/Devolutions/IronRDP) and [Tauri](https://tauri.app), with
[quinn](https://github.com/quinn-rs/quinn), [OpenH264](https://github.com/cisco/openh264), React and many other
open-source projects.

## License

[MIT](LICENSE)
