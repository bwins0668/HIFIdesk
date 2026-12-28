//! Pure Bit-Exact `DFF -> DSF` 1-Bit Lossless DSD Remuxer for Android DAP v10.0.
//!
//! Converts Philips DSDIFF (`.dff`, byte-interleaved MSB-first uncompressed DSD) into standard
//! Sony DSF (`.dsf`, `4096`-byte channel-block-interleaved LSB-first DSD) with:
//! - Strictly 1-bit bit-exact preservation (`0` DSP, `0` PCM conversion, `0` gain change).
//! - Final partial `4096`-byte block tail strictly padded with `0x69` zero-DC DSD silence.
//! - Automatic DSDIFF `DIIN` (`DITI` title / `DIAR` artist) + filename metadata extraction and
//!   sibling `cover.jpg` / `cover.png` front-cover embedding inside an ID3v2 trailer.
//! - Mandatory post-write 1-bit DSD stream cryptographic hash verification (`MD5` per channel
//!   over all `valid_bytes_per_channel` chronological bits) BEFORE atomic `.dsf.part -> .dsf`
//!   rename; original `.dff` source files are opened strictly read-only and never modified.
//! - `64 KiB` streaming buffers + cooperative cancellation (`DffRemuxControl`) for 4GB RAM DAPs.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, TagExt};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::audio::dop_stream::{
    dsd_tier_label, open_and_parse_dsd_source, parse_dsd_source, BIT_REVERSE_TABLE,
    DsdContainerFormat,
};
use crate::audio::scanner;
use crate::ecosystem::dual_storage;
use crate::error::{AppError, AppResult};

pub const DFF_REMUX_PROGRESS_EVENT: &str = "dff:remux-progress";

/// Sony DSF header size: `28B "DSD " + 52B "fmt " + 12B "data"`.
pub const DSF_HEADER_BYTES: usize = 92;
/// Sony DSF canonical block size per channel (`4096` bytes).
pub const DSF_BLOCK_SIZE_PER_CHANNEL: usize = 4096;
/// Zero-DC DSD silence tail fill byte (`0110_1001` = 4 ones, 4 zeros).
pub const DSF_TAIL_PAD_BYTE: u8 = 0x69;

const IO_BUF_BYTES: usize = 64 * 1024;
const MIN_FREE_SPACE_MARGIN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_COVER_EMBED_BYTES: u64 = 12 * 1024 * 1024;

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

/// Cooperative cancellation token shared across JNI commands and the streaming remux worker.
#[derive(Clone, Default)]
pub struct DffRemuxControl {
    cancelled: Arc<AtomicBool>,
}

