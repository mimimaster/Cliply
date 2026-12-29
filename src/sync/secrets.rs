use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[cfg(not(target_os = "windows"))]
use sha2::{Digest, Sha256};

/// Platform-backed credential/key store.
/// Never falls back silently to plaintext files when OS secure storage is unavailable.
pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<(), String>;
}

/// In-memory secret store for deterministic offline and mock-HTTP tests.
#[derive(Default)]
pub struct MemorySecretStore {
    entries: Mutex<HashMap<String, String>>,
}

impl SecretStore for MemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        let guard = self
            .entries
            .lock()
            .map_err(|_| "凭据内存锁异常".to_string())?;
        Ok(guard.get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| "凭据内存锁异常".to_string())?;
        guard.insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| "凭据内存锁异常".to_string())?;
        guard.remove(key);
        Ok(())
    }
}

pub struct PlatformSecretStore {
    #[cfg(not(target_os = "windows"))]
    service_name: String,
    #[cfg(target_os = "windows")]
    vault_dir: PathBuf,
}

impl PlatformSecretStore {
    pub fn for_data_dir(data_dir: &Path) -> Self {
        #[cfg(not(target_os = "windows"))]
        {
            let mut h = Sha256::new();
            h.update(data_dir.to_string_lossy().as_bytes());
            let digest = h.finalize();
            let mut suffix = String::with_capacity(12);
            for b in &digest[..6] {
                use std::fmt::Write as _;
                let _ = write!(&mut suffix, "{b:02x}");
            }
            Self {
                service_name: format!("app.cliply.sync.{suffix}"),
            }
        }
        #[cfg(target_os = "windows")]
        {
            Self {
                vault_dir: data_dir.join("sync").join("dpapi"),
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn validate_account_key(key: &str) -> Result<(), String> {
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err("凭据键名不合法".to_string());
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
impl SecretStore for PlatformSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        use base64::Engine as _;
        use std::process::{Command, Stdio};

        Self::validate_account_key(key)?;
        let out = Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                &self.service_name,
                "-a",
                key,
                "-w",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("无法访问 macOS 钥匙串: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.contains("could not be found") || out.status.code() == Some(44) {
                return Ok(None);
            }
            return Err("读取 macOS 钥匙串失败".to_string());
        }
        let encoded = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if encoded.is_empty() {
            return Ok(None);
        }
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map_err(|_| "解析钥匙串数据失败".to_string())?;
        String::from_utf8(raw)
            .map(Some)
            .map_err(|_| "钥匙串数据编码无效".to_string())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        use base64::Engine as _;
        use std::io::Write;
        use std::process::{Command, Stdio};

        Self::validate_account_key(key)?;
        // Feed the base64-encoded secret through stdin (`security -i`) so secrets never appear in `ps`.
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.as_bytes());
        let mut child = Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("无法启动 macOS 钥匙串工具: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let cmd = format!(
                "add-generic-password -U -s {} -a {} -w {}\n",
                self.service_name, key, encoded
            );
            stdin
                .write_all(cmd.as_bytes())
                .map_err(|e| format!("写入 macOS 钥匙串失败: {e}"))?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("等待 macOS 钥匙串返回失败: {e}"))?;
        if !out.status.success() {
            return Err("保存凭据到 macOS 钥匙串失败".to_string());
        }
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        use std::process::{Command, Stdio};

        Self::validate_account_key(key)?;
        let out = Command::new("/usr/bin/security")
            .args([
                "delete-generic-password",
                "-s",
                &self.service_name,
                "-a",
                key,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("无法访问 macOS 钥匙串: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.contains("could not be found") || out.status.code() == Some(44) {
                return Ok(());
            }
            return Err("删除 macOS 钥匙串条目失败".to_string());
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl SecretStore for PlatformSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        use std::process::{Command, Stdio};

        Self::validate_account_key(key)?;
        let out = Command::new("secret-tool")
            .args(["lookup", "service", &self.service_name, "account", key])
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|_| {
                "系统安全凭据存储不可用（需安装 libsecret / secret-tool 并运行密钥环服务）"
                    .to_string()
            })?;
        if !out.status.success() {
            if out.stdout.is_empty() && out.stderr.is_empty() {
                return Ok(None);
            }
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.trim().is_empty() {
                return Ok(None);
            }
            return Err(format!("读取 Linux 密钥环失败: {}", stderr.trim()));
        }
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        if s.is_empty() {
            Ok(None)
        } else {
            Ok(Some(s))
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        use std::io::Write;
        use std::process::{Command, Stdio};

        Self::validate_account_key(key)?;
        let label = format!("Cliply Sync ({key})");
        let mut child = Command::new("secret-tool")
            .args([
                "store",
                "--label",
                &label,
                "service",
                &self.service_name,
                "account",
                key,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| {
                "系统安全凭据存储不可用（需安装 libsecret / secret-tool 并运行密钥环服务）"
                    .to_string()
            })?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(value.as_bytes())
                .map_err(|e| format!("写入 Linux 密钥环失败: {e}"))?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("等待 Linux 密钥环返回失败: {e}"))?;
        if !out.status.success() {
            return Err("保存凭据到 Linux 密钥环失败，已拒绝明文落盘".to_string());
        }
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        use std::process::{Command, Stdio};

        Self::validate_account_key(key)?;
        let out = Command::new("secret-tool")
            .args(["clear", "service", &self.service_name, "account", key])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|_| "系统安全凭据存储不可用（无法删除 Linux 密钥环中的凭据）".to_string())?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !stderr.trim().is_empty() {
                return Err(format!("删除 Linux 密钥环凭据失败: {}", stderr.trim()));
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl SecretStore for PlatformSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        let path = self.vault_dir.join(format!("{key}.dpapi"));
        let encrypted = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("读取 Windows 凭据文件失败: {e}")),
        };
        let plain = dpapi_unprotect(&encrypted)?;
        String::from_utf8(plain)
            .map(Some)
            .map_err(|_| "Windows 凭据解码失败".to_string())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        std::fs::create_dir_all(&self.vault_dir)
            .map_err(|e| format!("创建 Windows 凭据目录失败: {e}"))?;
        let encrypted = dpapi_protect(value.as_bytes())?;
        let path = self.vault_dir.join(format!("{key}.dpapi"));
        let tmp = self.vault_dir.join(format!("{key}.dpapi.tmp"));
        std::fs::write(&tmp, &encrypted).map_err(|e| format!("写入 Windows 凭据失败: {e}"))?;
        let _ = std::fs::remove_file(&path);
        std::fs::rename(&tmp, &path).map_err(|e| format!("替换 Windows 凭据失败: {e}"))?;
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        let path = self.vault_dir.join(format!("{key}.dpapi"));
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("删除 Windows 凭据文件失败: {e}")),
        }
    }
}

