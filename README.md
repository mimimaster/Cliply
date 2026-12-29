# Cliply

**极简、本地优先、超低内存的原生跨平台剪贴板管理器（macOS & Windows）**

使用 **Rust + CPUI（纯 CPU 原生渲染，无 Electron / 无 WebView / 无浏览器内核）** 构建。  
纯本地运行、零联网、零遥测、**零屏幕录制权限**。

---

## 界面预览

### 快选面板（深色 Inkstone / 浅色 Paper + 轻量预览抽屉）

<p align="center">
  <img src="docs/screenshots/picker-dark.png" width="360" alt="Cliply 快选面板深色模式" />
  &nbsp;&nbsp;
  <img src="docs/screenshots/picker-light.png" width="360" alt="Cliply 快选面板浅色模式与预览抽屉" />
</p>

> macOS 26+ 与 Windows 11 亦支持在「设置 → 隐私与通用 → 面板外观」中可选切换**液态玻璃 / 毛玻璃通透**外观（原有纯净实色模式完整保留）。

### 独立管理面板（历史与置顶 / 存储与清理）

<p align="center">
  <img src="docs/screenshots/manager-history.png" width="760" alt="Cliply 管理面板 - 历史与置顶" />
</p>

<p align="center">
  <img src="docs/screenshots/manager-storage.png" width="760" alt="Cliply 管理面板 - 存储与清理" />
</p>

---

## 核心特性

- **极低内存与不卡顿**：图片原件直接落盘，列表仅按需解码 `96px` 缩略图，内存缓存硬封顶 **`2 MiB` LRU**；关窗或清空历史即刻释放缓存、收缩 SQLite 页缓存并通知系统归还空闲页。
- **macOS 零堆读 + 只读 `fd` 延迟粘贴**：大图直接通过 ImageIO 文件 URL 降采样（不把原图读入堆）；复制历史图片时通过 `NSPasteboardItemDataProvider` 持有只读文件描述符按需交付，即便随后清空历史也能完成首次粘贴。
- **O(1) 存储统计与瞬时搜索**：SQLite WAL + FTS5 trigram（中英混合毫秒级搜索），磁盘用量随写入增量维护，统计耗时约 `0.15 ms`，无需遍历整个附件目录。
- **严格隐私护栏**：默认屏蔽主流密码管理器与系统敏感/瞬态剪贴板标记（`ConcealedType`、`TransientType`、`ExcludeClipboardContentFromMonitorProcessing` 等），支持一键「暂停记录」与「忽略下一次复制」。
- **零侵入设计**：无嵌套卡片、极简线条图标、纯色阶区分层级；macOS 仅在需要自动粘贴时按需请求辅助功能权限，绝不申请屏幕录制权限。

---

## 快速使用

### 1. 全局唤起
- **快选弹窗**：macOS 默认 `⇧⌘V` / Windows 默认 `Ctrl+Shift+V`（可在管理面板自定义录制）
- **管理面板**：macOS 默认 `⌥⌘V` / Windows 默认 `Ctrl+Alt+V`（或点击菜单栏/系统托盘图标）

### 2. 快选面板快捷键

| 按键（macOS / Windows） | 功能 |
|---|---|
| `↑` / `↓` | 上下选择历史记录（搜索框聚焦时同样生效） |
| `Enter` | 粘贴选中条目（按当前模式自动粘贴或仅复制） |
| `⇧Enter` / `Shift+Enter` | 强制无格式纯文本粘贴 |
| `⌥Enter` / `Alt+Enter` | 强制仅复制到剪贴板，不自动粘贴 |
| `⌘1–9` / `Ctrl+1–9` | 一键粘贴第 1–9 条（配合 `⇧` 纯文本、`⌥` 仅复制） |
| `Space`（空搜索）/ `Tab` / `⌥Space` | 展开或收起底部内容预览抽屉 |
| `⌘←` / `⌘→` 或 `⌃Tab` | 切换分类筛选（全部 / 文本 / 图片 / 文件 / 置顶） |
| `⌘P` / `Ctrl+P` | 置顶 / 取消置顶选中记录（置顶不受容量淘汰影响） |
| `⌘M` / `Ctrl+M` | 切换「自动粘贴 / 仅复制」模式 |
| `⌘T` / `Ctrl+T` | 切换「原格式 / 默认纯文本」模式 |
| `⌘⌫` / `⌥⌫`（仅空搜索） | 删除当前普通记录（置顶记录默认受保护防误删） |
| `⌘,` / `Ctrl+,` | 打开完整管理面板 |
| `Esc` | 先收起预览，再关闭弹窗 |

