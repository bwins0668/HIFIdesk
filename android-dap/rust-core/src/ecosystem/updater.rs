//! GitHub `bwins0668/HIFIdesk` Release checker & verified Android `.apk` updater.
//!
//! - Matches `.apk` release assets (preferring `arm64`/`dap`/`android` builds).
//! - Streams downloads directly to `<cache_dir>/updates/*.apk.part` with pure-Rust FIPS 180-4 /
//!   RFC 6234 streaming [`Sha256`] verification (zero external hash crate churn).
//! - Validates HTTPS GitHub origin, exact byte length, SHA-256 digest, ZIP `PK\x03\x04` header,
//!   and embedded `AndroidManifest.xml` before committing the staged APK.
//! - Emits live `"updater:progress"` events via [`EventSink`] so Kotlin triggers `PackageInstaller`
//!   while preserving 100% of local SQLite DB & Android Keystore TEE credentials.

use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::error::{AppError, AppResult};
use crate::models::{emit_event, AppUpdateCheckResult, AppUpdateProgressEvent, EventSink};

pub const CURRENT_APP_VERSION: &str = "17.0.0";
pub const GITHUB_OWNER: &str = "bwins0668";
pub const GITHUB_REPO: &str = "HIFIdesk";
pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/bwins0668/HIFIdesk/releases/latest";
pub const GITHUB_RELEASES_LIST_API: &str =
    "https://api.github.com/repos/bwins0668/HIFIdesk/releases?per_page=20";
pub const GITHUB_RELEASES_HTML_URL: &str = "https://github.com/bwins0668/HIFIdesk/releases";

const MIN_APK_BYTES: u64 = 1_048_576;
pub const MAX_APK_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_GITHUB_RELEASE_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIDECAR_SHA256_BYTES: u64 = 64 * 1024;
const STALE_PART_MAX_AGE: Duration = Duration::from_secs(10 * 60);

static UPDATER_HTTP_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .tcp_nodelay(true)
        .pool_max_idle_per_host(2)
        .user_agent(format!("HiResDesk-AndroidDAP-Updater/{CURRENT_APP_VERSION}"))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

struct PartFileCleanupGuard<'a> {
    path: &'a Path,
    committed: bool,
}

impl Drop for PartFileCleanupGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(self.path);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApkDownloadResult {
    pub apk_path: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub version: String,
}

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
// Pure-Rust FIPS 180-4 / RFC 6234 Streaming SHA-256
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
// Version, Asset Matching & APK Integrity Helpers
// ============================================================================

/// Normalize version strings (`"1.0"`, `"v1.0.0"`, `"dap-v3.0.0"`, `"version 1.2.3-rc1"`) into `(major, minor, patch)`.
pub fn parse_semver_tuple(raw: &str) -> (u32, u32, u32) {
    let mut s = raw.trim();
    for prefix in [
        "hiresdesk-dap-",
        "hiresdesk-dap_",
        "android-dap-",
        "android-",
        "android_",
        "dap-",
        "dap_",
        "version",
    ] {
        if s.as_bytes()
            .get(..prefix.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
        {
            s = s[prefix.len()..].trim();
            break;
        }
    }
    s = s.trim_start_matches(['v', 'V', '-', '_', ' ']);
    if !s.as_bytes().first().is_some_and(|b| b.is_ascii_digit()) {
        return (0, 0, 0);
    }

    let mut parts = [0u32; 3];
    for (idx, seg) in s.split('.').take(3).enumerate() {
        let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<u32>() {
            parts[idx] = n;
        }
    }
    (parts[0], parts[1], parts[2])
}

pub fn format_display_version(raw: &str) -> String {
    let (maj, min, pat) = parse_semver_tuple(raw);
    format!("{maj}.{min}.{pat}")
}

pub fn parse_github_sha256_digest(raw: Option<&str>) -> Option<String> {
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

pub fn is_allowed_github_download_url(raw: &str) -> bool {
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

/// Select the best Android `.apk` asset from a GitHub Release asset list.
fn select_apk_asset(assets: &[GitHubAsset]) -> Option<&GitHubAsset> {
    assets
        .iter()
        .find(|a| {
            let l = a.name.to_ascii_lowercase();
            l.ends_with(".apk") && (l.contains("arm64") || l.contains("dap") || l.contains("android"))
        })
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".apk"))
        })
}

/// Select the best `.sha256` sidecar asset corresponding to `apk_asset` when GitHub Release JSON
/// `digest` is null/empty. Never selects Windows `.exe.sha256` sidecars.
fn select_sha256_sidecar_asset<'a>(
    assets: &'a [GitHubAsset],
    apk_asset: &GitHubAsset,
) -> Option<&'a GitHubAsset> {
    let apk_lower = apk_asset.name.to_ascii_lowercase();
    let apk_stem = apk_lower.strip_suffix(".apk").unwrap_or(&apk_lower);

    let is_sha256_asset = |name_lower: &str| {
        name_lower.ends_with(".sha256")
            || name_lower.ends_with(".sha256sum")
            || name_lower.ends_with(".sha256.txt")
            || name_lower == "sha256sums"
            || name_lower == "sha256sums.txt"
    };

    // 1. Exact `<apk_name>.sha256` / `.sha256sum` / `.sha256.txt`
    if let Some(exact) = assets.iter().find(|a| {
        let l = a.name.to_ascii_lowercase();
        l == format!("{apk_lower}.sha256")
            || l == format!("{apk_lower}.sha256sum")
            || l == format!("{apk_lower}.sha256.txt")
            || l == format!("{apk_stem}.sha256")
    }) {
        return Some(exact);
    }

    // 2. DAP / Android / APK-named checksum file
    if let Some(named) = assets.iter().find(|a| {
        let l = a.name.to_ascii_lowercase();
        is_sha256_asset(&l)
            && !l.contains(".exe")
            && (l.contains("apk") || l.contains("dap") || l.contains("android"))
    }) {
        return Some(named);
    }

    // 3. Generic SHA256SUMS file or sole non-.exe `.sha256` asset
    let candidates: Vec<&GitHubAsset> = assets
        .iter()
        .filter(|a| {
            let l = a.name.to_ascii_lowercase();
            is_sha256_asset(&l) && !l.contains(".exe")
        })
        .collect();
    if let Some(sums) = candidates.iter().copied().find(|a| {
        let l = a.name.to_ascii_lowercase();
        l == "sha256sums" || l == "sha256sums.txt"
    }) {
        return Some(sums);
    }
    if candidates.len() == 1 {
        return Some(candidates[0]);
    }
    None
}