impl DffRemuxControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DffRemuxTrackItem {
    pub track_no: u32,
    pub source_path: String,
    pub file_name: String,
    pub title: String,
    pub artist: String,
    pub dsd_sample_rate: u32,
    pub dsd_tier: String,
    pub channels: u16,
    pub duration_secs: f64,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DffRemuxPreview {
    pub input_path: String,
    pub output_dir: String,
    pub album_title: String,
    pub artist: String,
    pub has_cover: bool,
    pub cover_path: Option<String>,
    pub total_source_bytes: u64,
    pub tracks: Vec<DffRemuxTrackItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DffRemuxProgressEvent {
    pub input_path: String,
    pub tracks_done: u32,
    pub tracks_total: u32,
    pub current_track: String,
    pub progress: f32,
    pub running: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DffRemuxTrackResult {
    pub source_path: String,
    pub output_path: String,
    pub title: String,
    pub dsd_tier: String,
    pub sample_count: u64,
    pub bitstream_hash_hex: String,
    pub verified_bit_exact: bool,
    pub cover_embedded: bool,
    pub bytes_written: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DffRemuxResult {
    pub input_path: String,
    pub output_dir: String,
    pub tracks_converted: u32,
    pub tracks_total: u32,
    pub total_bytes_written: u64,
    pub cover_embedded: bool,
    pub all_verified_bit_exact: bool,
    pub cancelled: bool,
    pub tracks: Vec<DffRemuxTrackResult>,
}

/// Inspect a single `.dff` file or an album directory containing `.dff` files for lossless remuxing.
pub fn inspect_dff_source(input_path: &Path) -> AppResult<DffRemuxPreview> {
    if !input_path.exists() {
        return Err(AppError::NotFound(format!(
            "未找到 DFF 文件或目录: {}",
            input_path.display()
        )));
    }

    let (source_dir, mut dff_files): (PathBuf, Vec<PathBuf>) = if input_path.is_dir() {
        let mut files = Vec::new();
        for entry in fs::read_dir(input_path)? {
            let entry = entry?;
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("dff"))
            {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !name.starts_with("._") {
                    files.push(p);
                }
            }
        }
        (input_path.to_path_buf(), files)
    } else if input_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dff"))
    {
        let dir = input_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        (dir, vec![input_path.to_path_buf()])
    } else {
        return Err(AppError::InvalidInput(
            "请选择 .dff 音频文件或包含 .dff 曲目的专辑目录".to_string(),
        ));
    };

    if dff_files.is_empty() {
        return Err(AppError::NotFound(
            "目标目录中未找到 .dff 文件".to_string(),
        ));
    }

    dff_files.sort_by(|a, b| {
        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
        crate::ecosystem::natural_str_cmp(an, bn)
    });

    let cover_opt = scanner::find_folder_cover(&source_dir);
    let album_title = source_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("DSD Album")
        .to_string();

    let mut tracks = Vec::with_capacity(dff_files.len());
    let mut total_source_bytes = 0u64;
    let mut album_artist = String::new();

    for (idx, path) in dff_files.iter().enumerate() {
        let info = parse_dsd_source(path).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("DST") {
                AppError::InvalidInput(
                    "该 DFF 采用 DST 压缩编码，仅支持未压缩 1-bit DSD 无损重封装".to_string(),
                )
            } else {
                e
            }
        })?;
        if info.container != DsdContainerFormat::Dff {
            return Err(AppError::InvalidInput(format!(
                "'{}' 不是有效的 Philips DSDIFF (.dff) 容器",
                path.display()
            )));
        }

        let size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        total_source_bytes = total_source_bytes.saturating_add(size_bytes);

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("track.dff")
            .to_string();
        let (diin_title, diin_artist) = extract_dff_diin_metadata(path).unwrap_or((None, None));
        let (parsed_no, fallback_title) = parse_track_no_and_title_from_stem(
            path.file_stem().and_then(|s| s.to_str()).unwrap_or("Track"),
            (idx + 1) as u32,
        );
        let title = diin_title
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(fallback_title);
        let artist = diin_artist
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| album_artist.clone());
        if album_artist.is_empty() && !artist.is_empty() {
            album_artist = artist.clone();
        }

        tracks.push(DffRemuxTrackItem {
            track_no: parsed_no,
            source_path: path.to_string_lossy().into_owned(),
            file_name,
            title,
            artist,
            dsd_sample_rate: info.dsd_sample_rate,
            dsd_tier: dsd_tier_label(info.dsd_sample_rate).to_string(),
            channels: info.channels,
            duration_secs: info.duration_secs,
            size_bytes,
        });
    }

    let output_dir = default_dsf_output_dir(&source_dir);

    Ok(DffRemuxPreview {
        input_path: input_path.to_string_lossy().into_owned(),
        output_dir: output_dir.to_string_lossy().into_owned(),
        album_title,
        artist: album_artist,
        has_cover: cover_opt.is_some(),
        cover_path: cover_opt.map(|p| p.to_string_lossy().into_owned()),
        total_source_bytes,
        tracks,
    })
}

