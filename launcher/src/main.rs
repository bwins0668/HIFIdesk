#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const FOOTER_MAGIC: &[u8; 8] = b"HRDSKPK1";
const FOOTER_SIZE: usize = 8 + 8 + 32 + 16; // magic(8) + payload_len(8) + sha256(32) + version(16, zero-padded UTF-8)

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buffer: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);

        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buffer[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buffer[self.buf_len..64].copy_from_slice(&data[..need]);
            let block = self.buffer;
            self.compress(&block);
            self.buf_len = 0;
            data = &data[need..];
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }

        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buffer[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            for b in &mut self.buffer[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buffer;
            self.compress(&block);
            self.buf_len = 0;
        }

        for b in &mut self.buffer[self.buf_len..56] {
            *b = 0;
        }
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut out = String::with_capacity(64);
        for word in &self.state {
            for b in word.to_be_bytes() {
                out.push_str(&format!("{b:02x}"));
            }
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

fn sanitize_version_component(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(['.', '_']).to_string();
    if trimmed.is_empty() {
        "1.0.0".to_string()
    } else {
        trimmed
    }
}

fn parse_footer_bytes(total_len: u64, buf: &[u8; FOOTER_SIZE]) -> Result<(u64, PayloadFooter), String> {
    if &buf[0..8] != FOOTER_MAGIC {
        return Err(
            "未检测到嵌入式运行包（请使用 build-portable-exe.ps1 打包生成 HiResDesk-Portable.exe）"
                .to_string(),
        );
    }

    let payload_len = u64::from_le_bytes([
        buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
    ]);
    if payload_len == 0 {
        return Err("便携版数据包长度异常（长度为 0）".to_string());
    }

    let sha_bytes = &buf[16..48];
    let sha256_hex: String = sha_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let ver_slice = &buf[48..64];
    let ver_end = ver_slice.iter().position(|&b| b == 0).unwrap_or(16);
    let raw_version = String::from_utf8_lossy(&ver_slice[..ver_end]);
    let version = sanitize_version_component(&raw_version);

    let payload_offset = total_len
        .checked_sub(FOOTER_SIZE as u64)
        .and_then(|v| v.checked_sub(payload_len))
        .filter(|&off| off >= 2)
        .ok_or_else(|| "便携版数据包长度异常".to_string())?;

    Ok((
        payload_offset,
        PayloadFooter {
            payload_len,
            sha256_hex,
            version,
        },
    ))
}

struct PayloadFooter {
    payload_len: u64,
    sha256_hex: String,
    version: String,
}

fn read_footer(file: &mut File) -> Result<(u64, PayloadFooter), String> {
    let total_len = file
        .metadata()
        .map_err(|e| format!("无法读取程序元数据: {e}"))?
        .len();
    if total_len < FOOTER_SIZE as u64 {
        return Err("便携版数据包不完整（未找到尾部索引）".to_string());
    }

    file.seek(SeekFrom::End(-(FOOTER_SIZE as i64)))
        .map_err(|e| format!("定位数据包尾部失败: {e}"))?;
    let mut buf = [0u8; FOOTER_SIZE];
    file.read_exact(&mut buf)
        .map_err(|e| format!("读取数据包尾部失败: {e}"))?;

    parse_footer_bytes(total_len, &buf)
}

struct SubReader {
    file: File,
    start: u64,
    len: u64,
    pos: u64,
}

impl SubReader {
    fn new(mut file: File, start: u64, len: u64) -> io::Result<Self> {
        file.seek(SeekFrom::Start(start))?;
        Ok(Self {
            file,
            start,
            len,
            pos: 0,
        })
    }
}

impl Read for SubReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let remaining = (self.len - self.pos) as usize;
        let to_read = buf.len().min(remaining);
        let n = self.file.read(&mut buf[..to_read])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SubReader {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let new_pos: i128 = match style {
            SeekFrom::Start(off) => off as i128,
            SeekFrom::End(off) => (self.len as i128) + (off as i128),
            SeekFrom::Current(off) => (self.pos as i128) + (off as i128),
        };
        if new_pos < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start of embedded payload",
            ));
        }
        let clamped = new_pos as u64;
        self.file.seek(SeekFrom::Start(self.start + clamped))?;
        self.pos = clamped;
        Ok(self.pos)
    }
}

fn runtime_root_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("HiResDesk").join("runtime")
}

fn runtime_dir_for(version: &str, sha256_hex: &str) -> PathBuf {
    let short_hash = &sha256_hex[..sha256_hex.len().min(12)];
    runtime_root_dir().join(format!("{version}-{short_hash}"))
}

