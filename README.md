<div align="center">

<img src="./assets/icon.png" alt="Cliply" width="112" height="112" />

# Cliply

**极简、超低内存的原生跨平台剪贴板管理器（macOS / Windows / Linux）**

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><img src="https://img.shields.io/github/v/release/mimimaster/Cliply?color=b43c2f&label=Release" alt="Release" height="20" /></a> <img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows%20%7C%20Linux-0ea5e9" alt="Platforms" height="20" /> <img src="https://img.shields.io/badge/Stack-Rust%20%7C%20CPUI-f59e0b" alt="Stack" height="20" /> <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.0-blue.svg" alt="License" height="20" /></a></p>

<p align="center"><b>简体中文</b> | <a href="./README.en.md">English</a></p>

<p align="center"><a href="https://github.com/mimimaster/Cliply/releases"><b>下载</b></a> · <a href="#预览"><b>预览</b></a> · <a href="#快速使用"><b>快速使用</b></a> · <a href="#本地表情包与扩展macos-可选"><b>表情包</b></a> · <a href="#本地构建"><b>构建</b></a></p>

</div>

基于 **Rust + CPUI** 纯 CPU 原生渲染，无 Electron / WebView；默认纯本地零联网（可选端到端加密云同步）、零遥测、**零屏幕录制权限**。

---

## 预览

<p align="center">
  <img src="./docs/screenshots/preview-picker.png" width="820" alt="Cliply 快选面板" />
</p>

<p align="center">
  <img src="./docs/screenshots/preview-manager.png" width="820" alt="Cliply 管理面板" />
</p>

---

## 核心特性

- **三套外观与定制**：砚石实色 / **纯净白** / 液态玻璃（Windows 11 毛玻璃），支持窗口透明度（`30%–100%`）、可折叠侧栏与自定义字体（`.ttf/.otf/.ttc`）。
- **可控低内存**：大图与长文本（`> 256 KiB`）外置落盘，历史与表情包共用 `2 MiB` 缩略图缓存上限；待机实测 Win `2.1 MB` / macOS `13 MB`，macOS 复制 PNG/GIF 走只读 `fd` 延迟交付。
- **毫秒级搜索**：SQLite WAL + `64K` 有界 FTS5 trigram，支持百万条记录（10 万条实测 `0.5 ms`）。
- **本地表情包与扩展（macOS 可选）**：按需懒加载独立库（未用零开销），响应式网格支持批量移分组 / 改备注 / 删除、拖拽多图导入、流式 MP4 转 GIF（`≤ 20 MB`）、Finder 快速操作与 Chromium 右键扩展。
- **隐私与低打扰**：默认忽略密码管理器，支持暂停记录与一键清空；速选搜索栏可一键切换列表缩略图预览（`Space` 仍按需展开大图）。
- **通用导入导出与首次引导**：支持 `cliply.exchange.v1` JSON 格式的导出模板、导入预检去重与可选含图导出；首次全新安装自动弹出 3 步极简引导页。

---

## 快速使用

前往 **[GitHub Releases](https://github.com/mimimaster/Cliply/releases)** 下载 macOS `.dmg`、Windows `.zip` 或 Linux `.tar.gz`（解压后运行 `./install.sh`）。

- **权限**：仅复制零权限；macOS 自动粘贴需在「系统设置 → 隐私与安全性 → 辅助功能」勾选 `Cliply`。Linux X11 支持完整功能，Wayland 经 `wl-clipboard` 降级为复制后手动粘贴（支持 `cliply --picker` / `--manager`）。

| 操作 | macOS | Windows / Linux |
| :--- | :--- | :--- |
| 快选弹窗 / 管理面板 | `⌘⇧V` / `⌘⌥V`（或 `⌘,`） | `Ctrl+Shift+V` / `Ctrl+Alt+V`（或 `Ctrl+,`） |
| 粘贴 / 纯文本 / 仅复制 | `Enter` / `⇧Enter` / `⌥Enter` | `Enter` / `Shift+Enter` / `Alt+Enter` |
| 快速粘贴第 1–9 条 | `⌘1–9` | `Ctrl+1–9` |
| 预览 / 筛选 / 收藏 / 删除 | `Space` / `⌘←→` / `⌘P` / `⌘⌫` | `Space` / `Ctrl+←→` / `Ctrl+P` / `Ctrl+⌫` |
| 切换自动粘贴 / 默认纯文本 | `⌘M` / `⌘T` | `Ctrl+M` / `Ctrl+T` |
| 表情包面板 / 存历史图（macOS） | `⌘⇧E` / `⌘E`（秒收快捷键可在设置自定义） | — |
| 管理面板侧栏切换 | `⌘1–6` | `Ctrl+1–5` |

---

## 本地表情包与扩展（macOS 可选）

仅存本机、不进入云同步，支持 PNG 与真 GIF 动图：

- **呼出与收集**：`⌘⇧E` 打开 `5×4` 表情面板；管理页 `⌘2` 支持响应式多选批量移分组/改备注/删除及拖拽导入；也支持快选 `⌘E`、剪贴板收图与 Finder 右键快速操作（`cliply --add-sticker`）。
- **Chromium 浏览器右键扩展**（[`personal/chrome-extension/`](./personal/chrome-extension/README.md)）：右键一键收集网页图片/GIF 或 X/Twitter、Reddit、Discord、微博、小红书、Telegram Web 等站点动图视频（原生 AVFoundation 流式转 GIF，上限 `20 MB`）。将 `Cliply.app` 放入 `/Applications/` 后运行 `./personal/install-local.sh`，再在浏览器开发者模式加载该目录即可。

---

## 本地构建

```bash
# macOS（本地开发加 --local；默认使用本机 Developer ID 签名）
cargo test --locked --all-targets && ./scripts/package-macos.sh

# Windows (PowerShell)
cargo test --locked --all-targets; .\scripts\package-windows.ps1

# Linux (x86_64 / arm64)
cargo test --locked --all-targets && ./scripts/package-linux.sh
```

---

## 致谢与友链

- **开源致谢**：[CPUI](https://github.com/DEEIX-AI/cpui) · [rusqlite](https://github.com/rusqlite/rusqlite) · [objc2](https://github.com/madsmtm/objc2) · [windows-rs](https://github.com/microsoft/windows-rs) · [x11rb](https://github.com/psychon/x11rb)
- **友情链接**：[Linux.Do](https://linux.do) — 新的理想型社区
- **License**：[MITNC-1.0 (MIT + NO CLAUDE License)](./LICENSE)
