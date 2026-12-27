//! Windows Single-Instance Guard, CLI Audio Argument Parser, and Localhost IPC Rendezvous.
//!
//! Ensures double-clicking an audio file (`.flac`, `.cue`, `.iso`, `.dsf`, etc.) or re-launching
//! HiResDesk forwards the request to the already-running primary instance BEFORE the secondary
//! process opens SQLite or initializes `libmpv-2.dll`.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};

/// Win32 session-scoped named mutex preventing duplicate HiResDesk instances.
pub const SINGLE_INSTANCE_MUTEX_NAME: &str = "Local\\HiResDesk_SingleInstance_Mutex_v1";

/// Supported audio / cue / SACD ISO file extensions accepted from OS file associations & CLI args.
pub const SUPPORTED_CLI_AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "wav", "dsf", "dff", "ape", "aiff", "aif", "wv", "m4a", "alac", "mp3", "ogg", "opus",
    "cue", "iso",
];

const IPC_CONNECT_TIMEOUT: Duration = Duration::from_millis(800);
const IPC_READ_TIMEOUT: Duration = Duration::from_millis(500);
const IPC_MAX_LINE_BYTES: u64 = 64 * 1024;

/// Rendezvous metadata written by the primary instance to `%LOCALAPPDATA%\HiResDesk\instance_ipc.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstanceIpcInfo {
    pub pid: u32,
    pub port: u16,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InstanceActivatePayload {
    token: String,
    paths: Vec<String>,
}

/// Outcome of single-instance startup acquisition before Tauri / SQLite / libmpv initialization.
pub enum SingleInstanceOutcome {
    Primary(SingleInstanceGuard),
    ForwardedToExisting,
}

/// Returns `%LOCALAPPDATA%\HiResDesk\instance_ipc.json`.
pub fn default_ipc_file_path() -> PathBuf {
    Database::default_data_dir().join("instance_ipc.json")
}

/// Returns `true` if `path` has a supported audio / CUE / SACD ISO extension (case-insensitive).
pub fn is_supported_cli_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            SUPPORTED_CLI_AUDIO_EXTENSIONS
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
        .unwrap_or(false)
}

fn normalize_dedup_path_key(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = canonical.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let unified = stripped.replace('\\', "/");
    if cfg!(target_os = "windows") {
        unified.to_ascii_lowercase()
    } else {
        unified
    }
}

/// Parse CLI arguments into existing, supported, deduplicated audio / `.cue` / `.iso` file paths.
///
/// - Ignores empty arguments and option flags starting with `-` (e.g. `--minimized`, `-v`).
/// - Resolves relative paths against `cwd`.
/// - Retains only existing files with extensions in [`SUPPORTED_CLI_AUDIO_EXTENSIONS`].
/// - Deduplicates while preserving original order.
pub fn parse_cli_audio_args<I>(args: I, cwd: &Path) -> Vec<PathBuf>
where
    I: IntoIterator<Item = OsString>,
{
    let mut results = Vec::new();
    let mut seen = HashSet::new();

    for raw in args {
        let lossy = raw.to_string_lossy();
        let trimmed = lossy.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }

        let candidate = PathBuf::from(&raw);
        let resolved = if candidate.is_relative() {
            cwd.join(&candidate)
        } else {
            candidate
        };

        if !resolved.is_file() || !is_supported_cli_audio_path(&resolved) {
            continue;
        }

        let key = normalize_dedup_path_key(&resolved);
        if seen.insert(key) {
            results.push(resolved);
        }
    }

    results
}

/// RAII handle for the running localhost single-instance IPC listener thread and rendezvous file.
pub struct IpcListenerGuard {
    ipc_path: PathBuf,
    port: u16,
    token: String,
    stop_flag: Arc<AtomicBool>,
}

impl IpcListenerGuard {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn ipc_path(&self) -> &Path {
        &self.ipc_path
    }
}

impl Drop for IpcListenerGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        // Unblock the listener thread's `accept()` cleanly on shutdown.
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port);
        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(50));

        // Remove the rendezvous file only if it still points to this listener instance.
        if let Ok(raw) = fs::read_to_string(&self.ipc_path) {
            if let Ok(info) = serde_json::from_str::<InstanceIpcInfo>(&raw) {
                if info.port == self.port && info.token == self.token {
                    let _ = fs::remove_file(&self.ipc_path);
                }
            }
        }
    }
}