/// Losslessly remux one `.dff` file or a directory of `.dff` files into Sony `.dsf` files,
/// embedding metadata + sibling `cover.jpg` and cryptographically verifying 1-bit DSD stream
/// identity per channel before committing each output file.
pub fn convert_dff_to_dsf<F>(
    input_path: &Path,
    output_dir_override: Option<&Path>,
    control: &DffRemuxControl,
    mut on_progress: F,
) -> AppResult<DffRemuxResult>
where
    F: FnMut(DffRemuxProgressEvent),
{
    let preview = inspect_dff_source(input_path)?;
    let out_dir = output_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(&preview.output_dir));
    fs::create_dir_all(&out_dir)?;

    let (vol_total, vol_free, _) = dual_storage::query_volume_space(&out_dir);
    let required_bytes = preview
        .total_source_bytes
        .saturating_add(MIN_FREE_SPACE_MARGIN_BYTES);
    if vol_total > 0 && vol_free < required_bytes {
        return Err(AppError::Io(
            "目标存储剩余空间不足，无法执行 DFF 无损重封装".to_string(),
        ));
    }

    let cover_payload = preview
        .cover_path
        .as_deref()
        .and_then(|p| load_cover_for_id3(Path::new(p)));

    let tracks_total = preview.tracks.len() as u32;
    let mut converted_results = Vec::with_capacity(preview.tracks.len());
    let mut total_bytes_written = 0u64;
    let mut all_verified = true;
    let mut any_cover_embedded = false;

    on_progress(DffRemuxProgressEvent {
        input_path: preview.input_path.clone(),
        tracks_done: 0,
        tracks_total,
        current_track: preview
            .tracks
            .first()
            .map(|t| t.title.clone())
            .unwrap_or_default(),
        progress: 0.0,
        running: true,
        message: format!("准备无损重封装 {tracks_total} 首 DFF 音轨"),
    });

    for (idx, item) in preview.tracks.iter().enumerate() {
        if control.is_cancelled() {
            on_progress(DffRemuxProgressEvent {
                input_path: preview.input_path.clone(),
                tracks_done: idx as u32,
                tracks_total,
                current_track: item.title.clone(),
                progress: (idx as f32) / (tracks_total.max(1) as f32),
                running: false,
                message: "已取消重封装，源文件未受影响".to_string(),
            });
            return Ok(DffRemuxResult {
                input_path: preview.input_path,
                output_dir: out_dir.to_string_lossy().into_owned(),
                tracks_converted: converted_results.len() as u32,
                tracks_total,
                total_bytes_written,
                cover_embedded: any_cover_embedded,
                all_verified_bit_exact: all_verified,
                cancelled: true,
                tracks: converted_results,
            });
        }

        let src_path = Path::new(&item.source_path);
        let stem = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("track");
        let final_dsf = out_dir.join(format!("{stem}.dsf"));
        let part_dsf = out_dir.join(format!(".{stem}.dsf.part"));

        let track_base_frac = (idx as f32) / (tracks_total.max(1) as f32);
        let track_span_frac = 1.0f32 / (tracks_total.max(1) as f32);

        let track_res = remux_single_dff_to_dsf(
            src_path,
            &part_dsf,
            &final_dsf,
            item,
            &preview.album_title,
            cover_payload.as_ref(),
            control,
            |inner_frac, msg| {
                on_progress(DffRemuxProgressEvent {
                    input_path: preview.input_path.clone(),
                    tracks_done: idx as u32,
                    tracks_total,
                    current_track: item.title.clone(),
                    progress: (track_base_frac + inner_frac.clamp(0.0, 1.0) * track_span_frac)
                        .clamp(0.0, 0.99),
                    running: true,
                    message: msg,
                });
            },
        )?;

        let Some(res) = track_res else {
            let _ = fs::remove_file(&part_dsf);
            on_progress(DffRemuxProgressEvent {
                input_path: preview.input_path.clone(),
                tracks_done: idx as u32,
                tracks_total,
                current_track: item.title.clone(),
                progress: track_base_frac,
                running: false,
                message: "已取消重封装，源文件未受影响".to_string(),
            });
            return Ok(DffRemuxResult {
                input_path: preview.input_path,
                output_dir: out_dir.to_string_lossy().into_owned(),
                tracks_converted: converted_results.len() as u32,
                tracks_total,
                total_bytes_written,
                cover_embedded: any_cover_embedded,
                all_verified_bit_exact: all_verified,
                cancelled: true,
                tracks: converted_results,
            });
        };

        total_bytes_written = total_bytes_written.saturating_add(res.bytes_written);
        all_verified &= res.verified_bit_exact;
        any_cover_embedded |= res.cover_embedded;
        converted_results.push(res);
    }

    // Copy sibling cover file into output directory as well if output_dir != source_dir
    if let Some(ref cov_src) = preview.cover_path {
        let cov_p = Path::new(cov_src);
        if let Some(fname) = cov_p.file_name() {
            let dst_cov = out_dir.join(fname);
            if dst_cov != cov_p && !dst_cov.exists() {
                let _ = fs::copy(cov_p, &dst_cov);
            }
        }
    }

    on_progress(DffRemuxProgressEvent {
        input_path: preview.input_path.clone(),
        tracks_done: tracks_total,
        tracks_total,
        current_track: String::new(),
        progress: 1.0,
        running: false,
        message: format!("已完成 {tracks_total} 首 DFF -> DSF 重封装且 1-bit 哈希一致"),
    });

    Ok(DffRemuxResult {
        input_path: preview.input_path,
        output_dir: out_dir.to_string_lossy().into_owned(),
        tracks_converted: converted_results.len() as u32,
        tracks_total,
        total_bytes_written,
        cover_embedded: any_cover_embedded,
        all_verified_bit_exact: all_verified,
        cancelled: false,
        tracks: converted_results,
    })
}

