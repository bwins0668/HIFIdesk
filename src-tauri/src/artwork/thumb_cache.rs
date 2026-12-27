//! Native Windows GDI+ 320px cover thumbnail cache with zero external image crates.
//!
//! Large audiophile cover scans (`2000x2000`..`4000x4000`, `16-64 MB` decoded RGBA textures)
//! are downscaled once on disk to `<= 320px` high-quality bicubic JPEGs (`~20-45 KB`,
//! `409.6 KB` decoded RGBA) inside `%LOCALAPPDATA%\HiResDesk\covers\thumbs_320\`.
//! Small covers (`< 100 KB` or `<= 400x400`) bypass thumbnail generation completely and point
//! straight at the original source file.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use md5::{Digest, Md5};

use crate::db::Database;

pub const THUMB_MAX_EDGE: u32 = 320;
pub const SKIP_MAX_EDGE: u32 = 400;
pub const SKIP_MIN_BYTES: u64 = 100 * 1024;
pub const MAX_THUMB_CACHE_BYTES: u64 = 128 * 1024 * 1024;

const HEADER_PROBE_MAX_BYTES: usize = 64 * 1024;
const MEMO_CACHE_MAX_ENTRIES: usize = 16_384;
const PRUNE_INTERVAL_SECS: u64 = 60;
const STALE_TMP_MAX_AGE_SECS: u64 = 10 * 60;
const WORKER_QUEUE_CAPACITY: usize = 4_096;
const MIN_VALID_THUMB_BYTES: u64 = 64;

#[cfg(windows)]
const JPEG_QUALITY: u32 = 88;

static MEMO_CACHE: OnceLock<RwLock<HashMap<String, (u64, i128, String)>>> = OnceLock::new();
static LAST_PRUNE_EPOCH_SECS: AtomicU64 = AtomicU64::new(0);
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct ThumbWarmQueue {
    tx: SyncSender<String>,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

static WARM_QUEUE: OnceLock<Option<ThumbWarmQueue>> = OnceLock::new();

enum ResizeOutcome {
    Generated(String),
    UseOriginal,
    FallbackOriginal,
}

/// Default on-disk directory for 320px cover thumbnails:
/// `%LOCALAPPDATA%\HiResDesk\covers\thumbs_320\`.
pub fn default_thumb_cache_dir() -> PathBuf {
    Database::default_data_dir().join("covers").join("thumbs_320")
}

/// Normalize and filter raw cover path inputs: ignores empty strings and remote HTTP(S) URLs.
fn normalize_source_input(cover_path: Option<&str>) -> Option<&str> {
    let trimmed = cover_path?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return None;
    }
    Some(trimmed)
}

fn normalize_path_key(path: &Path) -> String {
    path.to_string_lossy()
        .trim()
        .replace('/', "\\")
        .to_ascii_lowercase()
}

fn metadata_stamp(meta: &fs::Metadata) -> (u64, i128) {
    let size = meta.len();
    let mtime_nanos = meta
        .modified()
        .ok()
        .map(|t| match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i128,
            Err(e) => -(e.duration().as_nanos() as i128),
        })
        .unwrap_or(0);
    (size, mtime_nanos)
}

fn thumb_cache_key(norm_path_key: &str, file_size: u64, modified_unix_nanos: i128) -> String {
    let payload = format!("{norm_path_key}|{file_size}|{modified_unix_nanos}");
    let mut hasher = Md5::new();
    hasher.update(payload.as_bytes());
    hex::encode(hasher.finalize())
}

fn memo_get(norm_path_key: &str, file_size: u64, mtime_nanos: i128) -> Option<String> {
    let lock = MEMO_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let map = lock.read().ok()?;
    let (cached_size, cached_mtime, cached_out) = map.get(norm_path_key)?;
    if *cached_size == file_size && *cached_mtime == mtime_nanos {
        Some(cached_out.clone())
    } else {
        None
    }
}

fn memo_insert(norm_path_key: String, file_size: u64, mtime_nanos: i128, resolved: String) {
    let lock = MEMO_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(mut map) = lock.write() {
        if map.len() >= MEMO_CACHE_MAX_ENTRIES && !map.contains_key(&norm_path_key) {
            map.clear();
        }
        map.insert(norm_path_key, (file_size, mtime_nanos, resolved));
    }
}

/// Fast zero-crate image header dimension inspector reading at most 64 KiB from `path`.
/// Supports PNG, JPEG (SOF0..SOF3/SOF5..SOF7/SOF9..SOF11/SOF13..SOF15), BMP, GIF, and WebP.
pub(crate) fn probe_image_dimensions_fast(path: &Path) -> Option<(u32, u32)> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(HEADER_PROBE_MAX_BYTES as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.is_empty() {
        return None;
    }
    probe_image_dimensions_bytes(&buf)
}