/// RAII guard owning the Win32 named single-instance mutex handle and primary IPC listener.
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: Option<windows::Win32::Foundation::HANDLE>,
    ipc_listener: Option<IpcListenerGuard>,
}

// SAFETY: The named mutex is acquired with `bInitialOwner = FALSE` so it only keeps the kernel
// mutex object alive until `CloseHandle` on process exit; it holds no thread-affine ownership.
unsafe impl Send for SingleInstanceGuard {}
unsafe impl Sync for SingleInstanceGuard {}

impl SingleInstanceGuard {
    fn empty() -> Self {
        Self {
            #[cfg(windows)]
            handle: None,
            ipc_listener: None,
        }
    }

    #[cfg(windows)]
    fn from_handle(handle: windows::Win32::Foundation::HANDLE) -> Self {
        Self {
            handle: Some(handle),
            ipc_listener: None,
        }
    }

    /// Start the localhost IPC listener using `%LOCALAPPDATA%\HiResDesk\instance_ipc.json`.
    pub fn start_ipc_listener<F>(&mut self, on_activate: F) -> AppResult<()>
    where
        F: Fn(Vec<PathBuf>) + Send + Sync + 'static,
    {
        self.start_ipc_listener_at(default_ipc_file_path(), on_activate)
    }

    /// Start the localhost IPC listener writing rendezvous info to `ipc_path`.
    pub fn start_ipc_listener_at<F>(&mut self, ipc_path: PathBuf, on_activate: F) -> AppResult<()>
    where
        F: Fn(Vec<PathBuf>) + Send + Sync + 'static,
    {
        let guard = start_ipc_listener(&ipc_path, on_activate)?;
        self.ipc_listener = Some(guard);
        Ok(())
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.ipc_listener = None;
        #[cfg(windows)]
        {
            if let Some(handle) = self.handle.take() {
                // SAFETY: `handle` was returned by `CreateMutexW` and has not been closed yet.
                unsafe {
                    let _ = windows::Win32::Foundation::CloseHandle(handle);
                }
            }
        }
    }
}

fn write_ipc_info_atomic(ipc_path: &Path, info: &InstanceIpcInfo) -> AppResult<()> {
    if let Some(parent) = ipc_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(info)?;
    let tmp_path = ipc_path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp_path, json.as_bytes())?;
    if fs::rename(&tmp_path, ipc_path).is_err() {
        // On Windows `rename` fails if the destination already exists; write cleanly and remove tmp.
        fs::write(ipc_path, json.as_bytes())?;
        let _ = fs::remove_file(&tmp_path);
    }
    Ok(())
}

/// Bind `127.0.0.1:0`, persist `instance_ipc.json` (`pid`, `port`, `token`), and spawn the
/// `hiresdesk-single-instance` daemon thread that validates `token` before invoking `on_activate`.
pub fn start_ipc_listener<F>(ipc_path: &Path, on_activate: F) -> AppResult<IpcListenerGuard>
where
    F: Fn(Vec<PathBuf>) + Send + Sync + 'static,
{
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|e| AppError::Io(format!("绑定单实例本地 IPC 端口失败: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AppError::Io(format!("获取单实例 IPC 端口失败: {e}")))?
        .port();
    let token = Uuid::new_v4().simple().to_string();

    let info = InstanceIpcInfo {
        pid: std::process::id(),
        port,
        token: token.clone(),
    };
    write_ipc_info_atomic(ipc_path, &info)?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop_flag);
    let expected_token = token.clone();
    let callback = Arc::new(on_activate);

    thread::Builder::new()
        .name("hiresdesk-single-instance".to_string())
        .spawn(move || {
            for stream_res in listener.incoming() {
                if thread_stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream_res else {
                    continue;
                };
                handle_ipc_connection(stream, &expected_token, &callback);
            }
        })
        .map_err(|e| AppError::Internal(format!("启动单实例 IPC 线程失败: {e}")))?;

    Ok(IpcListenerGuard {
        ipc_path: ipc_path.to_path_buf(),
        port,
        token,
        stop_flag,
    })
}

fn handle_ipc_connection<F>(mut stream: TcpStream, expected_token: &str, callback: &Arc<F>)
where
    F: Fn(Vec<PathBuf>) + Send + Sync + 'static,
{
    let _ = stream.set_read_timeout(Some(IPC_CONNECT_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_READ_TIMEOUT));

    let mut line = String::new();
    {
        let mut reader = BufReader::new((&mut stream).take(IPC_MAX_LINE_BYTES));
        if reader.read_line(&mut line).is_err() {
            return;
        }
    }

    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }

    let Ok(payload) = serde_json::from_str::<InstanceActivatePayload>(trimmed) else {
        let _ = stream.write_all(b"ERR\n");
        let _ = stream.flush();
        return;
    };

    if payload.token != expected_token {
        let _ = stream.write_all(b"ERR\n");
        let _ = stream.flush();
        return;
    }

    let _ = stream.write_all(b"OK\n");
    let _ = stream.flush();

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let os_args: Vec<OsString> = payload.paths.into_iter().map(OsString::from).collect();
    let valid_paths = parse_cli_audio_args(os_args, &cwd);

    let cb = Arc::clone(callback);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        cb(valid_paths);
    }));
    if outcome.is_err() {
        tracing::error!("Panic inside single-instance activation callback");
    }
}

