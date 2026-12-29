# Cliply Privacy Policy / Cliply 隐私政策

Last updated: 2026-12-29

## Summary

Cliply is a local-first, open-source clipboard manager (`https://github.com/mimimaster/Cliply`).
Cliply operates **no developer backend servers**, collects **no telemetry or analytics**, and never sells or shares your data with third parties.

---

## 1. Local Storage (Default)

- By default (`Local Only`), all clipboard history (text, links, images, file references) and application settings are stored strictly on your local device.
- No network connections are made for clipboard data while cloud sync is disabled.
- Password managers and configured ignored apps/UTIs are excluded from local capture.

## 2. Optional Google Drive Sync

Cloud sync with Google Drive is **strictly opt-in** and disabled by default.

- **Scope requested**: Cliply requests **only** the non-sensitive `https://www.googleapis.com/auth/drive.appdata` scope.
- **What Cliply can access**: Only Cliply's own hidden application data folder inside **your personal Google Drive**. Cliply cannot view, read, modify, or delete any other files in your Google Drive.
- **What is synced**: Only the categories you explicitly enable in Settings → Data Sync (pinned text/links, bounded recent text/links up to 200 items / 128 KB each, and optionally recent images up to 50 items / 4 MB each).
- **Optional end-to-end encryption**: You may enable **Sync Password Protection** in Settings. When enabled, all synced segments (text and images) are encrypted locally using ChaCha20-Poly1305 AEAD with a key derived from your passphrase (PBKDF2-HMAC-SHA256) before leaving your device.
- **Credential storage**: OAuth tokens and optional sync encryption keys are stored in your operating system's native secret store (macOS Keychain, Windows DPAPI, or Linux Secret Service).
- **Revoking access & deleting data**: You can sign out of Google Drive or click **Clear Cloud Sync Data** directly in Cliply's Settings at any time, or revoke Cliply's access from your [Google Account Permissions](https://myaccount.google.com/permissions).
- **Limited Use disclosure**: Cliply's use of information received from Google APIs adheres to the [Google API Services User Data Policy](https://developers.google.com/terms/api-services-user-data-policy), including the Limited Use requirements.

## 3. Optional iCloud Sync (macOS)

- When enabled on macOS, Cliply stores immutable sync segments in a private `.CliplySync` folder inside your own iCloud Drive container, synchronized by macOS using your Apple ID.
- The same scope switches and optional local passphrase encryption apply.

## 4. Optional Software Update Checks

- When **Automatically check for updates** is enabled in Settings, Cliply sends a single unauthenticated `GET` request at most once every 24 hours to the public GitHub Releases API (`https://api.github.com/repos/mimimaster/Cliply/releases/latest`) solely to compare version numbers.
- No clipboard content, device identifier, or personal information is transmitted. You can disable automatic update checks at any time in Settings.

## 5. Contact

If you have questions about this Privacy Policy, please open an issue at <https://github.com/mimimaster/Cliply/issues> or email `yorickjue@gmail.com`.

---

## 中文摘要

Cliply 是一款本地优先的开源剪贴板管理工具，**不设开发者后台服务器，不收集遥测、统计或个人行为数据**：

1. **默认纯本地**：未开启云同步时，全部剪贴板记录仅存于本机。
2. **可选 Google Drive 同步**：仅申请非敏感权限 `drive.appdata`，只能访问你个人 Google Drive 内的 Cliply 专属隐藏目录，无法读取或修改你的其他网盘文件；支持可选本地「同步密码保护」（ChaCha20-Poly1305 AEAD 加密后再上传）；你可随时在设置中退出登录、清除云端同步数据或在 Google 账号权限页撤销授权。
3. **可选 macOS iCloud 同步**：使用你本机 Apple ID 托管的 iCloud 目录（`.CliplySync`），同样支持可选同步密码加密。
4. **可选更新检查**：开启后每 24 小时最多向 GitHub 公开 Releases 接口发送一次版本号查询请求，不上传任何用户数据，可在设置中随时关闭。
5. **联系方式**：`yorickjue@gmail.com` 或 GitHub Issues（`https://github.com/mimimaster/Cliply/issues`）。