fn probe_image_dimensions_bytes(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

    // 1. PNG: 8-byte signature + IHDR chunk (width at 16..20 BE, height at 20..24 BE)
    if bytes.len() >= 24 && bytes[0..8] == PNG_SIG && &bytes[12..16] == b"IHDR" {
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (width > 0 && height > 0).then_some((width, height));
    }

    // 2. JPEG: scan 0xFF markers safely across EXIF/APP/COM/DQT segments until SOF
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 1 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i + 1 < bytes.len() && bytes[i + 1] == 0xFF {
                i += 1;
            }
            if i + 1 >= bytes.len() {
                break;
            }
            let marker = bytes[i + 1];

            // Standalone markers without length prefix
            if marker == 0x00
                || marker == 0x01
                || marker == 0xD8
                || (0xD0..=0xD7).contains(&marker)
            {
                i += 2;
                continue;
            }
            // EOI (0xD9) or SOS (0xDA) — entropy-coded scan data follows
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if i + 4 > bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if seg_len < 2 {
                break;
            }

            let is_sof = matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            );
            if is_sof {
                if seg_len >= 7 && i + 9 <= bytes.len() {
                    let height = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                    let width = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                    if width > 0 && height > 0 {
                        return Some((width, height));
                    }
                }
                return None;
            }

            let Some(next_i) = i.checked_add(2).and_then(|v| v.checked_add(seg_len)) else {
                break;
            };
            if next_i > bytes.len() {
                break;
            }
            i = next_i;
        }
        return None;
    }

    // 3. BMP: "BM" + BITMAPINFOHEADER (>= 40 bytes) with i32 LE width/height at 18..26
    if bytes.len() >= 26 && &bytes[0..2] == b"BM" {
        let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
        if dib_size >= 40 {
            let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]])
                .unsigned_abs();
            let height = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]])
                .unsigned_abs();
            if width > 0 && height > 0 {
                return Some((width, height));
            }
        }
        return None;
    }

    // 4. GIF: "GIF87a" / "GIF89a" with u16 LE width/height at 6..10
    if bytes.len() >= 10 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return (width > 0 && height > 0).then_some((width, height));
    }

    // 5. WebP: RIFF....WEBP with VP8X, VP8L, or VP8 chunk
    if bytes.len() >= 20 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let chunk_tag = &bytes[12..16];
        if chunk_tag == b"VP8X" && bytes.len() >= 30 {
            let w_minus_1 =
                (bytes[24] as u32) | ((bytes[25] as u32) << 8) | ((bytes[26] as u32) << 16);
            let h_minus_1 =
                (bytes[27] as u32) | ((bytes[28] as u32) << 8) | ((bytes[29] as u32) << 16);
            return Some((w_minus_1 + 1, h_minus_1 + 1));
        }
        if chunk_tag == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2F {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            return Some((width, height));
        }
        if chunk_tag == b"VP8 " && bytes.len() >= 30 && bytes[23..26] == [0x9D, 0x01, 0x2A] {
            let raw_w = u16::from_le_bytes([bytes[26], bytes[27]]);
            let raw_h = u16::from_le_bytes([bytes[28], bytes[29]]);
            let width = (raw_w & 0x3FFF) as u32;
            let height = (raw_h & 0x3FFF) as u32;
            return (width > 0 && height > 0).then_some((width, height));
        }
    }

    None
}

#[cfg(windows)]
fn compute_thumb_dimensions(src_w: u32, src_h: u32, max_edge: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_edge == 0 {
        return (1, 1);
    }
    if src_w >= src_h {
        let tw = max_edge;
        let th = ((src_h as u64 * max_edge as u64 + (src_w as u64 / 2)) / src_w as u64)
            .clamp(1, max_edge as u64) as u32;
        (tw, th)
    } else {
        let th = max_edge;
        let tw = ((src_w as u64 * max_edge as u64 + (src_h as u64 / 2)) / src_h as u64)
            .clamp(1, max_edge as u64) as u32;
        (tw, th)
    }
}

/// Evict oldest cached `*.jpg` thumbnails in `cache_dir` when total size exceeds `max_bytes`
/// (pruning down to `<= 85%` of `max_bytes`), and remove stale `*.tmp.*` files older than 10 min.
pub fn prune_thumb_cache_dir(cache_dir: &Path, max_bytes: u64) -> usize {
    if !cache_dir.is_dir() {
        return 0;
    }
    let Ok(rd) = fs::read_dir(cache_dir) else {
        return 0;
    };

    let now = SystemTime::now();
    let stale_cutoff = Duration::from_secs(STALE_TMP_MAX_AGE_SECS);
    let mut jpg_entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);

        if name.contains(".tmp.") {
            if let Ok(age) = now.duration_since(modified) {
                if age >= stale_cutoff {
                    let _ = fs::remove_file(&path);
                }
            }
            continue;
        }

        if name.to_ascii_lowercase().ends_with(".jpg") {
            let len = meta.len();
            total_bytes = total_bytes.saturating_add(len);
            jpg_entries.push((path, len, modified));
        }
    }

    if total_bytes <= max_bytes {
        return 0;
    }

    let target_bytes = max_bytes.saturating_mul(85) / 100;
    jpg_entries.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));

    let mut removed = 0usize;
    for (path, len, _) in jpg_entries {
        if total_bytes <= target_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
            removed = removed.saturating_add(1);
        }
    }
    removed
}

