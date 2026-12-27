use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use chrono::Utc;
use tempfile::tempdir;

use crate::audio::dop_stream::{
    should_engage_dop, DopStreamServer, DOP_MARKER_EVEN, DOP_MARKER_ODD, STANDARD_WAV_HEADER_BYTES,
};
use crate::audio::gapless_cue::{
    can_append_gapless_next, compute_adaptive_poll_sleep, plan_cue_transition, CueBoundaryDecision,
    GracefulStopState,
};
use crate::audio::os_guard::{disable_process_eco_qos, PlaybackSleepGuard, ProAudioThreadGuard};
use crate::audio::purity::inspect_track_purity;
use crate::audio::queue_ops::{
    append_to_queue, insert_play_next, move_queue_item, remove_at_index, QueueInsertOutcome,
    QueueRemoveOutcome,
};
use crate::audio::ram_buffer::{normalize_ram_preload_max_mb, RamTrackCache};
use crate::audio::scanner::{extract_edition_suffix, LibraryService};
use crate::audio::waveform::compute_waveform_envelope;
use crate::db::Database;
use crate::models::{LocalAlbum, LocalTrack};

// ============================================================================
// Deterministic Test Fixtures & Helpers
// ============================================================================

fn send_raw_http_request(
    url: &str,
    method: &str,
    range: Option<&str>,
) -> (u16, HashMap<String, String>, Vec<u8>) {
    let stripped = url
        .strip_prefix("http://")
        .expect("loopback URL must start with http://");
    let (host_port, path) = stripped
        .split_once('/')
        .expect("loopback URL must contain path");

    let mut stream = TcpStream::connect(host_port).expect("connect to loopback HTTP server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set HTTP read timeout");

    let mut req = format!("{method} /{path} HTTP/1.1\r\nHost: {host_port}\r\n");
    if let Some(r) = range {
        req.push_str(&format!("Range: {r}\r\n"));
    }
    req.push_str("Connection: close\r\n\r\n");

    stream
        .write_all(req.as_bytes())
        .expect("write HTTP request");
    stream.flush().expect("flush HTTP request");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read HTTP response");

    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response must contain CRLFCRLF header separator");
    let header_text =
        String::from_utf8(raw[..header_end].to_vec()).expect("HTTP headers must be valid UTF-8");
    let mut lines = header_text.lines();
    let status_line = lines.next().expect("HTTP status line");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("HTTP status code token")
        .parse()
        .expect("numeric HTTP status code");

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    (status_code, headers, raw[header_end + 4..].to_vec())
}

fn write_synthetic_dsf(
    path: &Path,
    sample_rate: u32,
    bits_per_sample: u32,
    block_size: u32,
    sample_count: u64,
    left: &[u8],
    right: &[u8],
) {
    let channels: u32 = 2;
    let block_usize = block_size as usize;
    let max_len = left.len().max(right.len());
    let num_superblocks = max_len.div_ceil(block_usize).max(1);

    let mut payload = Vec::with_capacity(num_superblocks * (channels as usize) * block_usize);
    for sb in 0..num_superblocks {
        let start = sb * block_usize;
        for ch in [left, right] {
            for i in 0..block_usize {
                payload.push(ch.get(start + i).copied().unwrap_or(0x69));
            }
        }
    }

    let data_chunk_size = 12u64 + payload.len() as u64;
    let total_file_size = 28u64 + 52u64 + data_chunk_size;

    let mut out = Vec::with_capacity(total_file_size as usize);
    // DSD chunk (28 bytes)
    out.extend_from_slice(b"DSD ");
    out.extend_from_slice(&28u64.to_le_bytes());
    out.extend_from_slice(&total_file_size.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());

    // fmt chunk (52 bytes)
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&52u64.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // format version
    out.extend_from_slice(&0u32.to_le_bytes()); // format_id = 0 (raw DSD)
    out.extend_from_slice(&channels.to_le_bytes()); // channel_type = stereo
    out.extend_from_slice(&channels.to_le_bytes()); // channel_num = 2
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(&sample_count.to_le_bytes());
    out.extend_from_slice(&block_size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved

    // data chunk
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_chunk_size.to_le_bytes());
    out.extend_from_slice(&payload);

    fs::write(path, &out).expect("write synthetic DSF");
}

fn encode_ieee_extended_80(rate: u32) -> [u8; 10] {
    if rate == 0 {
        return [0u8; 10];
    }
    let msb_bit = 31 - rate.leading_zeros();
    let exponent = (16_383 + msb_bit) as u16;
    let mantissa = (rate as u64) << (63 - msb_bit);
    let mut out = [0u8; 10];
    out[0..2].copy_from_slice(&exponent.to_be_bytes());
    out[2..10].copy_from_slice(&mantissa.to_be_bytes());
    out
}

fn write_pcm24_wav(path: &Path, sample_rate: u32, channels: u16, samples_i32: &[i32]) {
    let bits_per_sample: u16 = 24;
    let bytes_per_sample: u32 = 3;
    let block_align: u16 = channels * 3;
    let byte_rate: u32 = sample_rate * (channels as u32) * bytes_per_sample;
    let data_size: u32 = (samples_i32.len() as u32) * bytes_per_sample;
    let riff_size: u32 = 36 + data_size;

    let mut payload = Vec::with_capacity(data_size as usize);
    for &sample in samples_i32 {
        let bytes = sample.to_le_bytes();
        payload.extend_from_slice(&bytes[0..3]);
    }

    let mut file = File::create(path).expect("create synthetic 24-bit WAV");
    file.write_all(b"RIFF").unwrap();
    file.write_all(&riff_size.to_le_bytes()).unwrap();
    file.write_all(b"WAVE").unwrap();
    file.write_all(b"fmt ").unwrap();
    file.write_all(&16u32.to_le_bytes()).unwrap();
    file.write_all(&1u16.to_le_bytes()).unwrap();
    file.write_all(&channels.to_le_bytes()).unwrap();
    file.write_all(&sample_rate.to_le_bytes()).unwrap();
    file.write_all(&byte_rate.to_le_bytes()).unwrap();
    file.write_all(&block_align.to_le_bytes()).unwrap();
    file.write_all(&bits_per_sample.to_le_bytes()).unwrap();
    file.write_all(b"data").unwrap();
    file.write_all(&data_size.to_le_bytes()).unwrap();
    file.write_all(&payload).unwrap();
}

