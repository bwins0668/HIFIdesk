use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use tauri::{AppHandle, Emitter};
use tracing::{info, warn};

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{AppUpdateCheckResult, AppUpdateProgressEvent};

pub const CURRENT_APP_VERSION: &str = "17.0.0";
pub const GITHUB_OWNER: &str = "bwins0668";
pub const GITHUB_REPO: &str = "HIFIdesk";
pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/bwins0668/HIFIdesk/releases/latest";
pub const GITHUB_RELEASES_LIST_API: &str =
    "https://api.github.com/repos/bwins0668/HIFIdesk/releases?per_page=5";
pub const GITHUB_RELEASES_HTML_URL: &str = "https://github.com/bwins0668/HIFIdesk/releases";
pub const MAX_RELEASE_JSON_BYTES: usize = 4 * 1024 * 1024;

const RELEASE_JSON_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
const FOOTER_MAGIC: &[u8; 8] = b"HRDSKPK1";
const MIN_PORTABLE_EXE_BYTES: u64 = 1_048_576;

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

// ============================================================================
// Pure-Rust FIPS 180-4 / RFC 6234 Streaming SHA-256 (zero external crate churn)
// ============================================================================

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

pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    pub fn new() -> Self {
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

    pub fn update(&mut self, mut data: &[u8]) {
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

    pub fn finalize_hex(mut self) -> String {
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

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        hex::encode(out)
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

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Version & Integrity Helpers
// ============================================================================

/// Normalize version strings (`"1.0"`, `"v1.0.0"`, `"version 1.2.3-rc1"`) into `(major, minor, patch)`.
pub fn parse_semver_tuple(raw: &str) -> (u32, u32, u32) {
    let mut s = raw.trim();
    if let Some(rest) = s
        .strip_prefix("version")
        .or_else(|| s.strip_prefix("Version"))
        .or_else(|| s.strip_prefix("VERSION"))
    {
        s = rest.trim();
    }
    s = s.trim_start_matches(['v', 'V', '-', ' ']);

    let mut parts = [0u32; 3];
    for (idx, seg) in s.split('.').take(3).enumerate() {
        let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<u32>() {
            parts[idx] = n;
        }
    }
    (parts[0], parts[1], parts[2])
}

/// Format normalized version cleanly (`"1.0.0"` -> `"1.0"`, `"1.0.2"` -> `"1.0.2"`).
pub fn format_display_version(raw: &str) -> String {
    let (maj, min, pat) = parse_semver_tuple(raw);
    if pat == 0 {
        format!("{maj}.{min}")
    } else {
        format!("{maj}.{min}.{pat}")
    }
}

fn parse_github_sha256_digest(raw: Option<&str>) -> Option<String> {
    let digest = raw?.trim();
    let hex_part = digest
        .strip_prefix("sha256:")
        .or_else(|| digest.strip_prefix("SHA256:"))
        .unwrap_or(digest)
        .trim();
    if hex_part.len() == 64 && hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex_part.to_ascii_lowercase())
    } else {
        None
    }
}

fn is_allowed_github_download_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    lower == "github.com"
        || lower == "objects.githubusercontent.com"
        || lower == "release-assets.githubusercontent.com"
        || lower.ends_with(".githubusercontent.com")
}

