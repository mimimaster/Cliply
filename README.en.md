<div align="center">

<img src="./assets/icon.png" alt="Cliply" width="112" height="112" />

# Cliply

**Minimal, ultra-low-memory native clipboard manager for macOS, Windows & Linux**

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><img src="https://img.shields.io/github/v/release/mimimaster/Cliply?color=b43c2f&label=Release" alt="Release" height="20" /></a> <img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows%20%7C%20Linux-0ea5e9" alt="Platforms" height="20" /> <img src="https://img.shields.io/badge/Stack-Rust%20%7C%20CPUI-f59e0b" alt="Stack" height="20" /> <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.0-blue.svg" alt="License" height="20" /></a></p>

<p align="center"><a href="./README.md">简体中文</a> | <b>English</b></p>

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><b>Downloads</b></a> · <a href="#preview"><b>Preview</b></a> · <a href="#quick-start"><b>Quick Start</b></a> · <a href="#comparison"><b>Comparison</b></a> · <a href="#build-from-source"><b>Build</b></a></p>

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

- **Themes & Custom Fonts**: Switch between macOS 26 Liquid Glass / Windows 11 backdrop and solid Inkstone, Light/Dark/System themes, upload custom `.ttf`/`.otf`/`.ttc` UI fonts, and toggle image previews on/off.
- **Bounded Low Memory**: Original images and large texts (`> 256 KiB`) stay on disk; lists decode `96px` thumbnails on demand inside a strict `2 MiB` LRU cache and reclaim memory promptly after window close, clear, or large-paste bursts.
- **Lazy Paste on macOS**: Copying image history uses `NSPasteboardItemDataProvider` backed by a read-only file descriptor instead of loading full PNGs into RAM.
- **Instant Search at Scale**: SQLite WAL + `64K`-bounded FTS5 trigram indexing (zero large-text DB bloat) with up to `1,000,000` items and sub-millisecond search on 100k rows.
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
| Toggle auto-paste / copy only | `Command + M` | `Ctrl + M` |
| Toggle original / plain text default | `Command + T` | `Ctrl + T` |
| Delete selected unpinned item | `Command + Delete` / `Option + Delete` | `Ctrl + Backspace` / `Alt + Backspace` |
| Open Manager Window | `Command + ,` | `Ctrl + ,` |
| Collapse preview / close picker | `Esc` | `Esc` |

---

## Comparison

| Item | Cliply | Maccy | Paste | Ditto |
| :--- | :--- | :--- | :--- | :--- |
| Platforms | macOS / Win / Linux | macOS | macOS / iOS | Windows |
| Stack | Rust + CPUI | Swift + AppKit | Swift | C++ + Win32 |
| Storage / Search | SQLite + FTS5 | SQLite | CoreData | SQLite |
| Image Cache | Disk + 2MB cap | In DB | Card cache | In DB |
| Large Image Write | macOS lazy | Direct | Direct | Direct |
| Idle Memory | Win 2.1MB / Mac 28.8MB | Unverified | Unverified | Unverified |
| Network | None | None | iCloud | Optional LAN |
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