fn maybe_prune_throttled(cache_dir: &Path, max_bytes: u64) {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let prev = LAST_PRUNE_EPOCH_SECS.load(Ordering::Acquire);
    if now_secs.saturating_sub(prev) < PRUNE_INTERVAL_SECS {
        return;
    }
    if LAST_PRUNE_EPOCH_SECS
        .compare_exchange(prev, now_secs, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let _ = prune_thumb_cache_dir(cache_dir, max_bytes);
    }
}

fn enqueue_thumb_warm(source_path: String) {
    let queue_opt = WARM_QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<String>(WORKER_QUEUE_CAPACITY);
        let in_flight: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let worker_in_flight = Arc::clone(&in_flight);
        match std::thread::Builder::new()
            .name("hiresdesk-thumb-320".to_string())
            .spawn(move || {
                while let Ok(path_str) = rx.recv() {
                    let dedup_key = normalize_path_key(Path::new(&path_str));
                    let _ = resolve_or_generate_thumb_320_blocking(Some(&path_str));
                    if let Ok(mut set) = worker_in_flight.lock() {
                        set.remove(&dedup_key);
                    }
                }
            }) {
            Ok(_) => Some(ThumbWarmQueue { tx, in_flight }),
            Err(err) => {
                tracing::warn!("Failed to spawn hiresdesk-thumb-320 worker thread: {err}");
                None
            }
        }
    });

    let Some(queue) = queue_opt.as_ref() else {
        return;
    };

    let dedup_key = normalize_path_key(Path::new(&source_path));
    {
        let Ok(mut set) = queue.in_flight.lock() else {
            return;
        };
        if !set.insert(dedup_key.clone()) {
            return;
        }
    }

    if queue.tx.try_send(source_path).is_err() {
        if let Ok(mut set) = queue.in_flight.lock() {
            set.remove(&dedup_key);
        }
    }
}

fn resolve_or_generate_impl(
    source_path: &Path,
    cache_dir: &Path,
    max_cache_bytes: u64,
    use_prod_memo_and_throttle: bool,
) -> Option<String> {
    let raw_str = source_path.to_string_lossy();
    let trimmed = normalize_source_input(Some(raw_str.as_ref()))?;
    let clean_path = Path::new(trimmed);
    let source_owned = trimmed.to_string();

    let Ok(meta) = fs::metadata(clean_path) else {
        return Some(source_owned);
    };
    if !meta.is_file() {
        return Some(source_owned);
    }

    let (file_size, mtime_nanos) = metadata_stamp(&meta);
    let norm_key = normalize_path_key(clean_path);

    if use_prod_memo_and_throttle {
        if let Some(cached) = memo_get(&norm_key, file_size, mtime_nanos) {
            if cached == source_owned
                || fs::metadata(&cached).is_ok_and(|m| m.is_file() && m.len() > MIN_VALID_THUMB_BYTES)
            {
                return Some(cached);
            }
        }
    }

    // Small file bypass (< 100 KiB): return original path directly with zero duplicate file.
    if file_size < SKIP_MIN_BYTES {
        if use_prod_memo_and_throttle {
            memo_insert(norm_key, file_size, mtime_nanos, source_owned.clone());
        }
        return Some(source_owned);
    }

    let hash = thumb_cache_key(&norm_key, file_size, mtime_nanos);
    let target_path = cache_dir.join(format!("{hash}.jpg"));

    if fs::metadata(&target_path).is_ok_and(|m| m.is_file() && m.len() > MIN_VALID_THUMB_BYTES) {
        let thumb_str = target_path.to_string_lossy().into_owned();
        if use_prod_memo_and_throttle {
            memo_insert(norm_key, file_size, mtime_nanos, thumb_str.clone());
        }
        return Some(thumb_str);
    }

    // Fast header dimension bypass (<= 400x400): return original path directly.
    if let Some((w, h)) = probe_image_dimensions_fast(clean_path) {
        if w > 0 && h > 0 && w <= SKIP_MAX_EDGE && h <= SKIP_MAX_EDGE {
            if use_prod_memo_and_throttle {
                memo_insert(norm_key, file_size, mtime_nanos, source_owned.clone());
            }
            return Some(source_owned);
        }
    }

    if fs::create_dir_all(cache_dir).is_err() {
        return Some(source_owned);
    }

    let tmp_seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = cache_dir.join(format!("{hash}.tmp.{}_{}", std::process::id(), tmp_seq));

    match resize_to_jpeg_320_atomic(clean_path, &tmp_path, &target_path) {
        ResizeOutcome::Generated(thumb_str) => {
            if use_prod_memo_and_throttle {
                memo_insert(norm_key, file_size, mtime_nanos, thumb_str.clone());
                maybe_prune_throttled(cache_dir, max_cache_bytes);
            } else if max_cache_bytes > 0 {
                let _ = prune_thumb_cache_dir(cache_dir, max_cache_bytes);
            }
            Some(thumb_str)
        }
        ResizeOutcome::UseOriginal => {
            if use_prod_memo_and_throttle {
                memo_insert(norm_key, file_size, mtime_nanos, source_owned.clone());
            }
            Some(source_owned)
        }
        ResizeOutcome::FallbackOriginal => Some(source_owned),
    }
}

