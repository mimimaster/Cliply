<div align="center">

<img src="./assets/icon.png" alt="Cliply" width="112" height="112" />

# Cliply

**Minimal, ultra-low-memory native clipboard manager for macOS, Windows & Linux**

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><img src="https://img.shields.io/github/v/release/mimimaster/Cliply?color=b43c2f&label=Release" alt="Release" height="20" /></a> <img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows%20%7C%20Linux-0ea5e9" alt="Platforms" height="20" /> <img src="https://img.shields.io/badge/Stack-Rust%20%7C%20CPUI-f59e0b" alt="Stack" height="20" /> <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.0-blue.svg" alt="License" height="20" /></a></p>

<p align="center"><a href="./README.md">简体中文</a> | <b>English</b></p>

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><b>Downloads</b></a> · <a href="#preview"><b>Preview</b></a> · <a href="#quick-start"><b>Quick Start</b></a> · <a href="#local-stickers--browser-extension-macos-optional"><b>Stickers &amp; Extension</b></a> · <a href="#comparison"><b>Comparison</b></a> · <a href="#build-from-source"><b>Build</b></a></p>

</div>

Built with **Rust + CPUI** pure-CPU native rendering — no Electron, no WebView, no telemetry, local-only with zero network calls by default (optional E2E-encrypted cloud sync, off by default), and **no Screen Recording permission**.

---

## Preview

<p align="center">
  <img src="./docs/screenshots/preview-picker.png" width="820" alt="Cliply Quick Picker (Dark Liquid Glass & Light Inkstone with Preview)" />
</p>

<p align="center">
  <img src="./docs/screenshots/preview-manager.png" width="820" alt="Cliply Manager Window (Liquid Glass)" />
</p>

---

## Highlights

- **Themes, Opacity & Custom Fonts**: Switch between macOS 26 Liquid Glass / Windows 11 backdrop and solid Inkstone, adjust window opacity (`30%–100%`), collapse the sidebar, pick Light/Dark/System themes, upload custom `.ttf`/`.otf`/`.ttc` UI fonts, and toggle image previews on/off.
- **Bounded Low Memory**: Original images and large texts (`> 256 KiB`) stay on disk; history and stickers share a single strict `2 MiB` LRU thumbnail cache (`96px`), the sticker database opens lazily on first use (zero idle overhead when unused), and memory is reclaimed promptly on window close, clear, or large-paste bursts.
- **Lazy Paste on macOS**: Copying history PNGs and animated GIF stickers uses an fd-backed `NSPasteboardItemDataProvider` instead of eagerly loading full blobs into RAM.
- **Instant Search at Scale**: SQLite WAL + `64K`-bounded FTS5 trigram indexing (zero large-text DB bloat) with up to `1,000,000` items and sub-millisecond search on 100k rows.
- **Local Stickers & Browser Collector (macOS Optional)**: Manage local PNG/GIF stickers with packs and search, streaming AVFoundation MP4-to-GIF conversion (`<= 20 MB`), Finder Quick Action, and a Chromium right-click extension.
- **Privacy Guardrails**: Ignores password managers and concealed/transient pasteboard types by default, with one-click pause, ignore-next-copy, and clear-unpinned.

---

## Quick Start