fn write_pcm24_aiff(path: &Path, sample_rate: u32, channels: u16, samples_i32: &[i32]) {
    let num_frames = (samples_i32.len() / channels as usize) as u32;
    let mut pcm = Vec::with_capacity(samples_i32.len() * 3);
    for &sample in samples_i32 {
        let bytes = sample.to_be_bytes();
        pcm.extend_from_slice(&bytes[1..4]);
    }

    let ssnd_size = 8 + pcm.len() as u32;
    let ssnd_padded = ssnd_size + (ssnd_size & 1);
    let form_size = 4 + (8 + 18) + (8 + ssnd_padded);

    let mut file = File::create(path).expect("create synthetic 24-bit AIFF");
    file.write_all(b"FORM").unwrap();
    file.write_all(&form_size.to_be_bytes()).unwrap();
    file.write_all(b"AIFF").unwrap();
    file.write_all(b"COMM").unwrap();
    file.write_all(&18u32.to_be_bytes()).unwrap();
    file.write_all(&channels.to_be_bytes()).unwrap();
    file.write_all(&num_frames.to_be_bytes()).unwrap();
    file.write_all(&24u16.to_be_bytes()).unwrap();
    file.write_all(&encode_ieee_extended_80(sample_rate))
        .unwrap();
    file.write_all(b"SSND").unwrap();
    file.write_all(&ssnd_size.to_be_bytes()).unwrap();
    file.write_all(&0u32.to_be_bytes()).unwrap();
    file.write_all(&0u32.to_be_bytes()).unwrap();
    file.write_all(&pcm).unwrap();
    if (ssnd_size & 1) == 1 {
        file.write_all(&[0u8]).unwrap();
    }
}