fn dsf_channel_type_for_count(channels: u16) -> u32 {
    match channels {
        1 => 1, // Mono
        2 => 2, // Stereo
        3 => 3, // 3 channels
        4 => 4, // Quad
        5 => 5, // 4 channels + LFE
        6 => 7, // 5.1 surround
        other => other as u32,
    }
}

fn build_dsf_header(
    channels: u16,
    dsd_sample_rate: u32,
    sample_count: u64,
    superblocks: u64,
    metadata_bytes_len: u64,
) -> AppResult<([u8; DSF_HEADER_BYTES], u64, u64)> {
    let sb_bytes = (channels as u64)
        .checked_mul(DSF_BLOCK_SIZE_PER_CHANNEL as u64)
        .ok_or_else(|| AppError::InvalidInput("DSF 块大小溢出".to_string()))?;
    let data_payload_bytes = superblocks
        .checked_mul(sb_bytes)
        .ok_or_else(|| AppError::InvalidInput("DSF 音频数据大小溢出".to_string()))?;
    let data_chunk_size = 12u64
        .checked_add(data_payload_bytes)
        .ok_or_else(|| AppError::InvalidInput("DSF data 块大小溢出".to_string()))?;
    let audio_end = (DSF_HEADER_BYTES as u64)
        .checked_add(data_payload_bytes)
        .ok_or_else(|| AppError::InvalidInput("DSF 音频末尾偏移溢出".to_string()))?;
    let metadata_ptr = if metadata_bytes_len > 0 { audio_end } else { 0 };
    let total_file_size = audio_end
        .checked_add(metadata_bytes_len)
        .ok_or_else(|| AppError::InvalidInput("DSF 总大小溢出".to_string()))?;

    let mut hdr = [0u8; DSF_HEADER_BYTES];
    hdr[0..4].copy_from_slice(b"DSD ");
    hdr[4..12].copy_from_slice(&28u64.to_le_bytes());
    hdr[12..20].copy_from_slice(&total_file_size.to_le_bytes());
    hdr[20..28].copy_from_slice(&metadata_ptr.to_le_bytes());

    hdr[28..32].copy_from_slice(b"fmt ");
    hdr[32..40].copy_from_slice(&52u64.to_le_bytes());
    hdr[40..44].copy_from_slice(&1u32.to_le_bytes()); // format version = 1
    hdr[44..48].copy_from_slice(&0u32.to_le_bytes()); // format ID = 0 (DSD raw)
    hdr[48..52].copy_from_slice(&dsf_channel_type_for_count(channels).to_le_bytes());
    hdr[52..56].copy_from_slice(&(channels as u32).to_le_bytes());
    hdr[56..60].copy_from_slice(&dsd_sample_rate.to_le_bytes());
    hdr[60..64].copy_from_slice(&1u32.to_le_bytes()); // bits_per_sample = 1 (LSB-first)
    hdr[64..72].copy_from_slice(&sample_count.to_le_bytes());
    hdr[72..76].copy_from_slice(&(DSF_BLOCK_SIZE_PER_CHANNEL as u32).to_le_bytes());
    hdr[76..80].copy_from_slice(&0u32.to_le_bytes());

    hdr[80..84].copy_from_slice(b"data");
    hdr[84..92].copy_from_slice(&data_chunk_size.to_le_bytes());

    Ok((hdr, data_payload_bytes, total_file_size))
}