/// Attempt a single IPC forward to the rendezvous file at `ipc_path` (`800ms` connect, `500ms` ack).
pub fn try_forward_to_ipc_file(ipc_path: &Path, paths: &[PathBuf]) -> bool {
    let Ok(raw) = fs::read_to_string(ipc_path) else {
        return false;
    };
    let Ok(info) = serde_json::from_str::<InstanceIpcInfo>(&raw) else {
        return false;
    };
    if info.port == 0 || info.token.trim().is_empty() {
        return false;
    }

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), info.port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, IPC_CONNECT_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(IPC_CONNECT_TIMEOUT));
    let _ = stream.set_read_timeout(Some(IPC_READ_TIMEOUT));

    let payload = InstanceActivatePayload {
        token: info.token,
        paths: paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    };
    let Ok(mut line) = serde_json::to_string(&payload) else {
        return false;
    };
    line.push('\n');

    if stream.write_all(line.as_bytes()).is_err() || stream.flush().is_err() {
        return false;
    }

    let mut ack = String::new();
    let mut reader = BufReader::new(stream.take(128));
    if reader.read_line(&mut ack).is_err() {
        return false;
    }

    ack.trim() == "OK"
}

/// Forward activation and optional CLI audio paths to an existing primary instance using
/// `%LOCALAPPDATA%\HiResDesk\instance_ipc.json`, retrying briefly if the primary is still booting.
pub fn try_forward_to_existing_instance(paths: &[PathBuf]) -> bool {
    let ipc_path = default_ipc_file_path();
    for attempt in 0..4 {
        if try_forward_to_ipc_file(&ipc_path, paths) {
            return true;
        }
        if attempt < 3 {
            thread::sleep(Duration::from_millis(120));
        }
    }
    false
}