fn make_track(
    id: &str,
    album_id: &str,
    file_path: &str,
    format: &str,
    sample_rate: u32,
    bit_depth: u16,
    channels: u16,
) -> LocalTrack {
    LocalTrack {
        id: id.to_string(),
        album_id: album_id.to_string(),
        disc_no: 1,
        track_no: 1,
        title: format!("Track {id}"),
        artist: "Test Artist".to_string(),
        file_path: file_path.to_string(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: 240.0,
        format: format.to_string(),
        sample_rate,
        bit_depth,
        channels,
        bitrate_kbps: 2_304,
        is_favorite: false,
        cover_path: None,
        ..Default::default()
    }
}

// ============================================================================
// 1. DoP v1.1 DSF Bit-Reversal, Alternating Markers & Loopback HTTP Range
// ============================================================================

#[test]
fn test_dop_v11_dsf_bit_reversal_markers_and_http_range() {
    let dir = tempdir().expect("create temp dir");
    let dsf_path = dir.path().join("master_dsd64.dsf");

    // 2 superblocks x 4096 bytes/ch = 8192 DSD bytes/ch = 4096 DoP frames = 65536 1-bit samples/ch
    let block_size: u32 = 4096;
    let bytes_per_ch: usize = 8192;
    let left_raw: Vec<u8> = (0..bytes_per_ch)
        .map(|i| ((i.wrapping_mul(37).wrapping_add(13)) & 0xFF) as u8)
        .collect();
    let right_raw: Vec<u8> = (0..bytes_per_ch)
        .map(|i| ((i.wrapping_mul(53).wrapping_add(129)) & 0xFF) as u8)
        .collect();
    let sample_count = (bytes_per_ch as u64) * 8;

    write_synthetic_dsf(
        &dsf_path,
        2_822_400,
        1, // LSB-first per Sony DSF specification
        block_size,
        sample_count,
        &left_raw,
        &right_raw,
    );

    let server = DopStreamServer::new().expect("start DopStreamServer");
    let prepared = server
        .register_dsd_file(&dsf_path)
        .expect("register DSD64 DSF");

    let expected_frames: u64 = 4096;
    let expected_pcm_bytes: u64 = expected_frames * 6;
    let expected_total_bytes: u64 = (STANDARD_WAV_HEADER_BYTES as u64) + expected_pcm_bytes;

    assert_eq!(prepared.dsd_sample_rate, 2_822_400);
    assert_eq!(prepared.dop_pcm_sample_rate, 176_400);
    assert_eq!(prepared.channels, 2);
    assert_eq!(prepared.total_virtual_bytes, expected_total_bytes);

    // Full HTTP 200 OK stream
    let (status_200, headers_200, full_body) = send_raw_http_request(&prepared.url, "GET", None);
    assert_eq!(status_200, 200);
    assert_eq!(
        headers_200.get("content-type").map(String::as_str),
        Some("audio/wav")
    );
    assert_eq!(
        headers_200.get("accept-ranges").map(String::as_str),
        Some("bytes")
    );
    assert_eq!(full_body.len(), expected_total_bytes as usize);

    // Validate 44-byte RIFF WAVE 24-bit / 176.4kHz stereo PCM header
    assert_eq!(&full_body[0..4], b"RIFF");
    assert_eq!(&full_body[8..12], b"WAVE");
    assert_eq!(&full_body[12..16], b"fmt ");
    assert_eq!(u16::from_le_bytes([full_body[20], full_body[21]]), 1);
    assert_eq!(u16::from_le_bytes([full_body[22], full_body[23]]), 2);
    assert_eq!(
        u32::from_le_bytes(full_body[24..28].try_into().unwrap()),
        176_400
    );
    assert_eq!(u16::from_le_bytes([full_body[32], full_body[33]]), 6);
    assert_eq!(u16::from_le_bytes([full_body[34], full_body[35]]), 24);
    assert_eq!(&full_body[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes(full_body[40..44].try_into().unwrap()),
        expected_pcm_bytes as u32
    );

    // Validate exact LSB->MSB bit reversal and alternating 0x05 / 0xFA markers across both 4096B blocks
    let pcm = &full_body[STANDARD_WAV_HEADER_BYTES..];
    for frame_idx in 0..(expected_frames as usize) {
        let marker = if (frame_idx & 1) == 0 {
            DOP_MARKER_EVEN
        } else {
            DOP_MARKER_ODD
        };
        let off = frame_idx * 6;
        let expected_frame = [
            left_raw[frame_idx * 2 + 1].reverse_bits(),
            left_raw[frame_idx * 2].reverse_bits(),
            marker,
            right_raw[frame_idx * 2 + 1].reverse_bits(),
            right_raw[frame_idx * 2].reverse_bits(),
            marker,
        ];
        assert_eq!(
            &pcm[off..off + 6],
            &expected_frame,
            "DoP frame {frame_idx} bit-reversal or marker mismatch"
        );
    }

    // HTTP 206 Partial Content: unaligned range spanning WAV header into PCM frame 0..4
    let (status_hdr_span, hdrs_span, body_hdr_span) =
        send_raw_http_request(&prepared.url, "GET", Some("bytes=41-68"));
    let expected_hdr_span_range = format!("bytes 41-68/{expected_total_bytes}");
    assert_eq!(status_hdr_span, 206);
    assert_eq!(
        hdrs_span.get("content-range").map(String::as_str),
        Some(expected_hdr_span_range.as_str())
    );
    assert_eq!(body_hdr_span.as_slice(), &full_body[41..=68]);

    // HTTP 206 Partial Content: unaligned byte seek crossing the 4096-byte DSF superblock boundary
    // Frame 2047 starts at virtual byte 44 + 2047 * 6 = 12326 (odd -> 0xFA);
    // Frame 2048 starts at virtual byte 44 + 2048 * 6 = 12332 (even -> 0x05, superblock 1);
    // Frame 2049 starts at virtual byte 44 + 2049 * 6 = 12338 (odd -> 0xFA).
    let (status_sb, hdrs_sb, body_sb) =
        send_raw_http_request(&prepared.url, "GET", Some("bytes=12325-12349"));
    let expected_sb_range = format!("bytes 12325-12349/{expected_total_bytes}");
    assert_eq!(status_sb, 206);
    assert_eq!(
        hdrs_sb.get("content-range").map(String::as_str),
        Some(expected_sb_range.as_str())
    );
    assert_eq!(body_sb.as_slice(), &full_body[12325..=12349]);
    // Verify alternating 0xFA -> 0x05 -> 0xFA markers directly inside the unaligned range slice
    assert_eq!(body_sb[3], DOP_MARKER_ODD);
    assert_eq!(body_sb[6], DOP_MARKER_ODD);
    assert_eq!(body_sb[9], DOP_MARKER_EVEN);
    assert_eq!(body_sb[12], DOP_MARKER_EVEN);
    assert_eq!(body_sb[15], DOP_MARKER_ODD);
    assert_eq!(body_sb[18], DOP_MARKER_ODD);

    // Clearing the server revokes registered URL cleanly
    server.clear();
    let (status_cleared, _, _) = send_raw_http_request(&prepared.url, "GET", None);
    assert_eq!(status_cleared, 404);

    // DoP safety interlock checks
    assert!(should_engage_dop(
        "native",
        true,
        true,
        "wasapi/{usb-dac}",
        true
    ));
    assert!(should_engage_dop("native", true, true, "auto", true));
    assert!(!should_engage_dop(
        "native",
        false,
        true,
        "wasapi/{usb-dac}",
        true
    ));
    assert!(!should_engage_dop(
        "native",
        true,
        false,
        "wasapi/{usb-dac}",
        true
    ));
    assert!(!should_engage_dop(
        "pcm",
        true,
        true,
        "wasapi/{usb-dac}",
        true
    ));
    assert!(!should_engage_dop(
        "off",
        true,
        true,
        "wasapi/{usb-dac}",
        true
    ));
    assert!(!should_engage_dop("native", true, true, "auto", false));
}

// ============================================================================
// 2. RAM Track Cache Preload, HTTP 200/206 Byte-Exact Range & LRU Eviction
// ============================================================================

#[test]
fn test_ram_track_cache_preload_http_range_and_eviction() {
    let dir = tempdir().expect("create temp dir");
    let payload_len = 16_384usize;

    let mut paths = Vec::new();
    let mut payloads = Vec::new();
    for idx in 0..5u8 {
        let p = dir.path().join(format!("track_{idx:02}.flac"));
        let data: Vec<u8> = (0..payload_len)
            .map(|i| ((i.wrapping_mul(29).wrapping_add((idx as usize) * 17 + 3)) % 251) as u8)
            .collect();
        fs::write(&p, &data).expect("write temp audio file");
        paths.push(p);
        payloads.push(data);
    }

    assert_eq!(normalize_ram_preload_max_mb(0), 0);
    assert_eq!(normalize_ram_preload_max_mb(128), 256);
    assert_eq!(normalize_ram_preload_max_mb(512), 512);
    assert_eq!(normalize_ram_preload_max_mb(2048), 1024);

    let cache = RamTrackCache::new(256).expect("start RamTrackCache");
    assert_eq!(cache.max_mb(), 256);
    assert_eq!(cache.active_bytes(), 0);

    // Preload 4 tracks (filling the 4-slot RAM cache window)
    let h0 = cache
        .preload_file(&paths[0])
        .expect("preload 0")
        .expect("handle 0");
    let h1 = cache
        .preload_file(&paths[1])
        .expect("preload 1")
        .expect("handle 1");
    let h2 = cache
        .preload_file(&paths[2])
        .expect("preload 2")
        .expect("handle 2");
    let h3 = cache
        .preload_file(&paths[3])
        .expect("preload 3")
        .expect("handle 3");

    assert_eq!(h0.bytes, payload_len as u64);
    assert_eq!(cache.active_bytes(), (payload_len as u64) * 4);

    // HTTP 200 full GET matches disk byte-for-byte
    let (st_200, hdr_200, body_200) = send_raw_http_request(&h0.url, "GET", None);
    assert_eq!(st_200, 200);
    assert_eq!(
        hdr_200.get("content-type").map(String::as_str),
        Some("audio/flac")
    );
    assert_eq!(body_200, payloads[0]);

    // HTTP 206 Partial Content Range requests (closed, open-ended, suffix) match disk byte-for-byte
    let (st_closed, hdr_closed, body_closed) =
        send_raw_http_request(&h0.url, "GET", Some("bytes=137-1024"));
    assert_eq!(st_closed, 206);
    assert_eq!(
        hdr_closed.get("content-range").map(String::as_str),
        Some("bytes 137-1024/16384")
    );
    assert_eq!(body_closed.as_slice(), &payloads[0][137..=1024]);

    let (st_open, _, body_open) = send_raw_http_request(&h0.url, "GET", Some("bytes=16000-"));
    assert_eq!(st_open, 206);
    assert_eq!(body_open.as_slice(), &payloads[0][16000..]);

    let (st_suffix, _, body_suffix) = send_raw_http_request(&h0.url, "GET", Some("bytes=-96"));
    assert_eq!(st_suffix, 206);
    assert_eq!(body_suffix.as_slice(), &payloads[0][payload_len - 96..]);

    // O(1) cache hit reuse returns exact same handle (token + URL) and updates LRU recency + pin
    let h0_hit = cache
        .preload_file(&paths[0])
        .expect("cache hit 0")
        .expect("handle 0 hit");
    assert_eq!(h0_hit, h0);
    assert_eq!(cache.active_bytes(), (payload_len as u64) * 4);

    // Preloading track 4 triggers LRU eviction of track 1 (oldest unpinned entry), while keeping track 0
    let h4 = cache
        .preload_file(&paths[4])
        .expect("preload 4")
        .expect("handle 4");
    assert_eq!(cache.active_bytes(), (payload_len as u64) * 4);

    let (st_evicted, _, _) = send_raw_http_request(&h1.url, "GET", None);
    assert_eq!(st_evicted, 404);

    for (handle, expected) in [
        (&h0, &payloads[0]),
        (&h2, &payloads[2]),
        (&h3, &payloads[3]),
        (&h4, &payloads[4]),
    ] {
        let (st, _, body) = send_raw_http_request(&handle.url, "GET", None);
        assert_eq!(st, 200);
        assert_eq!(&body, expected);
    }

    // Disabling RAM preload via set_max_mb(0) clears all cached entries cleanly
    cache.set_max_mb(0);
    assert_eq!(cache.max_mb(), 0);
    assert_eq!(cache.active_bytes(), 0);
    assert!(cache
        .preload_file(&paths[0])
        .expect("preload while disabled")
        .is_none());

    let (st_after_zero, _, _) = send_raw_http_request(&h4.url, "GET", None);
    assert_eq!(st_after_zero, 404);
}

// ============================================================================
// 3. OS Guard: MMCSS Pro Audio Thread Guard, EcoQoS & Sleep Inhibitor Lifecycle
// ============================================================================

#[test]
fn test_os_guard_pro_audio_and_sleep_guard_lifecycle() {
    let guard_first = ProAudioThreadGuard::enter();
    let elevated_first = guard_first.is_elevated();
    drop(guard_first);

    let guard_second = ProAudioThreadGuard::enter();
    assert_eq!(guard_second.is_elevated(), elevated_first);
    drop(guard_second);

    // Process EcoQoS opt-out must execute cleanly without panicking and stay consistent
    let eco_first = disable_process_eco_qos();
    let eco_second = disable_process_eco_qos();
    assert_eq!(eco_first, eco_second);

    // PlaybackSleepGuard idempotent state transitions + clean release on Drop
    let sleep_guard = Arc::new(PlaybackSleepGuard::new());
    assert!(!sleep_guard.is_active());

    sleep_guard.set_playing(false);
    assert!(!sleep_guard.is_active());

    sleep_guard.set_playing(true);
    assert!(sleep_guard.is_active());
    sleep_guard.set_playing(true);
    assert!(sleep_guard.is_active());

    sleep_guard.set_playing(false);
    assert!(!sleep_guard.is_active());
    sleep_guard.set_playing(false);
    assert!(!sleep_guard.is_active());

    // Thread-safe cross-thread toggle and active Drop cleanup
    let bg_guard = Arc::clone(&sleep_guard);
    thread::spawn(move || {
        bg_guard.set_playing(true);
        assert!(bg_guard.is_active());
    })
    .join()
    .expect("sleep guard worker thread");
    assert!(sleep_guard.is_active());
    drop(sleep_guard);
}

// ============================================================================
// 4. Gapless PCM Append, Red Book CUE INDEX 00 Continuity & Adaptive Polling
// ============================================================================

#[test]
fn test_gapless_and_redbook_cue_index00_continuity_and_graceful_stop() {
    let dir = tempdir().expect("create temp dir");
    let f1 = dir.path().join("01.flac");
    let f2 = dir.path().join("02.flac");
    let f_44k = dir.path().join("03_44k.flac");
    let f_dsf = dir.path().join("04.dsf");
    fs::write(&f1, b"pcm-1").unwrap();
    fs::write(&f2, b"pcm-2").unwrap();
    fs::write(&f_44k, b"pcm-44k").unwrap();
    fs::write(&f_dsf, b"dsd-4").unwrap();

    let t_cur = make_track(
        "t1",
        "alb-pcm",
        &f1.to_string_lossy(),
        "FLAC",
        96_000,
        24,
        2,
    );
    let t_next_same = make_track(
        "t2",
        "alb-pcm",
        &f2.to_string_lossy(),
        "FLAC",
        96_000,
        24,
        2,
    );
    let t_next_cross_rate = make_track(
        "t3",
        "alb-pcm",
        &f_44k.to_string_lossy(),
        "FLAC",
        44_100,
        24,
        2,
    );
    let t_next_dsd = make_track(
        "t4",
        "alb-pcm",
        &f_dsf.to_string_lossy(),
        "DSD64",
        2_822_400,
        1,
        2,
    );
    let mut t_next_cue = t_next_same.clone();
    t_next_cue.id = "t5".to_string();
    t_next_cue.cue_path = Some(dir.path().join("album.cue").to_string_lossy().into_owned());

    let mut gs = GracefulStopState::new();
    assert_eq!(gs.mode(), "off");
    assert!(!gs.is_active());

    // Same-rate PCM in list mode -> allowed
    assert!(can_append_gapless_next(
        &t_cur,
        &t_next_same,
        "list",
        &gs,
        1_000
    ));
    // Cross-rate PCM -> blocked
    assert!(!can_append_gapless_next(
        &t_cur,
        &t_next_cross_rate,
        "list",
        &gs,
        1_000
    ));
    // DSD -> blocked
    assert!(!can_append_gapless_next(
        &t_cur,
        &t_next_dsd,
        "list",
        &gs,
        1_000
    ));
    // CUE virtual track -> blocked
    assert!(!can_append_gapless_next(
        &t_cur,
        &t_next_cue,
        "list",
        &gs,
        1_000
    ));
    // Graceful stop `afterTrack` -> blocked
    gs.set_mode("afterTrack", 1_000);
    assert!(gs.is_active());
    assert!(!can_append_gapless_next(
        &t_cur,
        &t_next_same,
        "list",
        &gs,
        1_000
    ));
    gs.clear();

    // Red Book CUE image with 2.0s INDEX 00 -> INDEX 01 pre-gap (210.0s -> 212.0s)
    let cd_image = r"D:\Archive\RedBookCD.flac";
    let mut c1 = make_track("c1", "alb-cd", cd_image, "FLAC", 44_100, 16, 2);
    c1.cue_path = Some(r"D:\Archive\RedBookCD.cue".to_string());
    c1.start_secs = 0.0;
    c1.end_secs = Some(210.0);

    let mut c2 = make_track("c2", "alb-cd", cd_image, "FLAC", 44_100, 16, 2);
    c2.cue_path = Some(r"D:\Archive\RedBookCD.cue".to_string());
    c2.start_secs = 212.0; // 2.0s Red Book INDEX 00 -> INDEX 01 pre-gap (> old 0.25s bug threshold)
    c2.end_secs = Some(420.0);

    let mut c3 = make_track("c3", "alb-cd", cd_image, "FLAC", 44_100, 16, 2);
    c3.cue_path = Some(r"D:\Archive\RedBookCD.cue".to_string());
    c3.start_secs = 600.0; // Non-adjacent / large gap jump target
    c3.end_secs = Some(800.0);

    let other_album_track = make_track(
        "next-alb-1",
        "alb-other",
        r"D:\Archive\OtherAlbum\01.flac",
        "FLAC",
        96_000,
        24,
        2,
    );

    let cue_queue = vec![c1.clone(), c2.clone(), c3.clone(), other_album_track];

    // 2.0s Red Book INDEX 00 -> INDEX 01 pre-gap MUST continue seamlessly with zero seek
    assert_eq!(
        plan_cue_transition(&cue_queue, 0, &c1, 209.96, 210.0, "list", None, &gs, 2_000),
        CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 1 }
    );

    // Non-adjacent shuffle jump (track 0 -> track 2) & large gap -> SameFileSeek
    assert_eq!(
        plan_cue_transition(
            &cue_queue,
            0,
            &c1,
            209.96,
            210.0,
            "shuffle",
            Some(2),
            &gs,
            2_000
        ),
        CueBoundaryDecision::SameFileSeek {
            next_index: 2,
            seek_secs: 600.0
        }
    );
    assert_eq!(
        plan_cue_transition(&cue_queue, 1, &c2, 419.95, 420.0, "list", None, &gs, 2_000),
        CueBoundaryDecision::SameFileSeek {
            next_index: 2,
            seek_secs: 600.0
        }
    );

    // Graceful stop `afterTrack` stops cleanly at track boundary
    gs.set_mode("afterTrack", 2_000);
    assert_eq!(
        plan_cue_transition(&cue_queue, 0, &c1, 209.96, 210.0, "list", None, &gs, 2_000),
        CueBoundaryDecision::StopGracefully
    );

    // Graceful stop `afterAlbum` continues within same album, stops on album boundary or wraparound
    gs.set_mode("afterAlbum", 2_000);
    assert_eq!(
        plan_cue_transition(&cue_queue, 0, &c1, 209.96, 210.0, "list", None, &gs, 2_000),
        CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 1 }
    );
    assert_eq!(
        plan_cue_transition(&cue_queue, 2, &c3, 799.96, 800.0, "list", None, &gs, 2_000),
        CueBoundaryDecision::StopGracefully
    );

    // Adaptive boundary polling: 15ms inside final 0.50s of a CUE track, 250ms otherwise
    assert_eq!(
        compute_adaptive_poll_sleep(true, Some(&c1), Some(209.50)),
        Duration::from_millis(15)
    );
    assert_eq!(
        compute_adaptive_poll_sleep(true, Some(&c1), Some(209.88)),
        Duration::from_millis(15)
    );
    assert_eq!(
        compute_adaptive_poll_sleep(true, Some(&c1), Some(210.00)),
        Duration::from_millis(15)
    );
    assert_eq!(
        compute_adaptive_poll_sleep(true, Some(&c1), Some(209.49)),
        Duration::from_millis(250)
    );
    assert_eq!(
        compute_adaptive_poll_sleep(false, Some(&c1), Some(209.90)),
        Duration::from_millis(250)
    );
    assert_eq!(
        compute_adaptive_poll_sleep(true, Some(&t_cur), Some(209.90)),
        Duration::from_millis(250)
    );
}