#[allow(clippy::too_many_arguments)]
fn remux_single_dff_to_dsf<F>(
    src_path: &Path,
    part_dsf: &Path,
    final_dsf: &Path,
    item: &DffRemuxTrackItem,
    album_title: &str,
    cover_payload: Option<&(Vec<u8>, MimeType)>,
    control: &DffRemuxControl,
    mut on_track_progress: F,
) -> AppResult<Option<DffRemuxTrackResult>>
where
    F: FnMut(f32, String),
{
    let (mut src_file, src_info) = open_and_parse_dsd_source(src_path)?;
    if src_info.container != DsdContainerFormat::Dff {
        return Err(AppError::InvalidInput("仅支持 Philips .dff 源文件".to_string()));
    }

    let channels = src_info.channels as usize;
    let valid_bytes_per_ch = src_info.valid_bytes_per_channel;
    let sample_count = valid_bytes_per_ch
        .checked_mul(8)
        .ok_or_else(|| AppError::InvalidInput("DSD 采样计数溢出".to_string()))?;
    let superblocks = valid_bytes_per_ch.div_ceil(DSF_BLOCK_SIZE_PER_CHANNEL as u64);

    let (id3_trailer, cover_embedded) = build_id3v2_trailer(item, album_title, cover_payload);
    let (hdr, _data_payload_bytes, total_file_size) = build_dsf_header(
        src_info.channels,
        src_info.dsd_sample_rate,
        sample_count,
        superblocks,
        id3_trailer.len() as u64,
    )?;

    src_file.seek(SeekFrom::Start(src_info.data_offset))?;
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, src_file);

    // Declared BEFORE `writer` so reverse drop order closes `out_file` first and removes
    // `part_dsf` automatically on any I/O, ENOSPC, truncation, or verification error.
    let mut part_guard = PartFileCleanupGuard {
        path: part_dsf,
        committed: false,
    };
    let out_file = File::create(part_dsf)?;
    let mut writer = BufWriter::with_capacity(IO_BUF_BYTES, out_file);
    writer.write_all(&hdr)?;

    let mut src_hashers: Vec<Md5> = (0..channels).map(|_| Md5::new()).collect();
    let mut interleaved_buf = vec![0u8; DSF_BLOCK_SIZE_PER_CHANNEL * channels];
    let mut ch_blocks: Vec<Vec<u8>> = (0..channels)
        .map(|_| vec![DSF_TAIL_PAD_BYTE; DSF_BLOCK_SIZE_PER_CHANNEL])
        .collect();
    let mut ch_msb_scratch: Vec<Vec<u8>> = (0..channels)
        .map(|_| vec![0u8; DSF_BLOCK_SIZE_PER_CHANNEL])
        .collect();

    let mut bytes_done_per_ch = 0u64;
    let mut sb_done = 0u64;

    while bytes_done_per_ch < valid_bytes_per_ch {
        if control.is_cancelled() {
            drop(writer);
            let _ = fs::remove_file(part_dsf);
            return Ok(None);
        }

        let valid_in_sb = (valid_bytes_per_ch - bytes_done_per_ch)
            .min(DSF_BLOCK_SIZE_PER_CHANNEL as u64) as usize;
        let read_len = valid_in_sb * channels;
        reader.read_exact(&mut interleaved_buf[..read_len])?;

        for i in 0..valid_in_sb {
            let base = i * channels;
            for ch in 0..channels {
                let msb = interleaved_buf[base + ch];
                ch_msb_scratch[ch][i] = msb;
                ch_blocks[ch][i] = BIT_REVERSE_TABLE[msb as usize];
            }
        }

        // Pad any unused tail bytes in the final 4096-byte channel block strictly with `0x69`.
        if valid_in_sb < DSF_BLOCK_SIZE_PER_CHANNEL {
            for blk in &mut ch_blocks {
                blk[valid_in_sb..DSF_BLOCK_SIZE_PER_CHANNEL].fill(DSF_TAIL_PAD_BYTE);
            }
        }

        for ch in 0..channels {
            src_hashers[ch].update(&ch_msb_scratch[ch][..valid_in_sb]);
            writer.write_all(&ch_blocks[ch])?;
        }

        bytes_done_per_ch += valid_in_sb as u64;
        sb_done += 1;

        if sb_done % 32 == 0 || bytes_done_per_ch == valid_bytes_per_ch {
            let frac = (bytes_done_per_ch as f32) / (valid_bytes_per_ch.max(1) as f32);
            on_track_progress(
                frac * 0.80,
                format!("封装 {} ({:.0}%)", item.title, frac * 100.0),
            );
        }
    }

    if !id3_trailer.is_empty() {
        writer.write_all(&id3_trailer)?;
    }
    writer.flush()?;
    let inner_out = writer
        .into_inner()
        .map_err(|e| AppError::Io(format!("刷新 DSF 缓冲区失败: {}", e.error())))?;
    inner_out.sync_all()?;
    drop(inner_out);

    let src_combined_hash = finalize_channel_hashes(src_hashers);

    // Mandatory post-write 1-bit DSD stream cryptographic verification before commit!
    on_track_progress(0.85, format!("校验 1-bit 采样流哈希: {}", item.title));
    let dst_combined_hash = verify_dsf_bitstream_hash(
        part_dsf,
        src_info.channels,
        src_info.dsd_sample_rate,
        valid_bytes_per_ch,
        control,
    )?;

    let Some(dst_hash) = dst_combined_hash else {
        let _ = fs::remove_file(part_dsf);
        return Ok(None);
    };

    if src_combined_hash != dst_hash {
        let _ = fs::remove_file(part_dsf);
        return Err(AppError::Internal(format!(
            "DSD 1-bit 采样流校验不一致（源 {src_combined_hash} != 封装后 {dst_hash}），已中止写入"
        )));
    }

    if final_dsf.exists() {
        let _ = fs::remove_file(final_dsf);
    }
    fs::rename(part_dsf, final_dsf)?;
    part_guard.committed = true;
    on_track_progress(1.0, format!("已完成并校验一致: {}", item.title));

    Ok(Some(DffRemuxTrackResult {
        source_path: src_path.to_string_lossy().into_owned(),
        output_path: final_dsf.to_string_lossy().into_owned(),
        title: item.title.clone(),
        dsd_tier: item.dsd_tier.clone(),
        sample_count,
        bitstream_hash_hex: dst_hash,
        verified_bit_exact: true,
        cover_embedded,
        bytes_written: total_file_size,
    }))
}