/// Verify downloaded portable executable size, optional GitHub SHA-256 digest, PE MZ header,
/// and embedded `HRDSKPK1` payload footer integrity.
pub fn validate_downloaded_portable_exe(
    path: &Path,
    expected_size: u64,
    expected_sha256: Option<&str>,
    actual_sha256: &str,
) -> AppResult<()> {
    let meta = fs::metadata(path)
        .map_err(|e| AppError::Io(format!("无法读取更新包元数据: {e}")))?;
    let actual_size = meta.len();
    if actual_size < MIN_PORTABLE_EXE_BYTES {
        return Err(AppError::SecurityViolation(format!(
            "下载的更新文件异常偏小 ({actual_size} 字节)，已中止替换"
        )));
    }
    if expected_size > 0 && actual_size != expected_size {
        return Err(AppError::SecurityViolation(format!(
            "下载文件大小不完整（预期 {expected_size} 字节，实际 {actual_size} 字节）"
        )));
    }
    if let Some(expected_hex) = expected_sha256 {
        let norm_expected = expected_hex.trim().to_ascii_lowercase();
        let norm_actual = actual_sha256.trim().to_ascii_lowercase();
        if !norm_expected.is_empty() && norm_expected != norm_actual {
            let exp_preview: String = norm_expected.chars().take(12).collect();
            let act_preview: String = norm_actual.chars().take(12).collect();
            return Err(AppError::SecurityViolation(format!(
                "更新包 SHA-256 校验失败（预期 {exp_preview}...，实际 {act_preview}...）"
            )));
        }
    }

    let mut file = File::open(path)
        .map_err(|e| AppError::Io(format!("无法校验更新包文件头: {e}")))?;
    let mut mz = [0u8; 2];
    file.read_exact(&mut mz)
        .map_err(|e| AppError::Io(format!("读取更新包文件头失败: {e}")))?;
    if &mz != b"MZ" {
        return Err(AppError::SecurityViolation(
            "更新包不是有效的 Windows 可执行文件（缺少 MZ 头），已中止替换".to_string(),
        ));
    }

    if actual_size >= 64 {
        file.seek(SeekFrom::End(-64))
            .map_err(|e| AppError::Io(format!("读取更新包尾部失败: {e}")))?;
        let mut footer = [0u8; 64];
        file.read_exact(&mut footer)
            .map_err(|e| AppError::Io(format!("读取便携包尾部校验失败: {e}")))?;
        if &footer[0..8] == FOOTER_MAGIC {
            let payload_len = u64::from_le_bytes([
                footer[8], footer[9], footer[10], footer[11], footer[12], footer[13], footer[14],
                footer[15],
            ]);
            if payload_len == 0 || payload_len.saturating_add(64) >= actual_size {
                return Err(AppError::SecurityViolation(
                    "便携包内嵌运行包长度异常，已中止替换".to_string(),
                ));
            }
        }
    }

    Ok(())
}

async fn read_bounded_json<T: DeserializeOwned>(
    mut resp: reqwest::Response,
    max_bytes: usize,
    parse_err_context: &str,
) -> AppResult<T> {
    if let Some(cl) = resp.content_length() {
        if cl > max_bytes as u64 {
            return Err(AppError::Network(format!(
                "GitHub Release 响应体过大 ({cl} 字节，上限 {max_bytes} 字节)"
            )));
        }
    }

    let initial_cap = resp
        .content_length()
        .and_then(|cl| usize::try_from(cl).ok())
        .map(|cl| cl.min(max_bytes).min(64 * 1024))
        .unwrap_or_else(|| max_bytes.min(8 * 1024));
    let mut buf = Vec::with_capacity(initial_cap);

    loop {
        let next_chunk = tokio::time::timeout(RELEASE_JSON_CHUNK_TIMEOUT, resp.chunk())
            .await
            .map_err(|_| AppError::Network("读取 GitHub Release 响应超时".to_string()))?
            .map_err(|e| AppError::Network(format!("读取 GitHub Release 响应流失败: {e}")))?;

        let Some(chunk) = next_chunk else {
            break;
        };

        match buf.len().checked_add(chunk.len()) {
            Some(total) if total <= max_bytes => buf.extend_from_slice(&chunk),
            _ => {
                return Err(AppError::Network(format!(
                    "GitHub Release 响应体超过最大允许大小 ({max_bytes} 字节)"
                )));
            }
        }
    }

    serde_json::from_slice(&buf).map_err(|e| AppError::Parse(format!("{parse_err_context}: {e}")))
}

// ============================================================================
// `UpdaterService`
// ============================================================================

struct BusyResetGuard<'a>(&'a AtomicBool);

impl Drop for BusyResetGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub struct UpdaterService {
    db: Database,
    http: reqwest::Client,
    busy: AtomicBool,
}