// ============================================================================
// 5. Master Purity: True 24-bit vs Padded 16-in-24 WAV, 24/96 AIFF & Waveform
// ============================================================================

#[test]
fn test_master_purity_true_24bit_vs_fake_padded_and_aiff_and_dr() {
    let dir = tempdir().expect("create temp dir");

    // 1. True 24-bit / 96 kHz stereo WAV with dynamic amplitude modulation
    let true_wav = dir.path().join("true_master_24_96.wav");
    let wav_frames = 48usize * 128;
    let mut true_samples = Vec::with_capacity(wav_frames * 2);
    for i in 0..wav_frames {
        let amp = if i < (wav_frames * 3) / 4 { 0.22 } else { 0.78 };
        let phase = (i as f64) * std::f64::consts::TAU / 32.0;
        let sample = (amp * phase.sin() * 8_388_607.0).round() as i32;
        true_samples.push(sample);
        true_samples.push(sample);
    }
    write_pcm24_wav(&true_wav, 96_000, 2, &true_samples);

    let true_report = inspect_track_purity(&true_wav).expect("inspect true 24-bit WAV");
    assert_eq!(true_report.format, "WAV");
    assert_eq!(true_report.container_bit_depth, 24);
    assert_eq!(true_report.effective_bit_depth, 24);
    assert_eq!(true_report.purity_verdict, "trueMaster");
    assert_eq!(true_report.sample_rate, 96_000);
    assert_eq!(true_report.channels, 2);
    assert!(true_report.integrity_ok);
    assert_eq!(true_report.clipped_samples, 0);
    assert!(true_report.dynamic_range_dr.is_some());
    assert!(true_report
        .peak_dbfs
        .is_some_and(|v| v.is_finite() && v <= 0.0));
    assert!(true_report
        .rms_dbfs
        .is_some_and(|v| v.is_finite() && v <= 0.0));

    // 2. Fake 24-bit WAV containing 16-bit audio zero-padded in LSB byte
    let fake_wav = dir.path().join("fake_padded_16in24.wav");
    let mut padded_samples = Vec::with_capacity(wav_frames * 2);
    for i in 0..wav_frames {
        let amp = if i < wav_frames / 2 { 0.18 } else { 0.72 };
        let phase = (i as f64) * std::f64::consts::TAU / 32.0;
        let s16 = (amp * phase.sin() * 32_767.0).round() as i16;
        let s24_padded = (s16 as i32) << 8;
        padded_samples.push(s24_padded);
        padded_samples.push(s24_padded);
    }
    write_pcm24_wav(&fake_wav, 96_000, 2, &padded_samples);

    let fake_report = inspect_track_purity(&fake_wav).expect("inspect padded 24-bit WAV");
    assert_eq!(fake_report.format, "WAV");
    assert_eq!(fake_report.container_bit_depth, 24);
    assert_eq!(fake_report.effective_bit_depth, 16);
    assert_eq!(fake_report.purity_verdict, "paddedContainer");
    assert!(fake_report.integrity_ok);
    assert!(fake_report.dynamic_range_dr.is_some());
    assert!(fake_report
        .peak_dbfs
        .is_some_and(|v| v.is_finite() && v <= 0.0));

    // 3. True 24-bit / 96 kHz big-endian stereo AIFF + 64-bar non-flat waveform envelope
    let aiff_path = dir.path().join("studio_master_24_96.aiff");
    let aiff_frames = 16_384usize;
    let mut aiff_samples = Vec::with_capacity(aiff_frames * 2);
    for i in 0..aiff_frames {
        let amp = if i < aiff_frames / 2 { 0.10 } else { 0.85 };
        let phase = (i as f64) * 0.13;
        let sample = (amp * phase.sin() * 8_388_607.0).round() as i32;
        aiff_samples.push(sample);
        aiff_samples.push(sample);
    }
    write_pcm24_aiff(&aiff_path, 96_000, 2, &aiff_samples);

    let aiff_report = inspect_track_purity(&aiff_path).expect("inspect 24/96 AIFF");
    assert_eq!(aiff_report.format, "AIFF");
    assert_eq!(aiff_report.container_bit_depth, 24);
    assert_eq!(aiff_report.effective_bit_depth, 24);
    assert_eq!(aiff_report.purity_verdict, "trueMaster");
    assert_eq!(aiff_report.sample_rate, 96_000);
    assert_eq!(aiff_report.channels, 2);
    assert_eq!(aiff_report.total_frames, aiff_frames as u64);
    assert!(aiff_report.integrity_ok);
    assert!(aiff_report.dynamic_range_dr.is_some());
    assert!(aiff_report
        .peak_dbfs
        .is_some_and(|v| v.is_finite() && v <= 0.0));
    assert!(aiff_report
        .rms_dbfs
        .is_some_and(|v| v.is_finite() && v <= 0.0));

    let envelope = compute_waveform_envelope(&aiff_path, 64).expect("compute AIFF waveform");
    assert_eq!(envelope.peaks.len(), 64);
    assert!(envelope
        .peaks
        .iter()
        .all(|&p| p.is_finite() && (0.14..=1.0).contains(&p)));
    let min_peak = envelope.peaks.iter().copied().fold(f32::INFINITY, f32::min);
    let max_peak = envelope
        .peaks
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_peak - min_peak > 0.35,
        "AIFF waveform envelope must be non-flat (min={min_peak}, max={max_peak})"
    );
    let first_half_avg: f32 = envelope.peaks[..28].iter().sum::<f32>() / 28.0;
    let second_half_avg: f32 = envelope.peaks[36..].iter().sum::<f32>() / 28.0;
    assert!(
        second_half_avg > first_half_avg + 0.30,
        "AIFF louder second half ({second_half_avg}) should clearly exceed quiet first half ({first_half_avg})"
    );
}