### 3. 首次授权说明（仅 macOS）
- **仅复制模式**：零系统权限即可直接使用。
- **回车自动粘贴**：需在「系统设置 → 隐私与安全性 → 辅助功能」勾选 `Cliply`。
- Windows 版本无需额外系统权限，开箱支持自动粘贴。

---

## 与常见剪贴板软件对比

> 注：下表架构与特性基于各产品公开文档整理；内存表现为架构量级参考，不替代同机同负载横向实测。
> - **macOS 实测（Apple Silicon, `1,000` 文本 + `200` 张 `1280×800` 图片合成基准）**：缓存满载物理内存 `11.16 MiB`、查询 `p50 = 0.15 ms`、统计 `p50 = 0.15 ms`、原图全量解码 `0` 次（真机开窗受 AppKit/ColorSync 基础框架开销影响会高于纯存储基准）。
> - **Windows 11 实测（AMD64, 同规模合成基准 + 真机运行）**：合成基准满载缓存 `5.51 MiB`、释放回落至 **`2.62 MiB`**、查询 `p50 = 0.27 ms`、统计 `p50 = 0.26 ms`；真机启动后台常驻专用内存 **`2.13 MB`**（总工作集 `11.88 MB`），单文件 `cliply.exe` 约 `7.69 MB`（压缩包 `3.52 MB`）。

| 对比维度 | **Cliply** | **Maccy** | **EcoPaste** | **Paste** | **Raycast** | **CopyQ** | **Ditto** |
|---|---|---|---|---|---|---|---|
| 支持平台 | macOS / Windows | macOS | macOS / Win / Linux | macOS / iOS | macOS (Win 测试中) | Win / macOS / Linux | Windows |
| 技术栈 | Rust + CPUI 原生 | Swift + AppKit | Tauri + WebView | Swift 原生 | Swift + AppKit | C++ + Qt | C++ + Win32 |
| 内存控制策略 | 原件落盘 + 96px 缩略图 + 2 MiB 硬上限 + 关窗还页 | 原生轻量，历史常驻内存相对可控 | WebView 常驻开销相对较高 | 原生卡片流，媒体与同步开销偏高 | 启动器一体，常驻功能较多 | Qt 运行时轻量中等 | Win32 原生极轻量 |
| 大图延迟粘贴 | ✅ macOS 只读 `fd` 延迟交付 | ❌ 直接写入剪贴板 | ❌ 直接写入 | ❌ 直接写入 | ❌ 直接写入 | ❌ 直接写入 | ❌ 直接写入 |
| 屏幕录制权限 | **零需求** | 零需求 | 零需求 | 零需求 | 视扩展而定 | 零需求 | 零需求 |
| 云同步 / 账号 | 纯本地、零联网 | 纯本地 | 纯本地 | 需订阅 + iCloud | 可选云同步 | 纯本地 | 局域网可选 |
| 视觉风格 | Inkstone 纯色 + 原生玻璃双选 | 原生系统菜单风 | 卡片流 | 横向大卡片流 | 命令面板 | 经典多标签工具 | 经典列表 |
| 开源 / 许可 | MIT-NC（非商业免费） | MIT | Apache-2.0 | 闭源订阅 | 闭源基础免费 | GPL-3.0 | GPL-3.0 |

---

## 本地构建与打包

### macOS（Apple Silicon / Intel）

```bash
# 运行测试与检查
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets

# 运行合成性能与内存基准（1,000 文本 + 200 图片）
./scripts/verify-v1.sh

# 正式打包（自动使用本机 Developer ID 签名 .app 和 .dmg）
./scripts/package-macos.sh

# 仅本地开发测试打包（ad-hoc 签名）
./scripts/package-macos.sh --local
```

### Windows（x64）

Windows 构建默认静态编入 SQLite（`rusqlite/bundled`），产物为**单文件独立 `cliply.exe`**，无需额外 DLL：

```powershell
# 运行测试
cargo test --locked --all-targets

# 打包发布版单文件 zip
.\scripts\package-windows.ps1
```

---

## 许可协议

本项目采用 **[MIT Non-Commercial License (MIT-NC)](./LICENSE)** 授权：个人学习、自用、修改与非商业分发完全免费；任何商业用途（售卖、商业产品集成或收费服务等）需事先获得作者书面授权。