fn runtime_is_ready(runtime_dir: &Path, expected_hash: &str) -> bool {
    let marker = runtime_dir.join(".bundle-sha256");
    let current = match fs::read_to_string(&marker) {
        Ok(s) => s.trim().to_string(),
        Err(_) => return false,
    };
    if current != expected_hash {
        return false;
    }

    let required = [
        runtime_dir.join("hires-desk.exe"),
        runtime_dir.join("resources").join("7z.exe"),
        runtime_dir.join("resources").join("7z.dll"),
        runtime_dir.join("resources").join("libmpv-2.dll"),
    ];
    required.iter().all(|p| p.is_file())
}

fn clear_readonly_if_needed(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn verify_payload_sha256(
    exe_path: &Path,
    payload_offset: u64,
    footer: &PayloadFooter,
) -> Result<(), String> {
    let file = File::open(exe_path).map_err(|e| format!("无法打开便携程序进行完整性校验: {e}"))?;
    let mut sub = SubReader::new(file, payload_offset, footer.payload_len)
        .map_err(|e| format!("定位内嵌运行包校验起点失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = sub
            .read(&mut buf)
            .map_err(|e| format!("读取内嵌运行包校验数据失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual_hex = hasher.finalize_hex();
    if !actual_hex.eq_ignore_ascii_case(&footer.sha256_hex) {
        let exp_preview: String = footer.sha256_hex.chars().take(12).collect();
        let act_preview: String = actual_hex.chars().take(12).collect();
        return Err(format!(
            "便携版内嵌运行包 SHA-256 校验失败（预期 {exp_preview}...，实际 {act_preview}...），文件可能已损坏"
        ));
    }
    Ok(())
}

fn extract_payload(
    exe_path: &Path,
    payload_offset: u64,
    footer: &PayloadFooter,
    runtime_dir: &Path,
) -> Result<(), String> {
    verify_payload_sha256(exe_path, payload_offset, footer)?;

    fs::create_dir_all(runtime_dir).map_err(|e| format!("无法创建运行目录: {e}"))?;

    let file = File::open(exe_path).map_err(|e| format!("无法重新打开便携程序: {e}"))?;
    let sub = SubReader::new(file, payload_offset, footer.payload_len)
        .map_err(|e| format!("读取内嵌压缩包失败: {e}"))?;
    let buffered_sub = BufReader::with_capacity(256 * 1024, sub);
    let mut archive =
        zip::ZipArchive::new(buffered_sub).map_err(|e| format!("内嵌运行包格式损坏: {e}"))?;

    let pid = std::process::id();
    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("读取压缩条目失败: {e}"))?;
        let rel = entry
            .enclosed_name()
            .ok_or_else(|| "压缩包包含非法路径（已阻止）".to_string())?
            .to_path_buf();
        let dest = runtime_dir.join(&rel);

        if entry.is_dir() {
            fs::create_dir_all(&dest)
                .map_err(|e| format!("创建目录失败 {}: {e}", dest.display()))?;
            continue;
        }

        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建父目录失败 {}: {e}", parent.display()))?;
        }

        // Write atomically via PID-scoped temp file with 256 KiB buffer for fast extraction.
        let tmp_dest = PathBuf::from(format!("{}.extracting.{pid}.tmp", dest.display()));
        {
            let out = File::create(&tmp_dest)
                .map_err(|e| format!("写入运行文件失败 {}: {e}", dest.display()))?;
            let mut writer = BufWriter::with_capacity(256 * 1024, out);
            io::copy(&mut entry, &mut writer)
                .map_err(|e| format!("解压运行文件失败 {}: {e}", dest.display()))?;
            writer
                .flush()
                .map_err(|e| format!("刷新运行文件缓存失败 {}: {e}", dest.display()))?;
        }
        if dest.exists() {
            clear_readonly_if_needed(&dest);
            let _ = fs::remove_file(&dest);
        }
        fs::rename(&tmp_dest, &dest).map_err(|e| {
            let _ = fs::remove_file(&tmp_dest);
            format!("提交运行文件失败 {}: {e}", dest.display())
        })?;
    }

    fs::write(runtime_dir.join(".bundle-sha256"), &footer.sha256_hex)
        .map_err(|e| format!("写入运行包校验标记失败: {e}"))?;
    Ok(())
}

fn prune_old_runtime_dirs(current_runtime_dir: &Path) {
    let root = runtime_root_dir();
    let keep_name = current_runtime_dir.file_name();
    let entries = match fs::read_dir(&root) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.file_name() != keep_name {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

#[cfg(windows)]
mod win_lifecycle {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{
        CloseHandle, BOOL, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_ABANDONED,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, OpenProcess, QueryFullProcessImageNameW, ReleaseMutex, TerminateProcess,
        WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        SetForegroundWindow, ShowWindow, GW_OWNER, SW_RESTORE,
    };

    pub struct LauncherMutexGuard {
        handle: HANDLE,
        locked: bool,
    }

    impl Drop for LauncherMutexGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.handle.is_null() {
                    if self.locked {
                        ReleaseMutex(self.handle);
                    }
                    CloseHandle(self.handle);
                }
            }
        }
    }

    pub fn acquire_launcher_mutex() -> Option<LauncherMutexGuard> {
        let name: Vec<u16> = OsStr::new("Local\\HiResDeskPortableLauncherMutex")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if handle.is_null() {
                return None;
            }
            let wait_res = WaitForSingleObject(handle, 30_000);
            let locked = wait_res == WAIT_OBJECT_0 || wait_res == WAIT_ABANDONED;
            Some(LauncherMutexGuard { handle, locked })
        }
    }

    fn normalize_windows_path(raw: &str) -> String {
        let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
        stripped.replace('/', "\\").to_ascii_lowercase()
    }

    fn query_process_image_path(proc_handle: HANDLE) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(proc_handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut size)
        };
        if ok != 0 && size > 0 {
            Some(String::from_utf16_lossy(&buf[..size as usize]))
        } else {
            None
        }
    }

    struct FindWindowCtx {
        target_pid: u32,
        found_hwnd: HWND,
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut FindWindowCtx);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == ctx.target_pid
            && IsWindowVisible(hwnd) != 0
            && GetWindow(hwnd, GW_OWNER).is_null()
        {
            ctx.found_hwnd = hwnd;
            return 0; // stop enumeration
        }
        1
    }

    fn find_visible_top_level_window(pid: u32) -> Option<HWND> {
        let mut ctx = FindWindowCtx {
            target_pid: pid,
            found_hwnd: std::ptr::null_mut(),
        };
        unsafe {
            EnumWindows(Some(enum_windows_proc), (&mut ctx as *mut FindWindowCtx) as LPARAM);
        }
        if ctx.found_hwnd.is_null() {
            None
        } else {
            Some(ctx.found_hwnd)
        }
    }

    fn focus_window(hwnd: HWND) {
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }

    /// Inspect all running `hires-desk.exe` processes:
    /// - If the exact same `target_exe` is already running with a visible top-level window,
    ///   bring it to the foreground (while still terminating any leftover zombie/older builds)
    ///   and return `true` so the launcher does not spawn a duplicate instance.
    /// - Otherwise, terminate older builds and headless zombie instances and wait up to 3s each
    ///   so file/SQLite/WebView2 locks are cleanly released before starting `target_exe`.
    pub fn reconcile_running_instances(target_exe: &Path) -> bool {
        let target_norm = normalize_windows_path(&target_exe.to_string_lossy());
        let self_pid = std::process::id();

        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return false;
        }

        let mut matching_pids: Vec<u32> = Vec::new();
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        unsafe {
            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    let pid = entry.th32ProcessID;
                    if pid != self_pid && pid != 0 {
                        let nul = entry
                            .szExeFile
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(entry.szExeFile.len());
                        let name = String::from_utf16_lossy(&entry.szExeFile[..nul]);
                        if name.eq_ignore_ascii_case("hires-desk.exe") {
                            matching_pids.push(pid);
                        }
                    }
                    if Process32NextW(snapshot, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
        }

        let mut active_target_hwnd: Option<HWND> = None;

        for pid in matching_pids {
            let proc_handle = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            };
            if proc_handle.is_null() {
                continue;
            }

            let same_binary = query_process_image_path(proc_handle)
                .map(|p| normalize_windows_path(&p) == target_norm)
                .unwrap_or(false);

            if same_binary && active_target_hwnd.is_none() {
                if let Some(hwnd) = find_visible_top_level_window(pid) {
                    active_target_hwnd = Some(hwnd);
                    unsafe {
                        CloseHandle(proc_handle);
                    }
                    continue;
                }
            }

            // Older build, duplicate instance, or headless zombie process: terminate cleanly and wait.
            unsafe {
                let _ = TerminateProcess(proc_handle, 0);
                let _ = WaitForSingleObject(proc_handle, 3_000);
                CloseHandle(proc_handle);
            }
        }

        if let Some(hwnd) = active_target_hwnd {
            focus_window(hwnd);
            true
        } else {
            false
        }
    }
}