// ============================================================================
// 6. Scanner AIFF Indexing & Multi-Edition Folder Disambiguation
// ============================================================================

#[test]
fn test_scanner_aiff_indexing_and_edition_disambiguation() {
    let dir = tempdir().expect("create temp dir");
    let db_path = dir.path().join("library_v3.db");
    let covers_dir = dir.path().join("covers");
    let music_root = dir.path().join("Music");

    let aiff_dir = music_root.join("Album [24-96 AIFF]");
    let sacd_dir = music_root.join("Album [SACD]");
    fs::create_dir_all(&aiff_dir).expect("create AIFF album dir");
    fs::create_dir_all(&sacd_dir).expect("create SACD album dir");

    // Synthetic 24-bit / 96 kHz AIFF
    let aiff_file = aiff_dir.join("01 - Prelude.aiff");
    let aiff_samples = vec![0x0012_3456i32; 24_000 * 2];
    write_pcm24_aiff(&aiff_file, 96_000, 2, &aiff_samples);

    // Synthetic DSD64 DSF
    let dsf_file = sacd_dir.join("01 - Prelude.dsf");
    let dsd_channel = vec![0x69u8; 4096];
    write_synthetic_dsf(
        &dsf_file,
        2_822_400,
        1,
        4096,
        32_768,
        &dsd_channel,
        &dsd_channel,
    );

    let db = Database::open(&db_path).expect("open temp Database");
    let library = LibraryService::with_covers_dir(db.clone(), covers_dir);
    let scanned = library
        .scan_album_folder(&music_root)
        .expect("scan sibling album editions");

    assert_eq!(scanned.len(), 2);
    let stored_albums = db
        .list_local_albums(None, None, false)
        .expect("list local albums");
    assert_eq!(stored_albums.len(), 2);

    let aiff_album = scanned
        .iter()
        .find(|a| Path::new(&a.folder_path) == aiff_dir.as_path())
        .expect("AIFF album indexed");
    let sacd_album = scanned
        .iter()
        .find(|a| Path::new(&a.folder_path) == sacd_dir.as_path())
        .expect("SACD album indexed");

    // Distinct non-colliding IDs across sibling editions
    assert_ne!(aiff_album.id, sacd_album.id);
    assert_eq!(aiff_album.sample_rate, 96_000);
    assert_eq!(aiff_album.bit_depth, 24);
    assert_eq!(aiff_album.format_badge, "AIFF 24bit/96kHz");

    let aiff_tracks = library
        .get_album_tracks(&aiff_album.id)
        .expect("get AIFF tracks");
    assert_eq!(aiff_tracks.len(), 1);
    assert_eq!(aiff_tracks[0].format, "AIFF");
    assert_eq!(aiff_tracks[0].sample_rate, 96_000);
    assert_eq!(aiff_tracks[0].bit_depth, 24);

    let sacd_tracks = library
        .get_album_tracks(&sacd_album.id)
        .expect("get SACD tracks");
    assert_eq!(sacd_tracks.len(), 1);
    assert_eq!(sacd_tracks[0].format, "DSD64");
    assert_eq!(sacd_tracks[0].sample_rate, 2_822_400);
    assert_eq!(sacd_tracks[0].bit_depth, 1);

    // Edition suffix detection without duplication
    assert_eq!(
        extract_edition_suffix("Album [SACD]", &sacd_album.title),
        Some("SACD".to_string())
    );
    assert_eq!(
        extract_edition_suffix("Album [24-96 AIFF]", &aiff_album.title),
        Some("24-96".to_string())
    );
    assert_eq!(extract_edition_suffix("Album [SACD]", "Album (SACD)"), None);
}