fn finalize_channel_hashes(hashers: Vec<Md5>) -> String {
    let mut master = Md5::new();
    for h in hashers {
        master.update(h.finalize());
    }
    hex::encode(master.finalize())
}

fn verify_dsf_bitstream_hash(
    dsf_path: &Path,
    expected_channels: u16,
    expected_sample_rate: u32,
    expected_valid_bytes_per_ch: u64,
    control: &DffRemuxControl,
) -> AppResult<Option<String>> {
    let (mut dsf_file, info) = open_and_parse_dsd_source(dsf_path)?;
    if info.container != DsdContainerFormat::Dsf
        || info.channels != expected_channels
        || info.dsd_sample_rate != expected_sample_rate
        || info.valid_bytes_per_channel != expected_valid_bytes_per_ch
    {
        return Err(AppError::Internal(
            "封装后的 DSF 容器头参数与源 DFF 不匹配".to_string(),
        ));
    }

    let channels = info.channels as usize;
    let block_size = info.block_size_per_channel as usize;
    dsf_file.seek(SeekFrom::Start(info.data_offset))?;
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, dsf_file);

    let mut dst_hashers: Vec<Md5> = (0..channels).map(|_| Md5::new()).collect();
    let mut sb_buf = vec![0u8; block_size * channels];
    let mut msb_tmp = vec![0u8; block_size];
    let mut remaining = expected_valid_bytes_per_ch;

    while remaining > 0 {
        if control.is_cancelled() {
            return Ok(None);
        }
        let valid_in_sb = remaining.min(block_size as u64) as usize;
        reader.read_exact(&mut sb_buf)?;
        for ch in 0..channels {
            let src_slice = &sb_buf[ch * block_size..ch * block_size + valid_in_sb];
            if info.lsb_first {
                for (i, &b) in src_slice.iter().enumerate() {
                    msb_tmp[i] = BIT_REVERSE_TABLE[b as usize];
                }
                dst_hashers[ch].update(&msb_tmp[..valid_in_sb]);
            } else {
                dst_hashers[ch].update(src_slice);
            }
        }
        remaining -= valid_in_sb as u64;
    }

    Ok(Some(finalize_channel_hashes(dst_hashers)))
}

