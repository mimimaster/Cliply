# Cliply 表情包右键收集器（Chromium 浏览器扩展）

纯本地、零联网上报的 Manifest V3 浏览器扩展，用于在网页上右键一键收藏图片、GIF 及短视频动图到 macOS 本机 Cliply 表情包库。

> 扩展通过 Chrome Native Messaging（`app.cliply.sticker_host`）直接调用本机 `/Applications/Cliply.app/Contents/MacOS/cliply --native-messaging`，**不经过任何第三方服务器**，也不进入云同步。

## 功能特性

- **网页右键收藏**：在任意网页右键图片（`<img>`、CSS `background-image`、`data:`、`blob:`）或视频动图（`<video>`）时，点击「添加到 Cliply 表情包」即可入库。
- **绕过遮罩层与右键劫持**：针对 X/Twitter、Reddit、Discord、Tenor、Giphy、微博、小红书、Telegram Web、Bluesky、Threads、Instagram 等用透明覆盖层包裹媒体的站点，自动穿透命中底层 `<video>` / `<img>`；在 X/Twitter 上捕获阶段优先放行原生右键菜单。
- **MP4 / 短视频自动转真 GIF**：捕获到 MP4 等动图视频后，交由本机 Cliply 原生转码为 GIF（首选上限 `480px / 12fps / 12s`，超出 20 MB 时自动降级至 `320px / 10fps / 10s`）。
- **防盗链兼容与反馈**：直连下载失败时自动回退至页面上下文 `fetch`，支持页内 Toast 与系统通知反馈；自动跳过重复图片。
- **单文件上限**：`20 MB`（扩展侧与本地存储层一致校验）。

## 安装与配置（macOS）

1. **安装 Cliply 到 `/Applications/Cliply.app`**（需包含表情包功能的构建版本）。
2. **注册 Native Messaging Host 与 Finder 快速操作**：
   ```bash
   ./personal/install-local.sh
   ```
   该脚本会：
   - 生成 `~/.cliply-personal/cliply-native-host.sh`；
   - 自动检测并写入 Chrome、Edge、Brave、Vivaldi、Chromium、Arc 的 `NativeMessagingHosts/app.cliply.sticker_host.json`（绑定固定扩展 ID `afcdeiccbaohbopigjeabhbbljjnpmjo`）；
   - 安装 macOS Finder 右键快速操作「添加到 Cliply 表情包」（调用 `cliply --add-sticker "$@"`）。
3. **加载浏览器扩展**：
   - 打开 `chrome://extensions`（Edge/Brave/Arc 为对应扩展页）；
   - 开启右上角「开发者模式」；
   - 点击「加载已解压的扩展程序」，选择本仓库的 `personal/chrome-extension` 目录；
   - 若此前已打开网页，**刷新该标签页**后再右键即可生效。

## 与 Cliply 联动快捷键

| 操作 | 快捷键 |
| :--- | :--- |
| 打开 / 关闭表情包快选面板 | `Command + Shift + E` |
| 秒收当前剪贴板图片/GIF 为表情 | 在「设置 → 快捷键与行为」自定义（默认未绑定，避免冲突系统另存为） |
| 在历史快选面板将选中图片存入表情包 | `Command + E` |
| 打开管理面板 → 表情包管理 | `Command + Option + V`，然后 `Command + 2` |

## 已知限制

- 仅支持 macOS 本地使用（Windows / Linux 暂未提供原生表情包粘贴与视频转 GIF 桥接）。
- 使用 MSE 分段流媒体（`blob:`）的视频无法直接抓取；普通 X/Twitter GIF（MP4 循环）和图片可直接右键保存。
- 请勿修改 `manifest.json` 中的 `key` 字段，否则扩展 ID 会变化，需同步更新 `personal/install-local.sh` 中的 `EXT_ID` 并重新运行脚本。