impl UpdaterService {
    pub fn new(db: Database) -> AppResult<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(300))
            .user_agent(format!(
                "HiResDesk-Updater/{}",
                format_display_version(CURRENT_APP_VERSION)
            ))
            .build()
            .map_err(|e| AppError::Network(format!("初始化更新客户端失败: {e}")))?;

        Ok(Self {
            db,
            http,
            busy: AtomicBool::new(false),
        })
    }

    fn emit_progress(&self, app: &AppHandle, ev: &AppUpdateProgressEvent) {
        let _ = app.emit("updater:progress", ev);
    }

    async fn fetch_latest_release(&self) -> AppResult<GitHubRelease> {
        let resp = self
            .http
            .get(GITHUB_LATEST_RELEASE_API)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| AppError::Network(format!("连接 GitHub 检查更新失败: {e}")))?;

        if resp.status().is_success() {
            return read_bounded_json::<GitHubRelease>(
                resp,
                MAX_RELEASE_JSON_BYTES,
                "解析 GitHub Release 元数据失败",
            )
            .await;
        }

        if resp.status().as_u16() == 404 {
            let list_resp = self
                .http
                .get(GITHUB_RELEASES_LIST_API)
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
                .map_err(|e| AppError::Network(format!("获取 GitHub 发布列表失败: {e}")))?;
            if !list_resp.status().is_success() {
                return Err(AppError::Network(format!(
                    "GitHub 发布接口返回 HTTP {}",
                    list_resp.status().as_u16()
                )));
            }
            let releases: Vec<GitHubRelease> = read_bounded_json(
                list_resp,
                MAX_RELEASE_JSON_BYTES,
                "解析 GitHub 发布列表失败",
            )
            .await?;
            return releases
                .into_iter()
                .find(|r| !r.draft)
                .ok_or_else(|| AppError::NotFound("GitHub 仓库暂无可用发布版本".to_string()));
        }

        Err(AppError::Network(format!(
            "GitHub API 返回状态码 HTTP {}",
            resp.status().as_u16()
        )))
    }

    pub async fn check_update(&self) -> AppResult<AppUpdateCheckResult> {
        let release = self.fetch_latest_release().await?;
        let current_raw = CURRENT_APP_VERSION;
        let current_version = format_display_version(current_raw);
        let latest_version = format_display_version(&release.tag_name);

        let selected_asset = release
            .assets
            .iter()
            .find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.ends_with(".exe") && lower.contains("portable")
            })
            .or_else(|| {
                release
                    .assets
                    .iter()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
            });

        let has_update = parse_semver_tuple(&release.tag_name) > parse_semver_tuple(current_raw)
            && selected_asset.is_some();

        let release_url = if release.html_url.trim().is_empty() {
            GITHUB_RELEASES_HTML_URL.to_string()
        } else {
            release.html_url
        };

        Ok(AppUpdateCheckResult {
            current_version,
            latest_version,
            has_update,
            asset_name: selected_asset.map(|a| a.name.clone()),
            asset_size: selected_asset.map(|a| a.size).unwrap_or(0),
            download_url: selected_asset.map(|a| a.browser_download_url.clone()),
            expected_sha256: selected_asset
                .and_then(|a| parse_github_sha256_digest(a.digest.as_deref())),
            release_url,
            published_at: release.published_at,
        })
    }

    fn resolve_target_portable_exe(&self) -> PathBuf {
        if let Some(env_path) = std::env::var_os("HIRESDESK_PORTABLE_EXE") {
            let p = PathBuf::from(env_path);
            if !p.as_os_str().is_empty() && p.parent().is_some_and(|parent| parent.is_dir()) {
                return p;
            }
        }
        Database::default_data_dir().join("HiResDesk-Portable.exe")
    }

    pub async fn check_and_install_update(&self, app: &AppHandle) -> AppResult<AppUpdateCheckResult> {
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(AppError::InvalidInput(
                "更新任务正在进行中，请稍候".to_string(),
            ));
        }
        let _guard = BusyResetGuard(&self.busy);

        let current_version = format_display_version(CURRENT_APP_VERSION);
        self.emit_progress(
            app,
            &AppUpdateProgressEvent {
                stage: "checking".to_string(),
                progress: 0.0,
                downloaded_bytes: 0,
                total_bytes: 0,
                speed_bytes_per_sec: 0,
                current_version: current_version.clone(),
                latest_version: None,
                message: format!("正在检查 GitHub ({GITHUB_OWNER}/{GITHUB_REPO}) 最新版本..."),
            },
        );

        let info = match self.check_update().await {
            Ok(info) => info,
            Err(err) => {
                self.emit_progress(
                    app,
                    &AppUpdateProgressEvent {
                        stage: "failed".to_string(),
                        progress: 0.0,
                        downloaded_bytes: 0,
                        total_bytes: 0,
                        speed_bytes_per_sec: 0,
                        current_version: current_version.clone(),
                        latest_version: None,
                        message: err.to_string(),
                    },
                );
                return Err(err);
            }
        };

        if !info.has_update {
            self.emit_progress(
                app,
                &AppUpdateProgressEvent {
                    stage: "upToDate".to_string(),
                    progress: 100.0,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    speed_bytes_per_sec: 0,
                    current_version: info.current_version.clone(),
                    latest_version: Some(info.latest_version.clone()),
                    message: format!("当前已是最新版本 (v{})", info.current_version),
                },
            );
            return Ok(info);
        }

        let download_url = info.download_url.clone().ok_or_else(|| {
            AppError::NotFound("最新 Release 缺少便携版 .exe 附件".to_string())
        })?;
        if !is_allowed_github_download_url(&download_url) {
            return Err(AppError::SecurityViolation(format!(
                "拒绝从非 GitHub HTTPS 地址下载更新: {download_url}"
            )));
        }

        let updates_dir = Database::default_data_dir().join("updates");
        fs::create_dir_all(&updates_dir)
            .map_err(|e| AppError::Io(format!("创建更新缓存目录失败: {e}")))?;

        let safe_ver: String = info
            .latest_version
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
            .collect();
        let part_path = updates_dir.join(format!("HiResDesk-Portable-{safe_ver}.exe.part"));
        let staged_path = updates_dir.join(format!("HiResDesk-Portable-{safe_ver}.exe"));
        let _ = fs::remove_file(&part_path);

        info!(
            "Downloading HiResDesk update v{} from {}",
            info.latest_version, download_url
        );

        let resp = self
            .http
            .get(&download_url)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("下载更新包失败: {e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "下载更新包返回 HTTP {}",
                resp.status().as_u16()
            )));
        }

        let total_bytes = resp
            .content_length()
            .filter(|&n| n > 0)
            .unwrap_or(info.asset_size);

        let mut writer = BufWriter::with_capacity(
            256 * 1024,
            File::create(&part_path)
                .map_err(|e| AppError::Io(format!("创建临时更新文件失败: {e}")))?,
        );
        let mut hasher = Sha256::new();
        let mut downloaded_bytes: u64 = 0;
        let started_at = Instant::now();
        let mut last_emit = Instant::now() - Duration::from_millis(200);

        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(err) => {
                    drop(writer);
                    let _ = fs::remove_file(&part_path);
                    let app_err = AppError::Network(format!("下载更新流中断: {err}"));
                    self.emit_progress(
                        app,
                        &AppUpdateProgressEvent {
                            stage: "failed".to_string(),
                            progress: 0.0,
                            downloaded_bytes,
                            total_bytes,
                            speed_bytes_per_sec: 0,
                            current_version: info.current_version.clone(),
                            latest_version: Some(info.latest_version.clone()),
                            message: app_err.to_string(),
                        },
                    );
                    return Err(app_err);
                }
            };

            writer
                .write_all(&chunk)
                .map_err(|e| AppError::Io(format!("写入更新包失败: {e}")))?;
            hasher.update(&chunk);
            downloaded_bytes = downloaded_bytes.saturating_add(chunk.len() as u64);

            if last_emit.elapsed() >= Duration::from_millis(120) {
                let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
                let speed = (downloaded_bytes as f64 / elapsed) as u64;
                let progress = if total_bytes > 0 {
                    ((downloaded_bytes as f64 / total_bytes as f64) * 94.0).clamp(1.0, 94.0)
                } else {
                    45.0
                };
                self.emit_progress(
                    app,
                    &AppUpdateProgressEvent {
                        stage: "downloading".to_string(),
                        progress,
                        downloaded_bytes,
                        total_bytes,
                        speed_bytes_per_sec: speed,
                        current_version: info.current_version.clone(),
                        latest_version: Some(info.latest_version.clone()),
                        message: format!("正在下载新版本 v{}...", info.latest_version),
                    },
                );
                last_emit = Instant::now();
            }
        }

        writer
            .flush()
            .map_err(|e| AppError::Io(format!("刷新更新包缓存失败: {e}")))?;
        drop(writer);

        let actual_sha256 = hasher.finalize_hex();
        self.emit_progress(
            app,
            &AppUpdateProgressEvent {
                stage: "verifying".to_string(),
                progress: 96.0,
                downloaded_bytes,
                total_bytes,
                speed_bytes_per_sec: 0,
                current_version: info.current_version.clone(),
                latest_version: Some(info.latest_version.clone()),
                message: "正在校验 SHA-256 与便携包完整性...".to_string(),
            },
        );

        if let Err(err) = validate_downloaded_portable_exe(
            &part_path,
            info.asset_size,
            info.expected_sha256.as_deref(),
            &actual_sha256,
        ) {
            let _ = fs::remove_file(&part_path);
            self.emit_progress(
                app,
                &AppUpdateProgressEvent {
                    stage: "failed".to_string(),
                    progress: 0.0,
                    downloaded_bytes,
                    total_bytes,
                    speed_bytes_per_sec: 0,
                    current_version: info.current_version.clone(),
                    latest_version: Some(info.latest_version.clone()),
                    message: err.to_string(),
                },
            );
            return Err(err);
        }

        if staged_path.exists() {
            let _ = fs::remove_file(&staged_path);
        }
        fs::rename(&part_path, &staged_path)
            .map_err(|e| AppError::Io(format!("提交更新暂存包失败: {e}")))?;

        self.emit_progress(
            app,
            &AppUpdateProgressEvent {
                stage: "applying".to_string(),
                progress: 98.0,
                downloaded_bytes,
                total_bytes,
                speed_bytes_per_sec: 0,
                current_version: info.current_version.clone(),
                latest_version: Some(info.latest_version.clone()),
                message: "正在保留本地数据库与登录凭据并应用新版本...".to_string(),
            },
        );

        let target_portable_exe = self.resolve_target_portable_exe();
        let mut pre_applied = false;
        if let Some(parent) = target_portable_exe.parent() {
            if fs::create_dir_all(parent).is_ok() {
                let tmp_target = PathBuf::from(format!(
                    "{}.updating.tmp",
                    target_portable_exe.display()
                ));
                if fs::copy(&staged_path, &tmp_target).is_ok() {
                    if target_portable_exe.exists() {
                        let _ = fs::remove_file(&target_portable_exe);
                    }
                    if fs::rename(&tmp_target, &target_portable_exe).is_ok() {
                        pre_applied = true;
                    } else {
                        let _ = fs::remove_file(&tmp_target);
                    }
                }
            }
        }

        // Pre-extract new runtime cleanly before exiting when target binary was replaced in place.
        if pre_applied {
            let mut extract_cmd = Command::new(&target_portable_exe);
            extract_cmd.arg("--extract-only");
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                extract_cmd.creation_flags(0x08000000);
            }
            if let Ok(status) = extract_cmd.status() {
                if !status.success() {
                    warn!("Pre-extraction exited with status {:?}", status.code());
                }
            }
        }

        // Flush SQLite WAL cleanly so all local settings, library records, and DPAPI secrets are safe.
        self.db.checkpoint_wal();

        // Spawn pure-ASCII hidden PowerShell restart trampoline.
        let trampoline_path = updates_dir.join("apply-update.ps1");
        let trampoline_script = build_update_trampoline_script();
        fs::write(&trampoline_path, trampoline_script.as_bytes())
            .map_err(|e| AppError::Io(format!("写入更新重启脚本失败: {e}")))?;

        let current_pid = std::process::id().to_string();
        let mut ps_cmd = Command::new("powershell.exe");
        ps_cmd
            .arg("-NoProfile")
            .arg("-ExecutionPolicy")
            .arg("Bypass")
            .arg("-WindowStyle")
            .arg("Hidden")
            .arg("-File")
            .arg(&trampoline_path)
            .arg("-WaitPid")
            .arg(&current_pid)
            .arg("-StagedExe")
            .arg(&staged_path)
            .arg("-TargetExe")
            .arg(&target_portable_exe)
            .arg("-AlreadyReplaced")
            .arg(if pre_applied { "1" } else { "0" });
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            ps_cmd.creation_flags(0x08000000);
        }
        ps_cmd
            .spawn()
            .map_err(|e| AppError::ExternalTool(format!("拉起自动重启更新进程失败: {e}")))?;

        self.emit_progress(
            app,
            &AppUpdateProgressEvent {
                stage: "restarting".to_string(),
                progress: 100.0,
                downloaded_bytes,
                total_bytes,
                speed_bytes_per_sec: 0,
                current_version: info.current_version.clone(),
                latest_version: Some(info.latest_version.clone()),
                message: format!("已更新至 v{}，正在自动重启...", info.latest_version),
            },
        );

        let app_for_exit = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(350)).await;
            app_for_exit.exit(0);
        });

        Ok(info)
    }
}