fn load_cover_for_id3(cover_path: &Path) -> Option<(Vec<u8>, MimeType)> {
    let meta = fs::metadata(cover_path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_COVER_EMBED_BYTES {
        return None;
    }
    let bytes = fs::read(cover_path).ok()?;
    let mime = match cover_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => MimeType::Png,
        Some("bmp") => MimeType::Bmp,
        Some("gif") => MimeType::Gif,
        _ => MimeType::Jpeg,
    };
    Some((bytes, mime))
}

fn build_id3v2_trailer(
    item: &DffRemuxTrackItem,
    album_title: &str,
    cover_payload: Option<&(Vec<u8>, MimeType)>,
) -> (Vec<u8>, bool) {
    let mut id3_tag = lofty::id3::v2::Id3v2Tag::default();
    if !item.title.trim().is_empty() {
        id3_tag.set_title(item.title.trim().to_string());
    }
    if !item.artist.trim().is_empty() {
        id3_tag.set_artist(item.artist.trim().to_string());
    }
    if !album_title.trim().is_empty() {
        id3_tag.set_album(album_title.trim().to_string());
    }
    if item.track_no > 0 {
        id3_tag.set_track(item.track_no);
    }
    let mut cover_embedded = false;
    if let Some((bytes, mime)) = cover_payload {
        let pic = Picture::new_unchecked(
            PictureType::CoverFront,
            Some(mime.clone()),
            None,
            bytes.clone(),
        );
        id3_tag.insert(lofty::id3::v2::Frame::Picture(
            lofty::id3::v2::AttachedPictureFrame::new(lofty::TextEncoding::Latin1, pic),
        ));
        cover_embedded = true;
    }

    let mut write_opts = WriteOptions::new();
    write_opts.use_id3v23(true);
    let mut out = Vec::new();
    if let Err(err) = id3_tag.dump_to(&mut out, write_opts) {
        warn!("Skipping ID3v2 trailer during DFF->DSF remux ({}): {}", item.title, err);
        out.clear();
        cover_embedded = false;
    }
    (out, cover_embedded)
}

