use std::fs;
#[cfg(unix)]
use std::fs::File;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::thread::{self, JoinHandle};
#[cfg(unix)]
use std::time::Duration;

use cpui::Waker;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceCommand {
    OpenPicker,
    OpenManager,
    OpenSettings,
    OpenStickers,
    ReloadStickers,
}

impl InstanceCommand {
    #[cfg(unix)]
    fn as_wire(self) -> &'static str {
        match self {
            Self::OpenPicker => "picker\n",
            Self::OpenManager => "manager\n",
            Self::OpenSettings => "settings\n",
            Self::OpenStickers => "stickers\n",
            Self::ReloadStickers => "reload_stickers\n",
        }
    }

    #[cfg(unix)]
    fn parse_wire(raw: &str) -> Option<Self> {
        match raw.trim() {
            "picker" => Some(Self::OpenPicker),
            "manager" => Some(Self::OpenManager),
            "settings" => Some(Self::OpenSettings),
            "stickers" => Some(Self::OpenStickers),
            "reload_stickers" => Some(Self::ReloadStickers),
            _ => None,
        }
    }
}

pub enum AcquireOutcome {
    Primary(SingleInstanceGuard),
    ForwardedToExisting,
    AlreadyRunning,
}

pub struct SingleInstanceGuard {
    #[cfg(unix)]
    _lock_file: File,
    #[cfg(unix)]
    socket_path: PathBuf,
    #[cfg(unix)]
    listener: Option<std::os::unix::net::UnixListener>,
    #[cfg(unix)]
    stop: Arc<AtomicBool>,
    #[cfg(unix)]
    worker: Option<JoinHandle<()>>,
    #[cfg(windows)]
    mutex_handle: *mut core::ffi::c_void,
}

#[cfg(windows)]
unsafe impl Send for SingleInstanceGuard {}

impl SingleInstanceGuard {
    /// Starts the background IPC listener thread once the UI event loop `Waker` is ready.
    /// Until this is called, incoming connections queue cleanly in the kernel socket backlog.
    pub fn start_listener<F>(&mut self, on_command: F, waker: Waker)
    where
        F: Fn(InstanceCommand) + Send + 'static,
    {
        #[cfg(unix)]
        {
            let Some(listener) = self.listener.take() else {
                return;
            };
            let stop = Arc::clone(&self.stop);
            if let Ok(handle) = thread::Builder::new()
                .name("cliply-ipc".to_string())
                .stack_size(128 * 1024)
                .spawn(move || {
                    use std::io::{Read, Write};
                    while !stop.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                if stop.load(Ordering::Acquire) {
                                    break;
                                }
                                let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                                let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
                                let mut buf = [0u8; 64];
                                if let Ok(n) = stream.read(&mut buf) {
                                    if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                                        if let Some(cmd) = InstanceCommand::parse_wire(text) {
                                            let _ = stream.write_all(b"ok\n");
                                            on_command(cmd);
                                            waker.wake();
                                        }
                                    }
                                }
                            }
                            Err(_) => {
                                if stop.load(Ordering::Acquire) {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(25));
                            }
                        }
                    }
                })
            {
                self.worker = Some(handle);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (on_command, waker);
        }
    }

    pub fn attach_channel(&mut self, tx: Sender<InstanceCommand>, waker: Waker) {
        self.start_listener(
            move |cmd| {
                let _ = tx.send(cmd);
            },
            waker,
        );
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            self.stop.store(true, Ordering::Release);
            // Wake any thread blocked inside `UnixListener::accept`.
            let _ = std::os::unix::net::UnixStream::connect(&self.socket_path);
            if let Some(handle) = self.worker.take() {
                let _ = handle.join();
            }
            let _ = self.listener.take();
            let _ = fs::remove_file(&self.socket_path);
        }
        #[cfg(windows)]
        {
            if !self.mutex_handle.is_null() {
                unsafe {
                    windows_sys::Win32::Foundation::CloseHandle(self.mutex_handle);
                }
                self.mutex_handle = core::ptr::null_mut();
            }
        }
    }
}

fn data_dir_fingerprint(data_dir: &Path) -> String {
    let canonical = fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[cfg(unix)]
fn unix_socket_path(data_dir: &Path) -> PathBuf {
    let uid = unsafe { libc::geteuid() };
    let fp = data_dir_fingerprint(data_dir);
    let file_name = format!("cliply-{uid}-{fp}.sock");

    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        let rt = PathBuf::from(runtime_dir);
        if rt.is_dir() {
            let candidate = rt.join(&file_name);
            if candidate.as_os_str().len() < 96 {
                return candidate;
            }
        }
    }
    std::env::temp_dir().join(file_name)
}