/// Pure 7-bit ASCII PowerShell restart trampoline (safe on CP932/GBK Windows locales).
/// Never touches `%LOCALAPPDATA%\HiResDesk\hires_desk.db`, `webview_baidu`, or DPAPI secrets.
fn build_update_trampoline_script() -> &'static str {
    r#"param(
    [int]$WaitPid = 0,
    [string]$StagedExe = "",
    [string]$TargetExe = "",
    [string]$AlreadyReplaced = "0"
)
$ErrorActionPreference = "SilentlyContinue"
if ($WaitPid -gt 0) {
    Wait-Process -Id $WaitPid -Timeout 12 -ErrorAction SilentlyContinue
}
Start-Sleep -Milliseconds 450

if ($AlreadyReplaced -ne "1" -and -not [string]::IsNullOrWhiteSpace($StagedExe) -and -not [string]::IsNullOrWhiteSpace($TargetExe)) {
    if (Test-Path -LiteralPath $StagedExe -PathType Leaf) {
        $parent = Split-Path -Parent $TargetExe
        if (-not [string]::IsNullOrWhiteSpace($parent) -and -not (Test-Path -LiteralPath $parent)) {
            New-Item -ItemType Directory -Force -Path $parent | Out-Null
        }
        for ($i = 0; $i -lt 10; $i++) {
            try {
                Copy-Item -LiteralPath $StagedExe -Destination $TargetExe -Force
                break
            } catch {
                Start-Sleep -Milliseconds 350
            }
        }
    }
}