fn default_dsf_output_dir(source_dir: &Path) -> PathBuf {
    let parent = source_dir.parent().unwrap_or(source_dir);
    let leaf = source_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("DSD");
    parent.join(format!("{leaf} [DSF]"))
}

fn parse_track_no_and_title_from_stem(stem: &str, fallback_no: u32) -> (u32, String) {
    let trimmed = stem.trim();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() && digits.len() <= 3 {
        if let Ok(num) = digits.parse::<u32>() {
            let rest = trimmed[digits.len()..]
                .trim_start_matches(|c: char| matches!(c, ' ' | '-' | '.' | '_' | '、'))
                .trim();
            if !rest.is_empty() {
                return (num, rest.to_string());
            }
        }
    }
    (fallback_no, trimmed.to_string())
}

/// Best-effort scan of Philips DSDIFF `DIIN` sub-chunks (`DITI` title / `DIAR` artist).
fn extract_dff_diin_metadata(path: &Path) -> AppResult<(Option<String>, Option<String>)> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < 16 {
        return Ok((None, None));
    }
    let mut top = [0u8; 16];
    file.read_exact(&mut top)?;
    if &top[0..4] != b"FRM8" || &top[12..16] != b"DSD " {
        return Ok((None, None));
    }
    let Some(frm8_size) = crate::read_u64_be(&top, 4) else {
        return Ok((None, None));
    };
    let frm8_end = 12u64.saturating_add(frm8_size).min(file_len);

    let mut title = None;
    let mut artist = None;
    let mut pos = 16u64;

    while frm8_end.saturating_sub(pos) >= 12 {
        file.seek(SeekFrom::Start(pos))?;
        let mut ck = [0u8; 12];
        if file.read_exact(&mut ck).is_err() {
            break;
        }
        let id = &ck[0..4];
        let Some(size) = crate::read_u64_be(&ck, 4) else {
            break;
        };
        let data_start = pos + 12;
        let data_end = data_start.saturating_add(size).min(frm8_end);

        if id == b"DIIN" {
            let mut sub_pos = data_start;
            while data_end.saturating_sub(sub_pos) >= 12 {
                file.seek(SeekFrom::Start(sub_pos))?;
                let mut sub_ck = [0u8; 12];
                if file.read_exact(&mut sub_ck).is_err() {
                    break;
                }
                let sub_id = &sub_ck[0..4];
                let Some(sub_sz) = crate::read_u64_be(&sub_ck, 4) else {
                    break;
                };
                let sub_data = sub_pos + 12;
                if (sub_id == b"DITI" || sub_id == b"DIAR")
                    && sub_sz >= 4
                    && sub_sz <= 4096
                    && data_end.saturating_sub(sub_data) >= sub_sz
                {
                    let mut payload = vec![0u8; sub_sz as usize];
                    if file.read_exact(&mut payload).is_ok() {
                        let count = crate::read_u32_be(&payload, 0).unwrap_or(0) as usize;
                        let text_end = (4 + count).min(payload.len());
                        let text = String::from_utf8_lossy(&payload[4..text_end])
                            .trim_matches('\0')
                            .trim()
                            .to_string();
                        if !text.is_empty() {
                            if sub_id == b"DITI" {
                                title = Some(text);
                            } else {
                                artist = Some(text);
                            }
                        }
                    }
                }
                let padded = sub_sz.saturating_add(sub_sz & 1);
                let next_sub = sub_data.saturating_add(padded);
                if next_sub <= sub_pos || next_sub > data_end {
                    break;
                }
                sub_pos = next_sub;
            }
            break;
        }

        let padded = size.saturating_add(size & 1);
        let next_pos = data_start.saturating_add(padded);
        if next_pos <= pos || next_pos > frm8_end {
            break;
        }
        pos = next_pos;
    }

    Ok((title, artist))
}