/// Hermetic entry point for resolving or synchronously generating a 320px cover thumbnail inside
/// an explicit `cache_dir` with custom byte cap (used by unit tests in `tempfile::tempdir()`).
pub fn resolve_or_generate_in_dir(
    source_path: &Path,
    cache_dir: &Path,
    max_cache_bytes: u64,
) -> Option<String> {
    resolve_or_generate_impl(source_path, cache_dir, max_cache_bytes, false)
}

/// Synchronously resolve or generate the 320px JPEG cover thumbnail in the default cache
/// directory (`%LOCALAPPDATA%\HiResDesk\covers\thumbs_320\`).
/// Returns `None` for empty strings or HTTP(S) URLs, and gracefully falls back to the original
/// path on any I/O or codec error.
pub fn resolve_or_generate_thumb_320_blocking(cover_path: Option<&str>) -> Option<String> {
    let trimmed = normalize_source_input(cover_path)?;
    let cache_dir = default_thumb_cache_dir();
    resolve_or_generate_impl(
        Path::new(trimmed),
        &cache_dir,
        MAX_THUMB_CACHE_BYTES,
        true,
    )
}

/// Zero-stall non-blocking thumbnail lookup for library/IPC hot paths:
/// returns memoized or existing on-disk 320px thumbnail immediately; bypasses small covers
/// (`< 100 KiB` or `<= 400x400`); otherwise returns the original cover path immediately and
/// enqueues background thumbnail generation onto the bounded `hiresdesk-thumb-320` worker thread.
pub fn resolve_fast_or_warm_thumb_320(cover_path: Option<&str>) -> Option<String> {
    let trimmed = normalize_source_input(cover_path)?;
    let source_path = Path::new(trimmed);
    let source_owned = trimmed.to_string();

    let Ok(meta) = fs::metadata(source_path) else {
        return Some(source_owned);
    };
    if !meta.is_file() {
        return Some(source_owned);
    }

    let (file_size, mtime_nanos) = metadata_stamp(&meta);
    let norm_key = normalize_path_key(source_path);

    if let Some(cached) = memo_get(&norm_key, file_size, mtime_nanos) {
        return Some(cached);
    }

    if file_size < SKIP_MIN_BYTES {
        memo_insert(norm_key, file_size, mtime_nanos, source_owned.clone());
        return Some(source_owned);
    }

    let hash = thumb_cache_key(&norm_key, file_size, mtime_nanos);
    let thumb_path = default_thumb_cache_dir().join(format!("{hash}.jpg"));
    if fs::metadata(&thumb_path).is_ok_and(|m| m.is_file() && m.len() > MIN_VALID_THUMB_BYTES) {
        let thumb_str = thumb_path.to_string_lossy().into_owned();
        memo_insert(norm_key, file_size, mtime_nanos, thumb_str.clone());
        return Some(thumb_str);
    }

    if let Some((w, h)) = probe_image_dimensions_fast(source_path) {
        if w > 0 && h > 0 && w <= SKIP_MAX_EDGE && h <= SKIP_MAX_EDGE {
            memo_insert(norm_key, file_size, mtime_nanos, source_owned.clone());
            return Some(source_owned);
        }
    }

    enqueue_thumb_warm(source_owned.clone());
    Some(source_owned)
}

#[cfg(windows)]
fn resize_to_jpeg_320_atomic(
    source_path: &Path,
    tmp_path: &Path,
    target_path: &Path,
) -> ResizeOutcome {
    gdiplus_resizer::resize_to_jpeg_320_atomic(source_path, tmp_path, target_path)
}

#[cfg(not(windows))]
fn resize_to_jpeg_320_atomic(
    _source_path: &Path,
    _tmp_path: &Path,
    _target_path: &Path,
) -> ResizeOutcome {
    ResizeOutcome::FallbackOriginal
}

#[cfg(windows)]
mod gdiplus_resizer {
    use std::ffi::c_void;
    use std::fs;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;
    use std::sync::OnceLock;

    use super::{
        compute_thumb_dimensions, ResizeOutcome, JPEG_QUALITY, MIN_VALID_THUMB_BYTES,
        SKIP_MAX_EDGE, THUMB_MAX_EDGE,
    };