/// Parse a `.sha256` / `sha256sum` sidecar text body to extract the 64-hex SHA-256 digest for
/// `apk_file_name`. Supports bare hex, `sha256:<hex>`, `SHA256 (<file>) = <hex>`, and multi-line
/// `<hex>  <filename>` formats.
pub fn parse_sha256_sidecar_text(content: &str, apk_file_name: &str) -> Option<String> {
    let target_lower = apk_file_name.trim().to_ascii_lowercase();
    let mut single_unnamed_or_generic: Option<String> = None;
    let mut digest_line_count = 0usize;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // OpenSSL/BSD style: `SHA256 (file.apk) = <64-hex>`
        if let Some((lhs, rhs)) = line.split_once('=') {
            if lhs.to_ascii_uppercase().starts_with("SHA256") {
                if let Some(hex) = parse_github_sha256_digest(Some(rhs.trim())) {
                    digest_line_count += 1;
                    let lhs_lower = lhs.to_ascii_lowercase();
                    if lhs_lower.contains(&target_lower) {
                        return Some(hex);
                    }
                    if !lhs_lower.contains(".exe") {
                        single_unnamed_or_generic = Some(hex);
                    }
                    continue;
                }
            }
        }

        // Bare hex or `sha256:<hex>`
        if let Some(hex) = parse_github_sha256_digest(Some(line)) {
            digest_line_count += 1;
            single_unnamed_or_generic = Some(hex);
            continue;
        }

        // GNU `sha256sum` style: `<64-hex>  *?<filename>`
        let mut parts = line.splitn(2, |c: char| c.is_ascii_whitespace());
        if let Some(first) = parts.next() {
            if let Some(hex) = parse_github_sha256_digest(Some(first)) {
                digest_line_count += 1;
                if let Some(rest) = parts.next() {
                    let fname = rest.trim().trim_start_matches('*').trim();
                    let fname_base = fname
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or(fname)
                        .to_ascii_lowercase();
                    if fname_base == target_lower {
                        return Some(hex);
                    }
                    if !fname_base.ends_with(".exe") && fname_base.ends_with(".apk") {
                        single_unnamed_or_generic.get_or_insert(hex);
                    }
                } else {
                    single_unnamed_or_generic = Some(hex);
                }
            }
        }
    }

    if digest_line_count == 1 {
        single_unnamed_or_generic
    } else {
        None
    }
}

/// Extract a SemVer `(major, minor, patch)` tuple from a cached APK filename such as
/// `"HiResDesk-DAP-5.0.0.apk"`, `"HiResDesk-DAP-v5.1.0-arm64.apk"`, or
/// `"HiResDesk-arm64-v8a-v5.2.0.apk"` (ignoring ABI tokens like `v8a`).
fn parse_apk_filename_semver(file_name: &str) -> (u32, u32, u32) {
    let stem = if file_name.len() >= 4
        && file_name[file_name.len() - 4..].eq_ignore_ascii_case(".apk")
    {
        &file_name[..file_name.len() - 4]
    } else {
        file_name
    };

    let direct = parse_semver_tuple(stem);
    if direct != (0, 0, 0) {
        return direct;
    }

    let bytes = stem.as_bytes();
    for i in 0..bytes.len() {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if !prev_ok {
            continue;
        }
        let mut j = i;
        if matches!(bytes[j], b'v' | b'V') {
            j += 1;
        }
        let digit_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > digit_start
            && j + 1 < bytes.len()
            && bytes[j] == b'.'
            && bytes[j + 1].is_ascii_digit()
        {
            let parsed = parse_semver_tuple(&stem[i..]);
            if parsed != (0, 0, 0) {
                return parsed;
            }
        }
    }
    (0, 0, 0)
}

/// Remove stale `*.part` files older than 10 minutes and any cached `*.apk` whose parsed
/// SemVer tuple is `<= parse_semver_tuple(current_version)` so already-installed APKs
/// never linger on internal UFS storage.
pub fn sweep_installed_and_partial_apks(updates_dir: &Path, current_version: &str) -> u32 {
    sweep_installed_and_partial_apks_with_max_age(updates_dir, current_version, STALE_PART_MAX_AGE)
}