// ============================================================================
// 7. Queue Operations: Play Next, Append, Move & Remove Index Invariants
// ============================================================================

#[test]
fn test_queue_ops_play_next_append_move_remove_invariants() {
    let mk = |id: &str| {
        make_track(
            id,
            "alb-q",
            &format!(r"C:\Music\{id}.flac"),
            "FLAC",
            96_000,
            24,
            2,
        )
    };
    let ids = |q: &[LocalTrack]| -> Vec<String> { q.iter().map(|t| t.id.clone()).collect() };

    let mut queue: Vec<LocalTrack> = Vec::new();
    let mut queue_index: usize = 0;

    // Append into empty queue starts at index 0
    assert_eq!(
        append_to_queue(&mut queue, &mut queue_index, vec![mk("t1"), mk("t2"), mk("t3")]),
        QueueInsertOutcome::ShouldStartAt(0)
    );
    assert_eq!(ids(&queue), vec!["t1", "t2", "t3"]);
    assert_eq!(queue_index, 0);

    // Play next inserts directly after active track ("t2" at index 1)
    queue_index = 1;
    assert_eq!(
        insert_play_next(&mut queue, &mut queue_index, vec![mk("t4"), mk("t5")]),
        QueueInsertOutcome::UpdatedInPlace { inserted_count: 2 }
    );
    assert_eq!(ids(&queue), vec!["t1", "t2", "t4", "t5", "t3"]);
    assert_eq!(queue_index, 1);
    assert_eq!(queue[queue_index].id, "t2");

    // Play next skips active duplicate ("t2") and relocates non-active duplicate ("t1")
    assert_eq!(
        insert_play_next(&mut queue, &mut queue_index, vec![mk("t2"), mk("t1")]),
        QueueInsertOutcome::UpdatedInPlace { inserted_count: 1 }
    );
    assert_eq!(ids(&queue), vec!["t2", "t1", "t4", "t5", "t3"]);
    assert_eq!(queue_index, 0);
    assert_eq!(queue[queue_index].id, "t2");

    // Append skips existing IDs ("t5") and appends new IDs ("t6") at tail
    assert_eq!(
        append_to_queue(&mut queue, &mut queue_index, vec![mk("t5"), mk("t6")]),
        QueueInsertOutcome::UpdatedInPlace { inserted_count: 1 }
    );
    assert_eq!(ids(&queue), vec!["t2", "t1", "t4", "t5", "t3", "t6"]);
    assert_eq!(queue_index, 0);

    // Focus "t4" at index 2 and verify move_queue_item crossing active in both directions
    queue_index = 2;
    assert_eq!(queue[queue_index].id, "t4");

    // Move item from before active (0) to after active (4): active shifts 2 -> 1
    assert!(move_queue_item(&mut queue, &mut queue_index, 0, 4));
    assert_eq!(ids(&queue), vec!["t1", "t4", "t5", "t3", "t2", "t6"]);
    assert_eq!(queue_index, 1);
    assert_eq!(queue[queue_index].id, "t4");

    // Move item from after active (5) to before active (0): active shifts 1 -> 2
    assert!(move_queue_item(&mut queue, &mut queue_index, 5, 0));
    assert_eq!(ids(&queue), vec!["t6", "t1", "t4", "t5", "t3", "t2"]);
    assert_eq!(queue_index, 2);
    assert_eq!(queue[queue_index].id, "t4");

    // Move active item itself (2 -> 4): active follows to index 4
    assert!(move_queue_item(&mut queue, &mut queue_index, 2, 4));
    assert_eq!(ids(&queue), vec!["t6", "t1", "t5", "t3", "t4", "t2"]);
    assert_eq!(queue_index, 4);
    assert_eq!(queue[queue_index].id, "t4");

    // Invalid / no-op moves are rejected cleanly
    assert!(!move_queue_item(&mut queue, &mut queue_index, 4, 4));
    assert!(!move_queue_item(&mut queue, &mut queue_index, 0, 99));
    assert_eq!(queue_index, 4);

    // Remove before active (1): active shifts 4 -> 3
    assert_eq!(
        remove_at_index(&mut queue, &mut queue_index, 1),
        QueueRemoveOutcome::RemovedOther
    );
    assert_eq!(ids(&queue), vec!["t6", "t5", "t3", "t4", "t2"]);
    assert_eq!(queue_index, 3);
    assert_eq!(queue[queue_index].id, "t4");

    // Remove after active (4): active stays at 3
    assert_eq!(
        remove_at_index(&mut queue, &mut queue_index, 4),
        QueueRemoveOutcome::RemovedOther
    );
    assert_eq!(ids(&queue), vec!["t6", "t5", "t3", "t4"]);
    assert_eq!(queue_index, 3);
    assert_eq!(queue[queue_index].id, "t4");

    // Remove active at tail (3): clamps to new tail (2 -> "t3")
    assert_eq!(
        remove_at_index(&mut queue, &mut queue_index, 3),
        QueueRemoveOutcome::RemovedActivePlayIndex(2)
    );
    assert_eq!(ids(&queue), vec!["t6", "t5", "t3"]);
    assert_eq!(queue_index, 2);
    assert_eq!(queue[queue_index].id, "t3");

    // Out-of-bounds removal is a safe no-op
    assert_eq!(
        remove_at_index(&mut queue, &mut queue_index, 10),
        QueueRemoveOutcome::OutOfBounds
    );
    assert_eq!(queue_index, 2);

    // Drain remaining items -> QueueEmptied resets index to 0
    assert_eq!(
        remove_at_index(&mut queue, &mut queue_index, 0),
        QueueRemoveOutcome::RemovedOther
    );
    assert_eq!(
        remove_at_index(&mut queue, &mut queue_index, 0),
        QueueRemoveOutcome::RemovedOther
    );
    assert_eq!(
        remove_at_index(&mut queue, &mut queue_index, 0),
        QueueRemoveOutcome::QueueEmptied
    );
    assert!(queue.is_empty());
    assert_eq!(queue_index, 0);
}