if (-not [string]::IsNullOrWhiteSpace($StagedExe) -and (Test-Path -LiteralPath $StagedExe -PathType Leaf)) {
    Remove-Item -LiteralPath $StagedExe -Force -ErrorAction SilentlyContinue
}

if (-not [string]::IsNullOrWhiteSpace($TargetExe) -and (Test-Path -LiteralPath $TargetExe -PathType Leaf)) {
    $desktopDir = [Environment]::GetFolderPath([Environment+SpecialFolder]::DesktopDirectory)
    if (-not [string]::IsNullOrWhiteSpace($desktopDir)) {
        $latestSuffix = -join ([char[]]@(0x6700, 0x65B0, 0x7248))
        $lnkPath = Join-Path $desktopDir "HiResDesk $latestSuffix.lnk"
        if (Test-Path -LiteralPath $lnkPath -PathType Leaf) {
            try {
                $wsh = New-Object -ComObject WScript.Shell
                $sc = $wsh.CreateShortcut($lnkPath)
                $sc.TargetPath = $TargetExe
                $sc.WorkingDirectory = Split-Path -Parent $TargetExe
                $sc.Save()
                [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($sc)
                [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($wsh)
            } catch {
            }
        }
    }
    Start-Process -FilePath $TargetExe
}
"#
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sha256_nist_vectors() {
        let h_empty = Sha256::new().finalize_hex();
        assert_eq!(
            h_empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut h_abc = Sha256::new();
        h_abc.update(b"abc");
        assert_eq!(
            h_abc.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut h_multi = Sha256::new();
        let msg = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        h_multi.update(&msg[..17]);
        h_multi.update(&msg[17..]);
        assert_eq!(
            h_multi.finalize_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn test_semver_normalization_and_comparison() {
        assert_eq!(parse_semver_tuple("1.0"), (1, 0, 0));
        assert_eq!(parse_semver_tuple("1.0.0"), (1, 0, 0));
        assert_eq!(parse_semver_tuple("v1.0"), (1, 0, 0));
        assert_eq!(parse_semver_tuple("V1.2.3-beta"), (1, 2, 3));
        assert!(parse_semver_tuple("1.0.1") > parse_semver_tuple("1.0.0"));
        assert!(parse_semver_tuple("1.1") > parse_semver_tuple("1.0.0"));
        assert!(parse_semver_tuple("2.0") > parse_semver_tuple("1.9.9"));
        assert!(!(parse_semver_tuple("1.0") > parse_semver_tuple("1.0.0")));

        assert_eq!(format_display_version("1.0.0"), "1.0");
        assert_eq!(format_display_version("v1.0"), "1.0");
        assert_eq!(format_display_version("v1.0.2"), "1.0.2");
    }

    #[test]
    fn test_validate_downloaded_portable_exe_and_ascii_trampoline() {
        assert!(build_update_trampoline_script().is_ascii());
        assert!(is_allowed_github_download_url(
            "https://github.com/bwins0668/HIFIdesk/releases/download/1.1/HiResDesk-Portable.exe"
        ));
        assert!(!is_allowed_github_download_url("http://evil.example/a.exe"));

        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("HiResDesk-Portable.exe");
        let mut bytes = vec![0u8; (MIN_PORTABLE_EXE_BYTES as usize) + 128];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        let footer_start = bytes.len() - 64;
        bytes[footer_start..footer_start + 8].copy_from_slice(FOOTER_MAGIC);
        bytes[footer_start + 8..footer_start + 16].copy_from_slice(&4096u64.to_le_bytes());
        fs::write(&exe, &bytes).unwrap();

        let mut h = Sha256::new();
        h.update(&bytes);
        let digest = h.finalize_hex();

        assert!(validate_downloaded_portable_exe(
            &exe,
            bytes.len() as u64,
            Some(&digest),
            &digest
        )
        .is_ok());

        let wrong = "0".repeat(64);
        assert!(matches!(
            validate_downloaded_portable_exe(&exe, bytes.len() as u64, Some(&wrong), &digest),
            Err(AppError::SecurityViolation(_))
        ));

        let html_file = tmp.path().join("bad.exe");
        let bad_bytes = vec![b'<'; (MIN_PORTABLE_EXE_BYTES as usize) + 64];
        fs::write(&html_file, &bad_bytes).unwrap();
        assert!(matches!(
            validate_downloaded_portable_exe(&html_file, bad_bytes.len() as u64, None, &digest),
            Err(AppError::SecurityViolation(_))
        ));
    }

    async fn read_http_request_headers(stream: &mut tokio::net::TcpStream) {
        use tokio::io::AsyncReadExt;

        let mut req_buf = [0u8; 1024];
        let mut acc = Vec::new();
        while acc.len() < 8192 {
            match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut req_buf)).await {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(n)) => {
                    acc.extend_from_slice(&req_buf[..n]);
                    if acc.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                Ok(Err(_)) => break,
            }
        }
    }

    #[tokio::test]
    async fn test_read_bounded_json_rejects_oversized_chunked_and_content_length() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("build loopback reqwest client");

        // 1. Oversized Transfer-Encoding: chunked response without Content-Length must be rejected
        let chunked_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind oversized chunked listener");
        let chunked_addr = chunked_listener.local_addr().expect("chunked local addr");
        let chunked_server = tokio::spawn(async move {
            let Ok((mut stream, _)) = chunked_listener.accept().await else {
                return;
            };
            read_http_request_headers(&mut stream).await;
            let headers = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: application/json\r\n",
                "Transfer-Encoding: chunked\r\n",
                "Connection: close\r\n",
                "\r\n"
            );
            if stream.write_all(headers.as_bytes()).await.is_err() {
                return;
            }
            let chunk1 = format!("{{\"tag_name\":\"v17.0.0\",\"pad\":\"{}\",", "a".repeat(96));
            let chunk1_len = chunk1.len();
            let frame1 = format!("{chunk1_len:x}\r\n{chunk1}\r\n");
            if stream.write_all(frame1.as_bytes()).await.is_err() {
                return;
            }
            let _ = stream.flush().await;

            let filler = "b".repeat(128);
            let filler_len = filler.len();
            let frame_fill = format!("{filler_len:x}\r\n{filler}\r\n");
            for _ in 0..16 {
                if stream.write_all(frame_fill.as_bytes()).await.is_err() {
                    return;
                }
                let _ = stream.flush().await;
            }
            let tail = "\"draft\":false}";
            let tail_len = tail.len();
            let frame_tail = format!("{tail_len:x}\r\n{tail}\r\n0\r\n\r\n");
            let _ = stream.write_all(frame_tail.as_bytes()).await;
            let _ = stream.flush().await;
        });

        let resp = client
            .get(format!("http://{chunked_addr}/releases/latest"))
            .send()
            .await
            .expect("send oversized chunked request");
        assert!(resp.status().is_success());
        assert!(
            resp.content_length().is_none(),
            "chunked response must omit Content-Length"
        );
        let err = read_bounded_json::<GitHubRelease>(resp, 256, "test oversized chunked")
            .await
            .expect_err("oversized chunked release JSON must be rejected");
        assert!(
            matches!(err, AppError::Network(_)),
            "expected AppError::Network for oversized chunked body, got: {err:?}"
        );
        let _ = chunked_server.await;

        // 2. Oversized Content-Length header must be rejected upfront before reading body
        let cl_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind oversized content-length listener");
        let cl_addr = cl_listener.local_addr().expect("cl local addr");
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let cl_server = tokio::spawn(async move {
            let Ok((mut stream, _)) = cl_listener.accept().await else {
                return;
            };
            read_http_request_headers(&mut stream).await;
            let headers = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: application/json\r\n",
                "Content-Length: 4096\r\n",
                "Connection: close\r\n",
                "\r\n"
            );
            let _ = stream.write_all(headers.as_bytes()).await;
            let _ = stream.flush().await;
            let _ = tokio::time::timeout(Duration::from_secs(2), done_rx).await;
        });

        let cl_resp = client
            .get(format!("http://{cl_addr}/releases/latest"))
            .send()
            .await
            .expect("send oversized content-length request");
        assert_eq!(cl_resp.content_length(), Some(4096));
        let cl_err = read_bounded_json::<GitHubRelease>(cl_resp, 256, "test oversized cl")
            .await
            .expect_err("oversized Content-Length must be rejected upfront");
        assert!(
            matches!(cl_err, AppError::Network(_)),
            "expected AppError::Network for oversized Content-Length, got: {cl_err:?}"
        );
        let _ = done_tx.send(());
        let _ = cl_server.await;

        // 3. Valid chunked JSON within cap must parse cleanly
        let ok_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind valid chunked listener");
        let ok_addr = ok_listener.local_addr().expect("ok local addr");
        let ok_server = tokio::spawn(async move {
            let Ok((mut stream, _)) = ok_listener.accept().await else {
                return;
            };
            read_http_request_headers(&mut stream).await;
            let headers = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: application/json\r\n",
                "Transfer-Encoding: chunked\r\n",
                "Connection: close\r\n",
                "\r\n"
            );
            let part1 = r#"{"tag_name":"v17.0.0","#;
            let part2 = r#""draft":false,"html_url":"https://github.com/bwins0668/HIFIdesk/releases/tag/v17.0.0","assets":[]}"#;
            let len1 = part1.len();
            let len2 = part2.len();
            let payload = format!(
                "{headers}{len1:x}\r\n{part1}\r\n{len2:x}\r\n{part2}\r\n0\r\n\r\n"
            );
            let _ = stream.write_all(payload.as_bytes()).await;
            let _ = stream.flush().await;
        });

        let ok_resp = client
            .get(format!("http://{ok_addr}/releases/latest"))
            .send()
            .await
            .expect("send valid chunked request");
        assert!(ok_resp.content_length().is_none());
        let parsed = read_bounded_json::<GitHubRelease>(ok_resp, 512, "test valid chunked")
            .await
            .expect("valid chunked JSON under cap must succeed");
        assert_eq!(parsed.tag_name, "v17.0.0");
        assert!(!parsed.draft);
        let _ = ok_server.await;
    }
}