fn sweep_installed_and_partial_apks_with_max_age(
    updates_dir: &Path,
    current_version: &str,
    max_part_age: Duration,
) -> u32 {
    let Ok(entries) = fs::read_dir(updates_dir) else {
        return 0;
    };
    let current_tuple = parse_semver_tuple(current_version);
    let now = SystemTime::now();
    let mut removed = 0u32;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();

        if lower.ends_with(".part") {
            let is_stale = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mtime| now.duration_since(mtime).ok())
                .map(|age| age > max_part_age)
                .unwrap_or(false);
            if is_stale && fs::remove_file(&path).is_ok() {
                removed = removed.saturating_add(1);
            }
        } else if lower.ends_with(".apk") {
            let apk_tuple = parse_apk_filename_semver(name);
            if apk_tuple <= current_tuple && fs::remove_file(&path).is_ok() {
                removed = removed.saturating_add(1);
            }
        }
    }
    removed
}

/// Remove stale `.apk` and `.part` files inside `updates_dir` before staging a new update.
pub fn sweep_old_update_apks(updates_dir: &Path, keep_file_name: Option<&str>) -> u32 {
    let Ok(entries) = fs::read_dir(updates_dir) else {
        return 0;
    };
    let mut removed = 0u32;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if keep_file_name.map(|k| k == name).unwrap_or(false) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".apk") || lower.ends_with(".apk.part") || lower.ends_with(".part") {
            if fs::remove_file(&path).is_ok() {
                removed = removed.saturating_add(1);
            }
        }
    }
    removed
}

fn is_non_android_release_tag(tag: &str) -> bool {
    let lower = tag.trim().to_ascii_lowercase();
    lower.contains("desktop")
        || lower.contains("windows")
        || lower.starts_with("win-")
        || lower.starts_with("win_")
        || lower.contains("macos")
        || lower.contains("darwin")
        || lower.contains("linux")
}

/// Select the highest-semver non-draft GitHub Release that contains an Android `.apk` asset,
/// strictly ignoring Windows Desktop releases (e.g., `4.0` non-DAP tags or `.exe`-only releases).
fn select_best_apk_release(releases: Vec<GitHubRelease>) -> Option<GitHubRelease> {
    let mut best: Option<GitHubRelease> = None;
    for r in releases {
        if r.draft || is_non_android_release_tag(&r.tag_name) || select_apk_asset(&r.assets).is_none()
        {
            continue;
        }
        let r_ver = parse_semver_tuple(&r.tag_name);
        let should_replace = match &best {
            None => true,
            Some(cur) => r_ver > parse_semver_tuple(&cur.tag_name),
        };
        if should_replace {
            best = Some(r);
        }
    }
    best
}

/// Verify downloaded Android `.apk` size, optional GitHub SHA-256 digest, ZIP `PK\x03\x04` header,
/// and presence of `AndroidManifest.xml` inside the APK archive.
pub fn validate_downloaded_apk(
    path: &Path,
    expected_size: u64,
    expected_sha256: Option<&str>,
    actual_sha256: &str,
) -> AppResult<()> {
    validate_downloaded_apk_with_min_size(path, expected_size, expected_sha256, actual_sha256, MIN_APK_BYTES)
}

fn validate_downloaded_apk_with_min_size(
    path: &Path,
    expected_size: u64,
    expected_sha256: Option<&str>,
    actual_sha256: &str,
    min_bytes: u64,
) -> AppResult<()> {
    let meta = fs::metadata(path)
        .map_err(|e| AppError::Io(format!("无法读取更新 APK 元数据: {e}")))?;
    let actual_size = meta.len();
    if actual_size < min_bytes {
        return Err(AppError::SecurityViolation(format!(
            "下载的 APK 文件异常偏小 ({actual_size} 字节)，已中止安装"
        )));
    }
    if expected_size > 0 && actual_size != expected_size {
        return Err(AppError::SecurityViolation(format!(
            "下载 APK 大小不完整（预期 {expected_size} 字节，实际 {actual_size} 字节）"
        )));
    }
    if let Some(expected_hex) = expected_sha256 {
        let norm_expected = expected_hex.trim().to_ascii_lowercase();
        let norm_actual = actual_sha256.trim().to_ascii_lowercase();
        if !norm_expected.is_empty() && norm_expected != norm_actual {
            return Err(AppError::SecurityViolation(format!(
                "APK SHA-256 校验失败（预期 {}...，实际 {}...）",
                &norm_expected[..norm_expected.len().min(12)],
                &norm_actual[..norm_actual.len().min(12)]
            )));
        }
    }

    let mut file = File::open(path)
        .map_err(|e| AppError::Io(format!("无法打开 APK 校验文件头: {e}")))?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|e| AppError::Io(format!("读取 APK 文件头失败: {e}")))?;
    if &magic != b"PK\x03\x04" {
        return Err(AppError::SecurityViolation(
            "更新包不是有效的 Android APK / ZIP 归档（缺少 PK 文件头）".to_string(),
        ));
    }

    // Verify APK ZIP central directory contains `AndroidManifest.xml` without decompressing it
    let zip_file = File::open(path)
        .map_err(|e| AppError::Io(format!("无法验证 APK ZIP 结构: {e}")))?;
    let archive = zip::ZipArchive::new(zip_file)
        .map_err(|e| AppError::SecurityViolation(format!("APK ZIP 归档损坏: {e}")))?;
    if !archive.file_names().any(|name| name == "AndroidManifest.xml") {
        return Err(AppError::SecurityViolation(
            "更新包缺少 AndroidManifest.xml，拒绝安装".to_string(),
        ));
    }

    Ok(())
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
    http: reqwest::Client,
    cache_dir: PathBuf,
    sink: Arc<dyn EventSink>,
    current_version: String,
    busy: AtomicBool,
}