// ============================================================================
// 8. Database Album Play Stats Roundtrip, Ordering, DAP Filtering & Cleanup
// ============================================================================

#[test]
fn test_database_album_play_stats_roundtrip_and_cleanup() {
    let dir = tempdir().expect("create temp dir");
    let db_path = dir.path().join("play_stats_v3.db");
    let now = Utc::now().timestamp();

    {
        let db = Database::open(&db_path).expect("open isolated Database");

        let make_album = |id: &str, title: &str, folder: &str| LocalAlbum {
            id: id.to_string(),
            title: title.to_string(),
            artist: "Test Artist".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: folder.to_string(),
            track_count: 1,
            total_duration_secs: 240.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        };

        db.upsert_local_album(&make_album("alb-older", "Older Master", r"D:\Lib\Older"))
            .expect("insert alb-older");
        db.upsert_local_album(&make_album("alb-newer", "Newer Master", r"D:\Lib\Newer"))
            .expect("insert alb-newer");

        // Record 3 plays for alb-older first
        db.record_album_play("alb-older").expect("older play 1");
        db.record_album_play("alb-older").expect("older play 2");
        db.record_album_play("alb-older").expect("older play 3");

        // Transient portable-player (dap::*) and empty IDs must be silently ignored
        db.record_album_play("dap::fiio-m21::album-1")
            .expect("ignore dap id 1");
        db.record_album_play("  dap::walkman::album-2  ")
            .expect("ignore padded dap id");
        db.record_album_play("").expect("ignore empty id");
        db.record_album_play("   ").expect("ignore blank id");

        // Advance past whole-second Unix timestamp boundary so alb-newer is strictly more recent
        thread::sleep(Duration::from_millis(1_150));

        db.record_album_play("alb-newer").expect("newer play 1");
        db.record_album_play("alb-newer").expect("newer play 2");

        let stats = db.list_album_play_stats().expect("list play stats");
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].album_id, "alb-newer");
        assert_eq!(stats[0].play_count, 2);
        assert_eq!(stats[1].album_id, "alb-older");
        assert_eq!(stats[1].play_count, 3);
        assert!(
            stats[0].last_played_at > stats[1].last_played_at,
            "newest last_played_at ({}) must sort before older ({})",
            stats[0].last_played_at,
            stats[1].last_played_at
        );
    }

    // Reopen persisted SQLite DB to verify roundtrip durability & album-deletion cleanup
    let db_reopened = Database::open(&db_path).expect("reopen isolated Database");
    let persisted = db_reopened
        .list_album_play_stats()
        .expect("list persisted play stats");
    assert_eq!(persisted.len(), 2);
    assert_eq!(persisted[0].album_id, "alb-newer");
    assert_eq!(persisted[0].play_count, 2);
    assert_eq!(persisted[1].album_id, "alb-older");
    assert_eq!(persisted[1].play_count, 3);

    // Deleting a local album cleans up its play statistics entry
    db_reopened
        .delete_local_album("alb-newer")
        .expect("delete alb-newer");
    let after_delete = db_reopened
        .list_album_play_stats()
        .expect("list stats after delete");
    assert_eq!(after_delete.len(), 1);
    assert_eq!(after_delete[0].album_id, "alb-older");
    assert_eq!(after_delete[0].play_count, 3);
}