#[cfg(not(windows))]
mod win_lifecycle {
    use std::path::Path;

    pub struct LauncherMutexGuard;

    pub fn acquire_launcher_mutex() -> Option<LauncherMutexGuard> {
        Some(LauncherMutexGuard)
    }

    pub fn reconcile_running_instances(_target_exe: &Path) -> bool {
        false
    }
}

fn show_error_dialog(msg: &str) {
    #[cfg(windows)]
    unsafe {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

        let title: Vec<u16> = OsStr::new("HiResDesk 便携版启动失败")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let body: Vec<u16> = OsStr::new(msg)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
    #[cfg(not(windows))]
    {
        eprintln!("HiResDesk Portable Error: {msg}");
    }
}

fn run_launcher() -> Result<(), String> {
    let _mutex_guard = win_lifecycle::acquire_launcher_mutex();

    let extra_args: Vec<String> = std::env::args().skip(1).collect();
    let extract_only = extra_args.iter().any(|a| a == "--extract-only");

    let exe_path = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    let mut file = File::open(&exe_path).map_err(|e| format!("无法打开当前程序: {e}"))?;
    let (payload_offset, footer) = read_footer(&mut file)?;
    drop(file);

    let runtime_dir = runtime_dir_for(&footer.version, &footer.sha256_hex);
    let app_exe = runtime_dir.join("hires-desk.exe");

    let mut reconciled = false;
    if !extract_only && runtime_is_ready(&runtime_dir, &footer.sha256_hex) {
        if win_lifecycle::reconcile_running_instances(&app_exe) {
            prune_old_runtime_dirs(&runtime_dir);
            return Ok(());
        }
        reconciled = true;
    }

    if !runtime_is_ready(&runtime_dir, &footer.sha256_hex) {
        extract_payload(&exe_path, payload_offset, &footer, &runtime_dir)?;
    }

    if !app_exe.is_file() {
        return Err(format!("未找到主程序: {}", app_exe.display()));
    }

    if extract_only {
        prune_old_runtime_dirs(&runtime_dir);
        return Ok(());
    }

    if !reconciled && win_lifecycle::reconcile_running_instances(&app_exe) {
        prune_old_runtime_dirs(&runtime_dir);
        return Ok(());
    }

    prune_old_runtime_dirs(&runtime_dir);

    let mut launch_cmd = Command::new(&app_exe);
    launch_cmd
        .args(&extra_args)
        .current_dir(&runtime_dir)
        .env("HIRESDESK_RUNTIME_DIR", &runtime_dir)
        .env("HIRESDESK_PORTABLE_EXE", &exe_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        launch_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    launch_cmd
        .spawn()
        .map_err(|e| format!("启动 HiResDesk 主程序失败: {e}"))?;

    Ok(())
}

fn main() {
    let extract_only = std::env::args().skip(1).any(|a| a == "--extract-only");
    if let Err(err) = run_launcher() {
        if extract_only {
            eprintln!("HiResDesk Portable Error: {err}");
        } else {
            show_error_dialog(&err);
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_corrupt_footer_validation() {
        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            h.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        // Corrupt magic rejected without panicking
        let bad_magic = [0u8; FOOTER_SIZE];
        assert!(parse_footer_bytes(4096, &bad_magic).is_err());

        // Zero payload length rejected
        let mut zero_len = [0u8; FOOTER_SIZE];
        zero_len[0..8].copy_from_slice(FOOTER_MAGIC);
        assert!(parse_footer_bytes(4096, &zero_len).is_err());

        // Oversized payload length (> total_len - 64) rejected cleanly
        let mut oversized = [0u8; FOOTER_SIZE];
        oversized[0..8].copy_from_slice(FOOTER_MAGIC);
        oversized[8..16].copy_from_slice(&5000u64.to_le_bytes());
        assert!(parse_footer_bytes(4096, &oversized).is_err());

        // Traversal chars in version field are sanitized cleanly
        let mut traversal_ver = [0u8; FOOTER_SIZE];
        traversal_ver[0..8].copy_from_slice(FOOTER_MAGIC);
        traversal_ver[8..16].copy_from_slice(&128u64.to_le_bytes());
        traversal_ver[48..60].copy_from_slice(b"../../7.0.0\0");
        let (offset, parsed) = parse_footer_bytes(1024, &traversal_ver).expect("valid footer");
        assert_eq!(offset, 1024 - 64 - 128);
        assert!(!parsed.version.contains('/'));
        assert!(!parsed.version.contains(".."));
    }
}