/// Acquire the Win32 named mutex `Local\HiResDesk_SingleInstance_Mutex_v1` or forward to the
/// already-running primary instance BEFORE Tauri, SQLite, or `libmpv` initialize.
pub fn acquire_or_forward(cli_paths: &[PathBuf]) -> SingleInstanceOutcome {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};

        #[link(name = "kernel32")]
        extern "system" {
            fn CreateMutexW(
                lp_mutex_attributes: *const c_void,
                b_initial_owner: i32,
                lp_name: *const u16,
            ) -> *mut c_void;
        }

        let wide_name: Vec<u16> = SINGLE_INSTANCE_MUTEX_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        // SAFETY: `wide_name` is a valid NUL-terminated UTF-16 string and NULL security
        // attributes use the default desktop DACL.
        let raw_handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide_name.as_ptr()) };
        let last_err = unsafe { GetLastError() };
        let handle = HANDLE(raw_handle);

        if handle.is_invalid() {
            tracing::warn!(
                "CreateMutexW('{}') failed ({:?}); continuing as primary instance",
                SINGLE_INSTANCE_MUTEX_NAME,
                last_err
            );
            return SingleInstanceOutcome::Primary(SingleInstanceGuard::empty());
        }

        if last_err == ERROR_ALREADY_EXISTS {
            // Release our duplicate handle immediately before forwarding and exiting.
            unsafe {
                let _ = CloseHandle(handle);
            }
            let forwarded = try_forward_to_existing_instance(cli_paths);
            if !forwarded {
                tracing::warn!(
                    "Existing HiResDesk mutex detected but IPC rendezvous did not respond; exiting secondary instance cleanly"
                );
            }
            return SingleInstanceOutcome::ForwardedToExisting;
        }

        SingleInstanceOutcome::Primary(SingleInstanceGuard::from_handle(handle))
    }

    #[cfg(not(windows))]
    {
        let _ = cli_paths;
        SingleInstanceOutcome::Primary(SingleInstanceGuard::empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn parse_cli_audio_args_filters_flags_unsupported_resolves_relative_and_deduplicates() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let flac = dir.path().join("01 Track.flac");
        let cue = dir.path().join("Album.cue");
        let iso = dir.path().join("SACD.ISO");
        let dsf = dir.path().join("Master.dsf");
        let txt = dir.path().join("readme.txt");
        let img = dir.path().join("cover.jpg");

        fs::write(&flac, b"fLaC").expect("write flac");
        fs::write(&cue, b"TITLE \"Test\"").expect("write cue");
        fs::write(&iso, b"SACDMTOC").expect("write iso");
        fs::write(&dsf, b"DSD ").expect("write dsf");
        fs::write(&txt, b"notes").expect("write txt");
        fs::write(&img, b"jpeg").expect("write jpg");

        let args: Vec<OsString> = vec![
            OsString::from("--minimized"),
            OsString::from("-v"),
            OsString::from("   "),
            OsString::from("readme.txt"),
            OsString::from("cover.jpg"),
            OsString::from("missing.flac"),
            OsString::from("01 Track.flac"),
            flac.as_os_str().to_os_string(), // duplicate of relative flac
            OsString::from("Album.cue"),
            OsString::from("SACD.ISO"),
            OsString::from("./Master.dsf"),
        ];

        let parsed = parse_cli_audio_args(args, dir.path());
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed[0], flac);
        assert_eq!(parsed[1], cue);
        assert_eq!(parsed[2], iso);
        assert_eq!(
            fs::canonicalize(&parsed[3]).expect("canon dsf"),
            fs::canonicalize(&dsf).expect("canon expected dsf")
        );
    }

    #[test]
    fn ipc_listener_verifies_token_and_roundtrips_audio_paths() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let ipc_path = dir.path().join("instance_ipc.json");
        let flac = dir.path().join("symphony.flac");
        let cue = dir.path().join("concert.cue");
        fs::write(&flac, b"fLaC").expect("write flac");
        fs::write(&cue, b"FILE \"concert.flac\" WAVE").expect("write cue");

        let (tx, rx) = mpsc::channel::<Vec<PathBuf>>();
        let guard = start_ipc_listener(&ipc_path, move |paths| {
            let _ = tx.send(paths);
        })
        .expect("start ephemeral ipc listener");

        // Verify rendezvous JSON file content
        let raw = fs::read_to_string(&ipc_path).expect("read instance_ipc.json");
        let info: InstanceIpcInfo = serde_json::from_str(&raw).expect("parse instance_ipc.json");
        assert_eq!(info.pid, std::process::id());
        assert_eq!(info.port, guard.port());
        assert_eq!(info.token, guard.token());
        assert!(info.port > 0);
        assert!(!info.token.is_empty());

        // 1. Invalid token must be rejected with ERR and MUST NOT invoke callback
        {
            let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), info.port);
            let mut stream =
                TcpStream::connect_timeout(&addr, Duration::from_secs(1)).expect("connect");
            let bad_payload = serde_json::json!({
                "token": "wrong-token-123",
                "paths": [flac.to_string_lossy()],
            });
            writeln!(stream, "{bad_payload}").expect("write bad payload");
            stream.flush().expect("flush");

            let mut resp = String::new();
            let mut reader = BufReader::new(stream);
            reader.read_line(&mut resp).expect("read err ack");
            assert_eq!(resp.trim(), "ERR");
        }
        assert!(
            rx.recv_timeout(Duration::from_millis(120)).is_err(),
            "invalid token must not invoke activation callback"
        );

        // 2. Valid token with audio paths succeeds with OK and delivers parsed paths
        let forwarded = try_forward_to_ipc_file(&ipc_path, &[flac.clone(), cue.clone()]);
        assert!(forwarded);
        let received = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("receive forwarded paths");
        assert_eq!(received, vec![flac, cue]);

        // 3. Valid token with empty path list (focus-only wake) succeeds with OK
        let focus_wake = try_forward_to_ipc_file(&ipc_path, &[]);
        assert!(focus_wake);
        let empty_received = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("receive empty wake");
        assert!(empty_received.is_empty());

        drop(guard);
        assert!(
            !ipc_path.exists(),
            "dropping primary listener removes its own rendezvous file"
        );
    }
}
