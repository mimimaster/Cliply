<div align="center">

<img src="./assets/icon.png" alt="Cliply" width="112" height="112" />

# Cliply

**极简、超低内存的原生跨平台剪贴板管理器（macOS / Windows / Linux）**

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><img src="https://img.shields.io/github/v/release/mimimaster/Cliply?color=b43c2f&label=Release" alt="Release" height="20" /></a> <img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows%20%7C%20Linux-0ea5e9" alt="Platforms" height="20" /> <img src="https://img.shields.io/badge/Stack-Rust%20%7C%20CPUI-f59e0b" alt="Stack" height="20" /> <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.0-blue.svg" alt="License" height="20" /></a></p>

<p align="center"><b>简体中文</b> | <a href="./README.en.md">English</a></p>

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><b>下载安装包</b></a> · <a href="#界面预览"><b>界面预览</b></a> · <a href="#快速使用"><b>快速使用</b></a> · <a href="#本地表情包与浏览器扩展macos-可选"><b>表情包与扩展</b></a> · <a href="#产品对比"><b>产品对比</b></a> · <a href="#本地构建"><b>本地构建</b></a></p>

</div>

使用 **Rust + CPUI** 纯 CPU 原生渲染，无 Electron / WebView；默认纯本地零联网（可选端到端加密云同步，默认关闭）、零遥测、**零屏幕录制权限**。

---

## 界面预览

<p align="center">
  <img src="./docs/screenshots/preview-picker.png" width="820" alt="Cliply 快选面板（液态玻璃深色 / Inkstone 浅色与预览）" />
</p>

<p align="center">
  <img src="./docs/screenshots/preview-manager.png" width="820" alt="Cliply 独立管理面板（液态玻璃）" />
</p>

---

## 核心特性

- **双外观、透明度与自定义字体**：支持 macOS 26 液态玻璃 / Windows 11 毛玻璃 / Inkstone 实色切换、窗口不透明度调节（`30%–100%`）、可收起侧边栏、浅色/深色/跟随系统、上传自定义字体（`.ttf` / `.otf` / `.ttc`）及图片预览开关。
- **可控低内存**：图片与超长文本（`> 256 KiB`）原件外置落盘，列表仅按需解码 `96px` 缩略图，历史与表情包共用 `2 MiB` 硬上限缓存；本地表情库按需懒加载（未使用时零常驻额外数据库连接），关窗、清空或大图突发后即刻回收内存。
- **macOS 延迟粘贴**：复制历史图片与 GIF 动图表情均通过 `NSPasteboardItemDataProvider` 持有只读 `fd` 按需交付，不把大图读入内存。
- **毫秒级搜索与百万级容载**：SQLite WAL + `64K` 有界 FTS5 trigram 索引（消除大文本数据库膨胀），最高支持 `1,000,000` 条历史记录，10 万条库实测搜索 `0.5 ms`。
- **本地表情包与网页右键收集（macOS 可选）**：支持 PNG / 真 GIF 动图分组管理、后台流式 MP4 转 GIF（上限 `20 MB`）、Finder 快速操作与 Chromium 浏览器扩展右键一键收图。
- **隐私护栏**：默认忽略密码管理器与敏感剪贴板标记，支持「暂停记录」「忽略下一次复制」与底栏「一键清空（保留置顶）」。

---

## 快速使用