Download the macOS `.dmg`, Windows `.zip`, or Linux `.tar.gz` (`x86_64` / `arm64`, extract and run `./install.sh`) from **[GitHub Releases](https://github.com/mimimaster/Cliply/releases)**.

- **Permissions**: Copy-only requires zero permissions. For auto-paste on macOS, enable `Cliply` in **System Settings → Privacy & Security → Accessibility** (Windows and Linux X11 require no extra permission).
- **Linux Notes**: Full background capture, tray, and auto-paste on X11; on Wayland, Cliply supports `wl-clipboard` and gracefully falls back to copy-only (`Enter` copies, press `Ctrl+V` manually). Supports `cliply --picker` / `--manager` for desktop shortcuts without a tray host.

| Action | macOS | Windows / Linux |
| :--- | :--- | :--- |
| Open / Close Quick Picker | `Command + Shift + V` | `Ctrl + Shift + V` |
| Open / Close Manager Window | `Command + Option + V` | `Ctrl + Alt + V` |
| Select previous / next item | `↑` / `↓` | `↑` / `↓` |
| Paste selected item | `Enter` | `Enter` |
| Paste as plain text | `Shift + Enter` | `Shift + Enter` |
| Copy only | `Option + Enter` | `Alt + Enter` |
| Paste item 1–9 | `Command + 1–9` | `Ctrl + 1–9` |
| Toggle preview | `Space` / `Tab` / `Option + Space` | `Space` / `Tab` / `Alt + Space` |
| Switch filter | `Command + ←` / `→`, `Control + Tab` | `Ctrl + ←` / `→`, `Ctrl + Tab` |
| Pin / unpin item | `Command + P` | `Ctrl + P` |
| Save selected history image as sticker (macOS) | `Command + E` | — |
| Open / Close Sticker Picker (macOS) | `Command + Shift + E` | — |
| Save clipboard image as sticker (macOS) | Configurable in Settings (unbound by default) | — |
| Toggle auto-paste / copy only | `Command + M` | `Ctrl + M` |
| Toggle original / plain text default | `Command + T` | `Ctrl + T` |
| Delete selected unpinned item | `Command + Delete` / `Option + Delete` | `Ctrl + Backspace` / `Alt + Backspace` |
| Open Manager Window | `Command + ,` | `Ctrl + ,` |
| Collapse preview / close picker | `Esc` | `Esc` |

Manager window sidebar shortcuts: `⌘1` History, `⌘2` Stickers, `⌘3` Storage, `⌘4` Settings, `⌘5` Privacy, `⌘6` Sync on macOS (`Ctrl + 1–5` on Windows / Linux, where the macOS-only Stickers tab is hidden).

---

## Local Stickers & Browser Extension (macOS Optional)

Local-only PNG and animated GIF sticker library (never synced to the cloud), lazily opened on first use for zero startup/idle overhead and sharing the global `2 MiB` thumbnail cache:

- **Sticker Picker**: Press `Command + Shift + E` (or launch `cliply --stickers`) to open an IM-style `5×4` grid with pack tabs, label/keyword search, fd-backed lazy paste (GIFs publish both `public.file-url` and lazy `com.compuserve.gif`), and `Esc` dismissal.
- **Ways to Collect**:
  - Click **从剪贴板收图** in Stickers or bind a custom global quick-save shortcut in Settings (unbound by default to avoid conflicting with system `Cmd+Shift+S` Save As; decodes/transcodes on a background thread with strict `<= 20 MB` pre-read validation);
  - `Command + E` on any image row inside the Quick Picker;
  - Batch import, pack management, and label editing in the Manager window under **Stickers** (`⌘2`);
  - Finder right-click Quick Action **添加到 Cliply 表情包** (`cliply --add-sticker`).
- **Chromium Right-Click Extension** ([`personal/chrome-extension/`](./personal/chrome-extension/README.md)):
  - Right-click any image, GIF, or overlay-wrapped animated video on sites like X/Twitter, Reddit, Discord, Weibo, Xiaohongshu, and Telegram Web to save directly into Cliply via Native Messaging (streams short MP4 loops frame-by-frame into real GIFs via native AVFoundation, `20 MB` limit).
  - Bypasses X/Twitter's `contextmenu` hijack, falls back to in-page `fetch` for anti-hotlink media, and shows in-page toast notifications.
  - Setup: install `Cliply.app` in `/Applications/`, run `./personal/install-local.sh` to register the Native Messaging Host and Finder Quick Action, then load `personal/chrome-extension/` as an unpacked extension in Chrome/Edge/Brave/Arc. See [`personal/chrome-extension/README.md`](./personal/chrome-extension/README.md) (Chinese) for details.

---

## Comparison

| Item | Cliply | Maccy | Paste | Ditto |
| :--- | :--- | :--- | :--- | :--- |
| Platforms | macOS / Win / Linux | macOS | macOS / iOS | Windows |
| Stack | Rust + CPUI | Swift + AppKit | Swift | C++ + Win32 |
| Storage / Search | SQLite + FTS5 | SQLite | CoreData | SQLite |
| Image Cache | Disk + 2MB cap | In DB | Card cache | In DB |
| Large Image Write | macOS lazy (PNG & GIF) | Direct | Direct | Direct |
| Idle Memory | Win 2.1MB / Mac 13MB (idle) | Unverified | Unverified | Unverified |
| Network | Offline by default (optional E2E cloud sync) | None | iCloud | Optional LAN |
| License | MITNC-1.0 | MIT | Subscription | GPL-3.0 |

---

## Build from Source

```bash
# macOS
cargo test --locked --all-targets
./scripts/package-macos.sh          # Developer ID signed; pass --local for ad-hoc
```

```powershell
# Windows (x64)
cargo test --locked --all-targets
.\scripts\package-windows.ps1
```

```bash
# Linux (x86_64 / arm64)
cargo test --locked --all-targets
./scripts/package-linux.sh
```

---

## Acknowledgements

Cliply builds on these open-source projects:

- [CPUI](https://github.com/DEEIX-AI/cpui): the pure-CPU native Rust UI framework (`cpui`, `cpui-desktop`, `cpui-icons`) powering Cliply's zero-WebView interface.
- [rusqlite](https://github.com/rusqlite/rusqlite): ergonomic Rust bindings to SQLite (WAL & FTS5 trigram) for fast offline history indexing.
- [objc2](https://github.com/madsmtm/objc2): safe Objective-C bindings for macOS AppKit, `NSPasteboard`, and `NSStatusItem` integration.
- [windows-rs](https://github.com/microsoft/windows-rs): official Rust Win32 bindings (`windows-sys`) for the native Windows clipboard listener, system tray, and DWM backdrop.
- [x11rb](https://github.com/psychon/x11rb): pure-Rust X11 protocol client (`XFixes` & `XTest`) for the native Linux clipboard watcher, selection owner, and auto-paste.

---

## Friends

[Linux.Do](https://linux.do) — A community of ideals

---

## License

[MITNC-1.0 (MIT + NO CLAUDE License)](./LICENSE)