    const PIXEL_FORMAT_24BPP_RGB: i32 = 0x0002_1808;
    const INTERPOLATION_HIGH_QUALITY_BICUBIC: i32 = 7;
    const PIXEL_OFFSET_MODE_HALF: i32 = 4;
    const SMOOTHING_MODE_HIGH_QUALITY: i32 = 4;
    const ENCODER_PARAM_VALUE_TYPE_LONG: u32 = 4;

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct GdiplusStartupInput {
        gdiplus_version: u32,
        debug_event_callback: usize,
        suppress_background_thread: i32,
        suppress_external_codecs: i32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct EncoderParameter {
        guid: Guid,
        number_of_values: u32,
        param_type: u32,
        value: *const c_void,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct EncoderParameters {
        count: u32,
        parameter: [EncoderParameter; 1],
    }

    // Standard Windows GDI+ JPEG encoder CLSID: {557CF401-1A04-11D3-9A73-0000F81EF32E}
    const JPEG_ENCODER_CLSID: Guid = Guid {
        data1: 0x557C_F401,
        data2: 0x1A04,
        data3: 0x11D3,
        data4: [0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E],
    };

    // Standard Windows GDI+ EncoderQuality GUID: {1D5BE4B5-FA4A-452D-9CDD-5DB35105E7EB}
    const ENCODER_QUALITY_GUID: Guid = Guid {
        data1: 0x1D5B_E4B5,
        data2: 0xFA4A,
        data3: 0x452D,
        data4: [0x9C, 0xDD, 0x5D, 0xB3, 0x51, 0x05, 0xE7, 0xEB],
    };

    #[link(name = "gdiplus")]
    extern "system" {
        fn GdiplusStartup(
            token: *mut usize,
            input: *const GdiplusStartupInput,
            output: *mut c_void,
        ) -> i32;
        fn GdipLoadImageFromFile(filename: *const u16, image: *mut *mut c_void) -> i32;
        fn GdipGetImageWidth(image: *mut c_void, width: *mut u32) -> i32;
        fn GdipGetImageHeight(image: *mut c_void, height: *mut u32) -> i32;
        fn GdipCreateBitmapFromScan0(
            width: i32,
            height: i32,
            stride: i32,
            format: i32,
            scan0: *mut u8,
            bitmap: *mut *mut c_void,
        ) -> i32;
        fn GdipGetImageGraphicsContext(image: *mut c_void, graphics: *mut *mut c_void) -> i32;
        fn GdipSetInterpolationMode(graphics: *mut c_void, mode: i32) -> i32;
        fn GdipSetPixelOffsetMode(graphics: *mut c_void, mode: i32) -> i32;
        fn GdipSetSmoothingMode(graphics: *mut c_void, mode: i32) -> i32;
        fn GdipDrawImageRectI(
            graphics: *mut c_void,
            image: *mut c_void,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
        ) -> i32;
        fn GdipSaveImageToFile(
            image: *mut c_void,
            filename: *const u16,
            clsid_encoder: *const Guid,
            encoder_params: *const EncoderParameters,
        ) -> i32;
        fn GdipDeleteGraphics(graphics: *mut c_void) -> i32;
        fn GdipDisposeImage(image: *mut c_void) -> i32;
    }

    struct GdipImageGuard(*mut c_void);

    impl GdipImageGuard {
        fn as_ptr(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for GdipImageGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Handle came from GdipLoadImageFromFile or GdipCreateBitmapFromScan0
                // and is disposed exactly once on scope exit.
                unsafe {
                    let _ = GdipDisposeImage(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    struct GdipGraphicsGuard(*mut c_void);

    impl GdipGraphicsGuard {
        fn as_ptr(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for GdipGraphicsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Handle came from GdipGetImageGraphicsContext and is deleted
                // before its backing bitmap is saved or disposed.
                unsafe {
                    let _ = GdipDeleteGraphics(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    static GDIPLUS_STARTED: OnceLock<bool> = OnceLock::new();

    fn ensure_gdiplus_started() -> bool {
        *GDIPLUS_STARTED.get_or_init(|| {
            let input = GdiplusStartupInput {
                gdiplus_version: 1,
                debug_event_callback: 0,
                suppress_background_thread: 0,
                suppress_external_codecs: 0,
            };
            let mut token: usize = 0;
            // SAFETY: Valid initialized GdiplusStartupInput v1 and stack token slot.
            let status = unsafe { GdiplusStartup(&mut token, &input, ptr::null_mut()) };
            status == 0
        })
    }

    fn path_to_wide_null(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub(super) fn resize_to_jpeg_320_atomic(
        source_path: &Path,
        tmp_path: &Path,
        target_path: &Path,
    ) -> ResizeOutcome {
        if !ensure_gdiplus_started() {
            return ResizeOutcome::FallbackOriginal;
        }

        let src_wide = path_to_wide_null(source_path);
        let mut src_raw: *mut c_void = ptr::null_mut();
        // SAFETY: `src_wide` is NUL-terminated UTF-16; `src_raw` receives owned GpImage handle.
        let st_load = unsafe { GdipLoadImageFromFile(src_wide.as_ptr(), &mut src_raw) };
        if st_load != 0 || src_raw.is_null() {
            return ResizeOutcome::FallbackOriginal;
        }
        let src_guard = GdipImageGuard(src_raw);

        let mut src_w: u32 = 0;
        let mut src_h: u32 = 0;
        // SAFETY: `src_guard` holds a valid GpImage pointer.
        let st_w = unsafe { GdipGetImageWidth(src_guard.as_ptr(), &mut src_w) };
        let st_h = unsafe { GdipGetImageHeight(src_guard.as_ptr(), &mut src_h) };
        if st_w != 0 || st_h != 0 || src_w == 0 || src_h == 0 {
            return ResizeOutcome::FallbackOriginal;
        }

        if src_w <= SKIP_MAX_EDGE && src_h <= SKIP_MAX_EDGE {
            return ResizeOutcome::UseOriginal;
        }

        let (tw, th) = compute_thumb_dimensions(src_w, src_h, THUMB_MAX_EDGE);
        let tw_i32 = tw as i32;
        let th_i32 = th as i32;

        let mut dst_raw: *mut c_void = ptr::null_mut();
        // SAFETY: Null `scan0` with stride 0 asks GDI+ to allocate and manage a 24bpp RGB bitmap.
        let st_bmp = unsafe {
            GdipCreateBitmapFromScan0(
                tw_i32,
                th_i32,
                0,
                PIXEL_FORMAT_24BPP_RGB,
                ptr::null_mut(),
                &mut dst_raw,
            )
        };
        if st_bmp != 0 || dst_raw.is_null() {
            return ResizeOutcome::FallbackOriginal;
        }
        let dst_guard = GdipImageGuard(dst_raw);

        {
            let mut gfx_raw: *mut c_void = ptr::null_mut();
            // SAFETY: `dst_guard` holds a valid GpBitmap handle.
            let st_gfx = unsafe { GdipGetImageGraphicsContext(dst_guard.as_ptr(), &mut gfx_raw) };
            if st_gfx != 0 || gfx_raw.is_null() {
                return ResizeOutcome::FallbackOriginal;
            }
            let gfx_guard = GdipGraphicsGuard(gfx_raw);

            // SAFETY: `gfx_guard` holds a valid GpGraphics context for `dst_guard`.
            unsafe {
                let _ = GdipSetInterpolationMode(
                    gfx_guard.as_ptr(),
                    INTERPOLATION_HIGH_QUALITY_BICUBIC,
                );
                let _ = GdipSetPixelOffsetMode(gfx_guard.as_ptr(), PIXEL_OFFSET_MODE_HALF);
                let _ = GdipSetSmoothingMode(gfx_guard.as_ptr(), SMOOTHING_MODE_HIGH_QUALITY);
            }

            // SAFETY: Both `gfx_guard` and `src_guard` are valid GDI+ handles.
            let st_draw = unsafe {
                GdipDrawImageRectI(gfx_guard.as_ptr(), src_guard.as_ptr(), 0, 0, tw_i32, th_i32)
            };
            if st_draw != 0 {
                return ResizeOutcome::FallbackOriginal;
            }
            // Drop `gfx_guard` here before saving `dst_guard`.
        }

        // Release OS read lock on `source_path` immediately before encoding the JPEG output.
        drop(src_guard);

        let tmp_wide = path_to_wide_null(tmp_path);
        let quality: u32 = JPEG_QUALITY;
        let encoder_params = EncoderParameters {
            count: 1,
            parameter: [EncoderParameter {
                guid: ENCODER_QUALITY_GUID,
                number_of_values: 1,
                param_type: ENCODER_PARAM_VALUE_TYPE_LONG,
                value: (&quality as *const u32).cast::<c_void>(),
            }],
        };

        // SAFETY: `dst_guard` is valid and unlocked, `tmp_wide` is NUL-terminated UTF-16,
        // `JPEG_ENCODER_CLSID` and `encoder_params` (pointing to live `quality`) stay valid
        // for the full duration of the call.
        let st_save = unsafe {
            GdipSaveImageToFile(
                dst_guard.as_ptr(),
                tmp_wide.as_ptr(),
                &JPEG_ENCODER_CLSID,
                &encoder_params,
            )
        };
        drop(dst_guard);

        if st_save != 0 {
            let _ = fs::remove_file(tmp_path);
            return ResizeOutcome::FallbackOriginal;
        }

        if !fs::metadata(tmp_path).is_ok_and(|m| m.is_file() && m.len() > MIN_VALID_THUMB_BYTES) {
            let _ = fs::remove_file(tmp_path);
            return ResizeOutcome::FallbackOriginal;
        }

        match fs::rename(tmp_path, target_path) {
            Ok(()) => ResizeOutcome::Generated(target_path.to_string_lossy().into_owned()),
            Err(_) => {
                let _ = fs::remove_file(tmp_path);
                if fs::metadata(target_path)
                    .is_ok_and(|m| m.is_file() && m.len() > MIN_VALID_THUMB_BYTES)
                {
                    ResizeOutcome::Generated(target_path.to_string_lossy().into_owned())
                } else {
                    ResizeOutcome::FallbackOriginal
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::io::{BufWriter, Write};

    #[cfg(windows)]
    fn write_synthetic_bmp_24(path: &Path, width: u32, height: u32) {
        let row_stride = ((width * 3) + 3) & !3;
        let pixel_bytes = row_stride * height;
        let file_size = 54 + pixel_bytes;

        let file = fs::File::create(path).expect("create synthetic bmp");
        let mut w = BufWriter::with_capacity(256 * 1024, file);

        // 14-byte BITMAPFILEHEADER
        w.write_all(b"BM").expect("bmp magic");
        w.write_all(&file_size.to_le_bytes()).expect("file size");
        w.write_all(&0u32.to_le_bytes()).expect("reserved");
        w.write_all(&54u32.to_le_bytes()).expect("pixel offset");

        // 40-byte BITMAPINFOHEADER
        w.write_all(&40u32.to_le_bytes()).expect("dib size");
        w.write_all(&(width as i32).to_le_bytes()).expect("width");
        w.write_all(&(height as i32).to_le_bytes()).expect("height");
        w.write_all(&1u16.to_le_bytes()).expect("planes");
        w.write_all(&24u16.to_le_bytes()).expect("bpp");
        w.write_all(&0u32.to_le_bytes()).expect("compression");
        w.write_all(&pixel_bytes.to_le_bytes()).expect("img size");
        w.write_all(&2835i32.to_le_bytes()).expect("x ppm");
        w.write_all(&2835i32.to_le_bytes()).expect("y ppm");
        w.write_all(&0u32.to_le_bytes()).expect("colors used");
        w.write_all(&0u32.to_le_bytes()).expect("colors important");

        // Precompute 16 textured BGR scanlines for realistic JPEG encoding at fast test speed
        let mut bands: Vec<Vec<u8>> = Vec::with_capacity(16);
        for band in 0..16u32 {
            let mut row = vec![0u8; row_stride as usize];
            for x in 0..width {
                let base = (x * 3) as usize;
                row[base] = ((x.wrapping_mul(3) + band * 17) & 0xFF) as u8;
                row[base + 1] = ((x.wrapping_mul(5) + band * 29) & 0xFF) as u8;
                row[base + 2] = ((x.wrapping_mul(7) + band * 43) & 0xFF) as u8;
            }
            bands.push(row);
        }

        for y in 0..height {
            let idx = ((y / 8) % 16) as usize;
            w.write_all(&bands[idx]).expect("write bmp row");
        }
        w.flush().expect("flush bmp");
    }

    #[test]
    fn probe_image_dimensions_parses_png_jpeg_bmp_gif_and_webp() {
        // PNG (1200x800)
        let mut png = vec![0u8; 24];
        png[0..8].copy_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&1200u32.to_be_bytes());
        png[20..24].copy_from_slice(&800u32.to_be_bytes());
        assert_eq!(probe_image_dimensions_bytes(&png), Some((1200, 800)));

        // JPEG with APP1 EXIF before SOF2 (progressive 2400x1600)
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x0A];
        jpg.extend_from_slice(&[0u8; 8]);
        jpg.extend_from_slice(&[0xFF, 0xC2, 0x00, 0x11, 0x08]);
        jpg.extend_from_slice(&1600u16.to_be_bytes());
        jpg.extend_from_slice(&2400u16.to_be_bytes());
        jpg.extend_from_slice(&[0u8; 10]);
        assert_eq!(probe_image_dimensions_bytes(&jpg), Some((2400, 1600)));

        // GIF89a (640x480)
        let mut gif = Vec::new();
        gif.extend_from_slice(b"GIF89a");
        gif.extend_from_slice(&640u16.to_le_bytes());
        gif.extend_from_slice(&480u16.to_le_bytes());
        assert_eq!(probe_image_dimensions_bytes(&gif), Some((640, 480)));

        // WebP VP8X (1500x1500)
        let mut webp = vec![0u8; 30];
        webp[0..4].copy_from_slice(b"RIFF");
        webp[8..12].copy_from_slice(b"WEBP");
        webp[12..16].copy_from_slice(b"VP8X");
        let wm1 = 1500u32 - 1;
        let hm1 = 1500u32 - 1;
        webp[24] = (wm1 & 0xFF) as u8;
        webp[25] = ((wm1 >> 8) & 0xFF) as u8;
        webp[26] = ((wm1 >> 16) & 0xFF) as u8;
        webp[27] = (hm1 & 0xFF) as u8;
        webp[28] = ((hm1 >> 8) & 0xFF) as u8;
        webp[29] = ((hm1 >> 16) & 0xFF) as u8;
        assert_eq!(probe_image_dimensions_bytes(&webp), Some((1500, 1500)));

        // URLs & empty inputs return None
        assert_eq!(normalize_source_input(None), None);
        assert_eq!(normalize_source_input(Some("   ")), None);
        assert_eq!(
            normalize_source_input(Some("https://example.com/cover.jpg")),
            None
        );
        assert_eq!(
            normalize_source_input(Some("http://127.0.0.1:8080/cover.png")),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn thumb_cache_resizes_3200px_cover_rotates_key_on_modify_and_prunes_quota() {
        let tmp = tempfile::tempdir().expect("create tempdir");
        let cache_dir = tmp.path().join("thumbs_320");
        let big_bmp = tmp.path().join("audiophile_master_3200.bmp");
        write_synthetic_bmp_24(&big_bmp, 3200, 3200);

        let src_disk_bytes = fs::metadata(&big_bmp).expect("stat big bmp").len();
        assert_eq!(probe_image_dimensions_fast(&big_bmp), Some((3200, 3200)));

        let thumb1_str = resolve_or_generate_in_dir(&big_bmp, &cache_dir, MAX_THUMB_CACHE_BYTES)
            .expect("thumb1 resolved");
        let thumb1_path = PathBuf::from(&thumb1_str);
        assert_ne!(
            thumb1_str,
            big_bmp.to_string_lossy(),
            "3200x3200 cover must generate a cached 320px JPEG"
        );
        assert!(thumb1_path.is_file(), "thumb1 jpg must exist on disk");

        let thumb1_bytes = fs::read(&thumb1_path).expect("read thumb1");
        assert!(
            thumb1_bytes.len() > 64 && thumb1_bytes[0..3] == [0xFF, 0xD8, 0xFF],
            "output thumbnail must start with valid JPEG magic FF D8 FF"
        );
        assert_eq!(
            probe_image_dimensions_fast(&thumb1_path),
            Some((320, 320)),
            "3200x3200 square cover must downscale to exact 320x320"
        );

        let before_rgba_bytes: u64 = 3200 * 3200 * 4;
        let after_rgba_bytes: u64 = 320 * 320 * 4;
        let reduction_pct =
            (1.0 - (after_rgba_bytes as f64 / before_rgba_bytes as f64)) * 100.0;
        eprintln!(
            "[thumb_cache benchmark] disk: {} B -> {} B | decoded RGBA texture: {} B -> {} B (-{:.1}%)",
            src_disk_bytes,
            thumb1_bytes.len(),
            before_rgba_bytes,
            after_rgba_bytes,
            reduction_pct
        );

        // 256x256 BMP is ~192 KB (> 100 KB), so it exercises the <= 400px header bypass.
        let small_bmp = tmp.path().join("small_256.bmp");
        write_synthetic_bmp_24(&small_bmp, 256, 256);
        assert!(fs::metadata(&small_bmp).expect("stat small").len() > SKIP_MIN_BYTES);
        assert_eq!(probe_image_dimensions_fast(&small_bmp), Some((256, 256)));

        let small_resolved =
            resolve_or_generate_in_dir(&small_bmp, &cache_dir, MAX_THUMB_CACHE_BYTES)
                .expect("small bmp resolved");
        assert_eq!(
            small_resolved,
            small_bmp.to_string_lossy(),
            "256x256 cover must bypass thumbnail generation and return original path"
        );

        // Modify source cover (different size -> 3204x3200) and verify cache key rotates.
        write_synthetic_bmp_24(&big_bmp, 3204, 3200);
        let thumb2_str = resolve_or_generate_in_dir(&big_bmp, &cache_dir, MAX_THUMB_CACHE_BYTES)
            .expect("thumb2 resolved");
        let thumb2_path = PathBuf::from(&thumb2_str);
        assert_ne!(
            thumb2_str, thumb1_str,
            "modified source file must produce a new cache key .jpg"
        );
        assert!(thumb2_path.is_file());
        assert_eq!(probe_image_dimensions_fast(&thumb2_path), Some((320, 320)));

        // Quota pruning: verify oldest .jpg thumbnails are evicted when exceeding tight byte cap.
        let prune_dir = tmp.path().join("prune_quota_test");
        fs::create_dir_all(&prune_dir).expect("create prune dir");

        let old_file = prune_dir.join("00000000000000000000000000000001.jpg");
        let mid_file = prune_dir.join("00000000000000000000000000000002.jpg");
        let new_file = prune_dir.join("00000000000000000000000000000003.jpg");
        let stale_tmp = prune_dir.join("00000000000000000000000000000004.tmp.1_1");

        let payload = vec![0xABu8; 4096];
        let now = SystemTime::now();
        for (p, age_secs) in [
            (&old_file, 3600u64),
            (&mid_file, 1800u64),
            (&new_file, 60u64),
            (&stale_tmp, 1200u64),
        ] {
            let mut f = fs::File::create(p).expect("create prune test file");
            f.write_all(&payload).expect("write prune payload");
            f.sync_all().expect("sync file");
            let ts = now
                .checked_sub(Duration::from_secs(age_secs))
                .unwrap_or(UNIX_EPOCH);
            f.set_modified(ts).expect("set deterministic mtime");
        }

        // 3 jpg files = 12,288 B; cap = 9,000 B -> target 85% = 7,650 B -> must evict old_file + mid_file!
        let evicted = prune_thumb_cache_dir(&prune_dir, 9_000);
        assert_eq!(evicted, 2, "must evict oldest two thumbnails down to <= 85% cap");
        assert!(!old_file.exists(), "oldest thumbnail must be evicted");
        assert!(!mid_file.exists(), "second-oldest thumbnail must be evicted");
        assert!(new_file.exists(), "newest thumbnail must be retained");
        assert!(!stale_tmp.exists(), "stale .tmp file older than 10 min must be cleaned");
    }
}