前往 **[GitHub Releases](https://github.com/mimimaster/Cliply/releases)** 下载 macOS `.dmg`、Windows 单文件 `.zip` 或 Linux `.tar.gz`（含 `x86_64` / `arm64`，解压后运行 `./install.sh` 即可安装到 `~/.local/bin` 并注册桌面入口）。

- **系统权限**：仅复制零权限；macOS 如需回车自动粘贴，在「系统设置 → 隐私与安全性 → 辅助功能」勾选 `Cliply`（Windows 与 Linux X11 免授权）。
- **Linux 桌面说明**：X11 下支持后台监听、自动粘贴与托盘完整体验；Wayland 下自动兼容 `wl-clipboard` 并优雅降级为「回车复制，手动 `Ctrl+V`」（支持 `cliply --picker` / `--manager` 直接唤起，精简 X11 环境需安装 `libxkbcommon-x11-0`）。

| 功能 | macOS | Windows / Linux |
| :--- | :--- | :--- |
| 打开 / 关闭快选弹窗 | `Command + Shift + V` | `Ctrl + Shift + V` |
| 打开 / 关闭管理面板 | `Command + Option + V` | `Ctrl + Alt + V` |
| 上下选择记录 | `↑` / `↓` | `↑` / `↓` |
| 粘贴选中条目 | `Enter` | `Enter` |
| 无格式纯文本粘贴 | `Shift + Enter` | `Shift + Enter` |
| 仅复制到剪贴板 | `Option + Enter` | `Alt + Enter` |
| 粘贴第 1–9 条 | `Command + 1–9` | `Ctrl + 1–9` |
| 展开 / 收起预览 | `Space` / `Tab` / `Option + Space` | `Space` / `Tab` / `Alt + Space` |
| 切换分类筛选 | `Command + ←` / `→`、`Control + Tab` | `Ctrl + ←` / `→`、`Ctrl + Tab` |
| 置顶 / 取消置顶 | `Command + P` | `Ctrl + P` |
| 将选中历史图片存入表情包（macOS） | `Command + E` | — |
| 打开 / 关闭表情包面板（macOS） | `Command + Shift + E` | — |
| 秒收剪贴板图片为表情（macOS） | 设置中自定义（默认未绑定） | — |
| 切换自动粘贴 / 仅复制 | `Command + M` | `Ctrl + M` |
| 切换原格式 / 默认纯文本 | `Command + T` | `Ctrl + T` |
| 删除当前非置顶记录 | `Command + Delete` / `Option + Delete` | `Ctrl + Backspace` / `Alt + Backspace` |
| 打开管理面板 | `Command + ,` | `Ctrl + ,` |
| 收起预览 / 关闭弹窗 | `Esc` | `Esc` |

管理面板侧栏快捷键：macOS 为 `⌘1` 历史与置顶、`⌘2` 表情包、`⌘3` 存储与清理、`⌘4` 设置、`⌘5` 隐私与权限、`⌘6` 数据同步；Windows / Linux 为 `Ctrl + 1–5`（不含 macOS 专属表情包页）。

---

## 本地表情包与浏览器扩展（macOS 可选）

仅存本机、不进入云同步，按需懒打开独立数据库（未使用时零启动/待机内存开销），支持 PNG 与真 GIF 动图，缩略图与剪贴板历史共享全局 `2 MiB` 内存缓存上限：

- **表情包面板**：按 `Command + Shift + E`（或 `cliply --stickers`）呼出 IM 风格 `5×4` 网格，支持常用/全部分组切换、备注标签搜索、点击延迟粘贴（GIF 同时写入 `public.file-url` 与按需 `com.compuserve.gif`）与 `Esc` 收起。
- **多种收藏方式**：
  - 在「设置 → 快捷键与行为」中自定义秒收快捷键（默认未绑定，避免冲突系统 `⌘⇧S` 另存为），或在表情包页点击「从剪贴板收图」（后台线程执行解码/转码，读盘前严格校验 `<= 20 MB`）；
  - 历史快选面板中选中图片按 `Command + E` 存入表情包；
  - 管理面板「表情包」（`⌘2`）批量导入图片/GIF、新建/重命名分组及编辑搜索备注；
  - Finder 右键图片 → 快速操作「添加到 Cliply 表情包」（调用 `cliply --add-sticker`）。
- **Chromium 浏览器右键扩展**（[`personal/chrome-extension/`](./personal/chrome-extension/README.md)）：
  - 在网页右键任意图片、GIF 或 X/Twitter、Reddit、Discord、微博、小红书、Telegram Web 等站点覆盖层内的动图视频，一键通过 Native Messaging 存入本地表情包（MP4 动图使用 macOS 原生 AVFoundation 流式逐帧转为真 GIF，单文件上限 `20 MB`）。
  - 绕过 X/Twitter 等站点的右键劫持，支持防盗链页面内回退下载及页内 Toast 通知。
  - 安装步骤：先将构建好的 `Cliply.app` 放入 `/Applications/`，运行 `./personal/install-local.sh` 注册 Native Messaging Host 与 Finder 快速操作，再在 Chrome/Edge/Brave/Arc 开发者模式下加载 `personal/chrome-extension/`。详见 [`personal/chrome-extension/README.md`](./personal/chrome-extension/README.md)。

---

## 产品对比

| 对比项 | Cliply | Maccy | Paste | Ditto |
| :--- | :--- | :--- | :--- | :--- |
| 平台 | macOS / Win / Linux | macOS | macOS / iOS | Windows |
| 技术栈 | Rust + CPUI | Swift + AppKit | Swift | C++ + Win32 |
| 存储 / 搜索 | SQLite + FTS5 | SQLite | CoreData | SQLite |
| 图片缓存 | 落盘 + 2MB 上限 | 存库 | 卡片缓存 | 存库 |
| 大图写入 | macOS 延迟交付（PNG / GIF） | 直接写入 | 直接写入 | 直接写入 |
| 后台内存 | Win 2.1MB / Mac 13MB（待机） | 【未核实】 | 【未核实】 | 【未核实】 |
| 联网 | 默认零联网（可选加密云同步） | 零联网 | iCloud | 可选局域网 |
| 许可 | MITNC-1.0 | MIT | 订阅制 | GPL-3.0 |

---

## 本地构建

```bash
# macOS
cargo test --locked --all-targets
./scripts/package-macos.sh          # Developer ID 签名；本地开发加 --local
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

## 友情链接

[Linux.Do](https://linux.do) — 新的理想型社区

---

## License

[MITNC-1.0 (MIT + NO CLAUDE License)](./LICENSE)