impl UpdaterService {
    pub fn new(
        cache_dir: PathBuf,
        sink: Arc<dyn EventSink>,
        current_version: Option<String>,
    ) -> AppResult<Self> {
        let ver = current_version
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| CURRENT_APP_VERSION.to_string());
        let updates_dir = cache_dir.join("updates");
        let swept = sweep_installed_and_partial_apks(&updates_dir, &ver);
        if swept > 0 {
            info!(
                "UpdaterService startup swept {swept} installed/partial APK file(s) from {}",
                updates_dir.display()
            );
        }
        let http = UPDATER_HTTP_CLIENT.clone();

        Ok(Self {
            http,
            cache_dir,
            sink,
            current_version: ver,
            busy: AtomicBool::new(false),
        })
    }

    fn emit_progress(&self, ev: &AppUpdateProgressEvent) {
        emit_event(self.sink.as_ref(), "updater:progress", ev);
    }

    async fn fetch_latest_release(&self) -> AppResult<Option<GitHubRelease>> {
        let list_resp = self
            .http
            .get(GITHUB_RELEASES_LIST_API)
            .timeout(Duration::from_secs(25))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| AppError::Network(format!("连接 GitHub 检查更新失败: {e}")))?;

        let list_status = list_resp.status();
        if list_status.is_success() {
            let raw = crate::read_http_bytes_bounded(
                list_resp,
                MAX_GITHUB_RELEASE_JSON_BYTES,
                "GitHub Release JSON",
            )
            .await?;
            let releases = serde_json::from_slice::<Vec<GitHubRelease>>(&raw)
                .map_err(|e| AppError::Parse(format!("解析 GitHub 发布列表失败: {e}")))?;
            let page_full = releases.len() >= 20;
            if let Some(best) = select_best_apk_release(releases) {
                return Ok(Some(best));
            }
            if !page_full {
                return Ok(None);
            }
        } else if list_status.as_u16() == 404 {
            return Ok(None);
        } else {
            return Err(AppError::Network(format!(
                "GitHub 发布接口返回 HTTP {}",
                list_status.as_u16()
            )));
        }

        // Fallback when all 20 items on page 1 were non-APK releases: check `/releases/latest`
        let latest_resp = self
            .http
            .get(GITHUB_LATEST_RELEASE_API)
            .timeout(Duration::from_secs(25))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| AppError::Network(format!("获取 GitHub 最新 Release 失败: {e}")))?;

        if latest_resp.status().is_success() {
            let raw = crate::read_http_bytes_bounded(
                latest_resp,
                MAX_GITHUB_RELEASE_JSON_BYTES,
                "GitHub 最新 Release JSON",
            )
            .await?;
            let latest = serde_json::from_slice::<GitHubRelease>(&raw)
                .map_err(|e| AppError::Parse(format!("解析 GitHub Release 元数据失败: {e}")))?;
            return Ok(select_best_apk_release(vec![latest]));
        }
        if latest_resp.status().as_u16() == 404 {
            return Ok(None);
        }

        Err(AppError::Network(format!(
            "GitHub API 返回状态码 HTTP {}",
            latest_resp.status().as_u16()
        )))
    }

    /// Check `bwins0668/HIFIdesk` GitHub Releases for a newer Android `.apk` release.
    pub async fn check_update(&self) -> AppResult<AppUpdateCheckResult> {
        let updates_dir = self.cache_dir.join("updates");
        let swept = sweep_installed_and_partial_apks(&updates_dir, &self.current_version);
        if swept > 0 {
            info!(
                "UpdaterService check_update swept {swept} installed/partial APK file(s) from {}",
                updates_dir.display()
            );
        }

        let current_version = format_display_version(&self.current_version);
        self.emit_progress(&AppUpdateProgressEvent {
            stage: "checking".to_string(),
            progress: 0.0,
            downloaded_bytes: 0,
            total_bytes: 0,
            speed_bytes_per_sec: 0,
            current_version: current_version.clone(),
            latest_version: None,
            message: format!("正在检查 GitHub ({GITHUB_OWNER}/{GITHUB_REPO}) 最新 APK 版本..."),
        });

        let release_opt = match self.fetch_latest_release().await {
            Ok(opt) => opt,
            Err(err) => {
                self.emit_progress(&AppUpdateProgressEvent {
                    stage: "failed".to_string(),
                    progress: 0.0,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                    speed_bytes_per_sec: 0,
                    current_version,
                    latest_version: None,
                    message: err.to_string(),
                });
                return Err(err);
            }
        };

        let Some(release) = release_opt else {
            self.emit_progress(&AppUpdateProgressEvent {
                stage: "upToDate".to_string(),
                progress: 100.0,
                downloaded_bytes: 0,
                total_bytes: 0,
                speed_bytes_per_sec: 0,
                current_version: current_version.clone(),
                latest_version: Some(current_version.clone()),
                message: format!("当前已是最新版本 (v{current_version})"),
            });
            return Ok(AppUpdateCheckResult {
                current_version: current_version.clone(),
                latest_version: current_version,
                has_update: false,
                asset_name: None,
                asset_size: 0,
                download_url: None,
                expected_sha256: None,
                release_url: GITHUB_RELEASES_HTML_URL.to_string(),
                published_at: None,
            });
        };

        let latest_version = format_display_version(&release.tag_name);
        let selected_asset = select_apk_asset(&release.assets);
        let has_update =
            parse_semver_tuple(&release.tag_name) > parse_semver_tuple(&self.current_version)
                && selected_asset.is_some();

        let release_url = if release.html_url.trim().is_empty() {
            GITHUB_RELEASES_HTML_URL.to_string()
        } else {
            release.html_url
        };

        if !has_update {
            self.emit_progress(&AppUpdateProgressEvent {
                stage: "upToDate".to_string(),
                progress: 100.0,
                downloaded_bytes: 0,
                total_bytes: 0,
                speed_bytes_per_sec: 0,
                current_version: current_version.clone(),
                latest_version: Some(latest_version.clone()),
                message: format!("当前已是最新版本 (v{current_version})"),
            });
        }

        let mut expected_sha256 =
            selected_asset.and_then(|a| parse_github_sha256_digest(a.digest.as_deref()));
        if expected_sha256.is_none() {
            if let Some(apk_asset) = selected_asset {
                if let Some(sidecar) = select_sha256_sidecar_asset(&release.assets, apk_asset) {
                    if is_allowed_github_download_url(&sidecar.browser_download_url)
                        && (sidecar.size == 0 || sidecar.size <= MAX_SIDECAR_SHA256_BYTES)
                    {
                        expected_sha256 = self
                            .fetch_sha256_sidecar(&sidecar.browser_download_url, &apk_asset.name)
                            .await;
                    }
                }
            }
        }

        Ok(AppUpdateCheckResult {
            current_version,
            latest_version,
            has_update,
            asset_name: selected_asset.map(|a| a.name.clone()),
            asset_size: selected_asset.map(|a| a.size).unwrap_or(0),
            download_url: selected_asset.map(|a| a.browser_download_url.clone()),
            expected_sha256,
            release_url,
            published_at: release.published_at,
        })
    }

    async fn fetch_sha256_sidecar(&self, url: &str, apk_file_name: &str) -> Option<String> {
        let resp = self
            .http
            .get(url)
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = crate::read_http_bytes_bounded(
            resp,
            MAX_SIDECAR_SHA256_BYTES as usize,
            "SHA256 校验文件",
        )
        .await
        .ok()?;
        let text = String::from_utf8_lossy(&bytes);
        parse_sha256_sidecar_text(&text, apk_file_name)
    }

    /// Download and FIPS 180-4 SHA-256 verify an Android `.apk` from an allowed GitHub HTTPS URL.
    pub async fn download_apk(
        &self,
        download_url: &str,
        expected_sha256: Option<&str>,
        expected_size: u64,
        asset_name: Option<&str>,
        latest_version: Option<&str>,
    ) -> AppResult<ApkDownloadResult> {
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(AppError::InvalidInput(
                "APK 更新下载正在进行中，请稍候".to_string(),
            ));
        }
        let _guard = BusyResetGuard(&self.busy);

        if !is_allowed_github_download_url(download_url) {
            return Err(AppError::SecurityViolation(format!(
                "拒绝从非 GitHub HTTPS 地址下载 APK: {download_url}"
            )));
        }

        let current_version = format_display_version(&self.current_version);
        let ver_label = latest_version
            .map(format_display_version)
            .unwrap_or_else(|| "latest".to_string());

        let updates_dir = self.cache_dir.join("updates");
        fs::create_dir_all(&updates_dir)
            .map_err(|e| AppError::Io(format!("创建 APK 更新缓存目录失败: {e}")))?;

        // Sweep any old downloaded `.apk` and `.apk.part` files before staging the new update.
        let swept = sweep_old_update_apks(&updates_dir, None);
        if swept > 0 {
            info!("Swept {swept} stale APK update file(s) from {}", updates_dir.display());
        }

        let safe_name: String = asset_name
            .filter(|n| !n.trim().is_empty())
            .map(|n| {
                n.chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect()
            })
            .unwrap_or_else(|| format!("HiResDesk-DAP-{ver_label}.apk"));
        let final_name = if safe_name.to_ascii_lowercase().ends_with(".apk") {
            safe_name
        } else {
            format!("{safe_name}.apk")
        };

        let part_path = updates_dir.join(format!("{final_name}.part"));
        let staged_path = updates_dir.join(&final_name);
        let _ = fs::remove_file(&part_path);

        info!("Downloading Android DAP APK update v{ver_label} from {download_url}");

        let resp = self
            .http
            .get(download_url)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("下载 APK 更新包失败: {e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "下载 APK 更新包返回 HTTP {}",
                resp.status().as_u16()
            )));
        }

        let total_bytes = resp
            .content_length()
            .filter(|&n| n > 0)
            .unwrap_or(expected_size);
        if total_bytes > MAX_APK_DOWNLOAD_BYTES {
            return Err(AppError::InvalidInput(format!(
                "APK 更新包体积异常 ({total_bytes} 字节 > 256 MiB 上限)"
            )));
        }

        // Declared BEFORE `writer` so reverse drop order closes the file handle first and
        // unconditionally cleans up `*.apk.part` on any write/flush/sync/validation error.
        let mut part_guard = PartFileCleanupGuard {
            path: &part_path,
            committed: false,
        };
        let mut writer = BufWriter::with_capacity(
            64 * 1024,
            File::create(&part_path)
                .map_err(|e| AppError::Io(format!("创建临时 APK 文件失败: {e}")))?,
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
                    let app_err = AppError::Network(format!("下载 APK 数据流中断: {err}"));
                    self.emit_progress(&AppUpdateProgressEvent {
                        stage: "failed".to_string(),
                        progress: 0.0,
                        downloaded_bytes,
                        total_bytes,
                        speed_bytes_per_sec: 0,
                        current_version: current_version.clone(),
                        latest_version: Some(ver_label.clone()),
                        message: app_err.to_string(),
                    });
                    return Err(app_err);
                }
            };

            let next_total = downloaded_bytes.saturating_add(chunk.len() as u64);
            if next_total > MAX_APK_DOWNLOAD_BYTES {
                drop(writer);
                let app_err = AppError::InvalidInput(format!(
                    "APK 更新包流式写入超过 256 MiB 上限 ({next_total} 字节)"
                ));
                self.emit_progress(&AppUpdateProgressEvent {
                    stage: "failed".to_string(),
                    progress: 0.0,
                    downloaded_bytes,
                    total_bytes,
                    speed_bytes_per_sec: 0,
                    current_version: current_version.clone(),
                    latest_version: Some(ver_label.clone()),
                    message: app_err.to_string(),
                });
                return Err(app_err);
            }

            writer
                .write_all(&chunk)
                .map_err(|e| AppError::Io(format!("写入 APK 缓存失败: {e}")))?;
            hasher.update(&chunk);
            downloaded_bytes = next_total;

            if last_emit.elapsed() >= Duration::from_millis(120) {
                let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
                let speed = (downloaded_bytes as f64 / elapsed) as u64;
                let progress = if total_bytes > 0 {
                    ((downloaded_bytes as f64 / total_bytes as f64) * 94.0).clamp(1.0, 94.0)
                } else {
                    45.0
                };
                self.emit_progress(&AppUpdateProgressEvent {
                    stage: "downloading".to_string(),
                    progress,
                    downloaded_bytes,
                    total_bytes,
                    speed_bytes_per_sec: speed,
                    current_version: current_version.clone(),
                    latest_version: Some(ver_label.clone()),
                    message: format!("正在下载新版本 APK v{ver_label}..."),
                });
                last_emit = Instant::now();
            }
        }

        writer
            .flush()
            .map_err(|e| AppError::Io(format!("刷新 APK 磁盘缓存失败: {e}")))?;
        let part_file = writer
            .into_inner()
            .map_err(|e| AppError::Io(format!("刷新 APK 磁盘缓存失败: {}", e.error())))?;
        part_file
            .sync_all()
            .map_err(|e| AppError::Io(format!("落盘同步 APK 临时文件失败: {e}")))?;
        drop(part_file);

        let actual_sha256 = hasher.finalize_hex();
        self.emit_progress(&AppUpdateProgressEvent {
            stage: "verifying".to_string(),
            progress: 96.0,
            downloaded_bytes,
            total_bytes,
            speed_bytes_per_sec: 0,
            current_version: current_version.clone(),
            latest_version: Some(ver_label.clone()),
            message: "正在校验 FIPS 180-4 SHA-256 与 APK 签名结构...".to_string(),
        });

        let norm_expected = parse_github_sha256_digest(expected_sha256);
        if let Err(err) = validate_downloaded_apk(
            &part_path,
            expected_size,
            norm_expected.as_deref(),
            &actual_sha256,
        ) {
            self.emit_progress(&AppUpdateProgressEvent {
                stage: "failed".to_string(),
                progress: 0.0,
                downloaded_bytes,
                total_bytes,
                speed_bytes_per_sec: 0,
                current_version: current_version.clone(),
                latest_version: Some(ver_label.clone()),
                message: err.to_string(),
            });
            return Err(err);
        }

        if staged_path.exists() {
            let _ = fs::remove_file(&staged_path);
        }
        fs::rename(&part_path, &staged_path)
            .map_err(|e| AppError::Io(format!("提交已校验 APK 文件失败: {e}")))?;
        part_guard.committed = true;

        let final_size = fs::metadata(&staged_path)
            .map(|m| m.len())
            .unwrap_or(downloaded_bytes);

        self.emit_progress(&AppUpdateProgressEvent {
            stage: "applying".to_string(),
            progress: 100.0,
            downloaded_bytes: final_size,
            total_bytes: final_size,
            speed_bytes_per_sec: 0,
            current_version,
            latest_version: Some(ver_label.clone()),
            message: format!("SHA-256 校验通过，正在拉起系统安装器热更新 v{ver_label}..."),
        });

        Ok(ApkDownloadResult {
            apk_path: staged_path.to_string_lossy().into_owned(),
            sha256: actual_sha256,
            size_bytes: final_size,
            version: ver_label,
        })
    }

    /// Convenience helper: check GitHub Release and immediately download + verify the APK if newer.
    pub async fn check_and_download_apk(&self) -> AppResult<(AppUpdateCheckResult, Option<ApkDownloadResult>)> {
        let info = self.check_update().await?;
        if !info.has_update {
            return Ok((info, None));
        }
        let url = info
            .download_url
            .clone()
            .ok_or_else(|| AppError::NotFound("最新 Release 缺少 .apk 附件".to_string()))?;
        let dl = self
            .download_apk(
                &url,
                info.expected_sha256.as_deref(),
                info.asset_size,
                info.asset_name.as_deref(),
                Some(&info.latest_version),
            )
            .await?;
        Ok((info, Some(dl)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    #[test]
    fn test_sha256_nist_vectors() {
        assert_eq!(
            Sha256::new().finalize_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            h.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut h2 = Sha256::new();
        let msg = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        h2.update(&msg[..17]);
        h2.update(&msg[17..]);
        assert_eq!(
            h2.finalize_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn test_apk_asset_selection_semver_and_integrity_validation() {
        assert_eq!(parse_semver_tuple("v1.2.0"), (1, 2, 0));
        assert!(parse_semver_tuple("v1.1.0") > parse_semver_tuple("1.0.0"));
        assert!(is_allowed_github_download_url(
            "https://github.com/bwins0668/HIFIdesk/releases/download/v1.1.0/HiResDesk-DAP-arm64.apk"
        ));
        assert!(!is_allowed_github_download_url("http://evil.invalid/a.apk"));

        let assets = vec![
            GitHubAsset {
                name: "HiResDesk-Portable.exe".to_string(),
                size: 50_000_000,
                browser_download_url: "https://github.com/bwins0668/HIFIdesk/releases/download/v1.1/a.exe".to_string(),
                digest: None,
            },
            GitHubAsset {
                name: "HiResDesk-DAP-arm64-v8a.apk".to_string(),
                size: 18_000_000,
                browser_download_url: "https://github.com/bwins0668/HIFIdesk/releases/download/v1.1/app.apk".to_string(),
                digest: Some("sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string()),
            },
        ];
        let picked = select_apk_asset(&assets).unwrap();
        assert_eq!(picked.name, "HiResDesk-DAP-arm64-v8a.apk");

        // Build a minimal valid ZIP containing AndroidManifest.xml and test SHA-256 verification
        let dir = tempfile::tempdir().unwrap();
        let apk_path = dir.path().join("valid.apk");
        {
            let f = File::create(&apk_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("AndroidManifest.xml", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"<manifest package=\"net.cnhifi.hiresdap\"/>")
                .unwrap();
            zw.finish().unwrap();
        }
        let bytes = fs::read(&apk_path).unwrap();
        let mut h = Sha256::new();
        h.update(&bytes);
        let digest = h.finalize_hex();

        assert!(validate_downloaded_apk_with_min_size(
            &apk_path,
            bytes.len() as u64,
            Some(&digest),
            &digest,
            64,
        )
        .is_ok());

        let bad_digest = "f".repeat(64);
        assert!(matches!(
            validate_downloaded_apk_with_min_size(
                &apk_path,
                bytes.len() as u64,
                Some(&bad_digest),
                &digest,
                64,
            ),
            Err(AppError::SecurityViolation(_))
        ));
    }

    #[test]
    fn test_format_display_version_preserves_full_three_part_semver() {
        assert_eq!(format_display_version("3.0.0"), "3.0.0");
        assert_eq!(format_display_version("v3.0.0"), "3.0.0");
        assert_eq!(format_display_version("v3.0"), "3.0.0");
        assert_eq!(format_display_version("dap-v3.0.0"), "3.0.0");
        assert_eq!(format_display_version("4.0.0"), "4.0.0");
        assert_eq!(format_display_version("v4.0.0"), "4.0.0");
        assert_eq!(format_display_version("v4.0"), "4.0.0");
        assert_eq!(format_display_version("dap-v4.0.0"), "4.0.0");
        assert_eq!(format_display_version("v4.1.2-rc1"), "4.1.2");

        // SemVer tuple comparison remains identical across 2-part and 3-part tags
        assert_eq!(parse_semver_tuple("v3.0"), parse_semver_tuple("v3.0.0"));
        assert_eq!(parse_semver_tuple("v3.0"), parse_semver_tuple("3.0.0"));
        assert_eq!(parse_semver_tuple("v4.0"), parse_semver_tuple("v4.0.0"));
        assert!(parse_semver_tuple("v4.0.0") > parse_semver_tuple("v3.0.0"));
        assert!(parse_semver_tuple("v4.0.0") > parse_semver_tuple("v3.0"));
    }

    #[test]
    fn test_select_best_apk_release_mixed_platform_ignores_windows_exe() {
        assert_eq!(CURRENT_APP_VERSION, "17.0.0");
        assert!(GITHUB_RELEASES_LIST_API.ends_with("per_page=20"));
        assert_eq!(parse_semver_tuple("dap-v3.0.0"), (3, 0, 0));
        assert_eq!(parse_semver_tuple("dap-v4.0.0"), (4, 0, 0));

        let sidecar_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sidecar_hex_exe = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
        let sums_txt = format!(
            "{sidecar_hex_exe}  HiResDesk-Portable.exe\n{sidecar_hex} *HiResDesk-DAP-v3.1.0-arm64.apk\n"
        );
        assert_eq!(
            parse_sha256_sidecar_text(&sums_txt, "HiResDesk-DAP-v3.1.0-arm64.apk").as_deref(),
            Some(sidecar_hex)
        );
        assert_eq!(
            parse_sha256_sidecar_text(sidecar_hex, "HiResDesk-DAP-v3.1.0-arm64.apk").as_deref(),
            Some(sidecar_hex)
        );
        assert_eq!(
            parse_sha256_sidecar_text(
                &format!("SHA256 (HiResDesk-DAP-v3.1.0-arm64.apk) = {sidecar_hex}"),
                "HiResDesk-DAP-v3.1.0-arm64.apk"
            )
            .as_deref(),
            Some(sidecar_hex)
        );

        let sweep_dir = tempfile::tempdir().unwrap();
        fs::write(sweep_dir.path().join("old.apk"), b"old").unwrap();
        fs::write(sweep_dir.path().join("stale.apk.part"), b"part").unwrap();
        fs::write(sweep_dir.path().join("notes.txt"), b"keep").unwrap();
        assert_eq!(sweep_old_update_apks(sweep_dir.path(), None), 2);
        assert!(!sweep_dir.path().join("old.apk").exists());
        assert!(!sweep_dir.path().join("stale.apk.part").exists());
        assert!(sweep_dir.path().join("notes.txt").exists());

        let releases = vec![
            GitHubRelease {
                tag_name: "4.0".to_string(),
                draft: false,
                html_url: "https://github.com/bwins0668/HIFIdesk/releases/tag/4.0".to_string(),
                published_at: Some("2026-12-20T00:00:00Z".to_string()),
                assets: vec![GitHubAsset {
                    name: "HiResDesk-Portable.exe".to_string(),
                    size: 52_000_000,
                    browser_download_url:
                        "https://github.com/bwins0668/HIFIdesk/releases/download/4.0/HiResDesk-Portable.exe"
                            .to_string(),
                    digest: None,
                }],
            },
            GitHubRelease {
                tag_name: "v1.1.0".to_string(),
                draft: false,
                html_url: "https://github.com/bwins0668/HIFIdesk/releases/tag/v1.1.0".to_string(),
                published_at: Some("2026-12-25T00:00:00Z".to_string()),
                assets: vec![GitHubAsset {
                    name: "HiResDesk-DAP-v1.1.0-arm64.apk".to_string(),
                    size: 19_500_000,
                    browser_download_url:
                        "https://github.com/bwins0668/HIFIdesk/releases/download/v1.1.0/HiResDesk-DAP-v1.1.0-arm64.apk"
                            .to_string(),
                    digest: None,
                }],
            },
            GitHubRelease {
                tag_name: "v1.0.0".to_string(),
                draft: false,
                html_url: "https://github.com/bwins0668/HIFIdesk/releases/tag/v1.0.0".to_string(),
                published_at: Some("2026-12-01T00:00:00Z".to_string()),
                assets: vec![GitHubAsset {
                    name: "HiResDesk-DAP-v1.0.0-arm64.apk".to_string(),
                    size: 18_000_000,
                    browser_download_url:
                        "https://github.com/bwins0668/HIFIdesk/releases/download/v1.0.0/HiResDesk-DAP-v1.0.0-arm64.apk"
                            .to_string(),
                    digest: None,
                }],
            },
        ];

        let selected = select_best_apk_release(releases).expect("must select an APK release");
        assert_eq!(selected.tag_name, "v1.1.0");
        assert_eq!(
            select_apk_asset(&selected.assets).unwrap().name,
            "HiResDesk-DAP-v1.1.0-arm64.apk"
        );

        let windows_and_draft_only = vec![
            GitHubRelease {
                tag_name: "4.0".to_string(),
                draft: false,
                html_url: String::new(),
                published_at: None,
                assets: vec![GitHubAsset {
                    name: "HiResDesk-Portable.exe".to_string(),
                    size: 52_000_000,
                    browser_download_url: String::new(),
                    digest: None,
                }],
            },
            GitHubRelease {
                tag_name: "v2.0.0".to_string(),
                draft: true,
                html_url: String::new(),
                published_at: None,
                assets: vec![GitHubAsset {
                    name: "HiResDesk-DAP-v2.0.0-arm64.apk".to_string(),
                    size: 20_000_000,
                    browser_download_url: String::new(),
                    digest: None,
                }],
            },
        ];
        assert!(select_best_apk_release(windows_and_draft_only).is_none());
    }

    #[test]
    fn test_sweep_installed_and_partial_apks() {
        let dir = tempfile::tempdir().unwrap();
        let updates = dir.path();

        // Already-installed or older APKs (<= 5.0.0) must be removed.
        let installed = updates.join("HiResDesk-DAP-5.0.0.apk");
        let older = updates.join("HiResDesk-DAP-v4.0.0-arm64.apk");
        let unversioned = updates.join("HiResDesk-DAP-latest.apk");
        // Newer APKs (> 5.0.0) must be preserved.
        let newer = updates.join("HiResDesk-DAP-v5.1.0-arm64.apk");
        let newer_abi = updates.join("HiResDesk-arm64-v8a-v5.2.0.apk");
        // Fresh .part file must be preserved under the 10-minute guard.
        let fresh_part = updates.join("HiResDesk-DAP-5.1.0.apk.part");
        let keep_txt = updates.join("notes.txt");

        for p in [
            &installed,
            &older,
            &unversioned,
            &newer,
            &newer_abi,
            &fresh_part,
            &keep_txt,
        ] {
            fs::write(p, b"payload").unwrap();
        }

        let swept = sweep_installed_and_partial_apks(updates, "5.0.0");
        assert_eq!(swept, 3);
        assert!(!installed.exists());
        assert!(!older.exists());
        assert!(!unversioned.exists());
        assert!(newer.exists());
        assert!(newer_abi.exists());
        assert!(fresh_part.exists());
        assert!(keep_txt.exists());

        // When age exceeds threshold, stale .part files are swept too.
        std::thread::sleep(Duration::from_millis(20));
        let swept_stale =
            sweep_installed_and_partial_apks_with_max_age(updates, "5.0.0", Duration::from_millis(5));
        assert_eq!(swept_stale, 1);
        assert!(!fresh_part.exists());
        assert!(newer.exists());
        assert!(newer_abi.exists());
    }
}