#[cfg(unix)]
fn forward_unix_command(socket_path: &Path, command: InstanceCommand) -> bool {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    for _ in 0..15 {
        if let Ok(mut stream) = UnixStream::connect(socket_path) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            if stream.write_all(command.as_wire().as_bytes()).is_ok() {
                let mut reply = [0u8; 16];
                if let Ok(n) = stream.read(&mut reply) {
                    if reply[..n].starts_with(b"ok") {
                        return true;
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
    false
}

/// Sends a one-shot IPC command to an already-running Cliply instance for `data_dir`,
/// without waiting or acquiring the single-instance lock.
pub fn try_notify_running_instance(data_dir: &Path, command: InstanceCommand) -> bool {
    #[cfg(unix)]
    {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;

        let socket_path = unix_socket_path(data_dir);
        if let Ok(mut stream) = UnixStream::connect(&socket_path) {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
            if stream.write_all(command.as_wire().as_bytes()).is_ok() {
                let mut reply = [0u8; 16];
                if let Ok(n) = stream.read(&mut reply) {
                    return reply[..n].starts_with(b"ok");
                }
            }
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = (data_dir, command);
        false
    }
}

/// Acquires the per-`data_dir` single-instance lock BEFORE opening SQLite or starting any poller.
/// If another instance already owns this `data_dir`, forwards `command` (if any) over local IPC
/// and instructs the caller to exit cleanly without touching the database.
pub fn acquire_single_instance(
    data_dir: &Path,
    command: Option<InstanceCommand>,
) -> Result<AcquireOutcome, String> {
    #[cfg(unix)]
    {
        use std::fs::OpenOptions;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use std::os::unix::io::AsRawFd;
        use std::os::unix::net::UnixListener;

        fs::create_dir_all(data_dir)
            .map_err(|e| format!("创建数据目录 {} 失败: {e}", data_dir.display()))?;
        let _ = fs::set_permissions(data_dir, fs::Permissions::from_mode(0o700));

        let lock_path = data_dir.join("cliply.lock");
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| format!("打开单实例锁文件 {} 失败: {e}", lock_path.display()))?;
        let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));

        let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        let flock_err = if rc != 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        let socket_path = unix_socket_path(data_dir);
        if let Some(err) = flock_err {
            if err.kind() == std::io::ErrorKind::WouldBlock
                || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                let cmd = command.unwrap_or(InstanceCommand::OpenPicker);
                if forward_unix_command(&socket_path, cmd) {
                    return Ok(AcquireOutcome::ForwardedToExisting);
                }
                return Ok(AcquireOutcome::AlreadyRunning);
            }
            return Err(format!("获取单实例文件锁失败: {err}"));
        }

        // We hold the exclusive lock for this data_dir: any leftover socket file is stale.
        let _ = fs::remove_file(&socket_path);
        let listener = match UnixListener::bind(&socket_path) {
            Ok(l) => {
                let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600));
                Some(l)
            }
            Err(err) => {
                eprintln!(
                    "[cliply] warning: failed to bind single-instance socket {}: {err}",
                    socket_path.display()
                );
                None
            }
        };

        Ok(AcquireOutcome::Primary(SingleInstanceGuard {
            _lock_file: lock_file,
            socket_path,
            listener,
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
        }))
    }

    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;

        let _ = command;
        let _ = fs::create_dir_all(data_dir);
        let fp = data_dir_fingerprint(data_dir);
        let name = format!("Local\\CliplyInstance-{fp}");
        let wide: Vec<u16> = OsStr::new(&name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe { CreateMutexW(core::ptr::null(), 1, wide.as_ptr()) };
        if handle.is_null() {
            return Err("创建单实例互斥体失败".to_string());
        }
        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(handle);
            }
            return Ok(AcquireOutcome::AlreadyRunning);
        }
        Ok(AcquireOutcome::Primary(SingleInstanceGuard {
            mutex_handle: handle,
        }))
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (data_dir, command);
        Ok(AcquireOutcome::Primary(SingleInstanceGuard {}))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn single_instance_lock_forwards_commands_and_releases_on_drop() {
        let dir = std::env::temp_dir().join(format!(
            "cliply-instance-test-{}-{}",
            std::process::id(),
            crate::contracts::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();

        let mut primary = match acquire_single_instance(&dir, None).unwrap() {
            AcquireOutcome::Primary(g) => g,
            _ => panic!("expected primary lock"),
        };

        let (tx, rx) = mpsc::channel();
        // Start listener directly without requiring a GUI event loop waker.
        let listener = primary.listener.take().unwrap();
        let stop = Arc::clone(&primary.stop);
        primary.worker = Some(
            thread::Builder::new()
                .name("cliply-ipc-test".to_string())
                .spawn(move || {
                    use std::io::{Read, Write};
                    while !stop.load(Ordering::Acquire) {
                        if let Ok((mut s, _)) = listener.accept() {
                            if stop.load(Ordering::Acquire) {
                                break;
                            }
                            let mut buf = [0u8; 64];
                            if let Ok(n) = s.read(&mut buf) {
                                if let Ok(txt) = std::str::from_utf8(&buf[..n]) {
                                    if let Some(cmd) = InstanceCommand::parse_wire(txt) {
                                        let _ = s.write_all(b"ok\n");
                                        let _ = tx.send(cmd);
                                    }
                                }
                            }
                        }
                    }
                })
                .unwrap(),
        );

        let second = acquire_single_instance(&dir, Some(InstanceCommand::OpenSettings)).unwrap();
        assert!(matches!(second, AcquireOutcome::ForwardedToExisting));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            InstanceCommand::OpenSettings
        );

        let third = acquire_single_instance(&dir, Some(InstanceCommand::OpenPicker)).unwrap();
        assert!(matches!(third, AcquireOutcome::ForwardedToExisting));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            InstanceCommand::OpenPicker
        );

        drop(primary);

        let reacquired = acquire_single_instance(&dir, None).unwrap();
        assert!(matches!(reacquired, AcquireOutcome::Primary(_)));
        drop(reacquired);
        let _ = fs::remove_dir_all(&dir);
    }
}