#[cfg(target_os = "windows")]
fn dpapi_protect(data: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).map_err(|_| "凭据过长".to_string())?,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: core::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null_mut(),
            core::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err("Windows DPAPI 加密凭据失败".to_string());
    }
    let slice = unsafe { core::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let res = slice.to_vec();
    unsafe {
        LocalFree(out_blob.pbData as *mut core::ffi::c_void);
    }
    Ok(res)
}

#[cfg(target_os = "windows")]
fn dpapi_unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len()).map_err(|_| "凭据过长".to_string())?,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: core::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            core::ptr::null_mut(),
            core::ptr::null(),
            core::ptr::null_mut(),
            core::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pbData.is_null() {
        return Err("Windows DPAPI 解密凭据失败".to_string());
    }
    let slice = unsafe { core::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let res = slice.to_vec();
    unsafe {
        LocalFree(out_blob.pbData as *mut core::ffi::c_void);
    }
    Ok(res)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl SecretStore for PlatformSecretStore {
    fn get(&self, _key: &str) -> Result<Option<String>, String> {
        Err("当前平台不支持安全凭据存储".to_string())
    }
    fn set(&self, _key: &str, _value: &str) -> Result<(), String> {
        Err("当前平台不支持安全凭据存储".to_string())
    }
    fn delete(&self, _key: &str) -> Result<(), String> {
        Ok(())
    }
}

pub const SECRET_SYNC_KEY_GOOGLE: &str = "sync_passphrase_key_google_v1";
pub const SECRET_SYNC_KEY_ICLOUD: &str = "sync_passphrase_key_icloud_v1";
pub const SECRET_GOOGLE_TOKENS: &str = "google_oauth_tokens_v1";

#[allow(dead_code)]
fn _keep_pathbuf_used(_: PathBuf) {}
