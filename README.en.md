<div align="center">

<img src="./assets/icon.png" alt="Cliply" width="112" height="112" />

# Cliply

**Minimal, ultra-low-memory native clipboard manager for macOS, Windows & Linux**

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><img src="https://img.shields.io/github/v/release/mimimaster/Cliply?color=b43c2f&label=Release" alt="Release" height="20" /></a> <img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows%20%7C%20Linux-0ea5e9" alt="Platforms" height="20" /> <img src="https://img.shields.io/badge/Stack-Rust%20%7C%20CPUI-f59e0b" alt="Stack" height="20" /> <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.0-blue.svg" alt="License" height="20" /></a></p>

<p align="center"><a href="./README.md">简体中文</a> | <b>English</b></p>

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><b>Downloads</b></a> · <a href="#preview"><b>Preview</b></a> · <a href="#quick-start"><b>Quick Start</b></a> · <a href="#local-stickers--extension-macos-optional"><b>Stickers</b></a> · <a href="#build-from-source"><b>Build</b></a></p>

</div>

Built with **Rust + CPUI** pure-CPU native rendering — no Electron, no WebView, no telemetry, local-only by default (optional E2E-encrypted cloud sync), and **no Screen Recording permission**.

---

## Preview

<p align="center">
  <img src="./docs/screenshots/preview-picker.png" width="820" alt="Cliply Quick Picker" />
</p>

<p align="center">
  <img src="./docs/screenshots/preview-manager.png" width="820" alt="Cliply Manager Window" />
</p>

---

## Highlights

- **Three Panel Styles & Customization**: Solid Inkstone, **Pure White**, and macOS Liquid Glass / Windows 11 backdrop, with window opacity (`30%–100%`), collapsible sidebar, and custom fonts (`.ttf/.otf/.ttc`).
- **Bounded Low Memory**: Large images and long text (`> 256 KiB`) stay on disk; history and stickers share a strict `2 MiB` thumbnail cache (`2.1 MB` idle on Windows, `13 MB` on macOS). macOS uses fd-backed lazy pasteboard delivery for PNGs and animated GIFs.
- **Instant Search**: SQLite WAL + `64K`-bounded FTS5 trigram supporting up to `1,000,000` items (`0.5 ms` on 100k rows).
- **Local Stickers & Extension (macOS Optional)**: Lazily opened local sticker DB (zero idle overhead when unused), responsive grid with batch move/label/delete and drag-and-drop import, streaming AVFoundation MP4-to-GIF (`<= 20 MB`), Finder Quick Action, and Chromium right-click extension.
- **Privacy & Low Noise**: Ignores password managers by default, one-click pause/clear, and a quick search-bar toggle for list image thumbnails (`Space` still opens on-demand preview).
- **Universal Import/Export & Onboarding**: Supports `cliply.exchange.v1` JSON template export, dry-run import with deduplication, and optional image export; fresh installs open a minimal 3-step onboarding flow.

---

## Quick Start

Download the macOS `.dmg`, Windows `.zip`, or Linux `.tar.gz` (extract and run `./install.sh`) from **[GitHub Releases](https://github.com/mimimaster/Cliply/releases)**.

- **Permissions**: Copy-only requires zero permissions. For auto-paste on macOS, enable `Cliply` in **System Settings → Privacy & Security → Accessibility**. Linux X11 has full support; Wayland uses `wl-clipboard` in copy-only mode (`cliply --picker` / `--manager` supported).

| Action | macOS | Windows / Linux |
| :--- | :--- | :--- |
| Quick Picker / Manager Window | `⌘⇧V` / `⌘⌥V` (or `⌘,`) | `Ctrl+Shift+V` / `Ctrl+Alt+V` (or `Ctrl+,`) |
| Paste / Plain Text / Copy Only | `Enter` / `⇧Enter` / `⌥Enter` | `Enter` / `Shift+Enter` / `Alt+Enter` |
| Paste item 1–9 | `⌘1–9` | `Ctrl+1–9` |
| Preview / Filter / Favorite / Delete | `Space` / `⌘←→` / `⌘P` / `⌘⌫` | `Space` / `Ctrl+←→` / `Ctrl+P` / `Ctrl+⌫` |
| Toggle Auto-Paste / Plain Default | `⌘M` / `⌘T` | `Ctrl+M` / `Ctrl+T` |
| Sticker Picker / Save History Image (macOS) | `⌘⇧E` / `⌘E` (custom quick-save in Settings) | — |
| Manager Sidebar Tabs | `⌘1–6` | `Ctrl+1–5` |

---

## Local Stickers & Extension (macOS Optional)

Local-only PNG and animated GIF library (never synced to the cloud):

- **Picker & Batch Management**: `⌘⇧E` opens the `5×4` sticker picker; Manager (`⌘2`) supports responsive grids, drag-and-drop import, and batch move/label/delete, alongside `⌘E` from history and Finder Quick Action (`cliply --add-sticker`).
- **Chromium Extension** ([`personal/chrome-extension/`](./personal/chrome-extension/README.md)): Right-click any image, GIF, or animated video on X/Twitter, Reddit, Discord, Weibo, Xiaohongshu, or Telegram Web to save directly via Native Messaging (streaming AVFoundation MP4-to-GIF, `20 MB` limit). Install `Cliply.app` in `/Applications/`, run `./personal/install-local.sh`, then load `personal/chrome-extension/` unpacked.

---

## Build from Source

```bash
# macOS (pass --local for ad-hoc; default signs with local Developer ID)
cargo test --locked --all-targets && ./scripts/package-macos.sh

# Windows (PowerShell)
cargo test --locked --all-targets; .\scripts\package-windows.ps1

# Linux (x86_64 / arm64)
cargo test --locked --all-targets && ./scripts/package-linux.sh
```

---

## Acknowledgements & License

- **Built with**: [CPUI](https://github.com/DEEIX-AI/cpui) · [rusqlite](https://github.com/rusqlite/rusqlite) · [objc2](https://github.com/madsmtm/objc2) · [windows-rs](https://github.com/microsoft/windows-rs) · [x11rb](https://github.com/psychon/x11rb)
- **Friends**: [Linux.Do](https://linux.do) — A community of ideals
- **License**: [MITNC-1.0 (MIT + NO CLAUDE License)](./LICENSE)
