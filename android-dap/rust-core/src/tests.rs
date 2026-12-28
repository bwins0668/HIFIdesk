//! Comprehensive Offline Integration & Redline Verification Tests for `hires-dap-core`.
//!
//! Covers:
//! 1. Redline #0: Zero EQ/DSP (`bit_perfect_mode == true`, `ram_preload_max_mb == 64`,
//!    `AudioSignalPath.dsp_state == "DISABLED"`).
//! 2. DoP v1.1 `0x05` / `0xFA` marker alternation & DSF LSB->MSB bit reversal.
//! 3. 1024-pt Radix-2 FFT `spectrum_fft`: synthetic 15 kHz sine (`redBook44k` / `suspectedUpsample`)
//!    vs synthetic 34 kHz Hi-Res ultrasonic signal (`nativeHiRes`).
//! 4. 64 MiB `AudioRingBuffer` tiers (`16/32/64/128 MiB`) + `on_trim_memory` shrink to `16 MiB`.
//! 5. `crypto_keystore` roundtrip + unconditional rejection of `plain:v1:`.
//! 6. `site` v1.1.0 `p.more > a`, `selecttab`, 3-row `<dl>` (`流派`/`地区`/`规格`) parsing,
//!    and `annotate_local_status` upgrade detection.
//! 7. 588-sample CD-DA frame-aligned `cue_splitter` + `dual_storage` POSIX `._*` cleanup.
//! 8. `AppCore::dispatch_command` end-to-end smoke checks across settings, library, playlists,
//!    playback, A/B comparator, forensic tools, dual storage, LAN sync, backup, and JNI envelopes.

use std::f64::consts::PI;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tempfile::tempdir;

use crate::audio::dop_stream::{
    bit_reverse_byte, dop_marker_for_frame, DopDirectStream, DopPackingFormat, DOP_MARKER_EVEN,
    DOP_MARKER_ODD,
};
use crate::audio::ring_buffer::{
    normalize_ring_capacity_mb, AudioRingBuffer, BYTES_PER_MIB, DEFAULT_RING_CAPACITY_MB,
    TRIMMED_RING_CAPACITY_MB, TRIM_MEMORY_RUNNING_LOW,
};
use crate::audio::{
    align_cue_frame_index, execute_cue_split, preview_cue_split, AudioDecoder, CueSplitControl,
    DecoderOpenOptions, OutputSampleFormat, PLAYBACK_QUEUE_UPDATED_EVENT,
};
use crate::baidu::oauth::{SECRET_BAIDU_WEB_BDUSS, SECRET_BAIDU_WEB_COOKIES};
use crate::baidu::transfer::{
    import_web_cookies_with_verifier, parse_cookie_header, resolve_svip_bduss,
};
use crate::crypto_keystore::{decrypt_secret, encrypt_secret, GlobalSecretCipher};
use crate::ecosystem::dual_storage::{clean_junk_files, get_mounted_storage_hints};
use crate::error::AppError;
use crate::forensic::spectrum_fft::analyze_pcm_samples_spectrum;
use crate::jni_bridge::{format_err_envelope, format_ok_envelope};
use crate::models::{
    AppSettings, AudioSignalPath, BaiduAuthStatus, CatalogSection, EventSink, LocalAlbum,
    NoopEventSink, PlaybackState,
};
use crate::pipeline::extractor::{
    extract_and_organize, fix_garbled_gbk_filenames, recover_mojibaked_gbk_name,
    zip_has_non_utf8_entries, ExtractionOptions, CP437_HIGH_TABLE,
};
use crate::site::{
    annotate_local_status, parse_catalog_page, parse_filter_groups, parse_next_cursor_url,
    SiteRules,
};
use crate::AppCore;

struct CaptureSink {
    events: Mutex<Vec<(String, String)>>,
}

impl CaptureSink {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }

    fn topics(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(t, _)| t.clone())
            .collect()
    }

    fn clear(&self) {
        self.events.lock().unwrap().clear();
    }

    fn payloads_for(&self, topic: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == topic)
            .filter_map(|(_, p)| serde_json::from_str::<Value>(p).ok())
            .collect()
    }
}

impl EventSink for CaptureSink {
    fn emit_json(&self, topic: &str, payload_json: &str) {
        self.events
            .lock()
            .unwrap()
            .push((topic.to_string(), payload_json.to_string()));
    }
}

/// Write a valid minimal uncompressed Sony `.dsf` stereo DSD64 file (LSB-first bit order).
fn write_synthetic_dsf(path: &Path, l_bytes: &[u8], r_bytes: &[u8]) {
    let block_size = 4096u32;
    let mut l_block = vec![0x96u8; block_size as usize];
    let mut r_block = vec![0x96u8; block_size as usize];
    for (i, &b) in l_bytes.iter().take(block_size as usize).enumerate() {
        l_block[i] = b;
    }
    for (i, &b) in r_bytes.iter().take(block_size as usize).enumerate() {
        r_block[i] = b;
    }

    let data_payload_size = (block_size as u64) * 2;
    let data_chunk_size = 12u64 + data_payload_size;
    let total_file_size = 28u64 + 52u64 + data_chunk_size;
    let sample_count = (l_bytes.len() as u64).max(4) * 8;

    let mut buf = Vec::with_capacity(total_file_size as usize);
    // "DSD " chunk (28 bytes)
    buf.extend_from_slice(b"DSD ");
    buf.extend_from_slice(&28u64.to_le_bytes());
    buf.extend_from_slice(&total_file_size.to_le_bytes());
    buf.extend_from_slice(&0u64.to_le_bytes()); // metadata pointer = 0
    // "fmt " chunk (52 bytes)
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&52u64.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes()); // format version
    buf.extend_from_slice(&0u32.to_le_bytes()); // DSD raw
    buf.extend_from_slice(&2u32.to_le_bytes()); // stereo channel type
    buf.extend_from_slice(&2u32.to_le_bytes()); // 2 channels
    buf.extend_from_slice(&2_822_400u32.to_le_bytes()); // DSD64
    buf.extend_from_slice(&1u32.to_le_bytes()); // 1 bit LSB-first
    buf.extend_from_slice(&sample_count.to_le_bytes());
    buf.extend_from_slice(&block_size.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // reserved
    // "data" chunk
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_chunk_size.to_le_bytes());
    buf.extend_from_slice(&l_block);
    buf.extend_from_slice(&r_block);

    let mut f = File::create(path).unwrap();
    f.write_all(&buf).unwrap();
}

/// Write a standard PCM 16-bit stereo 44.1 kHz WAV file with deterministic frames.
fn write_synthetic_wav_16bit_44k1(path: &Path, total_frames: usize) {
    let channels: u16 = 2;
    let sample_rate: u32 = 44_100;
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * (block_align as u32);
    let data_bytes = (total_frames as u32) * (block_align as u32);
    let riff_size = 36u32 + data_bytes;

    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());

    for n in 0..total_frames {
        let phase = 2.0 * PI * 1000.0 * (n as f64) / (sample_rate as f64);
        let sample = (phase.sin() * 16_000.0) as i16;
        out.extend_from_slice(&sample.to_le_bytes());
        out.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(path, out).unwrap();
}

#[test]
fn redline0_default_settings_and_signal_path_enforce_bit_perfect_zero_eq() {
    let settings = AppSettings::default();
    assert!(settings.bit_perfect_mode, "bit_perfect_mode must default to true");
    assert_eq!(settings.ram_preload_max_mb, 64, "ram_preload_max_mb must default to 64 MiB");
    assert_eq!(settings.dsd_output_mode, "dop");
    assert!(settings.anti_pop_drain_enabled);

    let signal_path = AudioSignalPath::default();
    assert_eq!(signal_path.dsp_state, "DISABLED");

    let serialized = serde_json::to_string(&settings).unwrap().to_ascii_lowercase();
    assert!(!serialized.contains("equalizer"));
    assert!(!serialized.contains("replaygain"));
    assert!(!serialized.contains("eqband"));
}

#[test]
fn dop_v11_marker_alternation_and_dsf_lsb_to_msb_reversal() {
    // 1. Verify strict alternating 0x05 / 0xFA markers by frame index
    assert_eq!(dop_marker_for_frame(0), DOP_MARKER_EVEN);
    assert_eq!(dop_marker_for_frame(1), DOP_MARKER_ODD);
    assert_eq!(dop_marker_for_frame(2), DOP_MARKER_EVEN);
    assert_eq!(dop_marker_for_frame(3), DOP_MARKER_ODD);

    // 2. Verify DSF LSB-first -> DoP MSB-first bit reversal on live DopDirectStream
    let dir = tempdir().unwrap();
    let dsf_path = dir.path().join("test_dsd64.dsf");
    // Frame 0: L=(0x01, 0x80) -> rev=(0x80, 0x01), R=(0x0F, 0xF0) -> rev=(0xF0, 0x0F)
    // Frame 1: L=(0xAA, 0x55) -> rev=(0x55, 0xAA), R=(0xC0, 0x03) -> rev=(0x03, 0xC0)
    write_synthetic_dsf(&dsf_path, &[0x01, 0x80, 0xAA, 0x55], &[0x0F, 0xF0, 0xC0, 0x03]);

    let mut stream = DopDirectStream::open(&dsf_path).unwrap();
    assert_eq!(stream.source().dop_pcm_sample_rate, 176_400);
    assert_eq!(stream.source().channels, 2);

    // 2 frames * 2 channels * 3 bytes/sample = 12 bytes
    let mut out = [0u8; 12];
    let n = stream
        .read_dop_bytes(&mut out, DopPackingFormat::Packed24Le)
        .unwrap();
    assert_eq!(n, 12);

    // Packed24Le layout: [b_lsb_next (second DSD byte), b_msb_first (first DSD byte), marker]
    // Frame 0 Left: first=rev(0x01)=0x80, second=rev(0x80)=0x01, marker=0x05
    assert_eq!(&out[0..3], &[bit_reverse_byte(0x80), bit_reverse_byte(0x01), 0x05]);
    // Frame 0 Right: first=rev(0x0F)=0xF0, second=rev(0xF0)=0x0F, marker=0x05
    assert_eq!(&out[3..6], &[bit_reverse_byte(0xF0), bit_reverse_byte(0x0F), 0x05]);
    // Frame 1 Left: first=rev(0xAA)=0x55, second=rev(0x55)=0xAA, marker=0xFA
    assert_eq!(&out[6..9], &[bit_reverse_byte(0x55), bit_reverse_byte(0xAA), 0xFA]);
    // Frame 1 Right: first=rev(0xC0)=0x03, second=rev(0x03)=0xC0, marker=0xFA
    assert_eq!(&out[9..12], &[bit_reverse_byte(0x03), bit_reverse_byte(0xC0), 0xFA]);
}

#[test]
fn spectrum_fft_distinguishes_redbook_upsample_from_true_34khz_hires() {
    let n_samples = 8192usize;

    // 1. 44.1 kHz signal capped at 15 kHz (< 17.5 kHz brickwall) -> lossyTranscode
    let sr_44k = 44_100u32;
    let sine_15k_44k: Vec<f64> = (0..n_samples)
        .map(|i| 0.5 * (2.0 * PI * 15_000.0 * (i as f64) / (sr_44k as f64)).sin())
        .collect();
    let rep_lossy = analyze_pcm_samples_spectrum(&sine_15k_44k, sr_44k);
    assert_eq!(rep_lossy.bins_dbfs.len(), 48);
    assert_eq!(rep_lossy.verdict, "lossyTranscode");

    // 2. 44.1 kHz full Red Book CD bandwidth (harmonics up to 19.5 kHz) -> redBook44k
    let redbook_44k: Vec<f64> = (0..n_samples)
        .map(|i| {
            let t = (i as f64) / (sr_44k as f64);
            0.35 * (2.0 * PI * 1_000.0 * t).sin()
                + 0.30 * (2.0 * PI * 15_000.0 * t).sin()
                + 0.25 * (2.0 * PI * 19_500.0 * t).sin()
        })
        .collect();
    let rep_44k = analyze_pcm_samples_spectrum(&redbook_44k, sr_44k);
    assert_eq!(rep_44k.bins_dbfs.len(), 48);
    assert_eq!(rep_44k.verdict, "redBook44k");

    // 3. 96 kHz container with ONLY <= 15 kHz content (zero energy > 22 kHz) -> suspectedUpsample
    let sr_96k = 96_000u32;
    let upsampled_96k: Vec<f64> = (0..n_samples)
        .map(|i| {
            let t = (i as f64) / (sr_96k as f64);
            0.35 * (2.0 * PI * 1_000.0 * t).sin()
                + 0.35 * (2.0 * PI * 8_000.0 * t).sin()
                + 0.30 * (2.0 * PI * 15_000.0 * t).sin()
        })
        .collect();
    let rep_upsample = analyze_pcm_samples_spectrum(&upsampled_96k, sr_96k);
    assert_eq!(rep_upsample.bins_dbfs.len(), 48);
    assert_eq!(
        rep_upsample.verdict, "suspectedUpsample",
        "96 kHz file with brickwall silence above 22 kHz must be flagged as suspectedUpsample"
    );

    // 4. 96 kHz true Hi-Res signal containing strong 34 kHz ultrasonic harmonic content -> nativeHiRes
    let hires_96k: Vec<f64> = (0..n_samples)
        .map(|i| {
            let t = (i as f64) / (sr_96k as f64);
            0.35 * (2.0 * PI * 1_000.0 * t).sin()
                + 0.25 * (2.0 * PI * 12_000.0 * t).sin()
                + 0.25 * (2.0 * PI * 28_000.0 * t).sin()
                + 0.30 * (2.0 * PI * 34_000.0 * t).sin()
        })
        .collect();
    let rep_hires = analyze_pcm_samples_spectrum(&hires_96k, sr_96k);
    assert_eq!(rep_hires.bins_dbfs.len(), 48);
    assert_eq!(
        rep_hires.verdict, "nativeHiRes",
        "96 kHz signal with real 34 kHz ultrasonic content must be verified nativeHiRes"
    );
    assert!(
        rep_hires.ultrasonic_band_mean_dbfs.unwrap_or(-120.0) > -60.0,
        "ultrasonic band mean should reflect strong 28/34 kHz energy"
    );
}

#[test]
fn audio_ring_buffer_64mb_tiers_and_trim_memory_shrink_to_16mb() {
    assert_eq!(normalize_ring_capacity_mb(0), DEFAULT_RING_CAPACITY_MB);
    assert_eq!(normalize_ring_capacity_mb(16), 16);
    assert_eq!(normalize_ring_capacity_mb(32), 32);
    assert_eq!(normalize_ring_capacity_mb(64), 64);
    assert_eq!(normalize_ring_capacity_mb(128), 128);
    assert_eq!(normalize_ring_capacity_mb(256), 128);

    let ring = AudioRingBuffer::new(64);
    assert_eq!(ring.max_capacity_bytes(), 64 * BYTES_PER_MIB);

    // Push 20 MiB into the 64 MiB ring + attach 4 MiB lookahead preload
    let chunk = vec![0x5Au8; 4 * BYTES_PER_MIB];
    for _ in 0..5 {
        assert_eq!(ring.push(&chunk), chunk.len());
    }
    assert!(ring.set_preload(
        "next-track".to_string(),
        "/music/next.flac".to_string(),
        vec![0x33u8; 4 * BYTES_PER_MIB],
    ));
    assert_eq!(ring.buffered_bytes(), 20 * BYTES_PER_MIB);
    assert!(ring.stats().preload_bytes == 4 * BYTES_PER_MIB);

    // Android TRIM_MEMORY_RUNNING_LOW drops lookahead and caps ring at 16 MiB
    // WITHOUT discarding unread decoded audio bytes (zero unread byte loss until drained).
    let report = ring.on_trim_memory(TRIM_MEMORY_RUNNING_LOW);
    assert!(report.active_trimmed);
    assert!(ring.is_trimmed());
    assert_eq!(report.dropped_preload_bytes, 4 * BYTES_PER_MIB);
    assert_eq!(
        report.new_max_capacity_bytes,
        TRIMMED_RING_CAPACITY_MB as usize * BYTES_PER_MIB
    );
    assert_eq!(
        ring.max_capacity_bytes(),
        TRIMMED_RING_CAPACITY_MB as usize * BYTES_PER_MIB
    );
    assert_eq!(ring.stats().preload_bytes, 0);
    assert_eq!(
        ring.buffered_bytes(),
        20 * BYTES_PER_MIB,
        "TRIM_MEMORY_RUNNING_LOW must preserve 100% of unread decoded audio bytes"
    );
    assert_eq!(ring.allocated_bytes(), 20 * BYTES_PER_MIB);
    assert_eq!(
        ring.push(&[0xEEu8; 4096]),
        0,
        "new pushes must stay capped while buffered_bytes exceeds the 16 MiB trim cap"
    );

    // Draining 4 MiB naturally retires chunks down to the 16 MiB cap with bit-exact audio.
    let mut drain_buf = vec![0u8; 4 * BYTES_PER_MIB];
    assert_eq!(ring.pull_bytes(&mut drain_buf), 4 * BYTES_PER_MIB);
    assert!(drain_buf.iter().all(|&b| b == 0x5A));
    assert_eq!(ring.buffered_bytes(), 16 * BYTES_PER_MIB);
    assert_eq!(
        ring.allocated_bytes(),
        TRIMMED_RING_CAPACITY_MB as usize * BYTES_PER_MIB
    );

    // Drain remaining 16 MiB and verify bit-exact preservation.
    for _ in 0..4 {
        assert_eq!(ring.pull_bytes(&mut drain_buf), 4 * BYTES_PER_MIB);
        assert!(drain_buf.iter().all(|&b| b == 0x5A));
    }
    assert_eq!(ring.buffered_bytes(), 0);

    // `restore_after_trim()` restores the full 64 MiB configured tier and re-enables preload.
    ring.restore_after_trim();
    assert!(!ring.is_trimmed());
    assert_eq!(ring.max_capacity_bytes(), 64 * BYTES_PER_MIB);
    assert!(ring.set_preload(
        "restored-track".to_string(),
        "/music/restored.flac".to_string(),
        vec![0x77u8; 2 * BYTES_PER_MIB],
    ));
}

#[test]
fn crypto_keystore_roundtrip_and_unconditional_plain_v1_rejection() {
    let secret = "BDUSS=svip_token_2026; STOKEN=abc123; 汉字凭证";
    let enc = encrypt_secret(secret).expect("encrypt_secret should succeed");
    assert!(!enc.starts_with("plain:v1:"));
    assert!(!enc.contains("svip_token_2026"));

    let dec = decrypt_secret(&enc).expect("decrypt_secret should roundtrip");
    assert_eq!(dec, secret);

    let rejected = decrypt_secret("plain:v1:c2VjcmV0X3Rva2Vu");
    assert!(rejected.is_err(), "plain:v1: MUST be unconditionally rejected");
}

#[test]
fn site_v110_parser_pagination_selecttab_three_row_dl_and_upgrade_detection() {
    let rules = SiteRules::default_rules();
    assert_eq!(rules.version, "1.1.0");
    assert!(rules.catalog.next_cursor_selector.contains("p.more > a"));
    assert!(rules.catalog.filter_active_classes.iter().any(|c| c == "selecttab"));

    let html = r#"
    <!doctype html>
    <html><body>
      <div class="classnav">
        <div class="sxcon">
          <div class="search-by">
            <dl><dt>流派</dt><dd><a href="/hires/?keyworks=流行" class="selecttab">流行</a><a href="/hires/?keyworks=古典">古典</a></dd></dl>
            <dl><dt>地区</dt><dd><a href="/class/?keyworks=华语">华语</a><a href="/class/?keyworks=欧美">欧美</a></dd></dl>
            <dl><dt>规格</dt><dd><a href="/class/?keyvorks=DSD64">DSD64</a><a href="/class/?keyvorks=WAV">WAV</a></dd></dl>
          </div>
        </div>
      </div>
      <div class="tuijian_row">
        <a class="tuijian_item img-badge-box" href="/show/?id=alb_upgrade_1">
          <img class="imgin" src="/uploads/c1.jpg" />
          <img class="am_biaoshi" src="/img/hires.png" />
          <div class="zhuanji_title">Kind of Blue</div>
          <div class="zhuanji_zz">Miles Davis</div>
          <div class="felx_b"><div class="buhuanhang"><span class="bm">DSD64 / 2.8MHz</span></div></div>
        </a>
        <a class="tuijian_item" href="/show/?id=alb_owned_2">
          <img class="imgin" src="/uploads/c2.jpg" />
          <div class="zhuanji_title">Time Out</div>
          <div class="zhuanji_zz">Dave Brubeck</div>
          <div class="felx_b"><div class="buhuanhang"><span class="bm">16bit / 44.1kHz FLAC</span></div></div>
        </a>
      </div>
      <p class="more"><a href="/hires/?nextid=99&amp;sig=opaque_signed_cursor_99">加载更多</a></p>
    </body></html>
    "#;

    let doc = scraper::Html::parse_document(html);
    let groups = parse_filter_groups(&doc, "https://hr.cnhifi.net/hires/", &rules);
    assert_eq!(groups.len(), 3, "must parse all 3 <dl> filter rows");
    assert_eq!(groups[0].title, "流派");
    assert!(groups[0].options[0].active, "selecttab class must mark active pill");
    assert_eq!(groups[1].title, "地区");
    assert_eq!(groups[2].title, "规格");

    let next_url = parse_next_cursor_url(&doc, "https://hr.cnhifi.net/hires/", &rules);
    assert_eq!(
        next_url.as_deref(),
        Some("https://hr.cnhifi.net/hires/?nextid=99&sig=opaque_signed_cursor_99")
    );

    let mut page = parse_catalog_page(
        CatalogSection::Hires,
        html,
        "https://hr.cnhifi.net/hires/",
        &rules,
        false,
    )
    .unwrap();
    assert_eq!(page.items.len(), 2);

    // Local library already owns Kind of Blue at 16/44.1 (online is DSD64 -> upgrade_available!)
    // and already owns Time Out at 24/96 (online is 16/44.1 -> owned_in_local, NOT upgrade)
    let local_albums = vec![
        LocalAlbum {
            id: "loc-1".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 16/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            folder_path: "/storage/emulated/0/Music/Kind of Blue".to_string(),
            ..Default::default()
        },
        LocalAlbum {
            id: "loc-2".to_string(),
            title: "Time Out".to_string(),
            artist: "Dave Brubeck".to_string(),
            format_badge: "FLAC 24/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: "/storage/emulated/0/Music/Time Out".to_string(),
            ..Default::default()
        },
    ];

    annotate_local_status(&mut page, &local_albums);
    let kob = page.items.iter().find(|c| c.title == "Kind of Blue").unwrap();
    assert!(kob.owned_in_local);
    assert!(kob.upgrade_available, "DSD64 online vs 16/44.1 local must flag upgrade_available");

    let timeout = page.items.iter().find(|c| c.title == "Time Out").unwrap();
    assert!(timeout.owned_in_local);
    assert!(!timeout.upgrade_available, "16/44.1 online vs 24/96 local must not flag upgrade");
}

#[test]
fn cue_splitter_588_sample_alignment_and_posix_junk_cleanup() {
    // 1. Verify exact 588-sample CD-DA sector alignment math
    let (f0, aligned0) = align_cue_frame_index(0.0, 44_100);
    let (f1, aligned1) = align_cue_frame_index(1.0, 44_100);
    let (f_frac, aligned_frac) = align_cue_frame_index(1.0 / 75.0, 44_100);
    assert!(aligned0 && aligned1 && aligned_frac);
    assert_eq!(f0, 0);
    assert_eq!(f1, 44_100);
    assert_eq!(f1 % 588, 0);
    assert_eq!(f_frac, 588);

    // 2. End-to-end 2-track CUE split on 44.1 kHz WAV (2 seconds = 88,200 frames)
    let dir = tempdir().unwrap();
    let wav_path = dir.path().join("album.wav");
    let cue_path = dir.path().join("album.cue");
    let out_dir = dir.path().join("split_out");
    write_synthetic_wav_16bit_44k1(&wav_path, 88_200);

    let cue_text = r#"PERFORMER "Test Artist"
TITLE "Test CD Image"
FILE "album.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Track One"
    PERFORMER "Test Artist"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Track Two"
    PERFORMER "Test Artist"
    INDEX 01 00:01:00
"#;
    fs::write(&cue_path, cue_text).unwrap();

    let preview = preview_cue_split(&cue_path).unwrap();
    assert_eq!(preview.tracks.len(), 2);
    assert!(preview.tracks.iter().all(|t| t.sector_aligned));

    let control = CueSplitControl::new();
    let res = execute_cue_split(&cue_path, Some(&out_dir), &control, |_| {}).unwrap();
    assert!(!res.cancelled);
    assert_eq!(res.tracks_split, 2);
    assert_eq!(res.files_written.len(), 2);
    assert!(wav_path.is_file(), "original WAV image must remain untouched");

    // 3. POSIX ._ AppleDouble & .DS_Store junk cleanup preserving valid split WAVs
    let apple_double = out_dir.join("._01 Track One.wav");
    let ds_store = out_dir.join(".DS_Store");
    fs::write(&apple_double, &[0x00, 0x05, 0x16, 0x07, 0x11, 0x22]).unwrap();
    fs::write(&ds_store, &[0xAAu8; 128]).unwrap();

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let sink = NoopEventSink;
    let junk_res = clean_junk_files(&[out_dir.clone()], &cancel, &sink).unwrap();
    assert_eq!(junk_res.deleted_count, 2);
    assert!(!apple_double.exists());
    assert!(!ds_store.exists());
    for written in &res.files_written {
        assert!(Path::new(written).is_file(), "valid split WAV must survive junk cleanup");
    }
}

#[test]
fn app_core_dispatch_command_smoke_tests_and_jni_envelopes() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_dir = dir.path().join("music");
    let album_dir = music_dir.join("Miles Davis - Kind of Blue");
    fs::create_dir_all(&album_dir).unwrap();

    let wav_path = album_dir.join("01 So What.wav");
    write_synthetic_wav_16bit_44k1(&wav_path, 44_100);
    fs::write(album_dir.join("._01 So What.wav"), &[0x00, 0x05, 0x16, 0x07]).unwrap();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();

    // 1. Settings get/save & Redline #0 enforcement
    let s_get = core.dispatch_command("settings_get", "{}").unwrap();
    assert_eq!(s_get["bitPerfectMode"], json!(true));
    assert_eq!(s_get["ramPreloadMaxMb"], json!(64));

    let mut modified_settings: AppSettings = serde_json::from_value(s_get).unwrap();
    modified_settings.default_download_dir = music_dir.to_string_lossy().into_owned();
    modified_settings.ram_preload_max_mb = 32;
    let s_save = core
        .dispatch_command(
            "settings_save",
            &serde_json::to_string(&modified_settings).unwrap(),
        )
        .unwrap();
    assert_eq!(s_save["ramPreloadMaxMb"], json!(32));

    // 2. Hardware capabilities
    let caps = core.dispatch_command("audio_hardware_caps", "{}").unwrap();
    assert_eq!(caps["fixedVolume0db"], json!(true));
    assert_eq!(caps["dspDisabled"], json!(true));

    // 3. Library scan + list albums + list tracks paged + play stats + playlists
    let scan = core.dispatch_command("library_scan", "{}").unwrap();
    assert_eq!(scan["albumsCount"], json!(1));
    assert_eq!(scan["tracksCount"], json!(1));

    let albums = core.dispatch_command("library_list_albums", "{}").unwrap();
    let album_id = albums[0]["id"].as_str().unwrap().to_string();

    let tracks = core
        .dispatch_command(
            "library_list_album_tracks",
            &json!({ "albumId": album_id }).to_string(),
        )
        .unwrap();
    assert_eq!(tracks.as_array().unwrap().len(), 1);
    let track_id = tracks[0]["id"].as_str().unwrap().to_string();

    let paged = core
        .dispatch_command(
            "library_list_tracks_paged",
            &json!({ "offset": 0, "limit": 50 }).to_string(),
        )
        .unwrap();
    assert_eq!(paged["total"], json!(1));

    let pl = core
        .dispatch_command(
            "playlist_create",
            &json!({ "name": "Reference Jazz", "trackIds": [track_id] }).to_string(),
        )
        .unwrap();
    assert_eq!(pl["trackCount"], json!(1));

    let m3u_path = dir.path().join("queue.m3u8");
    let exp = core
        .dispatch_command(
            "playlist_export_m3u8",
            &json!({ "outputPath": m3u_path, "trackIds": [track_id] }).to_string(),
        )
        .unwrap();
    assert_eq!(exp["exportedTracks"], json!(1));
    assert!(m3u_path.is_file());

    // 4. Playback transport (including #128/#129 playback_play / playback_pause / playback_stop)
    let pb_start = core
        .dispatch_command(
            "playback_play_track",
            &json!({ "trackId": track_id, "albumId": album_id }).to_string(),
        )
        .unwrap();
    assert_eq!(pb_start["isPlaying"], json!(true));
    assert_eq!(pb_start["signalPath"]["dspState"], json!("DISABLED"));

    let mut pull_buf = [0u8; 4096];
    let pulled = core.audio.pull_audio_bytes(&mut pull_buf);
    assert!(pulled > 0, "real-time ring pull must return decoded PCM bytes");

    let pb_pause = core.dispatch_command("playback_pause", "{}").unwrap();
    assert_eq!(pb_pause["isPlaying"], json!(false));

    let pb_play = core.dispatch_command("playback_play", "{}").unwrap();
    assert_eq!(pb_play["isPlaying"], json!(true));

    let pb_stop = core.dispatch_command("playback_stop", "{}").unwrap();
    assert_eq!(pb_stop["isPlaying"], json!(false));

    // 5. Pressing A/B comparator commands
    let ab_a = core
        .dispatch_command(
            "ab_set_slot",
            &json!({ "slot": "A", "trackId": track_id }).to_string(),
        )
        .unwrap();
    assert!(ab_a["slotA"].is_object());
    let ab_b = core
        .dispatch_command(
            "ab_set_slot",
            &json!({ "slot": "B", "trackId": track_id }).to_string(),
        )
        .unwrap();
    assert!(ab_b["slotB"].is_object());
    let ab_sw = core
        .dispatch_command("ab_switch", &json!({ "target": "B" }).to_string())
        .unwrap();
    assert_eq!(ab_sw["targetSlot"], json!("B"));
    assert!(ab_sw["abState"].is_object());
    assert!(ab_sw["playback"].is_object());
    let _ = core.dispatch_command("playback_stop", "{}").unwrap();

    // 6. Forensic purity & waveform & media assets
    let purity = core
        .dispatch_command(
            "forensic_inspect_purity",
            &json!({ "filePath": wav_path }).to_string(),
        )
        .unwrap();
    assert_eq!(purity["sampleRate"], json!(44_100));
    assert!(purity["ultrasonicSpectrum"].is_object());

    let wf = core
        .dispatch_command(
            "forensic_waveform",
            &json!({ "filePath": wav_path, "bars": 64 }).to_string(),
        )
        .unwrap();
    assert_eq!(wf["peaks"].as_array().unwrap().len(), 64);

    // 7. Dual storage snapshot & POSIX junk clean
    let snap = core
        .dispatch_command(
            "storage_snapshot",
            &json!({ "hasAllFilesAccess": true }).to_string(),
        )
        .unwrap();
    assert_eq!(snap["hasAllFilesPermission"], json!(true));
    let clean = core
        .dispatch_command(
            "storage_clean_junk",
            &json!({ "roots": [music_dir] }).to_string(),
        )
        .unwrap();
    assert_eq!(clean["deletedCount"], json!(1));

    // 8. LAN sync start/status/stop on ephemeral port 0
    let lan_start = core
        .dispatch_command(
            "lan_sync_start",
            &json!({ "targetDir": music_dir, "port": 0 }).to_string(),
        )
        .unwrap();
    assert_eq!(lan_start["running"], json!(true));
    let lan_stop = core.dispatch_command("lan_sync_stop", "{}").unwrap();
    assert_eq!(lan_stop["running"], json!(false));

    // 9. Backup export & import roundtrip
    let backup_path = dir.path().join("dap.hiresbackup");
    let exp_bk = core
        .dispatch_command(
            "backup_export",
            &json!({ "destPath": backup_path }).to_string(),
        )
        .unwrap();
    assert!(exp_bk["bytesWritten"].as_u64().unwrap() > 0);
    let imp_bk = core
        .dispatch_command(
            "backup_import",
            &json!({ "srcPath": backup_path }).to_string(),
        )
        .unwrap();
    assert_eq!(imp_bk["settingsRestored"], json!(true));

    // 10. Trim memory shrinks caches cleanly & JNI JSON envelopes match Kotlin DapJson contract
    let trim = core.on_trim_memory(TRIM_MEMORY_RUNNING_LOW);
    assert!(trim.active_trimmed);

    let ok_env: Value = serde_json::from_str(&format_ok_envelope(json!({ "v": 1 }))).unwrap();
    assert_eq!(ok_env["ok"], json!(true));
    assert_eq!(ok_env["data"]["v"], json!(1));

    let err_env: Value =
        serde_json::from_str(&format_err_envelope("SITE_AUTH_REQUIRED", "login required"))
            .unwrap();
    assert_eq!(err_env["ok"], json!(false));
    assert_eq!(err_env["code"], json!("SITE_AUTH_REQUIRED"));
    assert_eq!(err_env["error"]["code"], json!("SITE_AUTH_REQUIRED"));

    // Verify canonical event topics emitted match AppViewModel.onNativeEvent
    let topics = sink.topics();
    assert!(topics.iter().any(|t| t == "library:scan-progress"));
    assert!(topics.iter().any(|t| t == "playback:state"));
    assert!(topics.iter().any(|t| t == "playback:ab-state"));
    assert!(topics.iter().any(|t| t == "storage:junk-progress"));
    assert!(topics.iter().any(|t| t == "lan:sync-status"));
}

#[test]
fn mounted_roots_hints_registered_via_storage_snapshot_and_library_scan() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_dir = dir.path().join("music");
    let album_dir = music_dir.join("Bill Evans - Waltz for Debby");
    fs::create_dir_all(&album_dir).unwrap();
    write_synthetic_wav_16bit_44k1(&album_dir.join("01 My Foolish Heart.wav"), 44_100);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();

    let mut settings: AppSettings =
        serde_json::from_value(core.dispatch_command("settings_get", "{}").unwrap()).unwrap();
    settings.default_download_dir = music_dir.to_string_lossy().into_owned();
    core.dispatch_command(
        "settings_save",
        &serde_json::to_string(&settings).unwrap(),
    )
    .unwrap();

    // 1. storage_snapshot accepts "mountedRoots": ["/storage/external_sd"] and registers hint
    let snap = core
        .dispatch_command(
            "storage_snapshot",
            &json!({
                "hasAllFilesAccess": true,
                "scanJunk": false,
                "mountedRoots": ["/storage/external_sd"]
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(snap["hasAllFilesPermission"], json!(true));
    let hints_after_snap = get_mounted_storage_hints();
    assert!(
        hints_after_snap.iter().any(|h| h == "/storage/external_sd"),
        "storage_snapshot must register /storage/external_sd in mounted storage hints"
    );

    // 2. library_scan accepts "mountedRoots" (normalizing trailing slash) and registers hints
    let scan = core
        .dispatch_command(
            "library_scan",
            &json!({
                "mountedRoots": ["/storage/external_sd", "/storage/sdcard1/"]
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(scan["albumsCount"], json!(1));
    assert_eq!(scan["tracksCount"], json!(1));
    let hints_after_scan = get_mounted_storage_hints();
    assert!(hints_after_scan.iter().any(|h| h == "/storage/external_sd"));
    assert!(
        hints_after_scan.iter().any(|h| h == "/storage/sdcard1"),
        "library_scan must register normalized /storage/sdcard1 in mounted storage hints"
    );
}

#[test]
fn baidu_zero_appkey_save_config_and_bare_bduss_import_encrypted_via_global_secret_cipher() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let sink = Arc::new(CaptureSink::new());

    // Use persistent SQLite in files_dir so we can directly inspect raw kv_secrets ciphertext on disk
    let core = AppCore::new(files_dir.clone(), cache_dir, None, sink.clone()).unwrap();

    // 1. Zero-AppKey mode: baidu_save_config succeeds with empty appKey and custom appDirName
    let saved_cfg = core
        .dispatch_command(
            "baidu_save_config",
            &json!({
                "appKey": "",
                "appDirName": "MyHiRes"
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(saved_cfg["appKey"], json!(""));
    assert_eq!(saved_cfg["hasSecretKey"], json!(false));
    assert_eq!(saved_cfg["appDirName"], json!("MyHiRes"));

    let loaded_cfg = core.dispatch_command("baidu_get_config", "{}").unwrap();
    assert_eq!(loaded_cfg["appKey"], json!(""));
    assert_eq!(loaded_cfg["appDirName"], json!("MyHiRes"));
    assert!(!core.baidu.oauth().has_oauth_credentials());
    assert_eq!(core.baidu.oauth().app_cloud_root(), "/MyHiRes");
    assert_eq!(
        core.baidu
            .oauth()
            .normalize_cloud_temp_path("/apps/MyHiRes/HiResDesk_tmp/task_legacy"),
        "/MyHiRes/HiResDesk_tmp/task_legacy"
    );

    let settings = core.dispatch_command("settings_get", "{}").unwrap();
    assert_eq!(settings["baiduAppDirName"], json!("MyHiRes"));

    // 2. Bare 32+ char BDUSS string (without "BDUSS=" prefix) parsed & encrypted via GlobalSecretCipher
    let bare_bduss = "svip_bare_bduss_token_2026_0123456789abcdef9876543210";
    assert!(bare_bduss.len() >= 32);
    assert!(!bare_bduss.contains('='));

    let parsed_map = parse_cookie_header(bare_bduss);
    assert_eq!(
        parsed_map.get("BDUSS").map(String::as_str),
        Some(bare_bduss)
    );

    let import_status = core
        .dispatch_command(
            "baidu_import_cookies",
            &json!({ "cookieHeader": bare_bduss }).to_string(),
        )
        .unwrap();
    assert!(import_status.is_object());
    assert!(sink.topics().iter().any(|t| t == "baidu:oauth-updated"));

    // Decrypted roundtrip through Database & resolve_svip_bduss
    assert_eq!(
        core.db.get_secret(SECRET_BAIDU_WEB_BDUSS).unwrap().as_deref(),
        Some(bare_bduss)
    );
    assert_eq!(resolve_svip_bduss(&core.db).as_deref(), Some(bare_bduss));

    // Inspect raw SQLite kv_secrets table directly to verify GlobalSecretCipher encryption at rest
    let raw_conn = rusqlite::Connection::open(files_dir.join("hires_dap.db")).unwrap();
    let raw_bduss_enc: String = raw_conn
        .query_row(
            "SELECT value_enc FROM kv_secrets WHERE key = ?1",
            rusqlite::params![SECRET_BAIDU_WEB_BDUSS],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        !raw_bduss_enc.starts_with("plain:v1:"),
        "stored BDUSS must never use plain:v1: envelope"
    );
    assert!(
        !raw_bduss_enc.contains(bare_bduss),
        "stored BDUSS ciphertext must not contain plaintext BDUSS"
    );
    assert_eq!(
        GlobalSecretCipher::decrypt(&raw_bduss_enc).unwrap(),
        bare_bduss
    );
    assert_eq!(
        GlobalSecretCipher::encrypt(bare_bduss).unwrap(),
        raw_bduss_enc
    );

    let raw_cookies_enc: String = raw_conn
        .query_row(
            "SELECT value_enc FROM kv_secrets WHERE key = ?1",
            rusqlite::params![SECRET_BAIDU_WEB_COOKIES],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!raw_cookies_enc.starts_with("plain:v1:"));
    assert!(!raw_cookies_enc.contains(bare_bduss));
    let decrypted_cookies_json: Value =
        serde_json::from_str(&GlobalSecretCipher::decrypt(&raw_cookies_enc).unwrap()).unwrap();
    assert_eq!(decrypted_cookies_json["BDUSS"], json!(bare_bduss));

    // 3. Transactional rollback (#155 Fix #1b): importing an unauthenticated/expired login-page
    //    cookie (e.g. stale BDUSS_BFESS rejected with errno=-6) MUST roll back and preserve the
    //    existing valid Keystore BDUSS instead of wiping it!
    let rejected_err = core.runtime.block_on(import_web_cookies_with_verifier(
        core.baidu.oauth(),
        "BAIDUID=anon123; BDUSS_BFESS=stale_remembered_login_bfess_0000000000",
        || async {
            Err(AppError::BaiduAuthRequired(
                "百度网盘网页登录态 (BDUSS) 已失效 (errno=-6)".to_string(),
            ))
        },
    ));
    assert!(matches!(rejected_err, Err(AppError::BaiduAuthRequired(_))));
    assert_eq!(
        core.db.get_secret(SECRET_BAIDU_WEB_BDUSS).unwrap().as_deref(),
        Some(bare_bduss),
        "transactional rollback must preserve prior valid Keystore BDUSS on BaiduAuthRequired"
    );
    assert_eq!(resolve_svip_bduss(&core.db).as_deref(), Some(bare_bduss));
    assert!(core.baidu.oauth().is_web_session_ready());

    // Also verify rollback when status check returns !web_session_ready && !oauth_connected
    let unauth_status_err = core.runtime.block_on(import_web_cookies_with_verifier(
        core.baidu.oauth(),
        "BDUSS_BFESS=unauthenticated_status_bfess_1111111111",
        || async {
            Ok(BaiduAuthStatus {
                configured: true,
                oauth_connected: false,
                web_session_ready: false,
                ..Default::default()
            })
        },
    ));
    assert!(matches!(
        unauth_status_err,
        Err(AppError::BaiduAuthRequired(_))
    ));
    assert_eq!(
        core.db.get_secret(SECRET_BAIDU_WEB_BDUSS).unwrap().as_deref(),
        Some(bare_bduss)
    );

    // Clean up in-memory Baidu web cookie cache & verify rollback from clean empty state deletes secrets
    let _ = core.dispatch_command("baidu_disconnect", "{}").unwrap();
    let empty_rejected = core.runtime.block_on(import_web_cookies_with_verifier(
        core.baidu.oauth(),
        "BDUSS_BFESS=expired_first_time_bfess_2222222222",
        || async { Err(AppError::BaiduAuthRequired("expired".to_string())) },
    ));
    assert!(matches!(
        empty_rejected,
        Err(AppError::BaiduAuthRequired(_))
    ));
    assert_eq!(core.db.get_secret(SECRET_BAIDU_WEB_BDUSS).unwrap(), None);
    assert!(!core.baidu.oauth().is_web_session_ready());
}

// ============================================================================
// HiResDesk Android DAP v2.0 Integration & Benchmark Gate Tests
// ============================================================================

/// Write a bit-exact PCM 24-bit packed stereo WAV file (`6 bytes/frame` on disk)
/// with caller-supplied 24-bit signed integer frames `(left_i24, right_i24)`.
fn write_synthetic_wav_24bit(path: &Path, sample_rate: u32, frames: &[(i32, i32)]) {
    let channels: u16 = 2;
    let bits_per_sample: u16 = 24;
    let block_align: u16 = channels * (bits_per_sample / 8); // 6
    let byte_rate: u32 = sample_rate * (block_align as u32);
    let data_bytes: u32 = (frames.len() as u32) * (block_align as u32);
    let riff_size: u32 = 36u32 + data_bytes;

    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &(l, r) in frames {
        out.extend_from_slice(&l.to_le_bytes()[0..3]);
        out.extend_from_slice(&r.to_le_bytes()[0..3]);
    }
    fs::write(path, out).unwrap();
}

fn encode_flac_utf8_u32(val: u32, out: &mut Vec<u8>) {
    if val < 0x80 {
        out.push(val as u8);
    } else if val < 0x800 {
        out.push(0xC0 | ((val >> 6) as u8));
        out.push(0x80 | ((val & 0x3F) as u8));
    } else if val < 0x1_0000 {
        out.push(0xE0 | ((val >> 12) as u8));
        out.push(0x80 | (((val >> 6) & 0x3F) as u8));
        out.push(0x80 | ((val & 0x3F) as u8));
    } else {
        out.push(0xF0 | ((val >> 18) as u8));
        out.push(0x80 | (((val >> 12) & 0x3F) as u8));
        out.push(0x80 | (((val >> 6) & 0x3F) as u8));
        out.push(0x80 | ((val & 0x3F) as u8));
    }
}

/// Write an RFC 9639 compliant stereo 24-bit FLAC file using `VERBATIM` uncompressed subframes
/// and exact `Crc8Ccitt` / `Crc16Ansi` frame checksums so `symphonia` decodes every 24-bit
/// sample bit-for-bit without external fixtures.
fn write_synthetic_flac_24bit(path: &Path, sample_rate: u32, frames: &[(i32, i32)]) {
    use symphonia::core::checksum::{Crc16Ansi, Crc8Ccitt};
    use symphonia::core::io::Monitor;

    let fixed_block_len: usize = 256;
    let mut samples: Vec<(i32, i32)> = frames.to_vec();
    if samples.len() < 16 {
        samples.resize(16, (0, 0));
    }
    let total_samples = samples.len();

    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    // STREAMINFO (last-metadata-block = 1, type = 0, len = 34)
    out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    out.extend_from_slice(&(fixed_block_len as u16).to_be_bytes());
    out.extend_from_slice(&(fixed_block_len as u16).to_be_bytes());
    out.extend_from_slice(&[0u8; 6]); // min/max frame size = 0 (unknown)
    let packed: u64 = ((sample_rate as u64 & 0xF_FFFF) << 44)
        | (1u64 << 41) // 2 channels -> (2 - 1) = 1
        | (23u64 << 36) // 24-bit -> (24 - 1) = 23
        | (total_samples as u64 & 0xF_FFFF_FFFF);
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]); // MD5 = 0 (unset)

    for (frame_no, chunk) in samples.chunks(fixed_block_len).enumerate() {
        let blk_len = chunk.len();
        let mut frame_bytes = Vec::with_capacity(16 + blk_len * 6);
        // Sync 0xFFF8 (fixed block-size strategy = 0)
        frame_bytes.extend_from_slice(&0xFFF8u16.to_be_bytes());
        // block_size_enc = 0x6 (read 8-bit block_size - 1), sample_rate_enc = 0x0 (from STREAMINFO)
        // channels_enc = 0x1 (2 independent channels), bps_enc = 0x0 (from STREAMINFO), reserved = 0
        frame_bytes.push(0x60);
        frame_bytes.push(0x10);
        encode_flac_utf8_u32(frame_no as u32, &mut frame_bytes);
        frame_bytes.push((blk_len - 1) as u8);

        let mut crc8 = Crc8Ccitt::new(0);
        crc8.process_buf_bytes(&frame_bytes);
        frame_bytes.push(crc8.crc());

        // Subframe 0 (Left, VERBATIM = 0b0_000001_0 = 0x02, big-endian 24-bit signed words)
        frame_bytes.push(0x02);
        for &(l, _) in chunk {
            let be = (l << 8).to_be_bytes();
            frame_bytes.extend_from_slice(&be[0..3]);
        }
        // Subframe 1 (Right, VERBATIM = 0x02)
        frame_bytes.push(0x02);
        for &(_, r) in chunk {
            let be = (r << 8).to_be_bytes();
            frame_bytes.extend_from_slice(&be[0..3]);
        }

        let mut crc16 = Crc16Ansi::new(0);
        crc16.process_buf_bytes(&frame_bytes);
        frame_bytes.extend_from_slice(&crc16.crc().to_be_bytes());
        out.extend_from_slice(&frame_bytes);
    }

    fs::write(path, out).unwrap();
}

/// Build a minimal valid Stored (uncompressed) `.zip` archive whose entry header stores raw
/// GBK/CP936 bytes WITHOUT general-purpose UTF-8 bit 11 (`0x0800`).
fn build_raw_gbk_stored_zip_archive(entry_gbk_bytes: &[u8], payload: &[u8]) -> Vec<u8> {
    fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    let crc = crc32_ieee(payload);
    let size = payload.len() as u32;
    let name_len = entry_gbk_bytes.len() as u16;

    let mut out = Vec::new();
    // Local file header
    out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // flags = 0 (non-UTF-8 raw GBK!)
    out.extend_from_slice(&0u16.to_le_bytes()); // method = 0 (Stored)
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(entry_gbk_bytes);
    out.extend_from_slice(payload);

    let cd_offset = out.len() as u32;
    // Central directory header
    out.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // flags = 0 (non-UTF-8 raw GBK!)
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(entry_gbk_bytes);

    let cd_size = (out.len() as u32) - cd_offset;
    // End of central directory
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn v2_p0_fiio_m21_32bit_msb_container_alignment_wav_flac_dsd64_and_dop_seek_parity() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_dir = dir.path().join("music");
    let alb_dir = music_dir.join("FiiO M21 Reference Masters");
    fs::create_dir_all(&alb_dir).unwrap();

    // Deterministic 24-bit signed test samples covering positive, negative, MSB/LSB edge bits
    let pattern_24: [(i32, i32); 8] = [
        (0x12_34_56, -0x01_02_03),
        (0x7F_FF_FF, -0x80_00_00),
        (0x40_00_01, -0x40_00_01),
        (0x00_00_01, -0x00_00_01),
        (0x55_AA_55, -0x2A_55_2B),
        (0x23_45_67, -0x76_54_32),
        (0x00_FF_00, -0x00_FF_00),
        (0x00_00_00, 0x00_00_00),
    ];
    let mut frames_24 = Vec::with_capacity(512);
    for i in 0..512 {
        frames_24.push(pattern_24[i % pattern_24.len()]);
    }

    let wav24_path = alb_dir.join("01 Reference 24-96.wav");
    let flac24_path = alb_dir.join("02 Reference 24-96.flac");
    let dsf64_path = alb_dir.join("03 Reference DSD64.dsf");

    write_synthetic_wav_24bit(&wav24_path, 96_000, &frames_24);
    write_synthetic_flac_24bit(&flac24_path, 96_000, &frames_24);

    // 64 bytes per channel = 32 stereo DoP frames (plus full 4096-byte DSF superblock)
    let mut dsf_l = Vec::with_capacity(64);
    let mut dsf_r = Vec::with_capacity(64);
    for i in 0..64u8 {
        dsf_l.push(0x80u8.wrapping_add(i));
        dsf_r.push(0x11u8.wrapping_add(i.wrapping_mul(3)));
    }
    write_synthetic_dsf(&dsf64_path, &dsf_l, &dsf_r);

    // 1. Direct AudioDecoder verification: default options MUST emit 32-bit MSB containers
    //    ("Pcm32Le" / "Dop32Le", 8 bytes/frame, 0.0 dB bit-exact `[0x00, b0, b1, b2]`).
    let default_opts = DecoderOpenOptions::default();
    assert!(default_opts.prefer_32bit_container);

    for pcm_path in [&wav24_path, &flac24_path] {
        let mut dec = AudioDecoder::open(pcm_path, &default_opts).unwrap();
        assert_eq!(dec.spec().source_bit_depth, 24);
        assert_eq!(dec.spec().output_bit_depth, 32);
        assert_eq!(dec.spec().output_format, OutputSampleFormat::Pcm32Le);
        assert_eq!(dec.spec().bytes_per_frame, 8);
        assert_eq!(dec.spec().output_sample_rate, 96_000);

        let mut buf = vec![0u8; 64]; // 8 frames * 8 bytes/frame
        let n = dec.pull_bytes(&mut buf).unwrap();
        assert_eq!(n, 64);
        for (idx, &(l24, r24)) in pattern_24.iter().enumerate() {
            let base = idx * 8;
            assert_eq!(
                &buf[base..base + 4],
                &(l24 << 8).to_le_bytes(),
                "0.0 dB bit-exact 24->32 MSB left sample mismatch in {}",
                pcm_path.display()
            );
            assert_eq!(
                buf[base], 0x00,
                "LSB pad byte[0] must be 0x00 in 32-bit MSB container"
            );
            assert_eq!(
                &buf[base + 4..base + 8],
                &(r24 << 8).to_le_bytes(),
                "0.0 dB bit-exact 24->32 MSB right sample mismatch in {}",
                pcm_path.display()
            );
            assert_eq!(buf[base + 4], 0x00);
        }
    }

    // 2. Direct DSD64 .dsf verification: 32-bit Dop32Le (`8 bytes/frame`, `[0x00, lsb, msb, marker]`)
    //    AND uninterrupted alternating `0x05` / `0xFA` marker parity across odd-frame seeks!
    {
        let mut dsf_dec = AudioDecoder::open(&dsf64_path, &default_opts).unwrap();
        assert!(dsf_dec.spec().is_dsd);
        assert!(dsf_dec.spec().is_dop);
        assert_eq!(dsf_dec.spec().output_format, OutputSampleFormat::Dop32Le);
        assert_eq!(dsf_dec.spec().output_bit_depth, 32);
        assert_eq!(dsf_dec.spec().bytes_per_frame, 8);
        assert_eq!(dsf_dec.spec().output_sample_rate, 176_400);

        // Pull 3 frames (odd count: markers 0x05, 0xFA, 0x05) -> next marker MUST be 0xFA!
        let mut three_frames = [0u8; 24];
        assert_eq!(dsf_dec.pull_bytes(&mut three_frames).unwrap(), 24);
        // Verify Frame 0 bit-exact DoP32Le layout: `[0x00, bit_rev(d1), bit_rev(d0), 0x05]`
        assert_eq!(
            &three_frames[0..4],
            &[0x00, bit_reverse_byte(dsf_l[1]), bit_reverse_byte(dsf_l[0]), DOP_MARKER_EVEN]
        );
        assert_eq!(
            &three_frames[4..8],
            &[0x00, bit_reverse_byte(dsf_r[1]), bit_reverse_byte(dsf_r[0]), DOP_MARKER_EVEN]
        );
        assert_eq!(three_frames[11], DOP_MARKER_ODD);
        assert_eq!(three_frames[15], DOP_MARKER_ODD);
        assert_eq!(three_frames[19], DOP_MARKER_EVEN);
        assert_eq!(three_frames[23], DOP_MARKER_EVEN);
        assert!(dsf_dec.next_marker_is_fa());

        // Seek back to 0.0s (even frame 0): marker MUST continue with `0xFA` (never `0x05, 0x05`!)
        dsf_dec.seek_secs(0.0).unwrap();
        let mut post_seek = [0u8; 16]; // 2 frames
        assert_eq!(dsf_dec.pull_bytes(&mut post_seek).unwrap(), 16);
        assert_eq!(
            &post_seek[0..4],
            &[0x00, bit_reverse_byte(dsf_l[1]), bit_reverse_byte(dsf_l[0]), DOP_MARKER_ODD],
            "DoP marker parity must stay continuous (0xFA after 0x05) across seek to frame 0"
        );
        assert_eq!(post_seek[7], DOP_MARKER_ODD);
        assert_eq!(post_seek[11], DOP_MARKER_EVEN);
        assert_eq!(post_seek[15], DOP_MARKER_EVEN);

        // Pull 1 more frame (`0xFA`), seek forward to frame 4 (`4 / 176400.0`), verify next is `0x05`
        let mut one_frame = [0u8; 8];
        assert_eq!(dsf_dec.pull_bytes(&mut one_frame).unwrap(), 8);
        assert_eq!(one_frame[3], DOP_MARKER_ODD);
        dsf_dec.seek_secs(4.0 / 176_400.0).unwrap();
        assert_eq!(dsf_dec.pull_bytes(&mut one_frame).unwrap(), 8);
        assert_eq!(one_frame[3], DOP_MARKER_EVEN);
        assert_eq!(one_frame[7], DOP_MARKER_EVEN);
    }

    // 3. Full AppCore playback pipeline verification for 24-bit WAV, 24-bit FLAC, and DSD64 .dsf
    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();

    // Sync FiiO M21 direct hardware capabilities (supports DoP64 + 16/24/32-bit up to 768 kHz)
    core.dispatch_command(
        "audio_sync_hal_caps",
        &json!({
            "activeOutputName": "FiiO M21 Direct 4.4mm Balanced",
            "activeOutputType": "wired_direct",
            "directPcmSupported": true,
            "supportedSampleRates": [44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000, 705600, 768000],
            "supportedBitDepths": [16, 24, 32],
            "dop64Supported": true,
            "dop128Supported": true,
            "dop256Supported": true,
            "routedSampleRate": 0
        })
        .to_string(),
    )
    .unwrap();

    let scan = core
        .dispatch_command("library_scan", &json!({ "roots": [music_dir] }).to_string())
        .unwrap();
    assert_eq!(scan["tracksCount"], json!(3));

    let paged = core
        .dispatch_command(
            "library_list_tracks_paged",
            r#"{"sortMode":"alpha","offset":0,"limit":10}"#,
        )
        .unwrap();
    let items = paged["items"].as_array().unwrap();
    let wav_id = items
        .iter()
        .find(|t| t["filePath"].as_str().unwrap().ends_with(".wav"))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let flac_id = items
        .iter()
        .find(|t| t["filePath"].as_str().unwrap().ends_with(".flac"))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dsf_id = items
        .iter()
        .find(|t| t["filePath"].as_str().unwrap().ends_with(".dsf"))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Disable anti-pop silence preamble here so initial ring bytes start at sample 0 for bit-exact assertion
    let mut settings: AppSettings =
        serde_json::from_value(core.dispatch_command("settings_get", "{}").unwrap()).unwrap();
    settings.anti_pop_drain_enabled = false;
    core.dispatch_command("settings_save", &serde_json::to_string(&settings).unwrap())
        .unwrap();

    for (tid, label) in [(&wav_id, "24-bit WAV"), (&flac_id, "24-bit FLAC")] {
        let pb = core
            .dispatch_command("playback_play_track", &json!({ "trackId": tid }).to_string())
            .unwrap();
        assert_eq!(pb["isPlaying"], json!(true));
        assert_eq!(pb["volume"], json!(100), "{label} must stay locked at 0.0 dB (100)");
        assert_eq!(pb["signalPath"]["dspState"], json!("DISABLED"));

        let cfg = core.audio.active_stream_config();
        assert!(cfg.active);
        assert_eq!(cfg.wire_format, "Pcm32Le", "{label} must emit Pcm32Le wire format");
        assert_eq!(cfg.bit_depth, 32, "{label} wire container must be 32-bit");
        assert_eq!(cfg.channels, 2);
        assert_eq!(cfg.sample_rate, 96_000);
        assert_eq!(cfg.output_format.bytes_per_sample() * (cfg.channels as usize), 8);

        let mut ring_out = [0u8; 64];
        let pulled = core.audio.pull_audio_bytes(&mut ring_out);
        assert_eq!(pulled, 64);
        for (idx, &(l24, r24)) in pattern_24.iter().enumerate() {
            let base = idx * 8;
            assert_eq!(&ring_out[base..base + 4], &(l24 << 8).to_le_bytes());
            assert_eq!(&ring_out[base + 4..base + 8], &(r24 << 8).to_le_bytes());
        }
    }

    // 3a. Play DSD64 .dsf on Built-in FiiO M21 Direct 4.4mm (`wired_direct`, `!usb_uac2_active`):
    //     MUST automatically engage 256-Tap Linear-Phase FIR -> `Pcm32Le` (176.4 kHz, 32-bit, `is_dop == false`)
    //     and NEVER emit raw `0x05`/`0xFA` DoP carrier frames into Android AudioTrack!
    let pb_dsf_builtin = core
        .dispatch_command("playback_play_track", &json!({ "trackId": dsf_id }).to_string())
        .unwrap();
    assert_eq!(pb_dsf_builtin["isPlaying"], json!(true));
    assert_eq!(
        pb_dsf_builtin["dopActive"],
        json!(false),
        "Built-in Android AudioTrack MUST decode DSD via Linear-Phase FIR PCM32 (never raw DoP static!)"
    );
    assert_eq!(pb_dsf_builtin["volume"], json!(100));
    assert_eq!(pb_dsf_builtin["signalPath"]["dspState"], json!("DISABLED"));

    let dsf_builtin_cfg = core.audio.active_stream_config();
    assert!(dsf_builtin_cfg.active && !dsf_builtin_cfg.is_dop && dsf_builtin_cfg.is_dsd);
    assert_eq!(dsf_builtin_cfg.wire_format, "Pcm32Le");
    assert_eq!(dsf_builtin_cfg.bit_depth, 32);
    assert_eq!(dsf_builtin_cfg.sample_rate, 176_400);
    assert_eq!(
        dsf_builtin_cfg.output_format.bytes_per_sample() * (dsf_builtin_cfg.channels as usize),
        8
    );

    let mut d2p_ring_out = [0u8; 64]; // 8 stereo Pcm32Le frames
    let d2p_pulled = core.audio.pull_audio_bytes(&mut d2p_ring_out);
    assert_eq!(d2p_pulled, 64);
    let has_dop_alternating_carrier = (0..8usize).all(|frame_idx| {
        let base = frame_idx * 8;
        let m = if frame_idx % 2 == 0 {
            DOP_MARKER_EVEN
        } else {
            DOP_MARKER_ODD
        };
        d2p_ring_out[base + 3] == m && d2p_ring_out[base + 7] == m
    });
    assert!(
        !has_dop_alternating_carrier,
        "Built-in AudioTrack DSD->PCM32 stream must NEVER contain 0x05/0xFA DoP carrier markers!"
    );

    // 3b. Attach External USB-C UAC2 Exclusive DAC (`isUsbDacConnected: true, uac2ExclusiveSupported: true`)
    //     -> Playing DSD64 .dsf MUST now engage bit-exact `Dop32Le` (`is_dop == true`, `0x05`/`0xFA` markers)!
    core.dispatch_command(
        "audio_sync_hal_caps",
        &json!({
            "activeOutputName": "External USB-C UAC2 Reference DAC",
            "activeOutputType": "usb_dac",
            "isUsbDacConnected": true,
            "uac2ExclusiveSupported": true,
            "directPcmSupported": true,
            "supportedSampleRates": [44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000, 705600, 768000],
            "supportedBitDepths": [16, 24, 32],
            "dop64Supported": true,
            "dop128Supported": true,
            "dop256Supported": true,
            "routedSampleRate": 0
        })
        .to_string(),
    )
    .unwrap();

    let pb_dsf = core
        .dispatch_command("playback_play_track", &json!({ "trackId": dsf_id }).to_string())
        .unwrap();
    assert_eq!(pb_dsf["isPlaying"], json!(true));
    assert_eq!(pb_dsf["dopActive"], json!(true));
    assert_eq!(pb_dsf["volume"], json!(100));
    assert_eq!(pb_dsf["signalPath"]["dspState"], json!("DISABLED"));

    let dsf_cfg = core.audio.active_stream_config();
    assert!(dsf_cfg.active && dsf_cfg.is_dop && dsf_cfg.is_dsd);
    assert_eq!(dsf_cfg.wire_format, "Dop32Le");
    assert_eq!(dsf_cfg.bit_depth, 32);
    assert_eq!(dsf_cfg.sample_rate, 176_400);
    assert_eq!(
        dsf_cfg.output_format.bytes_per_sample() * (dsf_cfg.channels as usize),
        8
    );

    let mut dop_ring_out = [0u8; 64]; // 8 stereo DoP32Le frames
    let dop_pulled = core.audio.pull_audio_bytes(&mut dop_ring_out);
    assert_eq!(dop_pulled, 64);
    for frame_idx in 0..8usize {
        let base = frame_idx * 8;
        let expected_marker = if frame_idx % 2 == 0 {
            DOP_MARKER_EVEN
        } else {
            DOP_MARKER_ODD
        };
        assert_eq!(dop_ring_out[base], 0x00);
        assert_eq!(dop_ring_out[base + 3], expected_marker);
        assert_eq!(dop_ring_out[base + 4], 0x00);
        assert_eq!(dop_ring_out[base + 7], expected_marker);
    }

    let _ = core.dispatch_command("playback_stop", "{}").unwrap();
}

#[test]
fn v2_slim_playback_state_and_o1_server_side_filtered_queue_contract() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_dir = dir.path().join("music");
    let alb_a = music_dir.join("Album Zeta");
    let alb_b = music_dir.join("Album Alpha");
    fs::create_dir_all(&alb_a).unwrap();
    fs::create_dir_all(&alb_b).unwrap();

    // Deliberately non-alphabetical filenames across 2 albums + mixed WAV/DSF formats
    write_synthetic_wav_16bit_44k1(&alb_a.join("01 Waltz for Debby.wav"), 44_100);
    write_synthetic_wav_16bit_44k1(&alb_a.join("02 Blue in Green.wav"), 44_100);
    write_synthetic_wav_16bit_44k1(&alb_b.join("01 Autumn Leaves.wav"), 44_100);
    write_synthetic_wav_16bit_44k1(&alb_b.join("02 Someday My Prince Will Come.wav"), 44_100);
    write_synthetic_dsf(&alb_b.join("03 Flamenco Sketches.dsf"), &[0x55; 64], &[0xAA; 64]);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [music_dir] }).to_string())
        .unwrap();

    // Find "Blue in Green" track ID so we can test starting mid-queue in alphabetical order
    let all_paged = core
        .dispatch_command(
            "library_list_tracks_paged",
            r#"{"sortMode":"alpha","offset":0,"limit":20}"#,
        )
        .unwrap();
    assert_eq!(all_paged["total"], json!(5));
    let alpha_titles: Vec<String> = all_paged["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap().to_string())
        .collect();
    // Alphabetical title sort order:
    // "01 Autumn Leaves" / "Autumn Leaves", "Blue in Green", "Flamenco Sketches", "Someday...", "Waltz..."
    let mut sorted_check = alpha_titles.clone();
    sorted_check.sort_by_key(|s| s.to_ascii_lowercase());
    assert_eq!(alpha_titles, sorted_check, "SQLite alpha sort must order titles A..Z");

    let start_tid = all_paged["items"][1]["id"].as_str().unwrap().to_string();

    sink.clear();

    // 1. library_play_filtered builds full sorted multi-track queue in 1 SQLite query
    //    and emits "playback:queue-updated" with queueRevision > 0.
    let play_res: PlaybackState = serde_json::from_value(
        core.dispatch_command(
            "library_play_filtered",
            &json!({
                "startTrackId": start_tid,
                "sortMode": "alpha"
            })
            .to_string(),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(play_res.is_playing);
    assert!(play_res.queue_revision > 0);
    assert_eq!(play_res.queue_total, 5);
    assert_eq!(play_res.queue_index, 1);
    let initial_rev = play_res.queue_revision;

    let q_events = sink.payloads_for(PLAYBACK_QUEUE_UPDATED_EVENT);
    assert_eq!(
        q_events.len(),
        1,
        "library_play_filtered must emit exactly 1 playback:queue-updated event"
    );
    assert_eq!(q_events[0]["version"], json!(1));
    assert_eq!(q_events[0]["queueRevision"], json!(initial_rev));
    assert_eq!(q_events[0]["total"], json!(5));
    assert_eq!(q_events[0]["currentIndex"], json!(1));
    assert!(q_events[0].get("queue").is_none(), "slim playback:queue-updated must omit full queue array");
    let q_json_len = serde_json::to_string(&q_events[0]).unwrap().len();
    assert!(q_json_len < 96, "slim playback:queue-updated must be < 96 B, got {q_json_len}");

    // 2. Routine transport commands (playback_pause, playback_play, playback_seek) MUST return
    //    slim PlaybackState (`queue: []`, preserving `queueTotal` & `queueRevision`) and emit
    //    ZERO redundant "playback:queue-updated" events!
    sink.clear();

    let paused_val = core.dispatch_command("playback_pause", "{}").unwrap();
    assert_eq!(paused_val["isPlaying"], json!(false));
    assert_eq!(paused_val["queue"], json!([]), "playback_pause must return slim PlaybackState");
    assert_eq!(paused_val["queueTotal"], json!(5));
    assert_eq!(paused_val["queueRevision"], json!(initial_rev));

    let resumed_val = core.dispatch_command("playback_play", "{}").unwrap();
    assert_eq!(resumed_val["isPlaying"], json!(true));
    assert_eq!(resumed_val["queue"], json!([]), "playback_play must return slim PlaybackState");
    assert_eq!(resumed_val["queueTotal"], json!(5));
    assert_eq!(resumed_val["queueRevision"], json!(initial_rev));

    let seeked_val = core
        .dispatch_command("playback_seek", r#"{"positionSecs":0.25}"#)
        .unwrap();
    assert_eq!(seeked_val["queue"], json!([]), "playback_seek must return slim PlaybackState");
    assert_eq!(seeked_val["queueTotal"], json!(5));
    assert_eq!(seeked_val["queueRevision"], json!(initial_rev));
    assert!(
        (seeked_val["positionSecs"].as_f64().unwrap() - 0.25).abs() < 0.08,
        "playback_seek must land near requested 0.25s"
    );

    assert!(
        sink.payloads_for(PLAYBACK_QUEUE_UPDATED_EVENT).is_empty(),
        "routine pause/play/seek transport commands must NEVER re-emit playback:queue-updated"
    );

    // 3. "playback_get_queue" returns the full queue snapshot on demand
    let full_q = core.dispatch_command("playback_get_queue", "{}").unwrap();
    assert_eq!(full_q["queueRevision"], json!(initial_rev));
    assert_eq!(full_q["queueTotal"], json!(5));
    assert_eq!(full_q["queueIndex"], json!(1));
    let q_arr = full_q["queue"].as_array().unwrap();
    assert_eq!(q_arr.len(), 5);
    let q_titles: Vec<String> = q_arr
        .iter()
        .map(|t| t["title"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(q_titles, alpha_titles);

    // Also verify DSD-only formatFilter via library_play_filtered bumps queueRevision cleanly
    let dsd_play: PlaybackState = serde_json::from_value(
        core.dispatch_command(
            "library_play_filtered",
            r#"{"formatFilter":"DSD","sortMode":"alpha"}"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(dsd_play.queue_revision > initial_rev);
    assert_eq!(dsd_play.queue_total, 1);

    let _ = core.dispatch_command("playback_stop", "{}").unwrap();
}

#[test]
fn v2_cue_last_sibling_deletion_safety_via_library_delete_batch_preserves_wav_flac_and_cue_files() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_dir = dir.path().join("music");

    // Album 1: Monolithic WAV + CUE (3 virtual tracks)
    let wav_cue_dir = music_dir.join("CD Image WAV Master");
    fs::create_dir_all(&wav_cue_dir).unwrap();
    let mono_wav = wav_cue_dir.join("CDImage.wav");
    let mono_wav_cue = wav_cue_dir.join("CDImage.cue");
    write_synthetic_wav_16bit_44k1(&mono_wav, 44_100 * 3); // 3 seconds
    let wav_cue_content = r#"PERFORMER "Glenn Gould"
TITLE "Goldberg Variations WAV"
FILE "CDImage.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Aria"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Variation 1"
    INDEX 01 00:01:00
  TRACK 03 AUDIO
    TITLE "Variation 2"
    INDEX 01 00:02:00
"#;
    fs::write(&mono_wav_cue, wav_cue_content).unwrap();
    let orig_wav_bytes = fs::read(&mono_wav).unwrap();
    let orig_wav_cue_bytes = fs::read(&mono_wav_cue).unwrap();

    // Album 2: Monolithic 24-bit FLAC + CUE (3 virtual tracks)
    let flac_cue_dir = music_dir.join("CD Image FLAC Master");
    fs::create_dir_all(&flac_cue_dir).unwrap();
    let mono_flac = flac_cue_dir.join("ConcertImage.flac");
    let mono_flac_cue = flac_cue_dir.join("ConcertImage.cue");
    let flac_frames: Vec<(i32, i32)> = (0..4096)
        .map(|i| (((i as i32) * 257) & 0x3F_FFFF, -(((i as i32) * 131) & 0x3F_FFFF)))
        .collect();
    write_synthetic_flac_24bit(&mono_flac, 44_100, &flac_frames);
    let flac_cue_content = r#"PERFORMER "Carlos Kleiber"
TITLE "Beethoven 5 & 7 FLAC"
FILE "ConcertImage.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Allegro con brio"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Andante con moto"
    INDEX 01 00:00:02
  TRACK 03 AUDIO
    TITLE "Allegro"
    INDEX 01 00:00:04
"#;
    fs::write(&mono_flac_cue, flac_cue_content).unwrap();
    let orig_flac_bytes = fs::read(&mono_flac).unwrap();
    let orig_flac_cue_bytes = fs::read(&mono_flac_cue).unwrap();

    let core =
        AppCore::new_in_memory(files_dir, cache_dir, Arc::new(NoopEventSink)).unwrap();
    let scan = core
        .dispatch_command("library_scan", &json!({ "roots": [music_dir] }).to_string())
        .unwrap();
    assert_eq!(scan["albumsCount"], json!(2));
    assert_eq!(scan["tracksCount"], json!(6));

    let albums = core.dispatch_command("library_list_albums", "{}").unwrap();
    let wav_alb_id = albums
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["title"].as_str().unwrap().contains("WAV"))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let flac_alb_id = albums
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["title"].as_str().unwrap().contains("FLAC"))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let wav_tracks = core
        .dispatch_command(
            "library_list_album_tracks",
            &json!({ "albumId": wav_alb_id }).to_string(),
        )
        .unwrap();
    let wav_tids: Vec<String> = wav_tracks
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(wav_tids.len(), 3);

    // Case A (Step-by-step down to final remaining virtual sibling):
    // Delete tracks 1 & 2 via library_delete_batch with deleteFiles: true
    let del_first_two = core
        .dispatch_command(
            "library_delete_batch",
            &json!({
                "trackIds": [&wav_tids[0], &wav_tids[1]],
                "albumIds": [],
                "deleteFiles": true
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(del_first_two["sharedCuePreserved"], json!(true));
    assert_eq!(del_first_two["filesDeleted"], json!(0));
    assert_eq!(del_first_two["removedTrackIds"].as_array().unwrap().len(), 2);
    assert_eq!(del_first_two["updatedAlbums"][0]["trackCount"], json!(1));
    assert!(mono_wav.is_file() && mono_wav_cue.is_file());

    // Now delete track 3 — the FINAL remaining virtual track! — with deleteFiles: true
    let del_last_sibling = core
        .dispatch_command(
            "library_delete_batch",
            &json!({
                "trackIds": [&wav_tids[2]],
                "albumIds": [],
                "deleteFiles": true
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        del_last_sibling["sharedCuePreserved"],
        json!(true),
        "deleting the final remaining .cue virtual track with deleteFiles=true MUST set sharedCuePreserved=true"
    );
    assert_eq!(del_last_sibling["filesDeleted"], json!(0));
    assert_eq!(del_last_sibling["removedAlbumIds"], json!([wav_alb_id]));
    assert!(
        mono_wav.is_file() && mono_wav_cue.is_file(),
        "monolithic WAV and CUE files MUST remain on disk after last virtual track deletion"
    );
    assert_eq!(fs::read(&mono_wav).unwrap(), orig_wav_bytes);
    assert_eq!(fs::read(&mono_wav_cue).unwrap(), orig_wav_cue_bytes);

    // Case B (Single atomic batch deleting ALL virtual tracks of a .flac + .cue album at once):
    let flac_tracks = core
        .dispatch_command(
            "library_list_album_tracks",
            &json!({ "albumId": flac_alb_id }).to_string(),
        )
        .unwrap();
    let flac_tids: Vec<String> = flac_tracks
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(flac_tids.len(), 3);

    let del_all_flac_cue = core
        .dispatch_command(
            "library_delete_batch",
            &json!({
                "trackIds": flac_tids,
                "albumIds": [],
                "deleteFiles": true
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(del_all_flac_cue["sharedCuePreserved"], json!(true));
    assert_eq!(del_all_flac_cue["filesDeleted"], json!(0));
    assert_eq!(del_all_flac_cue["removedAlbumIds"], json!([flac_alb_id]));
    assert!(
        mono_flac.is_file() && mono_flac_cue.is_file(),
        "monolithic FLAC and CUE files MUST remain 100% intact on disk"
    );
    assert_eq!(fs::read(&mono_flac).unwrap(), orig_flac_bytes);
    assert_eq!(fs::read(&mono_flac_cue).unwrap(), orig_flac_cue_bytes);
}

#[test]
fn v2_dual_volume_posix_file_manager_rebase_transfer_delete_and_fast_storage_snapshot() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let internal_vol = dir.path().join("vol_internal");
    let sd_vol = dir.path().join("vol_external_sd");
    let internal_music = internal_vol.join("Music");
    let sd_music = sd_vol.join("Music");
    fs::create_dir_all(&internal_music).unwrap();
    fs::create_dir_all(&sd_music).unwrap();

    // Seed an album with WAV + CUE + AppleDouble junk on internal_vol
    let orig_album_dir = internal_music.join("Keith Jarrett - The Koln Concert");
    fs::create_dir_all(&orig_album_dir).unwrap();
    write_synthetic_wav_16bit_44k1(&orig_album_dir.join("01 Part I.wav"), 44_100);
    write_synthetic_wav_16bit_44k1(&orig_album_dir.join("02 Part IIa.wav"), 44_100);
    fs::write(
        orig_album_dir.join("._01 Part I.wav"),
        &[0x00, 0x05, 0x16, 0x07, 0x99],
    )
    .unwrap();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();

    let mut settings: AppSettings =
        serde_json::from_value(core.dispatch_command("settings_get", "{}").unwrap()).unwrap();
    settings.default_download_dir = internal_music.to_string_lossy().into_owned();
    settings.extra_library_dirs = vec![sd_music.to_string_lossy().into_owned()];
    core.dispatch_command("settings_save", &serde_json::to_string(&settings).unwrap())
        .unwrap();

    let mounted = vec![
        internal_vol.to_string_lossy().into_owned(),
        sd_vol.to_string_lossy().into_owned(),
    ];

    // 1. storage_snapshot defaults scanJunk to false (zero WalkDir storm on resume!)
    let snap_default = core
        .dispatch_command(
            "storage_snapshot",
            &json!({ "mountedRoots": mounted, "hasAllFilesAccess": true }).to_string(),
        )
        .unwrap();
    assert_eq!(snap_default["hasAllFilesPermission"], json!(true));
    assert_eq!(
        snap_default["junkFileCount"],
        json!(0),
        "storage_snapshot must default scanJunk to false without walking directories"
    );

    let snap_with_junk = core
        .dispatch_command(
            "storage_snapshot",
            &json!({ "scanJunk": true }).to_string(),
        )
        .unwrap();
    assert!(snap_with_junk["junkFileCount"].as_u64().unwrap() >= 1);

    // Index the initial album into SQLite
    let scan = core.dispatch_command("library_scan", "{}").unwrap();
    assert_eq!(scan["albumsCount"], json!(1));
    assert_eq!(scan["tracksCount"], json!(2));

    let albums_before = core.dispatch_command("library_list_albums", "{}").unwrap();
    let orig_album_id = albums_before[0]["id"].as_str().unwrap().to_string();

    // 2. fs_list_dir: lists internal_music with dirs-first sorting & accurate metadata
    let list_res = core
        .dispatch_command("fs_list_dir", &json!({ "path": internal_music }).to_string())
        .unwrap();
    let entries = list_res["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["name"], json!("Keith Jarrett - The Koln Concert"));
    assert_eq!(entries[0]["isDir"], json!(true));
    assert!(entries[0]["childCount"].as_u64().unwrap() >= 2);

    // 3. fs_create_dir: create destination directories on external MicroSD volume
    let created_copy_dir = core
        .dispatch_command(
            "fs_create_dir",
            &json!({ "parentPath": sd_music, "name": "SD_Vault_Copy" }).to_string(),
        )
        .unwrap()["path"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(Path::new(&created_copy_dir).is_dir());

    let created_move_dir = core
        .dispatch_command(
            "fs_create_dir",
            &json!({ "parentPath": sd_music, "name": "SD_Vault_Move" }).to_string(),
        )
        .unwrap()["path"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(Path::new(&created_move_dir).is_dir());

    // 4. fs_rename: rename indexed album directory and verify SQLite local_albums & local_tracks rebase!
    let rename_res = core
        .dispatch_command(
            "fs_rename",
            &json!({
                "path": orig_album_dir,
                "newName": "Keith Jarrett - The Koln Concert [ECM 24-96]"
            })
            .to_string(),
        )
        .unwrap();
    assert!(rename_res["rebasedRows"].as_u64().unwrap() >= 1);
    let renamed_album_dir = rename_res["newPath"].as_str().unwrap().to_string();
    assert!(!orig_album_dir.exists());
    assert!(Path::new(&renamed_album_dir).is_dir());

    let albums_after_rename = core.dispatch_command("library_list_albums", "{}").unwrap();
    assert_eq!(albums_after_rename.as_array().unwrap().len(), 1);
    let rebased_folder = albums_after_rename[0]["folderPath"].as_str().unwrap();
    assert!(
        rebased_folder.contains("Keith Jarrett - The Koln Concert [ECM 24-96]"),
        "local_albums.folder_path must automatically rebase after fs_rename, got {rebased_folder}"
    );
    let tracks_after_rename = core
        .dispatch_command(
            "library_list_album_tracks",
            &json!({ "albumId": orig_album_id }).to_string(),
        )
        .unwrap();
    for t in tracks_after_rename.as_array().unwrap() {
        let fp = t["filePath"].as_str().unwrap();
        assert!(
            fp.contains("Keith Jarrett - The Koln Concert [ECM 24-96]"),
            "local_tracks.file_path must automatically rebase after fs_rename, got {fp}"
        );
        assert!(Path::new(fp).is_file());
    }

    // 5. fs_transfer (COPY: isMove = false) from internal_vol -> sd_vol/Music/SD_Vault_Copy
    let copy_res = core
        .dispatch_command(
            "fs_transfer",
            &json!({
                "sources": [renamed_album_dir],
                "targetDir": created_copy_dir,
                "isMove": false
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(copy_res["cancelled"], json!(false));
    assert!(copy_res["filesTransferred"].as_u64().unwrap() >= 2);
    let copied_dest_dir = copy_res["destPaths"][0].as_str().unwrap().to_string();
    assert!(Path::new(&renamed_album_dir).is_dir(), "copy must keep source intact");
    assert!(Path::new(&copied_dest_dir).is_dir(), "copy must populate SD destination");

    // Verify copied album was automatically imported into SQLite library (now 2 albums total!)
    let albums_after_copy = core.dispatch_command("library_list_albums", "{}").unwrap();
    assert_eq!(
        albums_after_copy.as_array().unwrap().len(),
        2,
        "fs_transfer copy must automatically import destination album into SQLite library"
    );

    // 6. fs_transfer (MOVE: isMove = true) from SD_Vault_Copy -> SD_Vault_Move
    let move_res = core
        .dispatch_command(
            "fs_transfer",
            &json!({
                "sources": [copied_dest_dir],
                "targetDir": created_move_dir,
                "isMove": true
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(move_res["cancelled"], json!(false));
    let moved_dest_dir = move_res["destPaths"][0].as_str().unwrap().to_string();
    assert!(!Path::new(&copied_dest_dir).exists(), "move must remove source folder");
    assert!(Path::new(&moved_dest_dir).is_dir(), "move must place folder in target");

    let albums_after_move = core.dispatch_command("library_list_albums", "{}").unwrap();
    assert_eq!(albums_after_move.as_array().unwrap().len(), 2);
    assert!(
        albums_after_move
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["folderPath"].as_str().unwrap().contains("SD_Vault_Move")),
        "SQLite library must reflect moved album folder under SD_Vault_Move"
    );

    // 7. fs_delete: remove SD_Vault_Move and verify missing library entries are pruned automatically
    let del_res = core
        .dispatch_command("fs_delete", &json!({ "paths": [created_move_dir] }).to_string())
        .unwrap();
    assert!(del_res["deletedDirs"].as_u64().unwrap() >= 1);
    assert!(!Path::new(&created_move_dir).exists());

    let albums_after_del = core.dispatch_command("library_list_albums", "{}").unwrap();
    assert_eq!(
        albums_after_del.as_array().unwrap().len(),
        1,
        "fs_delete must prune deleted album from SQLite local_albums"
    );
}

#[test]
fn v2_gbk_chinese_zip_extraction_and_bare_192char_base64_bduss_double_equals_padding() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let dl_dir = dir.path().join("downloads");
    let music_dir = dir.path().join("Music");
    fs::create_dir_all(&dl_dir).unwrap();
    fs::create_dir_all(&music_dir).unwrap();

    // 1. Build a real decodable 24-bit FLAC payload and wrap it inside a non-UTF-8 raw GBK `.zip`
    //    entry `"单依纯 - 独白/01 - 单依纯 - 独白.flac"`.
    let tmp_flac = dir.path().join("seed_24_48.flac");
    let sample_frames: Vec<(i32, i32)> = (0..64)
        .map(|i| ((i as i32) * 4096, -(i as i32) * 4096))
        .collect();
    write_synthetic_flac_24bit(&tmp_flac, 48_000, &sample_frames);
    let flac_payload = fs::read(&tmp_flac).unwrap();

    let (gbk_entry_bytes, _, _) =
        encoding_rs::GB18030.encode("单依纯 - 独白/01 - 单依纯 - 独白.flac");
    let zip_bytes = build_raw_gbk_stored_zip_archive(&gbk_entry_bytes, &flac_payload);
    let zip_path = dl_dir.join("shanyichun_dubai_gbk.zip");
    fs::write(&zip_path, zip_bytes).unwrap();

    assert!(
        zip_has_non_utf8_entries(&zip_path),
        "raw GBK zip without UTF-8 bit 11 must be detected as non-UTF-8"
    );

    let extract_res = extract_and_organize(
        &ExtractionOptions {
            archive_dir: dl_dir,
            target_root_dir: music_dir.clone(),
            folder_template: "{artist} - {album}".to_string(),
            artist: "单依纯".to_string(),
            album: "独白".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: true,
            native_lib_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
            cancel_flag: None,
        },
        |_pct, _msg| {},
    )
    .unwrap();

    assert_eq!(extract_res.audio_file_count, 1);
    let extracted_track_path = extract_res.output_dir.join("01 - 单依纯 - 独白.flac");
    assert!(
        extracted_track_path.is_file(),
        "GBK .zip extraction must produce exact UTF-8 '01 - 单依纯 - 独白.flac' on disk"
    );

    // Also verify CP437 OEM mojibake reverse-byte recovery for `"01 - 单依纯 - 独白.flac"`
    let cp437_mojibake: String = encoding_rs::GB18030
        .encode("01 - 单依纯 - 独白.flac")
        .0
        .iter()
        .map(|&b| {
            if b < 0x80 {
                b as char
            } else {
                CP437_HIGH_TABLE[(b - 0x80) as usize]
            }
        })
        .collect();
    assert_eq!(
        recover_mojibaked_gbk_name(&cp437_mojibake).as_deref(),
        Some("01 - 单依纯 - 独白.flac")
    );
    let mojibake_dir = dir.path().join("cp437_staging");
    fs::create_dir_all(&mojibake_dir).unwrap();
    fs::write(mojibake_dir.join(&cp437_mojibake), &flac_payload).unwrap();
    assert_eq!(fix_garbled_gbk_filenames(&mojibake_dir), 1);
    assert!(mojibake_dir.join("01 - 单依纯 - 独白.flac").is_file());

    // Index extracted GBK .zip output directory into AppCore and verify exact UTF-8 track metadata
    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();
    let scan = core
        .dispatch_command("library_scan", &json!({ "roots": [music_dir] }).to_string())
        .unwrap();
    assert_eq!(scan["albumsCount"], json!(1));
    assert_eq!(scan["tracksCount"], json!(1));

    let tracks_paged = core
        .dispatch_command("library_list_tracks_paged", r#"{"offset":0,"limit":10}"#)
        .unwrap();
    let indexed_track = &tracks_paged["items"][0];
    assert!(
        indexed_track["filePath"]
            .as_str()
            .unwrap()
            .ends_with("01 - 单依纯 - 独白.flac"),
        "indexed track filePath must preserve exact UTF-8 filename"
    );
    assert!(
        indexed_track["title"].as_str().unwrap().contains("独白"),
        "indexed track title must preserve exact UTF-8 Chinese characters, got {}",
        indexed_track["title"]
    );

    // 2. Bare 192-char Base64 `BDUSS` ending in `==` (with NO `BDUSS=` prefix!)
    let body_190 = "V1JLIHiresDesk2026SvipTokenBase64Payload0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOP";
    assert_eq!(body_190.len(), 190);
    let bare_192_bduss = format!("{body_190}==");
    assert_eq!(bare_192_bduss.len(), 192);
    assert!(bare_192_bduss.ends_with("=="));

    // Direct cookie parser verification (including soft line-wrap resilience)
    let parsed_direct = parse_cookie_header(&bare_192_bduss);
    assert_eq!(
        parsed_direct.get("BDUSS").map(String::as_str),
        Some(bare_192_bduss.as_str()),
        "192-char bare Base64 BDUSS ending in '==' MUST NOT lose its '==' padding or fail key=value split"
    );

    let wrapped_bduss = format!("{}\r\n{}", &bare_192_bduss[..96], &bare_192_bduss[96..]);
    let parsed_wrapped = parse_cookie_header(&wrapped_bduss);
    assert_eq!(
        parsed_wrapped.get("BDUSS").map(String::as_str),
        Some(bare_192_bduss.as_str())
    );

    // End-to-end AppCore `baidu_import_cookies` roundtrip with bare 192-char `BDUSS==`
    let import_res = core
        .dispatch_command(
            "baidu_import_cookies",
            &json!({ "cookieHeader": bare_192_bduss }).to_string(),
        )
        .unwrap();
    assert!(import_res.is_object());
    assert_eq!(
        core.db.get_secret(SECRET_BAIDU_WEB_BDUSS).unwrap().as_deref(),
        Some(bare_192_bduss.as_str())
    );
    assert_eq!(
        resolve_svip_bduss(&core.db).as_deref(),
        Some(bare_192_bduss.as_str())
    );
}

fn write_v3_pcm16_wav(path: &Path, sample_rate: u32, frames: usize, amp: i16) {
    let data_bytes = (frames * 4) as u32;
    let riff_size = 36 + data_bytes;
    let mut f = File::create(path).unwrap();
    f.write_all(b"RIFF").unwrap();
    f.write_all(&riff_size.to_le_bytes()).unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&sample_rate.to_le_bytes()).unwrap();
    f.write_all(&(sample_rate * 4).to_le_bytes()).unwrap();
    f.write_all(&4u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data_bytes.to_le_bytes()).unwrap();
    let mut buf = Vec::with_capacity(frames * 4);
    for i in 0..frames {
        let s = if (i & 1) == 0 { amp } else { -amp };
        buf.extend_from_slice(&s.to_le_bytes());
        buf.extend_from_slice(&s.to_le_bytes());
    }
    f.write_all(&buf).unwrap();
}

#[test]
fn v3_50k_queue_window_stays_under_25kb_and_slim_queue_event_under_96b() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let wav = dir.path().join("q50k.wav");
    write_v3_pcm16_wav(&wav, 44_100, 4_096, 12_000);
    let wav_str = wav.to_string_lossy().into_owned();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();

    let mut tracks = Vec::with_capacity(50_000);
    for i in 0..50_000usize {
        tracks.push(crate::models::LocalTrack {
            id: format!("t-{i}"),
            album_id: format!("alb-{}", i / 10),
            disc_no: 1,
            track_no: ((i % 10) + 1) as u32,
            title: format!("Track {i}"),
            artist: "Test Artist".to_string(),
            file_path: wav_str.clone(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 180.0,
            format: "WAV".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            channels: 2,
            bitrate_kbps: 1411,
            is_favorite: false,
            cover_path: None,
        });
    }

    sink.clear();
    let state = core.audio.play_queue(tracks, 25_000).unwrap();
    assert!(
        state.queue.is_empty(),
        "play_queue must return slim PlaybackState without cloning 50k tracks"
    );
    assert_eq!(state.queue_total, 50_000);
    assert_eq!(state.queue_index, 25_000);

    let q_events = sink.payloads_for(PLAYBACK_QUEUE_UPDATED_EVENT);
    assert_eq!(q_events.len(), 1);
    let q_json = serde_json::to_string(&q_events[0]).unwrap();
    assert!(
        q_json.len() < 96,
        "slim playback:queue-updated must be < 96 B for 50k queue, got {} B: {q_json}",
        q_json.len()
    );
    assert_eq!(q_events[0]["total"], json!(50_000));
    assert_eq!(q_events[0]["currentIndex"], json!(25_000));
    assert!(q_events[0].get("queue").is_none());

    let win = core
        .dispatch_command(
            "playback_get_queue_window",
            r#"{"offset":25000,"limit":50}"#,
        )
        .unwrap();
    let win_json = serde_json::to_string(&win).unwrap();
    assert!(
        win_json.len() < 25 * 1024,
        "get_queue_window(25000, 50) must be < 25 KB, got {} B",
        win_json.len()
    );
    assert_eq!(win["total"], json!(50_000));
    assert_eq!(win["items"].as_array().unwrap().len(), 50);

    let slim_state = core.dispatch_command("playback_get_state", "{}").unwrap();
    assert_eq!(slim_state["queue"], json!([]));
    assert_eq!(slim_state["queueTotal"], json!(50_000));
    core.audio.stop();
}

#[test]
fn v3_two_phase_hardware_drain_rate_switch_and_stream_eos() {
    use crate::audio::PLAYBACK_HARDWARE_DRAIN_EVENT;

    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let wav_44k = dir.path().join("r44.wav");
    let wav_96k = dir.path().join("r96.wav");
    write_v3_pcm16_wav(&wav_44k, 44_100, 11_025, 10_000);
    write_v3_pcm16_wav(&wav_96k, 96_000, 16_000, 10_000);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();

    let t1 = crate::models::LocalTrack {
        id: "drain-1".to_string(),
        album_id: "alb-d".to_string(),
        disc_no: 1,
        track_no: 1,
        title: "44k Track".to_string(),
        artist: "A".to_string(),
        file_path: wav_44k.to_string_lossy().into_owned(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: 0.25,
        format: "WAV".to_string(),
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        bitrate_kbps: 1411,
        is_favorite: false,
        cover_path: None,
    };
    let t2 = crate::models::LocalTrack {
        id: "drain-2".to_string(),
        album_id: "alb-d".to_string(),
        disc_no: 1,
        track_no: 2,
        title: "96k Track".to_string(),
        artist: "A".to_string(),
        file_path: wav_96k.to_string_lossy().into_owned(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: 0.16,
        format: "WAV".to_string(),
        sample_rate: 96_000,
        bit_depth: 16,
        channels: 2,
        bitrate_kbps: 3072,
        is_favorite: false,
        cover_path: None,
    };

    // Phase 1: RateSwitch drain (44.1 kHz -> 96 kHz)
    core.audio.play_queue(vec![t1, t2], 0).unwrap();
    sink.clear();
    let mut buf = [0u8; 4096];
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(800);
    let mut saw_rate_switch = false;
    while std::time::Instant::now() < deadline {
        let _ = core.audio.pull_audio_bytes(&mut buf);
        if sink
            .payloads_for(PLAYBACK_HARDWARE_DRAIN_EVENT)
            .iter()
            .any(|p| p["reason"] == json!("rate_switch"))
        {
            saw_rate_switch = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(saw_rate_switch, "expected playback:hardware-drain(rate_switch)");
    let ack1 = core
        .dispatch_command(
            "audio_complete_hardware_drain",
            r#"{"reason":"rate_switch"}"#,
        )
        .unwrap();
    assert_eq!(ack1["accepted"], json!(true));

    let sw_deadline = std::time::Instant::now() + std::time::Duration::from_millis(600);
    while core.audio.active_stream_config().sample_rate != 96_000
        && std::time::Instant::now() < sw_deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(core.audio.active_stream_config().sample_rate, 96_000);

    // Phase 2: StreamEos drain at end of Track 2 (arm afterCurrent so queue ends instead of wrapping)
    core.audio.set_graceful_stop("afterCurrent");
    sink.clear();
    let eos_deadline = std::time::Instant::now() + std::time::Duration::from_millis(800);
    let mut saw_eos = false;
    while std::time::Instant::now() < eos_deadline {
        let _ = core.audio.pull_audio_bytes(&mut buf);
        if sink
            .payloads_for(PLAYBACK_HARDWARE_DRAIN_EVENT)
            .iter()
            .any(|p| p["reason"] == json!("stream_eos"))
        {
            saw_eos = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(saw_eos, "expected playback:hardware-drain(stream_eos)");
    let ack2 = core
        .dispatch_command(
            "audio_complete_hardware_drain",
            r#"{"reason":"stream_eos"}"#,
        )
        .unwrap();
    assert_eq!(ack2["accepted"], json!(true));
    let stop_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while core.audio.get_state_slim().is_playing && std::time::Instant::now() < stop_deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!core.audio.get_state_slim().is_playing);
}

#[test]
fn v3_auto_native_dsd_clocks_enforce_16x_decimation_floor() {
    use crate::audio::gapless_cue::resolve_auto_dsd_pcm_rate;

    let hal_352 = [44_100, 88_200, 176_400, 352_800];
    // Auto mode (requested_rate_hz == 0) on standard 352.8 kHz DAC
    assert_eq!(resolve_auto_dsd_pcm_rate(2_822_400, 0, &hal_352), 176_400);
    assert_eq!(resolve_auto_dsd_pcm_rate(5_644_800, 0, &hal_352), 352_800);
    assert_eq!(resolve_auto_dsd_pcm_rate(11_289_600, 0, &hal_352), 352_800);
    assert_eq!(resolve_auto_dsd_pcm_rate(22_579_200, 0, &hal_352), 352_800);

    // 705.6 kHz / 768 kHz-capable DAC still caps Auto(0) at 352.8k / 384k (DSD64 @ 176.4k, >= 16:1);
    // explicit requests remain supported for UAC2 DACs.
    let hal_705 = [44_100, 88_200, 176_400, 352_800, 705_600];
    let hal_768 = [48_000, 96_000, 192_000, 384_000, 768_000];
    assert_eq!(resolve_auto_dsd_pcm_rate(2_822_400, 0, &hal_705), 176_400);
    assert_eq!(resolve_auto_dsd_pcm_rate(5_644_800, 0, &hal_705), 352_800);
    assert_eq!(resolve_auto_dsd_pcm_rate(11_289_600, 0, &hal_705), 352_800);
    assert_eq!(resolve_auto_dsd_pcm_rate(22_579_200, 0, &hal_705), 352_800);
    assert_eq!(resolve_auto_dsd_pcm_rate(12_288_000, 0, &hal_768), 384_000);
    assert_eq!(resolve_auto_dsd_pcm_rate(24_576_000, 0, &hal_768), 384_000);
    assert!(11_289_600 / resolve_auto_dsd_pcm_rate(11_289_600, 0, &hal_705) >= 16);
    assert_eq!(
        resolve_auto_dsd_pcm_rate(11_289_600, 705_600, &hal_705),
        705_600
    );
    assert_eq!(
        resolve_auto_dsd_pcm_rate(12_288_000, 768_000, &hal_768),
        768_000
    );

    // DSD64 MUST reject explicit 352.8 kHz request (only 8:1 decimation < 16:1 floor)
    assert_eq!(
        resolve_auto_dsd_pcm_rate(2_822_400, 352_800, &hal_705),
        176_400
    );
    assert!(2_822_400 / resolve_auto_dsd_pcm_rate(2_822_400, 352_800, &hal_705) >= 16);
}

#[test]
fn v3_dsd_welch_fft_flags_fake_mp3_and_cd_upsampled_dsd() {
    use crate::forensic::spectrum_fft::analyze_dsd_baseband_windows_spectrum;

    let pcm_sr = 176_400u32;
    let dsd_sr = 2_822_400u32;
    let n = 4096usize;

    // 1. Fake MP3-upsampled DSD: energy only in 2..15 kHz, brickwall silence above 16 kHz.
    let fake_mp3: Vec<f64> = (0..n)
        .map(|i| {
            let t = i as f64 / pcm_sr as f64;
            0.25 * (2.0 * PI * 3_000.0 * t).sin()
                + 0.20 * (2.0 * PI * 8_000.0 * t).sin()
                + 0.15 * (2.0 * PI * 13_500.0 * t).sin()
        })
        .collect();
    let mp3_rep = analyze_dsd_baseband_windows_spectrum(&[&fake_mp3], pcm_sr, dsd_sr);
    assert_ne!(
        mp3_rep.verdict, "dsdNative1Bit",
        "fake MP3-upsampled DSD MUST NEVER return green dsdNative1Bit PASS"
    );
    assert_eq!(mp3_rep.verdict, "lossyTranscode");

    // 2. Fake CD-upsampled DSD: content up to 20.5 kHz, dead trench 22.3..27.5 kHz, ultrasonic SDM noise >= 48 kHz.
    let fake_cd: Vec<f64> = (0..n)
        .map(|i| {
            let t = i as f64 / pcm_sr as f64;
            0.20 * (2.0 * PI * 4_000.0 * t).sin()
                + 0.18 * (2.0 * PI * 14_000.0 * t).sin()
                + 0.16 * (2.0 * PI * 19_500.0 * t).sin()
                + 0.08 * (2.0 * PI * 58_000.0 * t).sin()
        })
        .collect();
    let cd_rep = analyze_dsd_baseband_windows_spectrum(&[&fake_cd], pcm_sr, dsd_sr);
    assert_ne!(
        cd_rep.verdict, "dsdNative1Bit",
        "fake CD-upsampled DSD MUST NEVER return green dsdNative1Bit PASS"
    );
    assert_eq!(cd_rep.verdict, "suspectedUpsample");
}

#[test]
fn v3_traditional_simplified_kana_pinyin_sort_and_3cd_boxset_merge() {
    use crate::audio::pinyin_sort::{compute_alpha_bucket, compute_pinyin_sort_key};

    // Traditional == Simplified Pinyin key (including HK/TW variants)
    assert_eq!(
        compute_pinyin_sort_key("張學友 吻別"),
        compute_pinyin_sort_key("张学友 吻别")
    );
    assert_eq!(
        compute_pinyin_sort_key("周杰倫 晴天"),
        compute_pinyin_sort_key("周杰伦 晴天")
    );
    // Japanese Kana -> Romaji sort key & alpha bucket
    let kana_key = compute_pinyin_sort_key("さくら");
    assert!(kana_key.starts_with("sakura"), "expected sakura*, got {kana_key}");
    assert_eq!(compute_alpha_bucket("さくら"), 'S');

    // 3CD boxset merge via library_scan: CD1/CD2/CD3 under one parent folder merge into 1 album
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let box_root = dir.path().join("music").join("Symphony Complete [3CD]");
    for disc in 1..=3 {
        let ddir = box_root.join(format!("CD{disc}"));
        fs::create_dir_all(&ddir).unwrap();
        write_v3_pcm16_wav(&ddir.join("01 - Movement.wav"), 44_100, 4_096, 8_000);
    }

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    let scan = core
        .dispatch_command(
            "library_scan",
            &json!({ "roots": [dir.path().join("music")] }).to_string(),
        )
        .unwrap();
    assert_eq!(scan["albumsCount"], json!(1), "3CD folders must merge into 1 boxset album");
    assert_eq!(scan["tracksCount"], json!(3), "all 3 discs' tracks must be indexed");
}

#[test]
fn v3_hires_seg_v2_zero_hole_guard_and_lan_web_uploader_pin_auth() {
    use crate::ecosystem::lan_sync::LanSyncServer;
    use crate::pipeline::downloader::{
        build_segments, compute_url_key, DownloadFileSpec, HIRES_SEG_V2_SCHEMA,
        HIRES_SEG_V2_VERSION,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // 1. HIRES_SEG_V2 constants & contiguous zero-hole segment partition invariant
    assert_eq!(HIRES_SEG_V2_SCHEMA, "HIRES_SEG_V2");
    assert_eq!(HIRES_SEG_V2_VERSION, 2);
    let total_size = 12 * 1024 * 1024 + 333;
    let segs = build_segments(total_size);
    assert!(!segs.is_empty());
    let mut cursor = 0u64;
    for seg in &segs {
        assert_eq!(seg.start, cursor, "segment partition must have zero holes or overlaps");
        assert!(seg.end >= seg.start);
        cursor = seg.end + 1;
    }
    assert_eq!(cursor, total_size, "segment partition must cover exact total_size");
    let spec = DownloadFileSpec {
        fs_id: 99,
        filename: "master.flac".to_string(),
        relative_path: "master.flac".to_string(),
        cloud_path: Some("/apps/HiResDesk/master.flac".to_string()),
        dlink: String::new(),
        size: total_size,
        md5: None,
        candidate_urls: Vec::new(),
    };
    assert!(compute_url_key(&spec).starts_with("cloud:"));

    // 2. `:28920` HTML5 web uploader: `GET /` returns 200 HTML; `/api/status` rejects bad PIN with 401
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let dir = tempdir().unwrap();
        let server = LanSyncServer::new(Arc::new(NoopEventSink));
        let status = server
            .start(dir.path().to_path_buf(), 0, None)
            .await
            .unwrap();
        let valid_pin = server.pairing_pin();
        let addr = format!("127.0.0.1:{}", status.listen_port);

        // GET / -> 200 OK text/html
        let mut s1 = tokio::net::TcpStream::connect(&addr).await.unwrap();
        s1.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut r1 = String::new();
        s1.read_to_string(&mut r1).await.unwrap();
        assert!(r1.starts_with("HTTP/1.1 200 OK"), "GET / must return 200 OK");
        assert!(
            r1.to_ascii_lowercase().contains("text/html"),
            "GET / must return HTML content-type"
        );

        // GET /api/status with wrong PIN -> 401 Unauthorized
        let bad_pin = if valid_pin == "0000" { "9999" } else { "0000" };
        let req_bad = format!(
            "GET /api/status HTTP/1.1\r\nHost: localhost\r\nX-HiRes-Pin: {bad_pin}\r\nConnection: close\r\n\r\n"
        );
        let mut s2 = tokio::net::TcpStream::connect(&addr).await.unwrap();
        s2.write_all(req_bad.as_bytes()).await.unwrap();
        let mut r2 = String::new();
        s2.read_to_string(&mut r2).await.unwrap();
        assert!(
            r2.starts_with("HTTP/1.1 401 Unauthorized"),
            "bad PIN must be rejected with 401 Unauthorized, got: {}",
            r2.lines().next().unwrap_or("")
        );

        // GET /api/status with valid PIN -> 200 OK
        let req_ok = format!(
            "GET /api/status HTTP/1.1\r\nHost: localhost\r\nX-HiRes-Pin: {valid_pin}\r\nConnection: close\r\n\r\n"
        );
        let mut s3 = tokio::net::TcpStream::connect(&addr).await.unwrap();
        s3.write_all(req_ok.as_bytes()).await.unwrap();
        let mut r3 = String::new();
        s3.read_to_string(&mut r3).await.unwrap();
        assert!(
            r3.starts_with("HTTP/1.1 200 OK"),
            "valid PIN must succeed with 200 OK, got: {}",
            r3.lines().next().unwrap_or("")
        );

        server.stop();
    });
}

fn make_v4_test_jpg(len: usize) -> Vec<u8> {
    let mut buf = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    buf.resize(len.max(2048), 0x5A);
    buf
}

#[test]
fn v4_playback_delete_current_active_standalone_advances_heals_cover_and_invalidates_cache() {
    use crate::audio::scanner::{
        format_audio_cover_uri, normalize_path_key_lexical, write_audio_cover,
    };

    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_root = dir.path().join("music");
    let alb_dir = music_root.join("Active Delete Album");
    fs::create_dir_all(&alb_dir).unwrap();

    let wav1 = alb_dir.join("01 First.wav");
    let lrc1 = alb_dir.join("01 First.lrc");
    let wav2 = alb_dir.join("02 Second.wav");
    let lrc2 = alb_dir.join("02 Second.lrc");
    write_v3_pcm16_wav(&wav1, 44_100, 44_100, 10_000);
    write_v3_pcm16_wav(&wav2, 44_100, 44_100, 14_000);

    let jpg = make_v4_test_jpg(3072);
    assert!(write_audio_cover(&wav1, &jpg, "image/jpeg").unwrap());
    assert!(write_audio_cover(&wav2, &jpg, "image/jpeg").unwrap());
    fs::write(&lrc1, "[00:00.50] First line\n").unwrap();
    fs::write(&lrc2, "[00:00.50] Second line\n").unwrap();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();

    let scan = core
        .dispatch_command("library_scan", &json!({ "roots": [&music_root] }).to_string())
        .unwrap();
    assert_eq!(scan["albumsCount"], json!(1));
    assert_eq!(scan["tracksCount"], json!(2));

    let dir_cache_key = normalize_path_key_lexical(&alb_dir);
    assert!(
        core.db.get_scan_dir_cache(&dir_cache_key).unwrap().is_some(),
        "library_scan must populate scan_dir_cache for the album directory"
    );

    let albums = core.db.list_local_albums(None, None, false).unwrap();
    assert_eq!(albums.len(), 1);
    let album_id = albums[0].id.clone();
    let old_cover_uri = format_audio_cover_uri(&wav1);
    let healed_cover_uri = format_audio_cover_uri(&wav2);
    assert_eq!(albums[0].cover_path.as_deref(), Some(old_cover_uri.as_str()));

    let tracks = core.library.get_album_tracks(&album_id).unwrap();
    assert_eq!(tracks.len(), 2);
    let t1 = tracks[0].clone();
    let t2 = tracks[1].clone();

    // Start live playback of Track 1 so decoder feeder actively opens and buffers `wav1`.
    core.audio.play_queue(vec![t1.clone(), t2.clone()], 0).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while core.audio.ring_buffer().buffered_bytes() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(core.audio.is_playing_fast());
    assert!(core.audio.ring_buffer().buffered_bytes() > 0);

    // Execute v4.0 `playback_delete_current` while Track 1 is actively playing.
    let res = core
        .dispatch_command(
            "playback_delete_current",
            &json!({
                "trackId": t1.id,
                "filePath": t1.file_path,
                "scope": "singleTrack",
                "deletePhysicalFiles": true
            })
            .to_string(),
        )
        .unwrap();

    assert_eq!(res["scope"], json!("singleTrack"));
    assert_eq!(res["filesDeleted"], json!(2));
    assert!(!wav1.exists(), "active track audio file must be cleanly closed and unlinked");
    assert!(!lrc1.exists(), "matching .lrc sidecar must be unlinked");
    assert!(wav2.is_file() && lrc2.is_file(), "surviving sibling files must remain untouched");

    // Seamless auto-advance preserving `is_playing == true`.
    assert_eq!(res["advancedToTrack"]["id"], json!(t2.id));
    assert!(core.audio.is_playing_fast(), "auto-advance must preserve is_playing == true");
    let st = core.dispatch_command("playback_get_state", "{}").unwrap();
    assert_eq!(st["isPlaying"], json!(true));
    assert_eq!(st["currentTrack"]["id"], json!(t2.id));
    assert_eq!(st["queueTotal"], json!(1));

    // `audio-cover://` healed to surviving sibling & `updatedAlbum` returned.
    assert!(
        res["invalidatedCoverUris"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(old_cover_uri.as_str())),
        "deleted track audio-cover:// URI must be listed in invalidatedCoverUris"
    );
    assert_eq!(res["updatedAlbum"]["id"], json!(album_id));
    assert_eq!(res["updatedAlbum"]["trackCount"], json!(1));
    assert_eq!(res["updatedAlbum"]["coverPath"], json!(healed_cover_uri));
    assert_eq!(
        core.db
            .get_local_album(&album_id)
            .unwrap()
            .unwrap()
            .cover_path
            .as_deref(),
        Some(healed_cover_uri.as_str())
    );

    // `scan_dir_cache` invalidated inside DB transaction.
    assert!(
        core.db.get_scan_dir_cache(&dir_cache_key).unwrap().is_none(),
        "scan_dir_cache entry for album folder must be invalidated on delete"
    );

    core.audio.stop();
}

#[test]
fn v4_playback_delete_current_upcoming_gapless_ring_stitched_track_truncates_boundary() {
    use crate::audio::ring_buffer::RingSegmentBoundary;

    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_root = dir.path().join("music");
    let alb_dir = music_root.join("Gapless Stitch Album");
    fs::create_dir_all(&alb_dir).unwrap();

    // Track A & Track B share identical 44.1 kHz / 16-bit wire format so feeder stitches Track B
    // gaplessly into the 64 MiB ring buffer; Track C is 96 kHz so stitching halts after Track B.
    let wav_a = alb_dir.join("01 TrackA.wav");
    let wav_b = alb_dir.join("02 TrackB.wav");
    let wav_c = alb_dir.join("03 TrackC.wav");
    let frames_ab = 16_384usize;
    write_v3_pcm16_wav(&wav_a, 44_100, frames_ab, 9_000);
    write_v3_pcm16_wav(&wav_b, 44_100, frames_ab, 15_000);
    write_v3_pcm16_wav(&wav_c, 96_000, 16_384, 12_000);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_root] }).to_string())
        .unwrap();

    let albums = core.db.list_local_albums(None, None, false).unwrap();
    let tracks = core.library.get_album_tracks(&albums[0].id).unwrap();
    assert_eq!(tracks.len(), 3);
    let ta = tracks[0].clone();
    let tb = tracks[1].clone();
    let tc = tracks[2].clone();

    core.audio
        .play_queue(vec![ta.clone(), tb.clone(), tc.clone()], 0)
        .unwrap();

    let ring = core.audio.ring_buffer();
    let cfg = core.audio.active_stream_config();
    let frame_bytes = (cfg.channels as usize) * ((cfg.bit_depth as usize) / 8);
    let track_a_bytes = frames_ab * frame_bytes;
    let track_b_bytes = frames_ab * frame_bytes;

    // Wait until feeder finishes Track A and gaplessly stitches Track B + its boundary into ring.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while (!ring.has_pending_boundaries() || ring.buffered_bytes() < track_a_bytes + track_b_bytes)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        ring.has_pending_boundaries(),
        "feeder must gaplessly stitch Track B boundary into ring buffer"
    );
    let buffered_before = ring.buffered_bytes();
    assert!(
        buffered_before >= track_a_bytes + track_b_bytes,
        "ring must contain both Track A and stitched Track B bytes before delete (got {buffered_before})"
    );

    // Delete upcoming stitched Track B via `playback_delete_current`.
    let res = core
        .dispatch_command(
            "playback_delete_current",
            &json!({
                "trackId": tb.id,
                "filePath": tb.file_path,
                "scope": "singleTrack",
                "deletePhysicalFiles": true
            })
            .to_string(),
        )
        .unwrap();

    assert_eq!(res["scope"], json!("singleTrack"));
    assert!(!wav_b.exists(), "stitched Track B file handle must close and unlink cleanly");
    assert!(wav_a.is_file() && wav_c.is_file());
    assert!(
        !ring.has_pending_boundaries(),
        "truncate_at_boundary_if must strip Track B's RingSegmentBoundary"
    );

    let buffered_after = ring.buffered_bytes();
    assert!(
        buffered_after < buffered_before && buffered_after > 0,
        "Track B bytes must be truncated while Track A unread bytes remain intact (before={buffered_before}, after={buffered_after})"
    );
    assert_eq!(
        buffered_before - buffered_after,
        track_b_bytes,
        "exact Track B decoded byte payload must be truncated at the boundary"
    );

    // Active playback continues uninterrupted on Track A; queue compacted to [Track A, Track C].
    assert!(core.audio.is_playing_fast());
    let st = core.dispatch_command("playback_get_state", "{}").unwrap();
    assert_eq!(st["currentTrack"]["id"], json!(ta.id));
    assert_eq!(
        core.audio.queue_track_ids_snapshot(),
        vec![ta.id.clone(), tc.id.clone()]
    );
    core.audio.stop();

    // Direct byte-exact unit verification of `AudioRingBuffer::truncate_at_boundary_if`.
    let direct_ring = AudioRingBuffer::new(16);
    let bytes_a = vec![0xAAu8; 32_768];
    let bytes_b = vec![0xBBu8; 32_768];
    assert_eq!(direct_ring.push(&bytes_a), bytes_a.len());
    direct_ring.push_boundary(RingSegmentBoundary {
        byte_offset: 0,
        track_index: 1,
        track_id: "track-b".to_string(),
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        bytes_per_frame: 4,
        start_secs: 0.0,
        cue_index01_secs: 0.0,
        end_secs: None,
        is_cue_seamless: false,
    });
    assert_eq!(direct_ring.push(&bytes_b), bytes_b.len());
    assert!(direct_ring.has_pending_boundaries());

    let cut = direct_ring.truncate_at_boundary_if(|b| b.track_id == "track-b");
    assert_eq!(cut.as_ref().map(|b| b.track_id.as_str()), Some("track-b"));
    assert!(!direct_ring.has_pending_boundaries());
    assert_eq!(direct_ring.buffered_bytes(), bytes_a.len());

    let mut drained = vec![0u8; bytes_a.len()];
    let mut crossed = Vec::new();
    assert_eq!(
        direct_ring.pull_with_boundaries(&mut drained, &mut crossed),
        bytes_a.len()
    );
    assert_eq!(drained, bytes_a);
    assert!(crossed.is_empty());
}

#[test]
fn v4_playback_delete_current_virtual_cue_and_sacd_iso_safety_guard_and_whole_album_scope() {
    use crate::models::LocalTrack;

    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_root = dir.path().join("music");

    // Part A: Monolithic `.cue` + `.wav` virtual album
    let cue_dir = music_root.join("Virtual CUE Master");
    fs::create_dir_all(&cue_dir).unwrap();
    let cue_wav = cue_dir.join("AlbumImage.wav");
    let cue_file = cue_dir.join("AlbumImage.cue");
    write_v3_pcm16_wav(&cue_wav, 44_100, 44_100, 10_000);
    fs::write(
        &cue_file,
        "PERFORMER \"Virt Artist\"\nTITLE \"Virt CUE\"\nFILE \"AlbumImage.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"Part 1\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"Part 2\"\n    INDEX 01 00:00:30\n",
    )
    .unwrap();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_root] }).to_string())
        .unwrap();

    let cue_albums = core.db.list_local_albums(None, None, false).unwrap();
    assert_eq!(cue_albums.len(), 1);
    let cue_album_id = cue_albums[0].id.clone();
    let cue_tracks = core.library.get_album_tracks(&cue_album_id).unwrap();
    assert_eq!(cue_tracks.len(), 2);

    core.audio.play_queue(cue_tracks.clone(), 0).unwrap();

    // `scope = "singleTrack"` on `.cue` MUST fail with `VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE`.
    let cue_err = core
        .dispatch_command(
            "playback_delete_current",
            &json!({
                "trackId": cue_tracks[0].id,
                "filePath": cue_tracks[0].file_path,
                "cuePath": cue_tracks[0].cue_path,
                "scope": "singleTrack",
                "deletePhysicalFiles": true
            })
            .to_string(),
        )
        .unwrap_err();
    assert!(
        matches!(cue_err, AppError::InvalidInput(_))
            && cue_err.to_string().contains("VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE"),
        "singleTrack on .cue must return VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE, got: {cue_err}"
    );
    assert!(cue_wav.is_file() && cue_file.is_file());
    assert!(core.db.get_local_album(&cue_album_id).unwrap().is_some());

    // `scope = "wholeAlbumImage"` on `.cue` MUST succeed and unlink monolithic WAV + CUE + dir.
    let cue_ok = core
        .dispatch_command(
            "playback_delete_current",
            &json!({
                "trackId": cue_tracks[0].id,
                "filePath": cue_tracks[0].file_path,
                "cuePath": cue_tracks[0].cue_path,
                "scope": "wholeAlbumImage",
                "deletePhysicalFiles": true
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(cue_ok["scope"], json!("wholeAlbumImage"));
    assert_eq!(cue_ok["removedAlbumIds"], json!([cue_album_id]));
    assert!(!cue_wav.exists() && !cue_file.exists() && !cue_dir.exists());
    assert!(core.db.get_local_album(&cue_album_id).unwrap().is_none());
    assert!(!core.audio.is_playing_fast());

    // Part B: `sacd-iso://` virtual album
    let iso_dir = music_root.join("Virtual SACD Master");
    fs::create_dir_all(&iso_dir).unwrap();
    let iso_file = iso_dir.join("MasterDisc.iso");
    fs::write(&iso_file, vec![0x69u8; 4096]).unwrap();
    let sacd_uri_t1 = format!("sacd-iso://{}#track=1", iso_file.to_string_lossy());
    let sacd_uri_t2 = format!("sacd-iso://{}#track=2", iso_file.to_string_lossy());

    core.db
        .upsert_local_album(&LocalAlbum {
            id: "alb-sacd-guard".to_string(),
            title: "SACD Guard Master".to_string(),
            artist: "SACD Artist".to_string(),
            format_badge: "SACD".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: iso_dir.to_string_lossy().into_owned(),
            track_count: 2,
            total_duration_secs: 240.0,
            ..Default::default()
        })
        .unwrap();
    core.db
        .replace_album_tracks(
            "alb-sacd-guard",
            &[
                LocalTrack {
                    id: "tr-sacd-1".to_string(),
                    album_id: "alb-sacd-guard".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "SACD Track 1".to_string(),
                    artist: "SACD Artist".to_string(),
                    file_path: sacd_uri_t1.clone(),
                    cue_path: Some("sacd-iso://track/1".to_string()),
                    duration_secs: 120.0,
                    format: "DSD64".to_string(),
                    sample_rate: 2_822_400,
                    bit_depth: 1,
                    channels: 2,
                    ..Default::default()
                },
                LocalTrack {
                    id: "tr-sacd-2".to_string(),
                    album_id: "alb-sacd-guard".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "SACD Track 2".to_string(),
                    artist: "SACD Artist".to_string(),
                    file_path: sacd_uri_t2,
                    cue_path: Some("sacd-iso://track/2".to_string()),
                    duration_secs: 120.0,
                    format: "DSD64".to_string(),
                    sample_rate: 2_822_400,
                    bit_depth: 1,
                    channels: 2,
                    ..Default::default()
                },
            ],
        )
        .unwrap();

    // `scope = "singleTrack"` on `sacd-iso://` MUST fail with `VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE`.
    let iso_err = core
        .dispatch_command(
            "playback_delete_current",
            &json!({
                "trackId": "tr-sacd-1",
                "filePath": sacd_uri_t1,
                "cuePath": "sacd-iso://track/1",
                "scope": "singleTrack",
                "deletePhysicalFiles": true
            })
            .to_string(),
        )
        .unwrap_err();
    assert!(
        matches!(iso_err, AppError::InvalidInput(_))
            && iso_err.to_string().contains("VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE"),
        "singleTrack on sacd-iso:// must return VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE, got: {iso_err}"
    );
    assert!(iso_file.is_file());

    // `scope = "wholeAlbumImage"` on `sacd-iso://` MUST normalize URI, unlink physical `.iso` & remove album.
    let iso_ok = core
        .dispatch_command(
            "playback_delete_current",
            &json!({
                "trackId": "tr-sacd-1",
                "filePath": sacd_uri_t1,
                "cuePath": "sacd-iso://track/1",
                "scope": "wholeAlbumImage",
                "deletePhysicalFiles": true
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(iso_ok["scope"], json!("wholeAlbumImage"));
    assert_eq!(iso_ok["removedAlbumIds"], json!(["alb-sacd-guard"]));
    assert!(!iso_file.exists(), "physical .iso behind sacd-iso:// URI must be unlinked");
    assert!(!iso_dir.exists());
    assert!(core.db.get_local_album("alb-sacd-guard").unwrap().is_none());
}

#[test]
fn v4_playback_delete_current_unindexed_adhoc_filesystem_track() {
    use crate::models::LocalTrack;

    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let adhoc_dir = dir.path().join("adhoc_volume").join("Loose Session");
    fs::create_dir_all(&adhoc_dir).unwrap();

    let wav1 = adhoc_dir.join("01 Adhoc First.wav");
    let lrc1 = adhoc_dir.join("01 Adhoc First.lrc");
    let wav2 = adhoc_dir.join("02 Adhoc Second.wav");
    write_v3_pcm16_wav(&wav1, 44_100, 44_100, 11_000);
    write_v3_pcm16_wav(&wav2, 44_100, 44_100, 13_000);
    fs::write(&lrc1, "[00:01.00] adhoc lyric\n").unwrap();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    // Deliberately NOT scanned into SQLite — verifies purely unindexed `adhoc-*` path.
    assert!(core.db.list_local_albums(None, None, false).unwrap().is_empty());

    let adhoc_t1 = LocalTrack {
        id: "adhoc-fs-1".to_string(),
        album_id: "adhoc-album".to_string(),
        disc_no: 1,
        track_no: 1,
        title: "01 Adhoc First".to_string(),
        artist: "Unknown".to_string(),
        file_path: wav1.to_string_lossy().into_owned(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: 1.0,
        format: "WAV".to_string(),
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        bitrate_kbps: 1411,
        is_favorite: false,
        cover_path: None,
    };
    let adhoc_t2 = LocalTrack {
        id: "adhoc-fs-2".to_string(),
        file_path: wav2.to_string_lossy().into_owned(),
        track_no: 2,
        title: "02 Adhoc Second".to_string(),
        ..adhoc_t1.clone()
    };

    core.audio
        .play_queue(vec![adhoc_t1.clone(), adhoc_t2.clone()], 0)
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while core.audio.ring_buffer().buffered_bytes() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(core.audio.is_playing_fast());

    // Delete first unindexed `adhoc-*` track while playing -> unlinks wav1 + lrc1, advances to adhoc_t2.
    let res1 = core
        .dispatch_command(
            "playback_delete_current",
            &json!({
                "trackId": "adhoc-fs-1",
                "filePath": wav1,
                "scope": "singleTrack",
                "deletePhysicalFiles": true
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(res1["scope"], json!("singleTrack"));
    assert_eq!(res1["filesDeleted"], json!(2));
    assert_eq!(res1["folderRemoved"], json!(false));
    assert_eq!(res1["advancedToTrack"]["id"], json!("adhoc-fs-2"));
    assert!(!wav1.exists() && !lrc1.exists());
    assert!(wav2.is_file());
    assert!(core.audio.is_playing_fast());

    // Delete final unindexed `adhoc-*` track -> unlinks wav2, removes empty leaf folder, stops cleanly.
    let res2 = core
        .dispatch_command(
            "playback_delete_current",
            &json!({
                "trackId": "adhoc-fs-2",
                "filePath": wav2,
                "scope": "singleTrack",
                "deletePhysicalFiles": true
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(res2["scope"], json!("singleTrack"));
    assert_eq!(res2["filesDeleted"], json!(1));
    assert_eq!(res2["folderRemoved"], json!(true));
    assert!(res2["advancedToTrack"].is_null());
    assert!(!wav2.exists() && !adhoc_dir.exists());
    assert!(!core.audio.is_playing_fast());
}

#[test]
fn v4_trim_memory_ui_hidden_preserves_active_64mib_and_trims_idle_to_zero() {
    use crate::audio::ring_buffer::TRIM_MEMORY_UI_HIDDEN;
    use crate::models::LocalTrack;

    // 1. Direct AudioRingBuffer contract for TRIM_MEMORY_UI_HIDDEN (20)
    let ring = AudioRingBuffer::new(64);
    assert!(ring.set_preload(
        "screen-off-next".to_string(),
        "/music/next.flac".to_string(),
        vec![0xCDu8; 4 * BYTES_PER_MIB],
    ));
    let payload: Vec<u8> = (0..(20 * BYTES_PER_MIB))
        .map(|i| ((i / 512) & 0xFF) as u8)
        .collect();
    assert_eq!(ring.push(&payload), payload.len());

    // Screen-off while playing (`buffered_bytes > 0`): preserve 100% unread audio, preload, and 64 MiB cap.
    let playing_report = ring.on_trim_memory(TRIM_MEMORY_UI_HIDDEN);
    assert_eq!(playing_report.level, 20);
    assert!(!playing_report.active_trimmed);
    assert!(!ring.is_trimmed());
    assert_eq!(playing_report.dropped_preload_bytes, 0);
    assert_eq!(playing_report.new_max_capacity_bytes, 64 * BYTES_PER_MIB);
    assert_eq!(ring.max_capacity_bytes(), 64 * BYTES_PER_MIB);
    assert_eq!(ring.preload_bytes(), 4 * BYTES_PER_MIB);
    assert_eq!(ring.buffered_bytes(), 20 * BYTES_PER_MIB);

    // Drain 100% of unread bytes and verify bit-exact match.
    let mut drained = vec![0u8; payload.len()];
    assert_eq!(ring.pull_bytes(&mut drained), payload.len());
    assert_eq!(drained, payload);
    assert_eq!(ring.buffered_bytes(), 0);
    assert_eq!(ring.allocated_bytes(), 20 * BYTES_PER_MIB);

    // Screen-off while idle (`buffered_bytes == 0`): trims allocated RAM to 0 while keeping 64 MiB cap.
    let idle_report = ring.on_trim_memory(TRIM_MEMORY_UI_HIDDEN);
    assert_eq!(idle_report.level, 20);
    assert!(!idle_report.active_trimmed);
    assert!(!ring.is_trimmed());
    assert_eq!(idle_report.new_allocated_bytes, 0);
    assert_eq!(ring.allocated_bytes(), 0);
    assert_eq!(ring.preload_bytes(), 0);
    assert_eq!(ring.max_capacity_bytes(), 64 * BYTES_PER_MIB);

    // 2. End-to-end AppCore::on_trim_memory(TRIM_MEMORY_UI_HIDDEN) during live playback vs idle
    let dir = tempdir().unwrap();
    let wav = dir.path().join("screen_off.wav");
    write_v3_pcm16_wav(&wav, 44_100, 44_100, 12_000);
    let core = AppCore::new_in_memory(
        dir.path().join("files"),
        dir.path().join("cache"),
        Arc::new(CaptureSink::new()),
    )
    .unwrap();
    let track = LocalTrack {
        id: "t-screen-off".to_string(),
        album_id: "alb-screen-off".to_string(),
        disc_no: 1,
        track_no: 1,
        title: "Screen Off Track".to_string(),
        artist: "DAP".to_string(),
        file_path: wav.to_string_lossy().into_owned(),
        duration_secs: 1.0,
        format: "WAV".to_string(),
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        bitrate_kbps: 1411,
        ..Default::default()
    };

    core.audio.play_queue(vec![track], 0).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while core.audio.ring_buffer().buffered_bytes() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let buffered_before = core.audio.ring_buffer().buffered_bytes();
    assert!(buffered_before > 0);

    let live_core_rep = core.on_trim_memory(TRIM_MEMORY_UI_HIDDEN);
    assert!(!live_core_rep.active_trimmed);
    assert_eq!(live_core_rep.new_max_capacity_bytes, 64 * BYTES_PER_MIB);
    assert_eq!(core.audio.ring_buffer().max_capacity_bytes(), 64 * BYTES_PER_MIB);
    assert!(
        core.audio.ring_buffer().buffered_bytes() >= buffered_before,
        "AppCore TRIM_MEMORY_UI_HIDDEN must preserve 100% buffered unread audio while playing"
    );

    // Stop playback (idle) -> TRIM_MEMORY_UI_HIDDEN trims ring allocations to 0.
    core.audio.stop();
    let idle_core_rep = core.on_trim_memory(TRIM_MEMORY_UI_HIDDEN);
    assert_eq!(idle_core_rep.new_allocated_bytes, 0);
    assert_eq!(core.audio.ring_buffer().allocated_bytes(), 0);
    assert_eq!(core.audio.ring_buffer().max_capacity_bytes(), 64 * BYTES_PER_MIB);
}

#[test]
fn v4_enriched_albums_owned_digests_filtered_play_and_semver_updater() {
    use crate::db::AlbumV3Meta;
    use crate::ecosystem::updater::{
        format_display_version, parse_semver_tuple, CURRENT_APP_VERSION,
    };
    use crate::models::LocalTrack;

    let dir = tempdir().unwrap();
    let wav_cd1 = dir.path().join("box_cd1_01.wav");
    let wav_cd2 = dir.path().join("box_cd2_01.wav");
    let dsf_hi = dir.path().join("mofi_01.dsf");
    write_v3_pcm16_wav(&wav_cd1, 44_100, 16_384, 10_000);
    write_v3_pcm16_wav(&wav_cd2, 44_100, 16_384, 11_000);
    write_synthetic_dsf(&dsf_hi, &[0x55; 2048], &[0xAA; 2048]);

    let core = AppCore::new_in_memory(
        dir.path().join("files"),
        dir.path().join("cache"),
        Arc::new(CaptureSink::new()),
    )
    .unwrap();

    let now = chrono::Utc::now().timestamp();
    core.db
        .upsert_local_album_v3(
            &LocalAlbum {
                id: "alb-v4-box".to_string(),
                title: "阿菲正传".to_string(),
                artist: "王菲".to_string(),
                format_badge: "WAV 16bit/44.1kHz".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                folder_path: dir.path().join("FayeBox").to_string_lossy().into_owned(),
                track_count: 2,
                total_duration_secs: 400.0,
                added_at: now + 10,
                ..Default::default()
            },
            &AlbumV3Meta {
                album_artist: "王菲",
                edition: "3CD Boxset",
                release_year: Some(2009),
                disc_count: 3,
                source_type: "folder",
                work_key: "faye_afzz_v4",
                res_tier: "cd",
                container: "wav_aiff",
                scan_generation: 1,
                ..Default::default()
            },
        )
        .unwrap();
    core.db
        .upsert_local_album_v3(
            &LocalAlbum {
                id: "alb-v4-dsd".to_string(),
                title: "Kind of Blue".to_string(),
                artist: "Miles Davis".to_string(),
                format_badge: "DSD128".to_string(),
                sample_rate: 5_644_800,
                bit_depth: 1,
                folder_path: dir.path().join("MilesDsd").to_string_lossy().into_owned(),
                track_count: 1,
                total_duration_secs: 540.0,
                added_at: now + 20,
                ..Default::default()
            },
            &AlbumV3Meta {
                album_artist: "Miles Davis",
                edition: "MoFi DSD128",
                release_year: Some(1959),
                disc_count: 1,
                source_type: "folder",
                work_key: "miles_kob_v4",
                res_tier: "dsd128",
                container: "dsf_dff",
                scan_generation: 1,
                ..Default::default()
            },
        )
        .unwrap();

    core.db
        .replace_album_tracks_v3(
            "alb-v4-box",
            &[
                LocalTrack {
                    id: "tr-v4-wav-1".to_string(),
                    album_id: "alb-v4-box".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "天空".to_string(),
                    artist: "王菲".to_string(),
                    file_path: wav_cd1.to_string_lossy().into_owned(),
                    duration_secs: 200.0,
                    format: "WAV".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    bitrate_kbps: 1411,
                    ..Default::default()
                },
                LocalTrack {
                    id: "tr-v4-wav-2".to_string(),
                    album_id: "alb-v4-box".to_string(),
                    disc_no: 2,
                    track_no: 1,
                    title: "棋子".to_string(),
                    artist: "王菲".to_string(),
                    file_path: wav_cd2.to_string_lossy().into_owned(),
                    duration_secs: 200.0,
                    format: "WAV".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    bitrate_kbps: 1411,
                    ..Default::default()
                },
            ],
            "王菲",
        )
        .unwrap();
    core.db
        .replace_album_tracks_v3(
            "alb-v4-dsd",
            &[LocalTrack {
                id: "tr-v4-dsf-1".to_string(),
                album_id: "alb-v4-dsd".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: dsf_hi.to_string_lossy().into_owned(),
                duration_secs: 540.0,
                format: "DSF".to_string(),
                sample_rate: 5_644_800,
                bit_depth: 1,
                channels: 2,
                bitrate_kbps: 11289,
                ..Default::default()
            }],
            "Miles Davis",
        )
        .unwrap();

    // 1. `library_list_albums_paged` returns enriched FLAT JSON fields (`discCount`, `edition`, `workKey`, `resTier`, `container`)
    let paged = core
        .dispatch_command(
            "library_list_albums_paged",
            &json!({ "sortMode": "added", "offset": 0, "limit": 20 }).to_string(),
        )
        .unwrap();
    assert_eq!(paged["total"], json!(2));
    let items = paged["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);

    let dsd_item = items.iter().find(|v| v["id"] == json!("alb-v4-dsd")).unwrap();
    assert!(dsd_item.get("album").is_none(), "EnrichedLocalAlbum must flatten LocalAlbum fields");
    assert_eq!(dsd_item["discCount"], json!(1));
    assert_eq!(dsd_item["edition"], json!("MoFi DSD128"));
    assert_eq!(dsd_item["workKey"], json!("miles_kob_v4"));
    assert_eq!(dsd_item["resTier"], json!("dsd128"));
    assert_eq!(dsd_item["container"], json!("dsf_dff"));

    let box_item = items.iter().find(|v| v["id"] == json!("alb-v4-box")).unwrap();
    assert!(box_item.get("album").is_none());
    assert_eq!(box_item["discCount"], json!(3));
    assert_eq!(box_item["edition"], json!("3CD Boxset"));
    assert_eq!(box_item["workKey"], json!("faye_afzz_v4"));
    assert_eq!(box_item["resTier"], json!("cd"));
    assert_eq!(box_item["container"], json!("wav_aiff"));

    // 2. `library_list_owned_digests` returns compact owned album digests ranked by specScore
    let digests_val = core
        .dispatch_command("library_list_owned_digests", "{}")
        .unwrap();
    let digests = digests_val.as_array().unwrap();
    assert_eq!(digests.len(), 2);
    let d_dsd = digests
        .iter()
        .find(|d| d["albumId"] == json!("alb-v4-dsd"))
        .unwrap();
    let d_box = digests
        .iter()
        .find(|d| d["albumId"] == json!("alb-v4-box"))
        .unwrap();
    assert_eq!(d_dsd["workKey"], json!("miles_kob_v4"));
    assert_eq!(d_dsd["resTier"], json!("dsd128"));
    assert_eq!(d_box["workKey"], json!("faye_afzz_v4"));
    assert_eq!(d_box["resTier"], json!("cd"));
    assert!(
        d_dsd["specScore"].as_i64().unwrap() > d_box["specScore"].as_i64().unwrap(),
        "DSD128 specScore must outrank CD 16/44.1 specScore"
    );

    // 3. `library_play_filtered` honors `resTier` & `container` matrix filtering
    let play_dsd = core
        .dispatch_command(
            "library_play_filtered",
            &json!({ "resTier": "dsd128", "container": "dsf_dff" }).to_string(),
        )
        .unwrap();
    assert_eq!(play_dsd["queueTotal"], json!(1));
    assert_eq!(play_dsd["currentTrack"]["id"], json!("tr-v4-dsf-1"));
    assert_eq!(play_dsd["isPlaying"], json!(true));

    let play_cd = core
        .dispatch_command(
            "library_play_filtered",
            &json!({ "resTier": "cd", "container": "wav_aiff" }).to_string(),
        )
        .unwrap();
    assert_eq!(play_cd["queueTotal"], json!(2));
    assert_eq!(play_cd["isPlaying"], json!(true));
    let q_ids = core.audio.queue_track_ids_snapshot();
    assert_eq!(q_ids.len(), 2);
    assert!(q_ids.contains(&"tr-v4-wav-1".to_string()));
    assert!(q_ids.contains(&"tr-v4-wav-2".to_string()));
    core.audio.stop();

    // 4. `updater` full 3-part SemVer "3.0.0" .. "17.0.0" formatting & CURRENT_APP_VERSION
    assert_eq!(CURRENT_APP_VERSION, "17.0.0");
    assert_eq!(format_display_version("3.0.0"), "3.0.0");
    assert_eq!(format_display_version("v3.0"), "3.0.0");
    assert_eq!(format_display_version("dap-v3.0.0"), "3.0.0");
    assert_eq!(format_display_version("4.0.0"), "4.0.0");
    assert_eq!(format_display_version("v4.0"), "4.0.0");
    assert_eq!(format_display_version("dap-v4.0.0"), "4.0.0");
    assert_eq!(format_display_version("5.0.0"), "5.0.0");
    assert_eq!(format_display_version("dap-v5.0.0"), "5.0.0");
    assert_eq!(format_display_version("6.0.0"), "6.0.0");
    assert_eq!(format_display_version("dap-v6.0.0"), "6.0.0");
    assert_eq!(format_display_version("7.0.0"), "7.0.0");
    assert_eq!(format_display_version("dap-v7.0.0"), "7.0.0");
    assert_eq!(format_display_version("7.1.0"), "7.1.0");
    assert_eq!(format_display_version("dap-v7.1.0"), "7.1.0");
    assert_eq!(format_display_version("7.1.1"), "7.1.1");
    assert_eq!(format_display_version("dap-v7.1.1"), "7.1.1");
    assert_eq!(parse_semver_tuple("dap-v3.0.0"), (3, 0, 0));
    assert_eq!(parse_semver_tuple("dap-v4.0.0"), (4, 0, 0));
    assert_eq!(parse_semver_tuple("dap-v5.0.0"), (5, 0, 0));
    assert_eq!(parse_semver_tuple("dap-v6.0.0"), (6, 0, 0));
    assert_eq!(parse_semver_tuple("dap-v7.0.0"), (7, 0, 0));
    assert_eq!(parse_semver_tuple("dap-v7.1.0"), (7, 1, 0));
    assert_eq!(parse_semver_tuple("dap-v7.1.1"), (7, 1, 1));
    assert!(parse_semver_tuple("dap-v7.1.1") > parse_semver_tuple("dap-v7.1.0"));
    assert!(parse_semver_tuple("dap-v7.1.0") > parse_semver_tuple("dap-v7.0.0"));
    assert!(parse_semver_tuple("dap-v7.0.0") > parse_semver_tuple("dap-v6.0.0"));
    assert!(parse_semver_tuple("dap-v6.0.0") > parse_semver_tuple("dap-v5.0.0"));
    assert!(parse_semver_tuple("dap-v5.0.0") > parse_semver_tuple("dap-v4.0.0"));
    assert!(parse_semver_tuple("dap-v4.0.0") > parse_semver_tuple("dap-v3.0.0"));
}

#[test]
fn v5_e2e_multidisc_concert_merge_smart_artist_lead_collab_and_zero_byte_cover() {
    use crate::audio::scanner::{write_audio_tags, AudioTagPatch};

    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_root = dir.path().join("CD分轨");

    // 1. Sibling multi-disc concert merging: `1314 容祖儿演唱会 CD1..CD3` under Pinyin artist folder
    //    with 0-byte corrupt `cover.jpg` in CD1 (MUST be rejected) and valid JPEG in CD2.
    let joey_root = music_root.join("R-容祖儿（Joey Yung）");
    for disc in 1..=3 {
        let disc_dir = joey_root.join(format!("1314 容祖儿演唱会 CD{disc}"));
        fs::create_dir_all(&disc_dir).unwrap();
        write_v3_pcm16_wav(&disc_dir.join(format!("01 Concert Part {disc}.wav")), 44_100, 4_410, 8_000);
        if disc == 1 {
            fs::write(disc_dir.join("cover.jpg"), &[]).unwrap();
        } else if disc == 2 {
            fs::write(disc_dir.join("cover.jpg"), make_v4_test_jpg(2048)).unwrap();
        }
    }

    // 2. Sibling multi-disc concert merging: `群星.2012 - CONCERT YY 黄伟文作品展演唱会 CD1..CD6`
    for disc in 1..=6 {
        let yy_dir = music_root.join(format!(
            "群星.2012 - CONCERT YY 黄伟文作品展演唱会 CD{disc}【Wyman】【WAV+CUE】"
        ));
        fs::create_dir_all(&yy_dir).unwrap();
        write_v3_pcm16_wav(&yy_dir.join(format!("01 YY Disc {disc}.wav")), 44_100, 4_410, 9_000);
    }

    // 3. Date-prefixed album under Pinyin artist folder: `R-容祖儿（Joey Yung）/1999.09 - 未知`
    //    Must resolve artist `"容祖儿"` (NEVER `"1999.09"`), plus 0-byte `cover.jpg` rejection.
    let unknown_1999_dir = joey_root.join("1999.09 - 未知");
    fs::create_dir_all(&unknown_1999_dir).unwrap();
    write_v3_pcm16_wav(&unknown_1999_dir.join("01 未知.wav"), 44_100, 4_410, 7_000);
    fs::write(unknown_1999_dir.join("cover.jpg"), &[]).unwrap();

    // 4. `>= 60%` lead artist resolution (`周杰伦` + duet `周杰伦&梁心颐` + T2S + feat -> `"周杰伦"`)
    let jay_dir = music_root.join("十一月的萧邦");
    fs::create_dir_all(&jay_dir).unwrap();
    let sample_frames: Vec<(i32, i32)> = (0..512).map(|i| (i * 1024, -i * 1024)).collect();
    let jay_track_specs = [
        ("01 夜曲.flac", "夜曲", "周杰伦"),
        ("02 珊瑚海.flac", "珊瑚海", "周杰伦&梁心颐"),
        ("03 发如雪.flac", "发如雪", "周杰倫 / 温岚"),
        ("04 飘移.flac", "飘移", "周杰伦 feat. 费玉清"),
        ("05 蓝色风暴.flac", "蓝色风暴", "客串歌手"),
    ];
    for (idx, (fname, title, artist)) in jay_track_specs.iter().enumerate() {
        let flac_p = jay_dir.join(fname);
        write_synthetic_flac_24bit(&flac_p, 44_100, &sample_frames);
        assert!(write_audio_tags(
            &flac_p,
            &AudioTagPatch {
                title: Some((*title).to_string()),
                artist: Some((*artist).to_string()),
                album: Some("十一月的萧邦".to_string()),
                track_no: Some((idx + 1) as u32),
                disc_no: Some(1),
            },
        )
        .unwrap());
    }

    // Verify 0-byte cover rejection directly via ArtworkService magic-byte guard too.
    assert!(crate::artwork::ArtworkService::validate_image_bytes(&[]).is_err());
    assert!(crate::artwork::ArtworkService::validate_image_bytes(b"<html>404</html>").is_err());

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    let scan = core
        .dispatch_command(
            "library_scan",
            &json!({ "roots": [&music_root] }).to_string(),
        )
        .unwrap();
    assert_eq!(scan["albumsCount"], json!(4), "CD1..CD3 and CD1..CD6 must merge into 4 total albums");
    assert_eq!(scan["tracksCount"], json!(3 + 6 + 1 + 5));

    let paged = core
        .dispatch_command(
            "library_list_albums_paged",
            &json!({ "offset": 0, "limit": 20 }).to_string(),
        )
        .unwrap();
    let items = paged["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);

    // Verify `1314 容祖儿演唱会 CD1..CD3`
    let alb_1314 = items
        .iter()
        .find(|a| a["title"] == json!("1314 容祖儿演唱会"))
        .expect("1314 容祖儿演唱会 CD1..CD3 must merge into 1 album");
    assert_eq!(alb_1314["artist"], json!("容祖儿"));
    assert_eq!(alb_1314["discCount"], json!(3));
    assert_eq!(alb_1314["trackCount"], json!(3));
    let expected_cd2_cover = joey_root
        .join("1314 容祖儿演唱会 CD2")
        .join("cover.jpg")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        alb_1314["coverPath"],
        json!(expected_cd2_cover),
        "0-byte CD1 cover.jpg must be rejected and valid CD2 JPEG cover selected"
    );
    let tracks_1314 = core
        .dispatch_command(
            "library_list_album_tracks",
            &json!({ "albumId": alb_1314["id"] }).to_string(),
        )
        .unwrap();
    let discs_1314: Vec<u64> = tracks_1314
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["discNo"].as_u64().unwrap())
        .collect();
    assert_eq!(discs_1314, vec![1, 2, 3]);

    // Verify `群星.2012 - CONCERT YY 黄伟文作品展演唱会 CD1..CD6`
    let alb_yy = items
        .iter()
        .find(|a| a["title"] == json!("CONCERT YY 黄伟文作品展演唱会"))
        .expect("CONCERT YY CD1..CD6 must merge into 1 album");
    assert_eq!(alb_yy["artist"], json!("群星"));
    assert_eq!(alb_yy["discCount"], json!(6));
    assert_eq!(alb_yy["trackCount"], json!(6));
    assert_eq!(alb_yy["releaseYear"], json!(2012));
    let tracks_yy = core
        .dispatch_command(
            "library_list_album_tracks",
            &json!({ "albumId": alb_yy["id"] }).to_string(),
        )
        .unwrap();
    let discs_yy: Vec<u64> = tracks_yy
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["discNo"].as_u64().unwrap())
        .collect();
    assert_eq!(discs_yy, vec![1, 2, 3, 4, 5, 6]);

    // Verify `R-容祖儿（Joey Yung）/1999.09 - 未知`
    let alb_1999 = items
        .iter()
        .find(|a| a["title"] == json!("未知"))
        .expect("1999.09 - 未知 must parse title '未知'");
    assert_eq!(alb_1999["artist"], json!("容祖儿"));
    assert_ne!(alb_1999["artist"], json!("1999.09"));
    assert_eq!(alb_1999["releaseYear"], json!(1999));
    assert!(
        alb_1999["coverPath"].is_null(),
        "0-byte cover.jpg must be rejected cleanly"
    );

    // Verify `>= 60%` lead artist resolution (`周杰伦` + duet `周杰伦&梁心颐` -> `"周杰伦"`)
    let alb_jay = items
        .iter()
        .find(|a| a["title"] == json!("十一月的萧邦"))
        .expect("十一月的萧邦 album must be indexed");
    assert_eq!(alb_jay["artist"], json!("周杰伦"));
    assert_eq!(alb_jay["albumArtist"], json!("周杰伦"));
    assert_eq!(alb_jay["trackCount"], json!(5));
}

#[test]
fn v5_e2e_bilingual_lrc_coalescing_and_cue_per_track_stem_scoring() {
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_root = dir.path().join("music");
    let album_dir = music_root.join("周杰伦 - 11月的蕭邦");
    fs::create_dir_all(&album_dir).unwrap();

    let img_wav = album_dir.join("CDImage.wav");
    write_v3_pcm16_wav(&img_wav, 44_100, 88_200, 10_000);

    let cue_path = album_dir.join("11月的蕭邦.cue");
    fs::write(
        &cue_path,
        concat!(
            "PERFORMER \"周杰伦\"\n",
            "TITLE \"11月的蕭邦\"\n",
            "FILE \"CDImage.wav\" WAVE\n",
            "  TRACK 01 AUDIO\n",
            "    TITLE \"夜曲\"\n",
            "    PERFORMER \"周杰伦\"\n",
            "    INDEX 01 00:00:00\n",
            "  TRACK 02 AUDIO\n",
            "    TITLE \"珊瑚海\"\n",
            "    PERFORMER \"周杰伦\"\n",
            "    INDEX 01 00:00:35\n",
            "  TRACK 03 AUDIO\n",
            "    TITLE \"发如雪\"\n",
            "    PERFORMER \"周杰伦\"\n",
            "    INDEX 01 00:01:10\n",
        ),
    )
    .unwrap();

    // Whole-disc `.lrc` MUST NOT contaminate multi-track CUE slices
    fs::write(
        album_dir.join("11月的蕭邦.lrc"),
        "[00:01.00]Whole Disc Should Not Contaminate\n",
    )
    .unwrap();
    // Per-track bilingual duplicate-timestamp `.lrc` for track 1 (`<stem>_01.lrc`)
    fs::write(
        album_dir.join("11月的蕭邦_01.lrc"),
        concat!(
            "[00:12.340]Original Lyric\n",
            "[00:12.340]中文翻译\n",
            "[00:12.344]Original Lyric\n",
            "[00:30.00][01:00.00]Chorus Original\n",
            "[00:30.00][01:00.00]副歌中文翻译\n",
        ),
    )
    .unwrap();
    // Per-track `.lrc` for track 2 (`<stem>_2.lrc`)
    fs::write(
        album_dir.join("11月的蕭邦_2.lrc"),
        "[00:05.00]Second Track Original\n[00:05.00]第二轨中文翻译\n",
    )
    .unwrap();
    // Track 3 intentionally has NO per-track `.lrc`

    let core = AppCore::new_in_memory(files_dir, cache_dir, Arc::new(CaptureSink::new())).unwrap();
    core.dispatch_command(
        "library_scan",
        &json!({ "roots": [&music_root] }).to_string(),
    )
    .unwrap();

    let albums = core.dispatch_command("library_list_albums", "{}").unwrap();
    assert_eq!(albums.as_array().unwrap().len(), 1);
    let album_id = albums[0]["id"].as_str().unwrap();
    let tracks = core
        .dispatch_command(
            "library_list_album_tracks",
            &json!({ "albumId": album_id }).to_string(),
        )
        .unwrap();
    let tracks_arr = tracks.as_array().unwrap();
    assert_eq!(tracks_arr.len(), 3);

    // Track 1: coalesces bilingual duplicate timestamps into `"Original\n中文翻译"`
    let m1 = core
        .dispatch_command(
            "forensic_media_assets",
            &json!({
                "trackId": tracks_arr[0]["id"],
                "filePath": tracks_arr[0]["filePath"]
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(m1["lyricSource"], json!("lrcFile"));
    let l1 = m1["syncedLyrics"].as_array().unwrap();
    assert_eq!(l1.len(), 3);
    assert_eq!(l1[0]["timeSecs"], json!(12.34));
    assert_eq!(l1[0]["text"], json!("Original Lyric\n中文翻译"));
    assert_eq!(l1[1]["timeSecs"], json!(30.0));
    assert_eq!(l1[1]["text"], json!("Chorus Original\n副歌中文翻译"));
    assert_eq!(l1[2]["timeSecs"], json!(60.0));
    assert_eq!(l1[2]["text"], json!("Chorus Original\n副歌中文翻译"));

    // Track 2: strictly matches `<stem>_2.lrc`, never Track 1 or whole-disc `.lrc`
    let m2 = core
        .dispatch_command(
            "forensic_media_assets",
            &json!({
                "trackId": tracks_arr[1]["id"],
                "filePath": tracks_arr[1]["filePath"]
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(m2["lyricSource"], json!("lrcFile"));
    let l2 = m2["syncedLyrics"].as_array().unwrap();
    assert_eq!(l2.len(), 1);
    assert_eq!(l2[0]["text"], json!("Second Track Original\n第二轨中文翻译"));

    // Track 3: no per-track `.lrc` -> MUST stay empty (zero cross-track contamination)
    let m3 = core
        .dispatch_command(
            "forensic_media_assets",
            &json!({
                "trackId": tracks_arr[2]["id"],
                "filePath": tracks_arr[2]["filePath"]
            })
            .to_string(),
        )
        .unwrap();
    assert!(m3["syncedLyrics"].as_array().unwrap().is_empty());
    assert!(m3["plainLyrics"].is_null());
}

#[test]
fn v5_e2e_mid_queue_corrupt_missing_auto_skip_and_sample_exact_flac_cue_seek() {
    use crate::models::LocalTrack;

    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_root = dir.path().join("music");
    fs::create_dir_all(&music_root).unwrap();

    // Part A: Corrupt & missing mid-queue tracks auto-skip cleanly across next & prev
    let good1_path = music_root.join("01_good.wav");
    let missing2_path = music_root.join("02_missing.wav");
    let corrupt3_path = music_root.join("03_corrupt.wav");
    let good4_path = music_root.join("04_good.wav");
    write_v3_pcm16_wav(&good1_path, 44_100, 22_050, 10_000);
    fs::write(&corrupt3_path, b"CORRUPTED_NON_AUDIO_GARBAGE_PAYLOAD").unwrap();
    write_v3_pcm16_wav(&good4_path, 44_100, 22_050, 14_000);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();

    let mk_track = |id: &str, title: &str, p: &Path| LocalTrack {
        id: id.to_string(),
        album_id: "alb-skip".to_string(),
        disc_no: 1,
        track_no: 1,
        title: title.to_string(),
        artist: "Tester".to_string(),
        file_path: p.to_string_lossy().into_owned(),
        duration_secs: 0.5,
        format: "WAV".to_string(),
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        bitrate_kbps: 1411,
        ..Default::default()
    };

    let q = vec![
        mk_track("q-good-1", "Good One", &good1_path),
        mk_track("q-missing-2", "Missing Two", &missing2_path),
        mk_track("q-corrupt-3", "Corrupt Three", &corrupt3_path),
        mk_track("q-good-4", "Good Four", &good4_path),
    ];
    let st0 = core.audio.play_queue(q.clone(), 0).unwrap();
    assert!(st0.is_playing);
    assert_eq!(st0.queue_index, 0);
    sink.clear();

    // `playback_next` from index 0 MUST skip missing2 + corrupt3 and land cleanly on good4 (index 3)
    let st_next = core.dispatch_command("playback_next", "{}").unwrap();
    assert_eq!(st_next["isPlaying"], json!(true));
    assert_eq!(st_next["queueIndex"], json!(3));
    assert_eq!(st_next["currentTrack"]["id"], json!("q-good-4"));
    let next_warnings = sink.payloads_for("playback:warning");
    assert_eq!(next_warnings.len(), 1);
    assert_eq!(next_warnings[0]["skippedCount"], json!(2));

    let mut pull_buf = [0u8; 4096];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut pulled = 0usize;
    while pulled == 0 && std::time::Instant::now() < deadline {
        pulled = core.audio.pull_audio_bytes(&mut pull_buf);
        if pulled == 0 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    assert!(pulled > 0, "auto-skipped valid track must stream PCM bytes");

    // `playback_prev` from index 3 MUST auto-skip backward over corrupt3 + missing2 back to good1 (index 0)
    sink.clear();
    let st_prev = core.dispatch_command("playback_prev", "{}").unwrap();
    assert_eq!(st_prev["isPlaying"], json!(true));
    assert_eq!(st_prev["queueIndex"], json!(0));
    assert_eq!(st_prev["currentTrack"]["id"], json!("q-good-1"));
    assert_eq!(sink.payloads_for("playback:warning").len(), 1);
    core.audio.stop();

    // All-bad queue halts cleanly without spinning
    assert!(core.audio.play_queue(vec![q[1].clone(), q[2].clone()], 0).is_err());
    assert!(!core.audio.is_playing_fast());
    assert!(!core.audio.active_stream_config().active);

    // Part B: Sample-exact FLAC CUE seek on real multi-block 24-bit 44.1 kHz stereo FLAC
    let cue_album_dir = music_root.join("FlacCueMaster");
    fs::create_dir_all(&cue_album_dir).unwrap();
    let flac_path = cue_album_dir.join("MasterDisc.flac");
    let cue_path = cue_album_dir.join("MasterDisc.cue");
    let sr = 44_100u32;
    let total_frames = 88_200usize; // 2.0s (344+ blocks of 256 samples)
    let flac_frames: Vec<(i32, i32)> = (0..total_frames)
        .map(|i| {
            let l = ((i as i32).wrapping_mul(37).wrapping_add(1_000)) & 0x3F_FFFF;
            let r = -l;
            (l, r)
        })
        .collect();
    write_synthetic_flac_24bit(&flac_path, sr, &flac_frames);

    // Track 2 @ 00:00:35 -> 35 * 588 = 20,580 (20580 % 256 == 100 -> strictly mid-FLAC-block!)
    // Track 3 @ 00:01:10 -> 85 * 588 = 49,980 (49980 % 256 == 60  -> strictly mid-FLAC-block!)
    fs::write(
        &cue_path,
        concat!(
            "PERFORMER \"Master Quartet\"\n",
            "TITLE \"FLAC CUE Precision\"\n",
            "FILE \"MasterDisc.flac\" WAVE\n",
            "  TRACK 01 AUDIO\n",
            "    TITLE \"Movement I\"\n",
            "    INDEX 01 00:00:00\n",
            "  TRACK 02 AUDIO\n",
            "    TITLE \"Movement II\"\n",
            "    INDEX 01 00:00:35\n",
            "  TRACK 03 AUDIO\n",
            "    TITLE \"Movement III\"\n",
            "    INDEX 01 00:01:10\n",
        ),
    )
    .unwrap();

    core.dispatch_command(
        "library_scan",
        &json!({ "roots": [&cue_album_dir] }).to_string(),
    )
    .unwrap();
    let albums = core.dispatch_command("library_list_albums", "{}").unwrap();
    let cue_alb_id = albums[0]["id"].as_str().unwrap().to_string();
    let cue_tracks = core
        .dispatch_command(
            "library_list_album_tracks",
            &json!({ "albumId": cue_alb_id }).to_string(),
        )
        .unwrap();
    let cue_tracks_arr = cue_tracks.as_array().unwrap();
    assert_eq!(cue_tracks_arr.len(), 3);

    let t2_start = cue_tracks_arr[1]["startSecs"].as_f64().unwrap();
    let t3_start = cue_tracks_arr[2]["startSecs"].as_f64().unwrap();
    assert!((t2_start - (20_580.0 / sr as f64)).abs() < 1e-6);
    assert!((t3_start - (49_980.0 / sr as f64)).abs() < 1e-6);

    // Verify AudioDecoder::seek_secs on real multi-block FLAC hits EXACT mid-block samples bit-for-bit
    let mut dec = AudioDecoder::open(&flac_path, &DecoderOpenOptions::default()).unwrap();
    assert_eq!(dec.spec().output_format, OutputSampleFormat::Pcm32Le);
    for &(expected_frame, target_secs) in &[
        (20_580usize, t2_start),
        (49_980usize, t3_start),
        (55_493usize, 55_493.0 / sr as f64),
    ] {
        let landed = dec.seek_secs(target_secs).unwrap();
        assert!(
            (landed - target_secs).abs() < (0.5 / sr as f64),
            "FLAC CUE seek drifted: landed={landed}, target={target_secs}"
        );
        let mut out = [0u8; 64]; // 8 stereo 32-bit frames
        assert_eq!(dec.pull_bytes(&mut out).unwrap(), 64);
        for k in 0..8usize {
            let (exp_l24, exp_r24) = flac_frames[expected_frame + k];
            let got_l = i32::from_le_bytes(out[k * 8..k * 8 + 4].try_into().unwrap());
            let got_r = i32::from_le_bytes(out[k * 8 + 4..k * 8 + 8].try_into().unwrap());
            assert_eq!(
                got_l,
                exp_l24 << 8,
                "FLAC CUE left channel mismatch at global frame {}",
                expected_frame + k
            );
            assert_eq!(
                got_r,
                exp_r24 << 8,
                "FLAC CUE right channel mismatch at global frame {}",
                expected_frame + k
            );
        }
    }

    // End-to-end AppCore playback + seek inside FLAC CUE Track 2 preserves 0.0 dB DSP-disabled path
    let pb_cue = core
        .dispatch_command(
            "playback_play_track",
            &json!({
                "trackId": cue_tracks_arr[1]["id"],
                "albumId": cue_alb_id
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(pb_cue["isPlaying"], json!(true));
    assert_eq!(pb_cue["signalPath"]["dspState"], json!("DISABLED"));

    let pb_seek = core
        .dispatch_command("playback_seek", &json!({ "positionSecs": 0.25 }).to_string())
        .unwrap();
    let landed_rel = pb_seek["positionSecs"].as_f64().unwrap();
    assert!(
        (landed_rel - 0.25).abs() < 0.02,
        "FLAC CUE playback_seek should land near 0.25s relative to Track 2, got {landed_rel}"
    );
    core.audio.stop();
}

#[test]
fn v5_e2e_lan_sync_diff_vs_upload_percent_colon_sanitization_and_size_matching() {
    use crate::ecosystem::lan_sync::{LanDiffResponse, LAN_PIN_HEADER, LAN_REL_HEADER};

    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_dir = dir.path().join("music");
    fs::create_dir_all(&music_dir).unwrap();

    let src_wav = dir.path().join("fixture.wav");
    write_v3_pcm16_wav(&src_wav, 44_100, 4_410, 11_000);
    let wav_bytes = fs::read(&src_wav).unwrap();

    let core = AppCore::new_in_memory(files_dir, cache_dir, Arc::new(CaptureSink::new())).unwrap();
    let mut settings: AppSettings =
        serde_json::from_value(core.dispatch_command("settings_get", "{}").unwrap()).unwrap();
    settings.default_download_dir = music_dir.to_string_lossy().into_owned();
    core.dispatch_command("settings_save", &serde_json::to_string(&settings).unwrap())
        .unwrap();

    let lan_start = core
        .dispatch_command(
            "lan_sync_start",
            &json!({ "targetDir": music_dir, "port": 0 }).to_string(),
        )
        .unwrap();
    assert_eq!(lan_start["running"], json!(true));
    let port = lan_start["listenPort"].as_u64().unwrap() as u16;
    let pin = lan_start["pairingPin"].as_str().unwrap().to_string();

    let rel_header_track = "Mahler: Symphony No. 5/01 100% Live?.wav";
    let rel_query_track = "Mahler: Symphony No. 5/02 50% Encore.wav";
    let expected_disk_1 = music_dir
        .join("Mahler_ Symphony No. 5")
        .join("01 100% Live_.wav");
    let expected_disk_2 = music_dir
        .join("Mahler_ Symphony No. 5")
        .join("02 50% Encore.wav");

    core.runtime.block_on(async {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Initial POST /api/diff with `%` & `:` filenames + zip-slip rejection
        let diff_before: LanDiffResponse = client
            .post(format!("http://127.0.0.1:{port}/api/diff"))
            .header(LAN_PIN_HEADER, &pin)
            .json(&json!({
                "albums": [],
                "files": [
                    { "rel": rel_header_track, "size": wav_bytes.len() },
                    { "rel": rel_query_track, "size": wav_bytes.len() },
                    { "rel": "../escape.wav", "size": 64 }
                ]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(diff_before.existing_count, 0);
        assert_eq!(
            diff_before.missing_files,
            vec![rel_header_track.to_string(), rel_query_track.to_string()]
        );
        assert_eq!(diff_before.invalid_files, vec!["../escape.wav".to_string()]);

        // 2. Upload Track 1 via X-HiRes-Rel header & Track 2 via ?rel= query param
        let up1 = client
            .put(format!("http://127.0.0.1:{port}/api/upload"))
            .header(LAN_PIN_HEADER, &pin)
            .header(
                LAN_REL_HEADER,
                urlencoding::encode(rel_header_track).into_owned(),
            )
            .body(wav_bytes.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(up1.status(), 200);

        let up2 = client
            .put(format!(
                "http://127.0.0.1:{port}/api/upload?rel={}",
                urlencoding::encode(rel_query_track)
            ))
            .header(LAN_PIN_HEADER, &pin)
            .body(wav_bytes.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(up2.status(), 200);

        assert!(expected_disk_1.is_file());
        assert!(expected_disk_2.is_file());

        // 3. Re-diff with EXACT file sizes -> 100% match across `/api/diff` vs `/api/upload`!
        let diff_exact: LanDiffResponse = client
            .post(format!("http://127.0.0.1:{port}/api/diff"))
            .header(LAN_PIN_HEADER, &pin)
            .json(&json!({
                "albums": [],
                "files": [
                    { "rel": rel_header_track, "size": wav_bytes.len() },
                    { "rel": rel_query_track, "size": wav_bytes.len() }
                ]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(diff_exact.existing_count, 2);
        assert!(diff_exact.missing_files.is_empty());

        // 4. Re-diff with mismatched file size -> re-queues ONLY the changed track
        let diff_mismatch: LanDiffResponse = client
            .post(format!("http://127.0.0.1:{port}/api/diff"))
            .header(LAN_PIN_HEADER, &pin)
            .json(&json!({
                "albums": [],
                "files": [
                    { "rel": rel_header_track, "size": wav_bytes.len() + 128 },
                    { "rel": rel_query_track, "size": wav_bytes.len() }
                ]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(diff_mismatch.existing_count, 1);
        assert_eq!(
            diff_mismatch.missing_files,
            vec![rel_header_track.to_string()]
        );
    });

    // Stopping LAN sync flushes debounced album auto-scan into SQLite
    let lan_stop = core.dispatch_command("lan_sync_stop", "{}").unwrap();
    assert_eq!(lan_stop["running"], json!(false));

    let albums = core.dispatch_command("library_list_albums", "{}").unwrap();
    assert_eq!(albums.as_array().unwrap().len(), 1);
    assert_eq!(albums[0]["trackCount"], json!(2));
}

#[test]
fn v5_e2e_backup_stats_history_btree_prefix_and_artwork_extract_embedded_filepath() {
    let dir = tempdir().unwrap();
    let backup_path = dir.path().join("v5_roundtrip.hiresbackup");

    // Device 1: seed colliding folder prefixes `CD1/Miles` vs `CD10/Miles`
    let music1 = dir.path().join("vol_a");
    let cd1_miles = music1.join("CD1").join("Miles");
    let cd10_miles = music1.join("CD10").join("Miles");
    fs::create_dir_all(&cd1_miles).unwrap();
    fs::create_dir_all(&cd10_miles).unwrap();

    let flac_frames: Vec<(i32, i32)> = (0..512).map(|i| (i * 512, -i * 512)).collect();
    let flac_cd1 = cd1_miles.join("01 So What.flac");
    let wav_cd10 = cd10_miles.join("01 Milestones.wav");
    write_synthetic_flac_24bit(&flac_cd1, 96_000, &flac_frames);
    write_v3_pcm16_wav(&wav_cd10, 44_100, 4_410, 9_000);

    // Embed valid PNG cover inside `flac_cd1`
    let mut png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    png_bytes.resize(3072, 0x42);
    assert!(crate::artwork::write_audio_cover(&flac_cd1, &png_bytes, "image/png").unwrap());

    let core1 = AppCore::new_in_memory(
        dir.path().join("files1"),
        dir.path().join("cache1"),
        Arc::new(CaptureSink::new()),
    )
    .unwrap();
    core1
        .dispatch_command("library_scan", &json!({ "roots": [&music1] }).to_string())
        .unwrap();

    // 1. B-tree prefix SQLite query isolates `CD1` from sibling prefix `CD10`
    let cd1_prefix = music1.join("CD1").to_string_lossy().into_owned();
    let cd1_tracks = core1
        .db
        .list_tracks_by_folder_prefix(&cd1_prefix, 50)
        .unwrap();
    assert_eq!(cd1_tracks.len(), 1);
    assert_eq!(
        Path::new(&cd1_tracks[0].file_path)
            .file_name()
            .and_then(|n| n.to_str()),
        Some("01 So What.flac")
    );
    let cd1_track_id = cd1_tracks[0].id.clone();
    let cd1_album_id = cd1_tracks[0].album_id.clone();

    // 2. `artwork_extract_embedded` `filePath` branch (without `albumId`) extracts embedded PNG & supports `audio-cover://`
    let emb_res = core1
        .dispatch_command(
            "artwork_extract_embedded",
            &json!({ "filePath": flac_cd1 }).to_string(),
        )
        .unwrap();
    let extracted_cover = emb_res["coverPath"]
        .as_str()
        .expect("artwork_extract_embedded filePath branch must return cached coverPath");
    let extracted_path = Path::new(extracted_cover);
    assert!(extracted_path.is_file());
    assert!(extracted_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("emb_") && n.ends_with(".png")));
    assert_eq!(fs::read(extracted_path).unwrap(), png_bytes);

    let audio_cover_uri = crate::audio::scanner::format_audio_cover_uri(&flac_cd1);
    let emb_uri_res = core1
        .dispatch_command(
            "artwork_extract_embedded",
            &json!({ "filePath": audio_cover_uri }).to_string(),
        )
        .unwrap();
    assert_eq!(emb_uri_res["coverPath"], json!(extracted_cover));

    let bare_res = core1
        .dispatch_command(
            "artwork_extract_embedded",
            &json!({ "filePath": wav_cd10 }).to_string(),
        )
        .unwrap();
    assert!(bare_res["coverPath"].is_null());

    // 3. `.hiresbackup` play-stats & play-history round-trip across separate storage roots + idempotency
    core1.db.record_album_play(&cd1_album_id).unwrap();
    core1.db.record_album_play(&cd1_album_id).unwrap();
    core1
        .db
        .record_track_play_event(
            &cd1_track_id,
            &flac_cd1.to_string_lossy(),
            None,
            "01 So What",
            "Miles",
            "Miles",
            96_000,
            24,
            "FLAC",
            320.0,
            false,
        )
        .unwrap();

    let exp = core1
        .dispatch_command(
            "backup_export",
            &json!({ "destPath": backup_path }).to_string(),
        )
        .unwrap();
    assert!(exp["bytesWritten"].as_u64().unwrap() > 0);

    // Device 2: same album stored under a different volume root (`vol_b/CD1/Miles`)
    let music2 = dir.path().join("vol_b");
    let cd1_miles_2 = music2.join("CD1").join("Miles");
    fs::create_dir_all(&cd1_miles_2).unwrap();
    let flac_cd1_2 = cd1_miles_2.join("01 So What.flac");
    fs::copy(&flac_cd1, &flac_cd1_2).unwrap();

    let core2 = AppCore::new_in_memory(
        dir.path().join("files2"),
        dir.path().join("cache2"),
        Arc::new(CaptureSink::new()),
    )
    .unwrap();
    core2
        .dispatch_command("library_scan", &json!({ "roots": [&music2] }).to_string())
        .unwrap();

    let imp = core2
        .dispatch_command(
            "backup_import",
            &json!({ "srcPath": backup_path }).to_string(),
        )
        .unwrap();
    assert_eq!(imp["settingsRestored"], json!(true));
    assert_eq!(imp["restoredPlayStats"], json!(2));
    assert_eq!(imp["restoredHistoryEntries"], json!(1));

    let stats_val = core2
        .dispatch_command("library_play_stats", "{}")
        .unwrap();
    let stats_arr = stats_val.as_array().unwrap();
    assert_eq!(stats_arr.len(), 1);
    assert_eq!(stats_arr[0]["playCount"], json!(2));

    let most_played = core2
        .dispatch_command(
            "library_list_most_played_tracks",
            &json!({ "offset": 0, "limit": 20 }).to_string(),
        )
        .unwrap();
    let mp_arr = most_played.as_array().unwrap();
    assert_eq!(mp_arr.len(), 1);
    assert_eq!(mp_arr[0]["playCount"], json!(1));
    assert_eq!(
        mp_arr[0]["filePath"],
        json!(flac_cd1_2.to_string_lossy().into_owned())
    );

    let history = core2
        .dispatch_command(
            "library_list_play_history",
            &json!({ "offset": 0, "limit": 20 }).to_string(),
        )
        .unwrap();
    let hist_arr = history.as_array().unwrap();
    assert_eq!(hist_arr.len(), 1);
    assert_eq!(
        hist_arr[0]["filePath"],
        json!(flac_cd1_2.to_string_lossy().into_owned())
    );

    // Re-importing the exact same backup must be idempotent
    let imp_again = core2
        .dispatch_command(
            "backup_import",
            &json!({ "srcPath": backup_path }).to_string(),
        )
        .unwrap();
    assert_eq!(imp_again["restoredPlayStats"], json!(0));
    assert_eq!(imp_again["restoredHistoryEntries"], json!(0));
}

// ============================================================================
// v6.0.0 Regression Suite: Forensic Master Purity, 60 FPS Live Meter & Full Dedup
// ============================================================================

struct V6XorShift64(u64);

impl V6XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn unit(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }
}

fn v6_synth_broadband_comb(
    sample_rate: u32,
    len: usize,
    f_lo: f64,
    f_hi: f64,
    spacing_hz: f64,
    seed: u64,
    amp_fn: impl Fn(f64) -> f64,
) -> Vec<f64> {
    let mut rng = V6XorShift64(seed);
    let sr = sample_rate as f64;
    let mut out = vec![0.0_f64; len];
    let mut f = f_lo;
    while f <= f_hi {
        let jitter = (rng.unit() - 0.5) * spacing_hz * 0.5;
        let phase = rng.unit() * std::f64::consts::TAU;
        let freq = f + jitter;
        let amp = amp_fn(freq);
        if amp > 0.0 {
            let w = std::f64::consts::TAU * freq / sr;
            for (n, slot) in out.iter_mut().enumerate() {
                *slot += amp * ((n as f64) * w + phase).sin();
            }
        }
        f += spacing_hz;
    }
    out
}

fn v6_cd_natural_rolloff_amp(freq: f64) -> f64 {
    let mut amp = 0.01;
    if freq > 4_000.0 {
        amp *= 10f64.powf(-8.0 / 20.0 * (freq / 4_000.0).log2());
    }
    amp
}

fn write_v6_pcm16_stereo_wav(path: &Path, sample_rate: u32, frames: &[(i16, i16)]) {
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let block_align: u16 = channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate * (block_align as u32);
    let data_bytes: u32 = (frames.len() as u32) * (block_align as u32);
    let riff_size: u32 = 36u32 + data_bytes;

    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &(l, r) in frames {
        out.extend_from_slice(&l.to_le_bytes());
        out.extend_from_slice(&r.to_le_bytes());
    }
    fs::write(path, out).unwrap();
}

#[test]
fn v6_forensic_purity_redbook_cd_tpdf_dither_and_24_96_acoustic_master_wav() {
    use crate::forensic::purity::inspect_track_purity;

    let dir = tempdir().unwrap();

    // 1. Genuine 16-bit/44.1kHz Red Book CD rip: multi-harmonic broadband signal with natural
    //    -8 dB/oct HF roll-off above 4 kHz + 16-bit +-1 LSB TPDF dither written to WAV.
    let cd_wav = dir.path().join("genuine_redbook_16_44k1.wav");
    let cd_signal = v6_synth_broadband_comb(
        44_100,
        20_480,
        40.0,
        21_500.0,
        31.0,
        0x9E37_79B9_7F4A_7C15,
        v6_cd_natural_rolloff_amp,
    );
    let mut dither_rng = V6XorShift64(0xD1B5_4A32_D192_ED03);
    let cd_frames: Vec<(i16, i16)> = cd_signal
        .iter()
        .map(|&v| {
            let tpdf_l = dither_rng.unit() + dither_rng.unit() - 1.0;
            let tpdf_r = dither_rng.unit() + dither_rng.unit() - 1.0;
            let ql = (v * 32_767.0 + tpdf_l).round().clamp(-32_768.0, 32_767.0) as i16;
            let qr = (v * 32_767.0 + tpdf_r).round().clamp(-32_768.0, 32_767.0) as i16;
            (ql, qr)
        })
        .collect();
    write_v6_pcm16_stereo_wav(&cd_wav, 44_100, &cd_frames);

    let cd_rep = inspect_track_purity(&cd_wav).unwrap();
    assert!(cd_rep.integrity_ok);
    assert_eq!(cd_rep.container_bit_depth, 16);
    assert_eq!(cd_rep.effective_bit_depth, 16);
    assert_eq!(
        cd_rep.purity_verdict, "standardLossless",
        "genuine 16/44.1 CD rip must never be misclassified as paddedContainer: {:?}",
        cd_rep
    );
    let cd_spec = cd_rep
        .ultrasonic_spectrum
        .as_ref()
        .expect("CD WAV must carry ultrasonic_spectrum");
    assert_eq!(
        cd_spec.verdict, "redBook44k",
        "genuine 16/44.1 CD rip with natural HF roll-off + TPDF dither must not be lossyTranscode: {:?}",
        cd_spec
    );

    // 2. Genuine 24-bit/96kHz acoustic studio master WAV: smooth natural ultrasonic roll-off
    //    above 20 kHz settling onto ~-100 dBFS/bin ultrasonic air / analog noise floor.
    let hires_wav = dir.path().join("genuine_acoustic_master_24_96k.wav");
    let air_amp = 5.5e-6; // ~ -100 dBFS/bin ultrasonic air floor
    let master_sig = v6_synth_broadband_comb(
        96_000,
        24_576,
        40.0,
        47_500.0,
        37.0,
        0x2545_F491_4F6C_DD1D,
        |freq| {
            let mut amp = v6_cd_natural_rolloff_amp(freq);
            if freq > 20_000.0 {
                amp *= 10f64.powf(-36.0 / 20.0 * (freq / 20_000.0).log2());
            }
            amp.max(air_amp)
        },
    );
    let mut hires_rng = V6XorShift64(0x517C_C1B7_2722_0A95);
    let hires_frames: Vec<(i32, i32)> = master_sig
        .iter()
        .map(|&v| {
            let d_l = hires_rng.unit() + hires_rng.unit() - 1.0;
            let d_r = hires_rng.unit() + hires_rng.unit() - 1.0;
            let ql = (v.clamp(-1.0, 1.0) * 8_388_607.0 + d_l)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            let qr = (v.clamp(-1.0, 1.0) * 8_388_607.0 + d_r)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            (ql, qr)
        })
        .collect();
    write_synthetic_wav_24bit(&hires_wav, 96_000, &hires_frames);

    let hires_rep = inspect_track_purity(&hires_wav).unwrap();
    assert!(hires_rep.integrity_ok);
    assert_eq!(hires_rep.container_bit_depth, 24);
    assert_eq!(hires_rep.effective_bit_depth, 24);
    assert_eq!(hires_rep.purity_verdict, "trueMaster");
    let hires_spec = hires_rep
        .ultrasonic_spectrum
        .as_ref()
        .expect("24/96 master WAV must carry ultrasonic_spectrum");
    assert_eq!(
        hires_spec.verdict, "nativeHiRes",
        "genuine 24/96 acoustic master with ultrasonic air must be nativeHiRes: {:?}",
        hires_spec
    );
}

#[test]
fn v6_forensic_purity_16khz_lossy_brickwall_and_22khz_cd_upsample_96k_wav() {
    use crate::forensic::purity::inspect_track_purity;

    let dir = tempdir().unwrap();

    // 1. Real 16 kHz hard brick-wall lossy transcode written to 16-bit/44.1kHz WAV -> lossyTranscode
    let lossy_wav = dir.path().join("fake_mp3_transcode_16k_brickwall.wav");
    let lossy_sig = v6_synth_broadband_comb(
        44_100,
        20_480,
        40.0,
        16_000.0,
        31.0,
        0xA076_1D64_78BD_642F,
        v6_cd_natural_rolloff_amp,
    );
    let mut rng = V6XorShift64(0xE703_7ED1_A0B4_28DB);
    let lossy_frames: Vec<(i16, i16)> = lossy_sig
        .iter()
        .map(|&v| {
            let d = rng.unit() + rng.unit() - 1.0;
            let q = (v * 32_767.0 + d).round().clamp(-32_768.0, 32_767.0) as i16;
            (q, q)
        })
        .collect();
    write_v6_pcm16_stereo_wav(&lossy_wav, 44_100, &lossy_frames);

    let lossy_rep = inspect_track_purity(&lossy_wav).unwrap();
    let lossy_spec = lossy_rep
        .ultrasonic_spectrum
        .as_ref()
        .expect("lossy transcode WAV must attach ultrasonic_spectrum");
    assert_eq!(
        lossy_spec.verdict, "lossyTranscode",
        "16 kHz hard brick-wall WAV must be flagged lossyTranscode: {:?}",
        lossy_spec
    );
    let cut_hz = lossy_spec.cutoff_freq_hz.expect("cutoff_freq_hz present");
    assert!(
        (15_000..=16_800).contains(&cut_hz),
        "expected ~16 kHz cutoff, got {cut_hz}"
    );

    // 2. Real 22.05 kHz CD-to-96k upsample written to 24-bit/96kHz WAV -> suspectedUpsample
    let upsample_wav = dir.path().join("cd_upsampled_to_24_96k.wav");
    let upsample_sig = v6_synth_broadband_comb(
        96_000,
        24_576,
        40.0,
        21_500.0,
        37.0,
        0x8EBC_6AF0_9C88_C6E3,
        v6_cd_natural_rolloff_amp,
    );
    let upsample_frames: Vec<(i32, i32)> = upsample_sig
        .iter()
        .map(|&v| {
            // Add LSB dither in 24-bit container (as Sox/dBpoweramp upsamplers do), leaving >22.05 kHz dead
            let q = (v.clamp(-1.0, 1.0) * 8_388_607.0)
                .round()
                .clamp(-8_388_608.0, 8_388_607.0) as i32;
            (q | 1, q | 1)
        })
        .collect();
    write_synthetic_wav_24bit(&upsample_wav, 96_000, &upsample_frames);

    let up_rep = inspect_track_purity(&upsample_wav).unwrap();
    let up_spec = up_rep
        .ultrasonic_spectrum
        .as_ref()
        .expect("upsampled 96k WAV must attach ultrasonic_spectrum");
    assert_eq!(
        up_spec.verdict, "suspectedUpsample",
        "22.05 kHz CD-to-96k upsample WAV must be flagged suspectedUpsample: {:?}",
        up_spec
    );
}

#[test]
fn v6_live_meter_60fps_packed_u64_full_scale_zero_atten_and_dsd_pcm_6db_ceiling() {
    use crate::audio::{
        compute_audible_meter_dbfs_readonly, pack_live_meter_u64, unpack_live_meter_u64,
        LIVE_METER_ACTIVE_BIT, LIVE_METER_FLOOR_ATTEN,
    };

    // 1. Full-scale 16-bit & 32-bit PCM peak -> 0.00 dBFS (attenuation == 0) with zero byte mutation
    let mut pcm16_fs = Vec::with_capacity(1024 * 4);
    for i in 0..1024usize {
        let l: i16 = if i % 2 == 0 { i16::MAX } else { i16::MIN };
        let r: i16 = if i % 4 < 2 { i16::MAX } else { i16::MIN };
        pcm16_fs.extend_from_slice(&l.to_le_bytes());
        pcm16_fs.extend_from_slice(&r.to_le_bytes());
    }
    let snapshot = pcm16_fs.clone();
    let (pl16, pr16, rl16, rr16) = compute_audible_meter_dbfs_readonly(
        &pcm16_fs,
        OutputSampleFormat::Pcm16Le,
        2,
        false,
    );
    assert_eq!(pcm16_fs, snapshot, "60 FPS meter must be strictly read-only");
    assert_eq!(pl16, 0.0);
    assert_eq!(pr16, 0.0);

    let packed_fs = pack_live_meter_u64(true, pl16, pr16, rl16, rr16);
    assert_ne!(packed_fs & LIVE_METER_ACTIVE_BIT, 0);
    assert_eq!(packed_fs & 0xFFFF, 0, "full-scale peak L atten must be 0");
    assert_eq!((packed_fs >> 16) & 0xFFFF, 0, "full-scale peak R atten must be 0");
    let (act, upl, upr, url, urr) = unpack_live_meter_u64(packed_fs);
    assert!(act);
    assert_eq!(upl, 0.0);
    assert_eq!(upr, 0.0);
    assert!(url >= -0.02 && urr >= -0.02);

    // 2. DSD-to-PCM +3.00 dB SACD Scarlet Book headroom calibration:
    //    Half-scale sine (1_073_741_824 in 32-bit PCM = -6.02 dBFS = 0 dB SACD nominal) reads ~602 atten in normal PCM,
    //    and leaves ~3.02 dB Scarlet Book dynamic peak headroom (~302 atten) when `is_dsd_pcm == true`
    //    so normal SACD passages never slam 0.0 dBFS full scale, while +3.10 dB SACD ceiling reaches 0.00 dBFS.
    let frames = 4800usize; // > 4096 exercises strided RMS while peak scans 100% of frames
    let mut pcm32_sacd = Vec::with_capacity(frames * 8);
    for i in 0..frames {
        let s = (1_073_741_824.0 * (2.0 * PI * (i as f64) / 48.0).sin()).round() as i32;
        pcm32_sacd.extend_from_slice(&s.to_le_bytes());
        pcm32_sacd.extend_from_slice(&s.to_le_bytes());
    }

    let (raw_pl, raw_pr, _, _) = compute_audible_meter_dbfs_readonly(
        &pcm32_sacd,
        OutputSampleFormat::Pcm32Le,
        2,
        false,
    );
    let raw_packed = pack_live_meter_u64(true, raw_pl, raw_pr, -9.03, -9.03);
    assert!(
        (601..=603).contains(&(raw_packed & 0xFFFF)),
        "uncalibrated -6.02 dBFS peak atten expected ~602, got {}",
        raw_packed & 0xFFFF
    );

    let (dsd_pl, dsd_pr, dsd_rl, dsd_rr) = compute_audible_meter_dbfs_readonly(
        &pcm32_sacd,
        OutputSampleFormat::Pcm32Le,
        2,
        true,
    );
    let dsd_packed = pack_live_meter_u64(true, dsd_pl, dsd_pr, dsd_rl, dsd_rr);
    assert!(
        (300..=305).contains(&(dsd_packed & 0xFFFF))
            && (300..=305).contains(&((dsd_packed >> 16) & 0xFFFF)),
        "DSD-PCM +3.00 dB Scarlet Book headroom must place 0 dB SACD at ~-3.02 dBFS (~302 atten), got L={} R={}",
        dsd_packed & 0xFFFF,
        (dsd_packed >> 16) & 0xFFFF
    );
    assert!(
        (595..=610).contains(&((dsd_packed >> 32) & 0xFFFF)),
        "DSD-PCM calibrated sine RMS expected ~ -6.03 dBFS (~603 atten), got {}",
        (dsd_packed >> 32) & 0xFFFF
    );

    // Silence stays at -96.00 dBFS floor even when `is_dsd_pcm == true` (never lifted to -89.98 dBFS).
    let silence = vec![0u8; 2048];
    let (sil_pl, sil_pr, sil_rl, sil_rr) =
        compute_audible_meter_dbfs_readonly(&silence, OutputSampleFormat::Pcm32Le, 2, true);
    let sil_packed = pack_live_meter_u64(false, sil_pl, sil_pr, sil_rl, sil_rr);
    assert_eq!(sil_packed & LIVE_METER_ACTIVE_BIT, 0);
    assert_eq!(sil_packed & 0xFFFF, LIVE_METER_FLOOR_ATTEN);
    assert_eq!((sil_packed >> 16) & 0xFFFF, LIVE_METER_FLOOR_ATTEN);
    assert_eq!((sil_packed >> 32) & 0xFFFF, LIVE_METER_FLOOR_ATTEN);
    assert_eq!((sil_packed >> 48) & 0x7FFF, LIVE_METER_FLOOR_ATTEN);
}

#[test]
fn v6_e2e_full_dedup_prefer_original_jaccard_album_cancel_and_selective_cleanup() {
    use crate::audio::scanner::{write_audio_tags, AudioTagPatch};

    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_root = dir.path().join("music");

    // 1. Studio 16/44.1 album ("周杰伦 - 叶惠美") + Instrumental track + unchecked duplicate ("七里香" 16/44.1)
    let studio_dir = music_root.join("周杰伦 - 叶惠美");
    fs::create_dir_all(&studio_dir).unwrap();
    let studio_qingtian = studio_dir.join("01 晴天.wav");
    let inst_qingtian = studio_dir.join("02 晴天 (Instrumental).wav");
    let unchecked_qilixiang_16 = studio_dir.join("03 七里香.wav");
    write_v3_pcm16_wav(&studio_qingtian, 44_100, 22_050, 11_000);
    write_v3_pcm16_wav(&inst_qingtian, 44_100, 22_050, 9_500);
    write_v3_pcm16_wav(&unchecked_qilixiang_16, 44_100, 22_050, 12_000);

    // 2. Live 24/48 album ("周杰伦 - 2004 无与伦比演唱会") with higher spec 24/48 "晴天 (Live)"
    let live_dir = music_root.join("周杰伦 - 2004 无与伦比演唱会");
    fs::create_dir_all(&live_dir).unwrap();
    let live_qingtian_24 = live_dir.join("01 晴天 (Live).flac");
    let live_frames_24: Vec<(i32, i32)> = (0..24_000)
        .map(|i| {
            let v = ((i as i32).wrapping_mul(97) & 0x1F_FFFF) - 0x10_0000;
            (v, -v)
        })
        .collect();
    write_synthetic_flac_24bit(&live_qingtian_24, 48_000, &live_frames_24);
    write_audio_tags(
        &live_qingtian_24,
        &AudioTagPatch {
            title: Some("晴天 (Live)".to_string()),
            artist: Some("周杰伦".to_string()),
            album: Some("2004 无与伦比演唱会".to_string()),
            track_no: Some(1),
            disc_no: Some(1),
        },
    )
    .unwrap();

    // 3. Hi-Res 24/96 studio single ("周杰伦 - 七里香 Master") pairing with unchecked 16/44.1 "七里香"
    let hires_single_dir = music_root.join("周杰伦 - 七里香 Master");
    fs::create_dir_all(&hires_single_dir).unwrap();
    let hires_qilixiang_24 = hires_single_dir.join("01 七里香.flac");
    let hires_frames_96: Vec<(i32, i32)> = (0..48_000)
        .map(|i| {
            let v = ((i as i32).wrapping_mul(131) & 0x3F_FFFF) - 0x20_0000;
            (v, v)
        })
        .collect();
    write_synthetic_flac_24bit(&hires_qilixiang_24, 96_000, &hires_frames_96);
    write_audio_tags(
        &hires_qilixiang_24,
        &AudioTagPatch {
            title: Some("七里香".to_string()),
            artist: Some("周杰伦".to_string()),
            album: Some("七里香 Master".to_string()),
            track_no: Some(1),
            disc_no: Some(1),
        },
    )
    .unwrap();

    // 4. Tracklist-Jaccard smart album match: two Miles Davis albums with distinct album titles
    //    ("Kind of Blue" 16/44.1 vs "Columbia Jazz Masterpiece" 24/96) sharing 4/4 track titles (Jaccard = 1.0)
    let miles_cd_dir = music_root.join("Miles Davis - Kind of Blue");
    let miles_hr_dir = music_root.join("Miles Davis - Columbia Jazz Masterpiece");
    fs::create_dir_all(&miles_cd_dir).unwrap();
    fs::create_dir_all(&miles_hr_dir).unwrap();
    for (idx, title) in ["So What", "Freddie Freeloader", "Blue in Green", "All Blues"]
        .iter()
        .enumerate()
    {
        let cd_p = miles_cd_dir.join(format!("0{} {}.wav", idx + 1, title));
        write_v3_pcm16_wav(&cd_p, 44_100, 8_820, 6_000 + (idx as i16) * 1_100);

        let hr_p = miles_hr_dir.join(format!("0{} {}.flac", idx + 1, title));
        let hr_f: Vec<(i32, i32)> = (0..19_200)
            .map(|n| {
                let s = ((n + idx * 71) as i32 * 257) & 0x2F_FFFF;
                (s, -s)
            })
            .collect();
        write_synthetic_flac_24bit(&hr_p, 96_000, &hr_f);
        write_audio_tags(
            &hr_p,
            &AudioTagPatch {
                title: Some((*title).to_string()),
                artist: Some("Miles Davis".to_string()),
                album: Some("Columbia Jazz Masterpiece".to_string()),
                track_no: Some((idx + 1) as u32),
                disc_no: Some(1),
            },
        )
        .unwrap();
    }

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();
    let scan_res = core
        .dispatch_command("library_scan", &json!({ "roots": [&music_root] }).to_string())
        .unwrap();
    assert_eq!(scan_res["tracksCount"], json!(13));
    assert_eq!(scan_res["albumsCount"], json!(5));

    // Verify `library_cancel_dedup_scan` sets cancel token cleanly
    let cancel_res = core
        .dispatch_command("library_cancel_dedup_scan", "{}")
        .unwrap();
    assert_eq!(cancel_res, json!(true));
    assert!(core.dedup_cancel.is_cancelled());

    // Dispatch `library_scan_full_dedup` with preferOriginalDropLive=true & includeSimilar=true
    sink.clear();
    let report = core
        .dispatch_command(
            "library_scan_full_dedup",
            &json!({
                "includeSimilar": true,
                "preferOriginalDropLive": true,
                "includeStandaloneLive": false
            })
            .to_string(),
        )
        .unwrap();
    assert!(!core.dedup_cancel.is_cancelled());
    assert_eq!(report["scannedTracks"], json!(13));
    assert_eq!(report["scannedAlbums"], json!(5));
    assert!(
        !sink.payloads_for("library:dedup-progress").is_empty(),
        "must emit library:dedup-progress events"
    );

    let track_groups = report["trackGroups"].as_array().unwrap();

    // A) `preferOriginalDropLive=true` keeps 16/44.1 Studio "晴天" over 24/48 Live "晴天 (Live)"
    let qingtian_grp = track_groups
        .iter()
        .find(|g| g["matchKind"] == json!("live_variant"))
        .expect("must cluster 16/44.1 Studio + 24/48 Live into live_variant group");
    let qt_members = qingtian_grp["members"].as_array().unwrap();
    assert_eq!(qt_members.len(), 2);
    assert_eq!(qt_members[0]["recommendedKeep"], json!(true));
    assert_eq!(qt_members[0]["isLive"], json!(false));
    assert_eq!(qt_members[0]["track"]["bitDepth"], json!(16));
    assert_eq!(qt_members[0]["track"]["sampleRate"], json!(44_100));
    assert_eq!(qt_members[1]["recommendedKeep"], json!(false));
    assert_eq!(qt_members[1]["isLive"], json!(true));
    assert_eq!(qt_members[1]["track"]["bitDepth"], json!(24));
    assert_eq!(qt_members[1]["track"]["sampleRate"], json!(48_000));

    let studio_qt_id = qt_members[0]["track"]["id"].as_str().unwrap().to_string();
    let live_qt_id = qt_members[1]["track"]["id"].as_str().unwrap().to_string();

    // B) Instrumental "晴天 (Instrumental)" is strictly isolated from Studio & Live
    let inst_leaked = track_groups.iter().any(|g| {
        g["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| {
                m["track"]["title"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Instrumental")
            })
    });
    assert!(
        !inst_leaked,
        "Instrumental track must never merge with Studio or Live tracks"
    );

    // C) "七里香" 24/96 vs 16/44.1 forms an upgrade group (user will leave 16/44.1 UNCHECKED)
    let qlx_grp = track_groups
        .iter()
        .find(|g| {
            g["members"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["track"]["title"].as_str().unwrap_or("").contains("七里香"))
        })
        .expect("must find 七里香 upgrade group");
    let qlx_members = qlx_grp["members"].as_array().unwrap();
    assert_eq!(qlx_members.len(), 2);
    assert_eq!(qlx_members[0]["track"]["sampleRate"], json!(96_000));
    assert_eq!(qlx_members[0]["recommendedKeep"], json!(true));
    assert_eq!(qlx_members[1]["track"]["sampleRate"], json!(44_100));
    assert_eq!(qlx_members[1]["recommendedKeep"], json!(false));
    let unchecked_qlx_id = qlx_members[1]["track"]["id"].as_str().unwrap().to_string();

    // D) Tracklist-Jaccard smart album match clusters "Kind of Blue" (16/44.1) with
    //    "Columbia Jazz Masterpiece" (24/96) and recommends keeping 24/96
    let album_groups = report["albumGroups"].as_array().unwrap();
    let miles_alb_grp = album_groups
        .iter()
        .find(|g| g["artist"] == json!("Miles Davis"))
        .expect("Tracklist-Jaccard must cluster Miles Davis editions despite distinct album titles");
    assert_eq!(miles_alb_grp["matchKind"], json!("similar"));
    let editions = miles_alb_grp["editions"].as_array().unwrap();
    assert_eq!(editions.len(), 2);
    assert_eq!(editions[0]["recommendedKeep"], json!(true));
    assert_eq!(editions[0]["album"]["title"], json!("Columbia Jazz Masterpiece"));
    assert_eq!(editions[1]["recommendedKeep"], json!(false));
    assert_eq!(editions[1]["album"]["title"], json!("Kind of Blue"));

    // E) Favorite & playlist migration + selective cleanup (ONLY checked `live_qt_id` deleted;
    //    unchecked `unchecked_qlx_id`, `studio_qt_id`, and `inst_qingtian` untouched on disk & DB)
    core.dispatch_command(
        "library_toggle_track_favorite",
        &json!({ "trackId": live_qt_id }).to_string(),
    )
    .unwrap();
    let pl = core
        .dispatch_command(
            "playlist_create",
            &json!({
                "name": "v6 Dedup Safe Migration",
                "trackIds": [live_qt_id, unchecked_qlx_id]
            })
            .to_string(),
        )
        .unwrap();
    let playlist_id = pl["id"].as_str().unwrap().to_string();

    let cleanup = core
        .dispatch_command(
            "library_execute_dedup_cleanup",
            &json!({
                "targetKind": "tracks",
                "items": [{ "deleteId": live_qt_id, "keepId": studio_qt_id }],
                "deleteFiles": true
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(cleanup["deletedTracks"], json!(1));
    assert_eq!(cleanup["filesDeleted"], json!(1));
    assert_eq!(cleanup["migratedFavorites"], json!(1));
    assert_eq!(cleanup["migratedPlaylistEntries"], json!(1));
    assert_eq!(cleanup["deletedTrackIds"], json!([live_qt_id]));

    // Checked item removed from disk & DB
    assert!(!live_qingtian_24.exists(), "checked duplicate file must be deleted from disk");
    assert!(core.db.get_local_track(&live_qt_id).unwrap().is_none());

    // Kept item inherited favorite + playlist entry and remains intact
    let kept_studio = core
        .db
        .get_local_track(&studio_qt_id)
        .unwrap()
        .expect("kept studio track must remain in DB");
    assert!(kept_studio.is_favorite, "favorite must migrate to keepId");
    assert!(studio_qingtian.is_file());

    let pl_tracks = core
        .dispatch_command(
            "playlist_tracks",
            &json!({ "playlistId": playlist_id }).to_string(),
        )
        .unwrap();
    let pl_ids: Vec<&str> = pl_tracks
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert!(pl_ids.contains(&studio_qt_id.as_str()), "playlist entry must migrate to keepId");
    assert!(pl_ids.contains(&unchecked_qlx_id.as_str()), "unchecked track must stay in playlist");

    // Unchecked duplicate & Instrumental remain 100% untouched on disk and in SQLite DB
    assert!(
        unchecked_qilixiang_16.is_file(),
        "unchecked user-kept duplicate file must remain untouched on disk"
    );
    assert!(
        core.db.get_local_track(&unchecked_qlx_id).unwrap().is_some(),
        "unchecked user-kept duplicate must remain untouched in DB"
    );
    assert!(inst_qingtian.is_file(), "instrumental file must remain untouched on disk");
}

#[test]
fn v6_0_1_singles_split_per_track_cover_isolation_and_dsd_meter_headroom() {
    use crate::artwork::score_cover_candidate;
    use crate::audio::scanner::{
        decode_audio_cover_uri, format_audio_cover_uri, write_audio_cover, write_audio_tags,
        AudioTagPatch, LibraryService,
    };
    use crate::audio::{
        compute_audible_meter_dbfs_readonly, dop_marker_for_frame, OutputSampleFormat,
    };

    let dir = tempdir().unwrap();
    let covers_dir = dir.path().join("covers");
    let db = crate::Database::new_in_memory().unwrap();
    let lib = LibraryService::with_covers_dir(db.clone(), covers_dir);

    let mut jpg_a = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    jpg_a.resize(6200, 0x31);
    let mut jpg_b = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    jpg_b.resize(8400, 0x72);

    // 1. Singles directory (`单曲`) containing:
    //    - Song A (`a.flac`): untagged album (single), own embedded cover `jpg_a`
    //    - Song B (`01 - 歌曲B.flac`): tagged `ALBUM = "B的专辑"`, embedded `jpg_b` + sidecar `01 - 歌曲B.jpg`
    //    - Song C (`歌手C - 歌曲C.wav`): untagged WAV single with NO cover
    let singles_dir = dir.path().join("单曲");
    fs::create_dir_all(&singles_dir).unwrap();
    let song_a = singles_dir.join("歌曲A.wav");
    let song_b = singles_dir.join("01 - 歌曲B.wav");
    let song_b_sidecar = singles_dir.join("01 - 歌曲B.jpg");
    let song_c = singles_dir.join("歌手C - 歌曲C.wav");

    write_synthetic_wav_16bit_44k1(&song_a, 8_820);
    write_synthetic_wav_16bit_44k1(&song_b, 8_820);
    write_synthetic_wav_16bit_44k1(&song_c, 8_820);
    fs::write(&song_b_sidecar, &jpg_b).unwrap();

    write_audio_tags(
        &song_a,
        &AudioTagPatch {
            title: Some("歌曲A".to_string()),
            artist: Some("歌手A".to_string()),
            album: None,
            track_no: None,
            disc_no: None,
        },
    )
    .unwrap();
    assert!(write_audio_cover(&song_a, &jpg_a, "image/jpeg").unwrap());

    write_audio_tags(
        &song_b,
        &AudioTagPatch {
            title: Some("歌曲B".to_string()),
            artist: Some("歌手B".to_string()),
            album: Some("B的专辑".to_string()),
            track_no: Some(1),
            disc_no: Some(1),
        },
    )
    .unwrap();
    assert!(write_audio_cover(&song_b, &jpg_b, "image/jpeg").unwrap());

    let split_albums = lib.scan_album_folder(&singles_dir).unwrap();
    assert_eq!(
        split_albums.len(),
        3,
        "singles folder must split into 3 isolated albums/singles instead of collapsing into Album B"
    );

    let all_tracks = db.list_all_local_tracks(None, None).unwrap();
    let tr_a = all_tracks.iter().find(|t| t.title == "歌曲A").unwrap();
    let tr_b = all_tracks.iter().find(|t| t.title == "歌曲B").unwrap();
    let tr_c = all_tracks.iter().find(|t| t.title == "歌曲C").unwrap();

    assert_ne!(tr_a.album_id, tr_b.album_id);
    assert_ne!(tr_c.album_id, tr_b.album_id);
    assert_eq!(
        tr_a.cover_path.as_deref(),
        Some(format_audio_cover_uri(&song_a).as_str()),
        "Song A must use its OWN embedded cover, never Song B's sidecar or embedded cover"
    );
    assert_eq!(
        decode_audio_cover_uri(tr_a.cover_path.as_deref().unwrap()).as_deref(),
        Some(song_a.to_string_lossy().as_ref())
    );
    assert_eq!(
        tr_b.cover_path.as_deref(),
        Some(song_b_sidecar.to_string_lossy().as_ref()),
        "Song B must match its own stem sidecar"
    );
    assert_eq!(tr_c.artist, "歌手C");
    assert_eq!(
        tr_c.cover_path, None,
        "coverless Single C must NOT inherit Song B's sidecar or embedded cover"
    );

    // 2. Cohesive OST folder where Track 1 and Track 2 share `ALBUM = "原声带"` but carry DIFFERENT embedded covers:
    //    Track 2 must keep its own `audio-cover://<track2>`, never overwritten by Track 1's cover!
    let ost_dir = dir.path().join("电影原声带");
    fs::create_dir_all(&ost_dir).unwrap();
    let ost_1 = ost_dir.join("01 Theme.wav");
    let ost_2 = ost_dir.join("02 Ending.wav");
    write_synthetic_wav_16bit_44k1(&ost_1, 8_820);
    write_synthetic_wav_16bit_44k1(&ost_2, 8_820);
    for (p, title, cov) in [(&ost_1, "Theme", &jpg_a), (&ost_2, "Ending", &jpg_b)] {
        write_audio_tags(
            p,
            &AudioTagPatch {
                title: Some(title.to_string()),
                artist: Some("Composer".to_string()),
                album: Some("电影原声带".to_string()),
                track_no: None,
                disc_no: None,
            },
        )
        .unwrap();
        assert!(write_audio_cover(p, cov, "image/jpeg").unwrap());
    }
    let ost_albums = lib.scan_album_folder(&ost_dir).unwrap();
    assert_eq!(ost_albums.len(), 1);
    let ost_tracks = lib.get_album_tracks(&ost_albums[0].id).unwrap();
    assert_eq!(ost_tracks.len(), 2);
    assert_eq!(
        ost_tracks[0].cover_path.as_deref(),
        Some(format_audio_cover_uri(&ost_1).as_str())
    );
    assert_eq!(
        ost_tracks[1].cover_path.as_deref(),
        Some(format_audio_cover_uri(&ost_2).as_str()),
        "Track 2 with its own embedded cover must NOT be overwritten by Track 1's embedded cover"
    );

    // 3. Cross-artist online cover score rejection: Artist A's "十年" must NOT high-score Eason Chan's "十年"
    let cross_artist_score =
        score_cover_candidate("歌手A", "十年", "陈奕迅", "十年", 1200, "itunes");
    assert!(
        cross_artist_score < 0.45,
        "different artist cover must be penalized below auto-fetch threshold, got {cross_artist_score}"
    );
    let single_cjk_overlap =
        score_cover_candidate("周杰伦", "夜曲", "周杰伦", "夜的第七章", 1200, "itunes");
    assert!(
        single_cjk_overlap < 0.72,
        "single-character CJK overlap must not pass 0.72 auto-fetch threshold, got {single_cjk_overlap}"
    );

    // 4. DoP ultrasonic noise-shaping burst immunity over 256-byte integration window
    //    (alternating +100% / -100% 16-byte ultrasonic burst cancels to silence instead of slamming 0 dBFS!)
    let mut dop_hf_burst = Vec::new();
    for i in 0..128u64 {
        let marker = dop_marker_for_frame(i);
        let b = if (i / 8) % 2 == 0 { 0xFF } else { 0x00 };
        dop_hf_burst.extend_from_slice(&[0x00, b, b, marker]);
        dop_hf_burst.extend_from_slice(&[0x00, 0x69, 0x69, marker]);
    }
    let (hf_pl, hf_pr, _, _) = compute_audible_meter_dbfs_readonly(
        &dop_hf_burst,
        OutputSampleFormat::Dop32Le,
        2,
        false,
    );
    assert_eq!(
        (hf_pl, hf_pr),
        (-96.0, -96.0),
        "zero-mean ultrasonic DSD bursts must integrate to silence rather than maxing out 0 dBFS"
    );
}

// ============================================================================
// v7.0.0 Dual-Stack Regression & Static Redline Verification Suite
// ============================================================================

#[test]
fn v7_uac1_uac2_packing_60min_isopacer_antipop_drain_and_usb_detach_pause() {
    use crate::models::HardwareAudioCapabilities;
    use crate::uac2_usb::{
        is_fatal_usb_disconnect_errno, repack_pcm_subslots, IsoPacer, SubslotScratchRepacker,
        UsbStreamMode,
    };

    // 1. UAC1/UAC2 24-bit (3B) vs 32-bit (4B MSB left-aligned [0x00, b0, b1, b2]) bit-exact packing
    let src_24b: [u8; 6] = [0x12, 0x34, 0x05, 0xAB, 0xCD, 0xFA];
    let mut dst_3b = [0u8; 6];
    assert_eq!(repack_pcm_subslots(&src_24b, &mut dst_3b, 3, 3), 6);
    assert_eq!(dst_3b, src_24b, "UAC 3-byte subslot packing must be 1:1 bit-exact");

    let mut dst_4b = [0xFFu8; 8];
    assert_eq!(repack_pcm_subslots(&src_24b, &mut dst_4b, 3, 4), 8);
    assert_eq!(
        dst_4b,
        [0x00, 0x12, 0x34, 0x05, 0x00, 0xAB, 0xCD, 0xFA],
        "24-bit -> 32-bit UAC2 subslot must be MSB left-aligned [0x00, b0, b1, b2] (zero -48 dB attenuation, DoP marker in MSB)"
    );

    let src_16b: [u8; 4] = [0x78, 0x56, 0x34, 0x12];
    let mut dst_16_to_32 = [0xFFu8; 8];
    assert_eq!(repack_pcm_subslots(&src_16b, &mut dst_16_to_32, 2, 4), 8);
    assert_eq!(dst_16_to_32, [0x00, 0x00, 0x78, 0x56, 0x00, 0x00, 0x34, 0x12]);

    // 2. 60-minute (3,600s) fractional IsoPacer zero cumulative frame drift across UAC2 HS & UAC1 FS
    for &sr in &[44_100u32, 48_000, 88_200, 176_400, 352_800, 705_600] {
        let mut pacer_hs = IsoPacer::new(sr, 2, 4, true, 1, 1024).unwrap();
        assert_eq!(pacer_hs.packets_per_sec, 8_000);
        let mut total_frames_hs: u64 = 0;
        for _ in 0..(8_000u64 * 3_600) {
            total_frames_hs += pacer_hs.next_packet_frames() as u64;
        }
        assert_eq!(
            total_frames_hs,
            (sr as u64) * 3_600,
            "60-min High-Speed UAC2 IsoPacer must have 0 cumulative frame drift at {sr} Hz"
        );
    }
    for &sr in &[44_100u32, 96_000] {
        let mut pacer_fs = IsoPacer::new(sr, 2, 3, false, 1, 1023).unwrap();
        assert_eq!(pacer_fs.packets_per_sec, 1_000);
        let mut total_frames_fs: u64 = 0;
        for _ in 0..(1_000u64 * 3_600) {
            total_frames_fs += pacer_fs.next_packet_frames() as u64;
        }
        assert_eq!(
            total_frames_fs,
            (sr as u64) * 3_600,
            "60-min Full-Speed UAC1 IsoPacer must have 0 cumulative frame drift at {sr} Hz"
        );
    }

    // Verify feedback URB outlier rejection & 10.14-in-4B shift-quirk normalization
    let mut fb_pacer = IsoPacer::new(44_100, 2, 4, true, 1, 1024).unwrap();
    assert!(fb_pacer.apply_usb_feedback_urb_payload(&[0, 0, 0, 0]).is_none());
    assert!(fb_pacer.apply_usb_feedback_urb_payload(&[0xFF, 0xFF, 0xFF, 0xFF]).is_none());
    let outlier_hi = ((20u32) << 16).to_le_bytes();
    assert!(fb_pacer.apply_usb_feedback_urb_payload(&outlier_hi).is_none());
    // 44.1 kHz / 8000 = 5.5125 frames/uframe => 10.14 fixed-point = 90_317 (0x0001_60CD) zero-extended in 4B
    let quirk_10_14_in_4b = 90_317u32.to_le_bytes();
    let fb_rate = fb_pacer
        .apply_usb_feedback_urb_payload(&quirk_10_14_in_4b)
        .expect("10.14-in-4B quirk within +-10% must normalize cleanly");
    assert!((fb_rate - 5.5125).abs() < 0.001);

    // 3. Format-aware anti-pop silence drain: 0x69 Native DSD, even-pair DoP 0x05/0xFA + 0x6969, 0x00 PCM
    let mut dsd_rep = SubslotScratchRepacker::new_with_mode(64, 2, 4, 2, 4, UsbStreamMode::NativeDsd);
    let mut dsd_wire = [0x00u8; 64];
    let (dsd_bytes, dsd_frames) = dsd_rep.fill_anti_pop_silence_wire(&mut dsd_wire, 8, false);
    assert_eq!((dsd_bytes, dsd_frames), (64, 8));
    assert!(
        dsd_wire.iter().all(|&b| b == 0x69),
        "Native DSD anti-pop silence must be 100% zero-DC 0x69 (never 0x00)"
    );

    let mut dop4_rep = SubslotScratchRepacker::new_with_mode(64, 2, 3, 2, 4, UsbStreamMode::Dop);
    let mut dop4_wire = [0xFFu8; 64];
    // Request odd count (5 frames) with `align_even_dop_end = true` -> expands to 6 frames (48 bytes)
    let (dop_bytes, dop_frames) = dop4_rep.fill_anti_pop_silence_wire(&mut dop4_wire, 5, true);
    assert_eq!((dop_bytes, dop_frames), (48, 6));
    assert_eq!(
        dop4_rep.next_dop_marker(),
        0x05,
        "even-pair aligned DoP anti-pop drain must end cleanly on completed (0x05, 0xFA) pair"
    );
    for f in 0..dop_frames {
        let expected_marker = if f % 2 == 0 { 0x05u8 } else { 0xFAu8 };
        let base = f * 8;
        assert_eq!(&dop4_wire[base..base + 4], &[0x00, 0x69, 0x69, expected_marker]);
        assert_eq!(&dop4_wire[base + 4..base + 8], &[0x00, 0x69, 0x69, expected_marker]);
    }

    assert!(is_fatal_usb_disconnect_errno(-19)); // -ENODEV
    assert!(is_fatal_usb_disconnect_errno(-108)); // -ESHUTDOWN
    assert!(is_fatal_usb_disconnect_errno(-71)); // -EPROTO

    // 4. USB detach immediate pause (both route-level transition and AppCore::detach_usb_dac)
    let dir = tempdir().unwrap();
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let music_dir = dir.path().join("music");
    let album_dir = music_dir.join("Reference Album");
    fs::create_dir_all(&album_dir).unwrap();
    let wav_path = album_dir.join("01 Test.wav");
    write_synthetic_wav_16bit_44k1(&wav_path, 44_100 * 2);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_dir] }).to_string())
        .unwrap();
    let albums = core.dispatch_command("library_list_albums", "{}").unwrap();
    let album_id = albums[0]["id"].as_str().unwrap();
    let tracks = core
        .dispatch_command(
            "library_list_album_tracks",
            &json!({ "albumId": album_id }).to_string(),
        )
        .unwrap();
    let track_id = tracks[0]["id"].as_str().unwrap();

    // Simulate active USB UAC2 route + active playback
    let mut usb_caps = HardwareAudioCapabilities::default();
    usb_caps.active_output_mode = "usbUac2Exclusive".to_string();
    usb_caps.device_id = "usb:20b1:3008".to_string();
    usb_caps.device_name = "XMOS UAC2 Reference DAC".to_string();
    usb_caps.is_usb_dac_connected = true;
    usb_caps.uac2_exclusive_supported = true;
    usb_caps.dop64_supported = true;
    core.audio.update_hardware_capabilities(usb_caps.clone());
    core.audio
        .set_active_output_route("usb:20b1:3008", "XMOS UAC2 Reference DAC", true, true, 44_100);

    core.dispatch_command(
        "playback_play_track",
        &json!({ "trackId": track_id, "albumId": album_id }).to_string(),
    )
    .unwrap();
    assert!(core.audio.is_playing_fast());

    // Route-level USB -> builtin detach transition must pause immediately
    core.audio
        .set_active_output_route("builtin-dac", "Built-in Direct DAC", false, true, 0);
    assert!(
        !core.audio.is_playing_fast(),
        "transitioning from active USB DAC route to builtin-dac must pause immediately to prevent speaker blast"
    );

    // Re-resume on USB route and verify AppCore::detach_usb_dac() unconditionally pauses & bumps cloud gen
    core.audio.update_hardware_capabilities(usb_caps);
    core.audio
        .set_active_output_route("usb:20b1:3008", "XMOS UAC2 Reference DAC", true, true, 44_100);
    core.dispatch_command("playback_play", "{}").unwrap();
    assert!(core.audio.is_playing_fast());
    let gen_before = core.audio.current_cloud_stream_generation();
    let _ = core.detach_usb_dac().unwrap();
    assert!(!core.audio.is_playing_fast());
    assert!(!core.audio.get_state_slim().is_playing);
    assert!(core.audio.current_cloud_stream_generation() > gen_before);
}

#[test]
fn v7_rt_audible_boundary_latency_zero_alloc_wire_silence_and_trim_zero_loss() {
    use crate::audio::gapless_cue::fill_wire_silence_in_place;
    use crate::audio::ring_buffer::RingSegmentBoundary;

    // 1. -19 RT RingSegmentBoundary crossing strictly aligned to audible cursor (`total_read - hardware_latency_bytes`)
    let ring = AudioRingBuffer::new(64);
    assert_eq!(ring.push(&vec![0x11u8; 4_096]), 4_096);
    let boundary_offset = ring.push_boundary(RingSegmentBoundary {
        byte_offset: 0,
        track_index: 1,
        track_id: "track-gapless-2".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        channels: 2,
        bytes_per_frame: 8,
        start_secs: 0.0,
        cue_index01_secs: 0.0,
        end_secs: Some(180.0),
        is_cue_seamless: false,
    });
    assert_eq!(boundary_offset, 4_096);
    assert_eq!(ring.push(&vec![0x22u8; 4_096]), 4_096);

    let hw_latency_bytes: u64 = 2_048;
    let mut rt_out = [0u8; 4_608];
    // Pull 4,608 bytes: `total_read = 4,608` (> 4,096!), BUT `audible_cursor = 4,608 - 2,048 = 2,560 < 4,096`.
    let (n1, pod1, count1) = ring.pull_rt_audible(&mut rt_out, hw_latency_bytes);
    assert_eq!(n1, 4_608);
    assert!(rt_out[..4_096].iter().all(|&b| b == 0x11));
    assert!(rt_out[4_096..].iter().all(|&b| b == 0x22));
    assert!(
        pod1.is_none() && count1 == 0 && !ring.has_committed_boundaries(),
        "boundary must NOT flip early while new track samples are still inside hardware latency FIFO"
    );

    // Pull another 2,048 bytes: `total_read = 6,656`, `audible_cursor = 6,656 - 2,048 = 4,608 >= 4,096`.
    let mut rt_out2 = [0u8; 2_048];
    let (n2, pod2, count2) = ring.pull_rt_audible(&mut rt_out2, hw_latency_bytes);
    assert_eq!(n2, 2_048);
    assert_eq!(count2, 1);
    let crossed = pod2.expect("boundary must cross once audible cursor passes byte_offset");
    assert_eq!(crossed.track_index, 1);
    assert_eq!(crossed.byte_offset, 4_096);
    assert_eq!(crossed.sample_rate, 96_000);
    assert!(ring.has_committed_boundaries());

    let mut committed = Vec::new();
    assert_eq!(ring.drain_committed_boundaries(&mut committed), 1);
    assert_eq!(committed[0].track_id, "track-gapless-2");
    assert!(!ring.has_committed_boundaries());

    // 2. Zero-allocation `fill_wire_silence_in_place` across PCM, Native DSD, Dop24PackedLe, Dop32Le
    let mut wire_buf = vec![0xAAu8; 24];
    let orig_ptr = wire_buf.as_ptr();
    let orig_cap = wire_buf.capacity();

    assert!(!fill_wire_silence_in_place(
        &mut wire_buf,
        OutputSampleFormat::Pcm32Le,
        8,
        false,
    ));
    assert!(wire_buf.iter().all(|&b| b == 0x00));

    assert!(!fill_wire_silence_in_place(
        &mut wire_buf,
        OutputSampleFormat::DsdNativeUac32,
        8,
        false,
    ));
    assert!(wire_buf.iter().all(|&b| b == 0x69));

    // Dop32Le: 24 bytes = 3 stereo frames (8 bytes/frame) -> markers 0x05, 0xFA, 0x05 -> returns next odd = true
    let next_odd = fill_wire_silence_in_place(
        &mut wire_buf,
        OutputSampleFormat::Dop32Le,
        8,
        false,
    );
    assert!(next_odd);
    assert_eq!(&wire_buf[0..8], &[0x00, 0x69, 0x69, 0x05, 0x00, 0x69, 0x69, 0x05]);
    assert_eq!(&wire_buf[8..16], &[0x00, 0x69, 0x69, 0xFA, 0x00, 0x69, 0x69, 0xFA]);
    assert_eq!(&wire_buf[16..24], &[0x00, 0x69, 0x69, 0x05, 0x00, 0x69, 0x69, 0x05]);

    // Continue seamlessly with `odd_dop_frame = next_odd (true)` -> starts with 0xFA!
    let next_odd_2 = fill_wire_silence_in_place(
        &mut wire_buf[..16],
        OutputSampleFormat::Dop32Le,
        8,
        next_odd,
    );
    assert!(next_odd_2);
    assert_eq!(&wire_buf[0..8], &[0x00, 0x69, 0x69, 0xFA, 0x00, 0x69, 0x69, 0xFA]);
    assert_eq!(&wire_buf[8..16], &[0x00, 0x69, 0x69, 0x05, 0x00, 0x69, 0x69, 0x05]);

    // Dop24PackedLe: 12 bytes = 2 stereo frames (6 bytes/frame)
    let next_odd_24 = fill_wire_silence_in_place(
        &mut wire_buf[..12],
        OutputSampleFormat::Dop24PackedLe,
        6,
        false,
    );
    assert!(!next_odd_24);
    assert_eq!(&wire_buf[0..6], &[0x69, 0x69, 0x05, 0x69, 0x69, 0x05]);
    assert_eq!(&wire_buf[6..12], &[0x69, 0x69, 0xFA, 0x69, 0x69, 0xFA]);
    assert_eq!(wire_buf.as_ptr(), orig_ptr, "in-place fill must never reallocate");
    assert_eq!(wire_buf.capacity(), orig_cap);

    // 3. `on_trim_memory` 16 MiB shrink with ZERO unread byte loss & deferred off-RT chunk retirement
    let trim_ring = AudioRingBuffer::new(64);
    let total_test_bytes = 24 * BYTES_PER_MIB;
    let mut expected_stream = vec![0u8; total_test_bytes];
    for (i, slot) in expected_stream.iter_mut().enumerate() {
        *slot = ((i.wrapping_mul(131)).wrapping_add(17) & 0xFF) as u8;
    }
    assert_eq!(trim_ring.push(&expected_stream), total_test_bytes);
    assert!(trim_ring.set_preload(
        "preload-next".to_string(),
        "/music/preload.flac".to_string(),
        vec![0x7Eu8; 4 * BYTES_PER_MIB],
    ));

    let rep = trim_ring.on_trim_memory(TRIM_MEMORY_RUNNING_LOW);
    assert!(rep.active_trimmed);
    assert_eq!(rep.dropped_preload_bytes, 4 * BYTES_PER_MIB);
    assert_eq!(rep.new_max_capacity_bytes, 16 * BYTES_PER_MIB);
    assert_eq!(trim_ring.buffered_bytes(), total_test_bytes);

    // Drain via RT `pull_rt_audible` and verify 100% bit-exact unread byte preservation + off-RT chunk reap
    let mut drained = vec![0u8; total_test_bytes];
    let mut cursor = 0usize;
    let mut saw_retired_chunks = false;
    while cursor < total_test_bytes {
        let end = (cursor + 256 * 1024).min(total_test_bytes);
        let (got, _, _) = trim_ring.pull_rt_audible(&mut drained[cursor..end], 0);
        assert!(got > 0);
        if trim_ring.has_retired_chunks() {
            saw_retired_chunks = true;
            assert!(trim_ring.reap_retired_chunks() > 0);
        }
        cursor += got;
    }
    assert!(
        saw_retired_chunks,
        "RT pull post-trim must park excess 1 MiB chunks in retired_chunks instead of freeing on -19 thread"
    );
    assert_eq!(trim_ring.buffered_bytes(), 0);
    assert_eq!(
        drained, expected_stream,
        "on_trim_memory 16 MiB shrink must lose ZERO unread audio bytes"
    );
}

#[test]
fn v7_jni_utf16_cjk_ext_bg_lan_traversal_polyphones_and_offline_sd_virtual_uri_prune() {
    use crate::audio::pinyin_sort::{compute_alpha_bucket, compute_pinyin_sort_key};
    use crate::crypto_keystore::{decode_jni_utf16_lossy, encode_utf8_to_jni_utf16};
    use crate::ecosystem::lan_sync::{
        sanitize_raw_relative_sync_path, sanitize_relative_sync_path, verify_no_symlink_escape,
    };
    use crate::models::LocalTrack;

    // 1. JNI UTF-16 supplementary-plane CJK Extension B-G (`U+20000..`) + lone-surrogate lossy safety
    let cjk_ext_bg = format!(
        "ExtB:\u{20000}\u{2000B} ExtC:\u{2A700} ExtD:\u{2B740} ExtE:\u{2B820} ExtF:\u{2CEB0} ExtG:\u{30000} 周杰伦"
    );
    let utf16_units = encode_utf8_to_jni_utf16(&cjk_ext_bg);
    let roundtripped = decode_jni_utf16_lossy(&utf16_units, true);
    assert_eq!(
        roundtripped, cjk_ext_bg,
        "supplementary-plane CJK Extension B-G hanzi (U+20000..U+30000) must roundtrip 100% lossless via UTF-16 JNI helpers"
    );

    // Inject lone high surrogate (0xD800), embedded NUL (0x0000), and lone low surrogate (0xDC00)
    // right next to valid CJK Extension B & G surrogate pairs (`\u{20000}`, `\u{30000}`).
    let mut corrupted_units: Vec<u16> = Vec::new();
    corrupted_units.extend(encode_utf8_to_jni_utf16("前\u{20000}"));
    corrupted_units.push(0xD800); // lone high surrogate
    corrupted_units.extend(encode_utf8_to_jni_utf16("\u{30000}中"));
    corrupted_units.push(0x0000); // embedded NUL
    corrupted_units.push(0xDC00); // lone low surrogate
    corrupted_units.extend(encode_utf8_to_jni_utf16("\u{2A700}后"));

    let lossy_clean = decode_jni_utf16_lossy(&corrupted_units, true);
    assert_eq!(
        lossy_clean,
        "前\u{20000}\u{FFFD}\u{30000}中\u{FFFD}\u{2A700}后",
        "lone surrogates must isolate as U+FFFD without corrupting neighboring CJK Extension B-G characters"
    );

    // 2. LAN Wi-Fi upload path-traversal, absolute path, OS junk & symlink escape rejection
    for malicious in [
        "../escape.flac",
        "Artist/../../etc/passwd",
        "%2e%2e%2f%2e%2e%2fsecret.flac",
        "%2e%2e\\secret.flac",
        "/storage/emulated/0/Music/root.flac",
        "//server/share/track.flac",
        "C:\\Windows\\System32\\cmd.exe",
        "D:/escape/track.flac",
        "Album/._01 Track.flac",
        "Album/.DS_Store",
        "__MACOSX/Album/01.flac",
        "Album/track\0evil.flac",
    ] {
        assert!(
            sanitize_relative_sync_path(malicious).is_err(),
            "LAN upload must reject malicious/junk path: {malicious:?}"
        );
    }
    assert!(sanitize_raw_relative_sync_path("Album/../escape.flac").is_err());

    let valid_rel =
        sanitize_relative_sync_path("Mahler%3A%20Symphony%20No.%205/CD1/01%20Trauermarsch.flac")
            .expect("valid audiophile album upload path must pass");
    let dir = tempdir().unwrap();
    let lan_root = dir.path().join("lan_target");
    fs::create_dir_all(lan_root.join("Mahler_ Symphony No. 5").join("CD1")).unwrap();
    verify_no_symlink_escape(&lan_root, &valid_rel).expect("normal subdirectory inside target_root must pass");

    // 3. Chinese musician polyphones (`单依纯`->S, `查阜西`->Z, `仇澜锡`->Q, `樸樹`->P)
    assert_eq!(compute_alpha_bucket("单依纯"), 'S');
    assert!(compute_pinyin_sort_key("单依纯").starts_with("shanyichun"));

    assert_eq!(compute_alpha_bucket("查阜西"), 'Z');
    assert!(compute_pinyin_sort_key("查阜西").starts_with("zhafuxi"));

    assert_eq!(compute_alpha_bucket("仇澜锡"), 'Q');
    assert!(compute_pinyin_sort_key("仇澜锡").starts_with("qiulanxi"));
    assert_eq!(compute_alpha_bucket("仇恨"), 'C');

    assert_eq!(compute_alpha_bucket("樸樹"), 'P');
    assert!(compute_pinyin_sort_key("樸樹").starts_with("pushu"));

    // 4. Offline MicroSD (`/storage/<vol>`) + virtual `sacd-iso://` / `embedded-cue://` prune protection via AppCore RPC
    let files_dir = dir.path().join("files");
    let cache_dir = dir.path().join("cache");
    let live_containers_dir = dir.path().join("containers");
    fs::create_dir_all(&live_containers_dir).unwrap();
    let iso_backing = live_containers_dir.join("sacd_disc.iso");
    let flac_backing = live_containers_dir.join("cd_image.flac");
    fs::write(&iso_backing, vec![0x69u8; 2048]).unwrap();
    write_synthetic_wav_16bit_44k1(&flac_backing, 4_410);

    let core = AppCore::new_in_memory(files_dir, cache_dir, Arc::new(NoopEventSink)).unwrap();

    // (a) Unmounted/offline removable MicroSD album + favorite + playlist
    core.db
        .upsert_local_album(&LocalAlbum {
            id: "v7_sd_offline_alb".to_string(),
            title: "Waltz for Debby (1TB MicroSD)".to_string(),
            artist: "Bill Evans".to_string(),
            format_badge: "DSD128".to_string(),
            sample_rate: 5_644_800,
            bit_depth: 1,
            folder_path: "/storage/4A21-9F0E/HiRes/Bill Evans - Waltz for Debby".to_string(),
            track_count: 1,
            total_duration_secs: 420.0,
            is_favorite: true,
            ..Default::default()
        })
        .unwrap();
    core.db
        .replace_album_tracks(
            "v7_sd_offline_alb",
            &[LocalTrack {
                id: "v7_sd_offline_trk".to_string(),
                album_id: "v7_sd_offline_alb".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "My Foolish Heart".to_string(),
                artist: "Bill Evans".to_string(),
                file_path:
                    "/storage/4A21-9F0E/HiRes/Bill Evans - Waltz for Debby/01 My Foolish Heart.dsf"
                        .to_string(),
                duration_secs: 420.0,
                format: "DSD128".to_string(),
                sample_rate: 5_644_800,
                bit_depth: 1,
                channels: 2,
                is_favorite: true,
                ..Default::default()
            }],
        )
        .unwrap();
    let pl = core
        .dispatch_command(
            "playlist_create",
            &json!({ "name": "Offline SD Guard", "trackIds": ["v7_sd_offline_trk"] }).to_string(),
        )
        .unwrap();
    let pl_id = pl["id"].as_str().unwrap().to_string();

    // (b) Live container album with virtual `sacd-iso://` and `embedded-cue://` track URIs
    let iso_s = iso_backing.to_string_lossy().into_owned();
    let flac_s = flac_backing.to_string_lossy().into_owned();
    core.db
        .upsert_local_album(&LocalAlbum {
            id: "v7_virtual_uri_alb".to_string(),
            title: "Scarlet & Embedded CUE".to_string(),
            artist: "Glenn Gould".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: live_containers_dir.to_string_lossy().into_owned(),
            track_count: 2,
            total_duration_secs: 240.0,
            ..Default::default()
        })
        .unwrap();
    core.db
        .replace_album_tracks(
            "v7_virtual_uri_alb",
            &[
                LocalTrack {
                    id: "v7_sacd_trk_1".to_string(),
                    album_id: "v7_virtual_uri_alb".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "Aria".to_string(),
                    artist: "Glenn Gould".to_string(),
                    file_path: format!("sacd-iso://{iso_s}#track=1"),
                    cue_path: Some("sacd-iso://track/1".to_string()),
                    duration_secs: 120.0,
                    format: "DSD64".to_string(),
                    sample_rate: 2_822_400,
                    bit_depth: 1,
                    channels: 2,
                    ..Default::default()
                },
                LocalTrack {
                    id: "v7_emb_cue_trk_2".to_string(),
                    album_id: "v7_virtual_uri_alb".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Variation 1".to_string(),
                    artist: "Glenn Gould".to_string(),
                    file_path: format!("embedded-cue://{flac_s}#track=2"),
                    cue_path: Some(format!("embedded-cue://{flac_s}")),
                    duration_secs: 120.0,
                    format: "FLAC".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    ..Default::default()
                },
            ],
        )
        .unwrap();

    // (c) Genuinely deleted internal album -> must be pruned cleanly
    let deleted_internal = dir.path().join("missing_internal_album");
    core.db
        .upsert_local_album(&LocalAlbum {
            id: "v7_deleted_internal_alb".to_string(),
            title: "Gone".to_string(),
            artist: "Nobody".to_string(),
            format_badge: "WAV".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            folder_path: deleted_internal.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 60.0,
            ..Default::default()
        })
        .unwrap();

    let prune_res = core.library.prune_missing_entries().unwrap();
    assert_eq!(prune_res.removed_albums, 1);
    assert!(core.db.get_local_album("v7_deleted_internal_alb").unwrap().is_none());

    assert!(
        core.db.get_local_album("v7_sd_offline_alb").unwrap().is_some(),
        "offline removable MicroSD album must NEVER be wiped during prune"
    );
    assert!(
        core.db.get_local_track("v7_sd_offline_trk").unwrap().unwrap().is_favorite,
        "offline MicroSD track & favorite flag must survive intact"
    );
    let pl_tracks = core
        .dispatch_command("playlist_tracks", &json!({ "playlistId": pl_id }).to_string())
        .unwrap();
    assert_eq!(pl_tracks.as_array().unwrap().len(), 1);

    let virtual_tracks = core.library.get_album_tracks("v7_virtual_uri_alb").unwrap();
    assert_eq!(
        virtual_tracks.len(),
        2,
        "sacd-iso:// and embedded-cue:// virtual URI tracks backed by live container files must survive prune"
    );
}

#[test]
fn v7_static_redline_gate_across_android_dap() {
    use walkdir::WalkDir;

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let android_dap_root = manifest_dir
        .parent()
        .expect("rust-core must sit under android-dap");

    // 1. `rust-core/Cargo.toml` == 47 lines exact
    let cargo_toml = fs::read_to_string(manifest_dir.join("Cargo.toml")).unwrap();
    assert_eq!(
        cargo_toml.lines().count(),
        47,
        "rust-core/Cargo.toml must remain locked at exactly 47 lines"
    );

    // 2. `CURRENT_APP_VERSION == "17.0.0"` & `app/build.gradle.kts` `versionCode == 23` + `versionName == "17.0.0"`
    assert_eq!(crate::ecosystem::CURRENT_APP_VERSION, "17.0.0");
    let gradle_kts =
        fs::read_to_string(android_dap_root.join("app").join("build.gradle.kts")).unwrap();
    assert!(
        gradle_kts.contains("versionCode = 23"),
        "app/build.gradle.kts must set versionCode = 23"
    );
    assert!(
        gradle_kts.contains("versionName = \"17.0.0\""),
        "app/build.gradle.kts must set versionName = \"17.0.0\""
    );

    // Helper: strip `//` line comments and `/* ... */` block comments before token scanning
    fn strip_c_style_comments(src: &str) -> String {
        let mut out = String::with_capacity(src.len());
        let bytes = src.as_bytes();
        let mut i = 0usize;
        let mut in_str = false;
        while i < bytes.len() {
            if in_str {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    out.push(bytes[i] as char);
                    out.push(bytes[i + 1] as char);
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    in_str = false;
                }
                out.push(bytes[i] as char);
                i += 1;
                continue;
            }
            if bytes[i] == b'"' {
                in_str = true;
                out.push('"');
                i += 1;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn is_forbidden_emoji(ch: char) -> bool {
        let cp = ch as u32;
        (0x2600..=0x27BF).contains(&cp)
            || (0x1F000..=0x1FAFF).contains(&cp)
            || cp == 0xFE0F
    }

    // 3. Scan all `.rs`, `.kt`, and `.html` sources across `rust-core/src` & `app/src`
    let rust_src_root = manifest_dir.join("src");
    let app_src_root = android_dap_root.join("app").join("src");
    let ui_pkg_root = app_src_root
        .join("main")
        .join("java")
        .join("net")
        .join("cnhifi")
        .join("hiresdap")
        .join("ui");

    let mut scanned_files = 0usize;
    for root in [&rust_src_root, &app_src_root] {
        if !root.exists() {
            continue;
        }
        for entry in WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(ext.as_str(), "rs" | "kt" | "html") {
                continue;
            }
            scanned_files += 1;
            let content = fs::read_to_string(path).unwrap_or_else(|e| {
                panic!("failed reading UTF-8 source {}: {e}", path.display())
            });

            // 3a. Zero emojis in `.rs` / `.kt` / `.html`
            if let Some(bad_ch) = content.chars().find(|&c| is_forbidden_emoji(c)) {
                panic!(
                    "Redline violation: emoji U+{:04X} found in {}",
                    bad_ch as u32,
                    path.display()
                );
            }

            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");

            // 3b. `lan_web_ui.html` Chinese equipment-grade UI copywriting & zero-blur gate
            if ext == "html" && file_name == "lan_web_ui.html" {
                let visible_html = content.split("<script").next().unwrap_or(&content);
                for forbidden_html in [
                    "UNPAIRED",
                    "/api/diff",
                    "1X SEQ",
                    "2X BOUNDED",
                    "Allowed:",
                    "backdrop-filter",
                ] {
                    assert!(
                        !visible_html.contains(forbidden_html),
                        "Redline violation: forbidden debug copy `{forbidden_html}` found in lan_web_ui.html markup"
                    );
                }
                for forbidden_any in [
                    "UNPAIRED",
                    "1X SEQ",
                    "2X BOUNDED",
                    "Allowed:",
                    "backdrop-filter",
                ] {
                    assert!(
                        !content.contains(forbidden_any),
                        "Redline violation: forbidden debug token `{forbidden_any}` found in lan_web_ui.html"
                    );
                }
                for required_endpoint in ["/api/status", "/api/diff", "/api/upload", "X-HiRes-Pin"]
                {
                    assert!(
                        content.contains(required_endpoint),
                        "lan_web_ui.html must preserve JS endpoint/header `{required_endpoint}`"
                    );
                }
            }

            // 3d. Zero non-test production Rust `.unwrap()` / `.expect(` panic sites across `rust-core/src`
            if ext == "rs" && path.starts_with(&rust_src_root) && file_name != "tests.rs" {
                let mut in_test_block = false;
                let mut test_brace_depth: i32 = 0;
                let mut pending_cfg_test = false;
                for (line_idx, raw_line) in content.lines().enumerate() {
                    let trimmed = raw_line.trim();
                    if trimmed.starts_with("#[cfg(test)]") {
                        pending_cfg_test = true;
                        continue;
                    }
                    if pending_cfg_test && !in_test_block {
                        let opens = raw_line.matches('{').count() as i32;
                        let closes = raw_line.matches('}').count() as i32;
                        if trimmed.starts_with("mod ")
                            || trimmed.starts_with("fn ")
                            || trimmed.starts_with("pub ")
                            || trimmed.starts_with("impl ")
                            || trimmed.starts_with("struct ")
                            || opens > 0
                        {
                            in_test_block = true;
                            pending_cfg_test = false;
                            test_brace_depth = opens - closes;
                            if test_brace_depth <= 0 && opens > 0 {
                                in_test_block = false;
                                test_brace_depth = 0;
                            }
                            continue;
                        } else if trimmed.is_empty()
                            || trimmed.starts_with("#[")
                            || trimmed.starts_with("//")
                        {
                            continue;
                        } else {
                            pending_cfg_test = false;
                        }
                    }
                    if in_test_block {
                        let opens = raw_line.matches('{').count() as i32;
                        let closes = raw_line.matches('}').count() as i32;
                        test_brace_depth += opens - closes;
                        if test_brace_depth <= 0 {
                            in_test_block = false;
                            test_brace_depth = 0;
                        }
                        continue;
                    }
                    if trimmed.starts_with("//") {
                        continue;
                    }
                    let code_part = raw_line.split("//").next().unwrap_or("");
                    assert!(
                        !code_part.contains(".unwrap()") && !code_part.contains(".expect("),
                        "Redline violation (v16.0 zero-panic production Rust): found `.unwrap()`/`.expect(` at {}:{} -> {}",
                        path.display(),
                        line_idx + 1,
                        trimmed
                    );
                }
            }

            // 3c. Kotlin `app/src/main` checks: 0 `Modifier.blur` / `RenderEffect`,
            //     0 `AudioEffect` / `Equalizer` / `LoudnessEnhancer`, 0 stray hardcoded
            //     `Color(0x...)` / `Color.White` / `Color.Black` outside `GraphiteTheme.kt`,
            //     and 0 developer self-praise / AI jargon in UI screens & dialogs.
            if ext == "kt" && path.starts_with(app_src_root.join("main")) {
                let code_only = strip_c_style_comments(&content);
                for forbidden in [
                    "Modifier.blur",
                    "RenderEffect",
                    "AudioEffect",
                    "Equalizer",
                    "LoudnessEnhancer",
                ] {
                    assert!(
                        !code_only.contains(forbidden),
                        "Redline violation: forbidden token `{forbidden}` found in {}",
                        path.display()
                    );
                }

                if path.starts_with(&ui_pkg_root) {
                    if file_name != "GraphiteTheme.kt" {
                        for color_lit in ["Color(0x", "Color.White", "Color.Black"] {
                            assert!(
                                !code_only.contains(color_lit),
                                "Redline violation: stray hardcoded `{color_lit}` outside GraphiteTheme.kt in {}",
                                path.display()
                            );
                        }
                    }

                    for jargon in [
                        "纯 Rust",
                        "Keystore",
                        "一次性浏览器",
                        "588对齐",
                        "硬件审计",
                        "超声鉴伪",
                    ] {
                        assert!(
                            !code_only.contains(jargon),
                            "Redline violation: forbidden developer jargon `{jargon}` found in {}",
                            path.display()
                        );
                    }
                }
            }
        }
    }
    assert!(scanned_files >= 40, "expected >= 40 source files scanned, got {scanned_files}");
}

// ============================================================================
// v8.0.0 Flagship Evolution Regression Suite (Wireless Direct v3, UAC FU, Humanities)
// ============================================================================

#[test]
fn v8_wireless_direct_udp_discovery_library_api_and_playlist_sync() {
    use crate::ecosystem::lan_sync::LanSyncServer;

    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_root = tmp.path().join("Music");
    fs::create_dir_all(&files_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::create_dir_all(&music_root).unwrap();

    // Create 1) a multi-track CUE+WAV album (3 tracks sharing 1 physical backing WAV file)
    // and 2) a standalone 2-track album to verify physical byte deduplication in GET /api/library.
    let cue_album_dir = music_root.join("Karajan - Beethoven 9");
    fs::create_dir_all(&cue_album_dir).unwrap();
    let backing_wav = cue_album_dir.join("disc.wav");
    write_synthetic_wav_16bit_44k1(&backing_wav, 44_100 * 12); // ~2.1 MB physical file
    let backing_size = fs::metadata(&backing_wav).unwrap().len();
    let cue_path = cue_album_dir.join("disc.cue");
    fs::write(
        &cue_path,
        concat!(
            "PERFORMER \"Herbert von Karajan\"\n",
            "TITLE \"Beethoven Symphony No. 9\"\n",
            "FILE \"disc.wav\" WAVE\n",
            "  TRACK 01 AUDIO\n",
            "    TITLE \"I. Allegro ma non troppo\"\n",
            "    INDEX 01 00:00:00\n",
            "  TRACK 02 AUDIO\n",
            "    TITLE \"II. Molto vivace\"\n",
            "    INDEX 01 00:04:00\n",
            "  TRACK 03 AUDIO\n",
            "    TITLE \"III. Adagio molto\"\n",
            "    INDEX 01 00:08:00\n",
        ),
    )
    .unwrap();

    let jazz_dir = music_root.join("Bill Evans - Waltz for Debby");
    fs::create_dir_all(&jazz_dir).unwrap();
    let t1 = jazz_dir.join("01 My Foolish Heart.wav");
    let t2 = jazz_dir.join("02 Waltz for Debby.wav");
    write_synthetic_wav_16bit_44k1(&t1, 8_820);
    write_synthetic_wav_16bit_44k1(&t2, 8_820);
    let jazz_expected_bytes = fs::metadata(&t1).unwrap().len() + fs::metadata(&t2).unwrap().len();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_root] }).to_string())
        .unwrap();

    let server = LanSyncServer::new(sink.clone());
    server.set_database(core.db.clone());
    server.set_device_identity(Some("FiiO M21 Reference"), Some("dap-v8-test-001"));

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let status = server
            .start_with_discovery_port(music_root.clone(), 0, Some(0), None)
            .await
            .unwrap();
        let http_port = status.listen_port;
        let udp_port = server
            .discovery_udp_port()
            .expect("UDP discovery socket must bind while LanSyncServer runs");
        let pin = server.pairing_pin();
        assert_eq!(pin.len(), 4);

        // 1. UDP zero-config discovery probe: must return HIRESDESK_DAP_V1 + protocolVersion 3
        //    and MUST NEVER expose pairingPin!
        let probe_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        probe_sock
            .send_to(b"HIRESDESK_DISCOVER_V1", format!("127.0.0.1:{udp_port}"))
            .await
            .unwrap();
        let mut buf = [0u8; 2048];
        let (n, _) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            probe_sock.recv_from(&mut buf),
        )
        .await
        .expect("UDP discovery reply timed out")
        .unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(reply["magic"], json!("HIRESDESK_DAP_V1"));
        assert_eq!(reply["deviceName"], json!("FiiO M21 Reference"));
        assert_eq!(reply["deviceId"], json!("dap-v8-test-001"));
        assert_eq!(reply["httpPort"], json!(http_port));
        assert_eq!(
            reply["protocolVersion"],
            json!(crate::ecosystem::LAN_PROTOCOL_VERSION)
        );
        assert!(
            reply.get("pairingPin").is_none(),
            "UDP discovery beacon must never leak pairingPin"
        );

        let client = reqwest::Client::new();
        let base_url = format!("http://127.0.0.1:{http_port}");

        // 2. GET /api/library must reject missing/wrong PIN with 401
        let unauth = client
            .get(format!("{base_url}/api/library"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        let wrong_pin = client
            .get(format!("{base_url}/api/library"))
            .header("X-HiRes-Pin", "0000")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_pin.status().as_u16(), 401);

        // 3. GET /api/library with valid PIN returns deduplicated physical bytes for multi-track CUE album
        let lib_resp = client
            .get(format!("{base_url}/api/library"))
            .header("X-HiRes-Pin", &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(lib_resp.status().as_u16(), 200);
        let lib_json: serde_json::Value = lib_resp.json().await.unwrap();
        assert_eq!(
            lib_json["protocolVersion"],
            json!(crate::ecosystem::LAN_PROTOCOL_VERSION)
        );
        let albums = lib_json["albums"].as_array().unwrap();
        assert_eq!(albums.len(), 2);

        let cue_alb = albums
            .iter()
            .find(|a| a["relativeDir"].as_str().unwrap_or("").contains("Karajan"))
            .expect("must return Karajan CUE album summary");
        assert_eq!(cue_alb["trackCount"], json!(3));
        assert_eq!(
            cue_alb["totalBytes"].as_u64().unwrap(),
            backing_size,
            "3-track single-backing CUE album must deduplicate physical backing bytes"
        );

        let jazz_alb = albums
            .iter()
            .find(|a| a["relativeDir"].as_str().unwrap_or("").contains("Bill Evans"))
            .expect("must return Bill Evans album summary");
        assert_eq!(jazz_alb["trackCount"], json!(2));
        assert_eq!(jazz_alb["totalBytes"].as_u64().unwrap(), jazz_expected_bytes);

        // 4. POST /api/playlists/sync with relative paths + M3U8 payload creates playlist & emits event
        sink.clear();
        let sync_resp = client
            .post(format!("{base_url}/api/playlists/sync"))
            .header("X-HiRes-Pin", &pin)
            .json(&json!({
                "name": "Late Night Jazz",
                "m3u8": "#EXTM3U\nBill Evans - Waltz for Debby/01 My Foolish Heart.wav\nBill Evans - Waltz for Debby/02 Waltz for Debby.wav\n"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(sync_resp.status().as_u16(), 200);
        let sync_json: serde_json::Value = sync_resp.json().await.unwrap();
        assert_eq!(sync_json["ok"], json!(true));
        let synced_list = sync_json["syncedPlaylists"].as_array().unwrap();
        assert_eq!(synced_list.len(), 1);
        assert_eq!(synced_list[0]["name"], json!("Late Night Jazz"));
        assert_eq!(synced_list[0]["matchedTracks"], json!(2));
        assert_eq!(synced_list[0]["unmatchedTracks"], json!(0));
        assert!(
            !sink.payloads_for("library:playlists-synced").is_empty(),
            "POST /api/playlists/sync must emit library:playlists-synced event"
        );

        let playlists = core.db.list_playlists().unwrap();
        let synced_pl = playlists
            .iter()
            .find(|p| p.name == "Late Night Jazz")
            .expect("synced playlist must be persisted in SQLite");
        assert_eq!(synced_pl.track_count, 2);

        server.stop();
        assert!(
            server.discovery_udp_port().is_none(),
            "UDP discovery responder must shut down immediately on stop()"
        );
    });
}

#[test]
fn v8_uac_feature_unit_playback_selection_1_256db_and_hearing_guard() {
    use crate::uac2_usb::{
        db_to_uac_raw, parse_uac1_volume_range, parse_uac2_volume_range, parse_uac_descriptors,
        resolve_playback_volume_feature_unit, snap_uac_volume_raw, uac_raw_to_db,
        UacHardwareVolumeRange,
    };

    // Build a composite UAC2 USB configuration descriptor containing:
    // - Microphone Capture path: InputTerminal(id=4, type=0x0201) -> FeatureUnit(id=5) -> OutputTerminal(id=6, type=0x0101)
    // - Playback path:           InputTerminal(id=1, type=0x0101) -> FeatureUnit(id=2, master+L/R vol+mute) -> OutputTerminal(id=3, type=0x0302)
    // - ClockSource(id=10) + AudioStreaming alt1 (24-bit in 4-byte subslot, EP 0x01)
    let mut composite_desc: Vec<u8> = Vec::new();
    // Configuration descriptor (9 bytes; wTotalLength patched at end)
    composite_desc.extend_from_slice(&[9, 0x02, 0, 0, 2, 1, 0, 0x80, 50]);
    // Interface 0: AudioControl UAC2 (class=0x01, subclass=0x01, protocol=0x20)
    composite_desc.extend_from_slice(&[9, 0x04, 0, 0, 0, 0x01, 0x01, 0x20, 0]);
    // CS_INTERFACE HEADER (UAC2, 9 bytes)
    composite_desc.extend_from_slice(&[9, 0x24, 0x01, 0x00, 0x02, 0x01, 0, 0, 0]);
    // CS_INTERFACE CLOCK_SOURCE (id=10, internal programmable, ctrl=0x03)
    composite_desc.extend_from_slice(&[8, 0x24, 0x0A, 10, 0x03, 0x03, 0, 0]);
    // Capture Input Terminal (id=4, Microphone 0x0201)
    composite_desc.extend_from_slice(&[17, 0x24, 0x02, 4, 0x01, 0x02, 0, 10, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    // Capture Feature Unit (id=5, bSourceID=4, master mute+vol = 0x0000000F)
    composite_desc.extend_from_slice(&[14, 0x24, 0x06, 5, 4, 0x0F, 0, 0, 0, 0x0F, 0, 0, 0, 0]);
    // Capture Output Terminal (id=6, USB Streaming 0x0101, bSourceID=5)
    composite_desc.extend_from_slice(&[12, 0x24, 0x03, 6, 0x01, 0x01, 0, 5, 10, 0, 0, 0]);
    // Playback Input Terminal (id=1, USB Streaming 0x0101)
    composite_desc.extend_from_slice(&[17, 0x24, 0x02, 1, 0x01, 0x01, 0, 10, 2, 3, 0, 0, 0, 0, 0, 0, 0]);
    // Playback Feature Unit (id=2, bSourceID=1, ch0=0x0F, ch1=0x0C, ch2=0x0C -> master mute+vol, L/R vol)
    composite_desc.extend_from_slice(&[
        18, 0x24, 0x06, 2, 1,
        0x0F, 0, 0, 0, // master: mute RW (0x03) + vol RW (0x0C)
        0x0C, 0, 0, 0, // ch1: vol RW
        0x0C, 0, 0, 0, // ch2: vol RW
        0,
    ]);
    // Playback Output Terminal (id=3, Headphones 0x0302, bSourceID=2)
    composite_desc.extend_from_slice(&[12, 0x24, 0x03, 3, 0x02, 0x03, 0, 2, 10, 0, 0, 0]);
    // Interface 1 Alt 0: AudioStreaming zero-bandwidth
    composite_desc.extend_from_slice(&[9, 0x04, 1, 0, 0, 0x01, 0x02, 0x20, 0]);
    // Interface 1 Alt 1: AudioStreaming 24-in-32 PCM
    composite_desc.extend_from_slice(&[9, 0x04, 1, 1, 1, 0x01, 0x02, 0x20, 0]);
    // AS_GENERAL (terminal=1, format_type=1, formats=PCM(1), channels=2)
    composite_desc.extend_from_slice(&[16, 0x24, 0x01, 1, 0, 1, 1, 0, 0, 0, 2, 3, 0, 0, 0, 0]);
    // FORMAT_TYPE I (subslot=4, bitres=24)
    composite_desc.extend_from_slice(&[6, 0x24, 0x02, 1, 4, 24]);
    // ISO OUT Endpoint 0x01 (maxPacket=1024, bInterval=1)
    composite_desc.extend_from_slice(&[7, 0x05, 0x01, 0x05, 0x00, 0x04, 1]);
    let total_len = (composite_desc.len() as u16).to_le_bytes();
    composite_desc[2] = total_len[0];
    composite_desc[3] = total_len[1];

    let topology = parse_uac_descriptors(&composite_desc).unwrap();
    let playback_fu = resolve_playback_volume_feature_unit(&topology)
        .expect("must resolve playback FEATURE_UNIT");
    assert_eq!(
        playback_fu.unit_id, 2,
        "must select playback FEATURE_UNIT id=2 and strictly exclude capture microphone FU id=5"
    );
    assert!(playback_fu.supports_volume());
    assert!(playback_fu.supports_mute());
    assert_eq!(playback_fu.volume_channels(), vec![0]);

    // Pure DDC descriptor (Playback InputTerminal 1 -> OutputTerminal 3 directly, NO playback FEATURE_UNIT)
    let mut ddc_desc: Vec<u8> = Vec::new();
    ddc_desc.extend_from_slice(&[9, 0x02, 0, 0, 2, 1, 0, 0x80, 50]);
    ddc_desc.extend_from_slice(&[9, 0x04, 0, 0, 0, 0x01, 0x01, 0x20, 0]);
    ddc_desc.extend_from_slice(&[9, 0x24, 0x01, 0x00, 0x02, 0x01, 0, 0, 0]);
    ddc_desc.extend_from_slice(&[8, 0x24, 0x0A, 10, 0x03, 0x03, 0, 0]);
    ddc_desc.extend_from_slice(&[17, 0x24, 0x02, 1, 0x01, 0x01, 0, 10, 2, 3, 0, 0, 0, 0, 0, 0, 0]);
    ddc_desc.extend_from_slice(&[12, 0x24, 0x03, 3, 0x05, 0x06, 0, 1, 10, 0, 0, 0]);
    ddc_desc.extend_from_slice(&[9, 0x04, 1, 0, 0, 0x01, 0x02, 0x20, 0]);
    ddc_desc.extend_from_slice(&[9, 0x04, 1, 1, 1, 0x01, 0x02, 0x20, 0]);
    ddc_desc.extend_from_slice(&[16, 0x24, 0x01, 1, 0, 1, 1, 0, 0, 0, 2, 3, 0, 0, 0, 0]);
    ddc_desc.extend_from_slice(&[6, 0x24, 0x02, 1, 4, 24]);
    ddc_desc.extend_from_slice(&[7, 0x05, 0x01, 0x05, 0x00, 0x04, 1]);
    let ddc_len = (ddc_desc.len() as u16).to_le_bytes();
    ddc_desc[2] = ddc_len[0];
    ddc_desc[3] = ddc_len[1];
    let ddc_topo = parse_uac_descriptors(&ddc_desc).unwrap();
    assert!(
        resolve_playback_volume_feature_unit(&ddc_topo).is_none(),
        "pure digital DDC without playback FEATURE_UNIT must report unsupported"
    );

    // UAC2 GET_RANGE parsing (1 subrange: -64.0 dB .. 0.0 dB, step 0.5 dB = 128 raw)
    let mut uac2_range_buf = Vec::new();
    uac2_range_buf.extend_from_slice(&1u16.to_le_bytes()); // wNumSubRanges = 1
    uac2_range_buf.extend_from_slice(&(-16_384i16).to_le_bytes()); // -64.0 dB
    uac2_range_buf.extend_from_slice(&0i16.to_le_bytes()); // 0.0 dB
    uac2_range_buf.extend_from_slice(&128u16.to_le_bytes()); // 0.5 dB step
    let parsed_uac2 = parse_uac2_volume_range(&uac2_range_buf).unwrap();
    assert_eq!(parsed_uac2.min_raw, -16_384);
    assert_eq!(parsed_uac2.max_raw, 0);
    assert_eq!(parsed_uac2.res_raw, 128);
    assert!((uac_raw_to_db(parsed_uac2.min_raw) - (-64.0)).abs() < 0.01);
    assert_eq!(snap_uac_volume_raw(db_to_uac_raw(-18.2), parsed_uac2), -4_608); // snaps to -18.0 dB

    // UAC1 GET_MIN / GET_MAX / GET_RES parsing with -inf (0x8000) safety clamping
    let parsed_uac1 = parse_uac1_volume_range(
        &(-32_768i16).to_le_bytes(),
        &0i16.to_le_bytes(),
        &256u16.to_le_bytes(),
    )
    .unwrap();
    assert!(
        parsed_uac1.min_raw > i16::MIN,
        "UAC1 -inf (0x8000) min raw must clamp safely to finite minimum"
    );
    assert_eq!(parsed_uac1.max_raw, 0);
    assert_eq!(parsed_uac1.res_raw, 256);

    // First-plug hearing guard (-24.0 dB clamp) & per-VID:PID memory restoration across replug
    let tmp = tempdir().unwrap();
    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(
        tmp.path().join("files"),
        tmp.path().join("cache"),
        sink.clone(),
    )
    .unwrap();
    let vid: u16 = 0x2972;
    let pid: u16 = 0x0047;
    core.uac2
        .attach_with_descriptors(-1, vid, pid, "Test USB Dongle".to_string(), &composite_desc)
        .unwrap();
    let mock_range = UacHardwareVolumeRange {
        min_raw: -16_384, // -64.0 dB
        max_raw: 0,       // 0.0 dB
        res_raw: 128,     // 0.5 dB
    };
    core.uac2
        .configure_mock_hw_volume_for_test(mock_range, 0, true)
        .unwrap(); // Dongle powers on at dangerous 0.0 dB full scale

    let attach_info = core.apply_usb_hw_volume_policy_on_attach(vid, pid);
    assert!(attach_info.hw_volume.supported);
    assert!(
        attach_info.hw_volume.safety_clamped_on_attach,
        "first-plug 0.0 dB dongle must trigger hearing guard clamp"
    );
    assert!(
        (attach_info.hw_volume.current_db - (-24.0)).abs() < 0.51,
        "expected safe clamp near -24.0 dB, got {}",
        attach_info.hw_volume.current_db
    );

    // User sets comfortable -15.0 dB via command, detaches, and replugs same VID:PID -> must restore -15.0 dB
    let updated_json = core
        .dispatch_command("uac_set_hw_volume", &json!({ "volumeDb": -15.0 }).to_string())
        .unwrap();
    assert!((updated_json["currentDb"].as_f64().unwrap() - (-15.0)).abs() < 0.51);

    core.detach_usb_dac().unwrap();
    core.uac2
        .attach_with_descriptors(-1, vid, pid, "Test USB Dongle".to_string(), &composite_desc)
        .unwrap();
    core.uac2
        .configure_mock_hw_volume_for_test(mock_range, 0, true)
        .unwrap();
    let replug_info = core.apply_usb_hw_volume_policy_on_attach(vid, pid);
    assert!(
        !replug_info.hw_volume.safety_clamped_on_attach,
        "known VID:PID should restore remembered volume without re-triggering first-plug clamp"
    );
    assert!(
        (replug_info.hw_volume.current_db - (-15.0)).abs() < 0.51,
        "expected restored -15.0 dB on replug, got {}",
        replug_info.hw_volume.current_db
    );
}

#[test]
fn v8_booklet_pdf_online_lyrics_cache_offset_lrc_export_sleep_timer_omni_search() {
    use crate::audio::gapless_cue::{
        GracefulStopState, GRACEFUL_STOP_AFTER_ALBUM, GRACEFUL_STOP_AFTER_TRACK,
        GRACEFUL_STOP_TIMER_15, GRACEFUL_STOP_TIMER_45, GRACEFUL_STOP_TIMER_90,
    };
    use crate::forensic::media_assets::{
        build_track_lyric_cache_key, lyrics_cache_file_path, scan_booklet_pdfs,
    };

    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_root = tmp.path().join("Music");
    let album_dir = music_root.join("Miles Davis - Kind of Blue");
    let booklet_dir = album_dir.join("Booklet");
    fs::create_dir_all(&files_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::create_dir_all(&booklet_dir).unwrap();

    // 1. Booklet.pdf discovery: accepts valid `%PDF-` file, rejects AppleDouble `._*` and non-PDF fakes
    let valid_pdf = booklet_dir.join("Digital_Booklet.pdf");
    let mut pdf_bytes = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n".to_vec();
    pdf_bytes.resize(2048, b' ');
    pdf_bytes.extend_from_slice(b"\n%%EOF\n");
    fs::write(&valid_pdf, &pdf_bytes).unwrap();
    let mut fake_apple = b"%PDF-1.7\n".to_vec();
    fake_apple.resize(2048, b' ');
    fs::write(booklet_dir.join("._Digital_Booklet.pdf"), &fake_apple).unwrap();
    let mut fake_hdr = b"NOT_A_PDF_HEADER".to_vec();
    fake_hdr.resize(2048, b' ');
    fs::write(booklet_dir.join("Corrupted.pdf"), &fake_hdr).unwrap();

    let found_pdfs = scan_booklet_pdfs(&album_dir);
    assert_eq!(found_pdfs.len(), 1);
    assert_eq!(found_pdfs[0].file_name, "Digital_Booklet.pdf");

    // 2. Scan track + seed private lyrics_cache + verify forensic_media_assets, offset persistence, and .lrc export
    let audio_file = album_dir.join("01 So What.wav");
    write_synthetic_wav_16bit_44k1(&audio_file, 8_820);
    let audio_bytes_before = fs::read(&audio_file).unwrap();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir.clone(), cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_root] }).to_string())
        .unwrap();
    let tracks = core.db.list_all_local_tracks(None, None).unwrap();
    assert_eq!(tracks.len(), 1);
    let tr = &tracks[0];

    let cache_key = build_track_lyric_cache_key(
        &tr.id,
        &tr.file_path,
        Some(tr.track_no),
        Some(&tr.title),
        Some(&tr.artist),
    );
    let cache_lrc_path = lyrics_cache_file_path(&files_dir, &cache_key);
    fs::create_dir_all(cache_lrc_path.parent().unwrap()).unwrap();
    fs::write(
        &cache_lrc_path,
        "[00:01.00]So What intro\n[00:05.50]Miles trumpet solo\n",
    )
    .unwrap();

    // Persist +1.5s lyric offset
    let off_res = core
        .dispatch_command(
            "lyrics_set_offset",
            &json!({ "trackId": tr.id, "offsetMs": 1500 }).to_string(),
        )
        .unwrap();
    assert_eq!(off_res["offsetMs"], json!(1500));

    let assets = core
        .dispatch_command(
            "forensic_media_assets",
            &json!({ "trackId": tr.id, "filePath": tr.file_path }).to_string(),
        )
        .unwrap();
    assert_eq!(assets["lyricSource"], json!("onlineCache"));
    assert_eq!(assets["lyricOffsetMs"], json!(1500));
    assert_eq!(assets["canSaveLrcToAlbum"], json!(true));
    assert_eq!(assets["syncedLyrics"].as_array().unwrap().len(), 2);
    assert_eq!(assets["bookletPdfs"].as_array().unwrap().len(), 1);

    // Export cached .lrc sidecar into album directory without touching the lossless audio file
    let save_res = core
        .dispatch_command(
            "lyrics_save_to_album",
            &json!({
                "trackId": tr.id,
                "filePath": tr.file_path,
                "title": tr.title,
                "artist": tr.artist,
                "trackNo": tr.track_no
            })
            .to_string(),
        )
        .unwrap();
    let saved_lrc_path = std::path::PathBuf::from(save_res["savedPath"].as_str().unwrap());
    assert!(saved_lrc_path.is_file());
    assert!(fs::read_to_string(&saved_lrc_path)
        .unwrap()
        .contains("Miles trumpet solo"));
    assert_eq!(
        fs::read(&audio_file).unwrap(),
        audio_bytes_before,
        "saving .lrc sidecar must never modify the lossless audio source file"
    );

    // 3. Sleep Timer state machine: timer15 / timer45 / timer90 / afterTrack / afterAlbum
    let mut same_album_next = tr.clone();
    same_album_next.id = "same-album-next".to_string();
    let mut other_album_next = tr.clone();
    other_album_next.id = "other-album-next".to_string();
    other_album_next.album_id = "different-album-id".to_string();

    let mut gs = GracefulStopState::new();
    gs.set_mode("timer15", 1_000);
    assert_eq!(gs.mode(), GRACEFUL_STOP_TIMER_15);
    assert_eq!(gs.target_at(), Some(1_900));
    assert!(!gs.should_stop_at_track_end(tr, Some(&same_album_next), false, 1_899));
    assert!(gs.should_stop_at_track_end(tr, Some(&same_album_next), false, 1_900));

    gs.set_mode("timer45", 1_000);
    assert_eq!(gs.mode(), GRACEFUL_STOP_TIMER_45);
    assert_eq!(gs.target_at(), Some(3_700));

    gs.set_mode("timer90", 1_000);
    assert_eq!(gs.mode(), GRACEFUL_STOP_TIMER_90);
    assert_eq!(gs.target_at(), Some(6_400));

    gs.set_mode("afterTrack", 1_000);
    assert_eq!(gs.mode(), GRACEFUL_STOP_AFTER_TRACK);
    assert!(gs.should_stop_at_track_end(tr, Some(&same_album_next), false, 1_005));

    gs.set_mode("afterAlbum", 1_000);
    assert_eq!(gs.mode(), GRACEFUL_STOP_AFTER_ALBUM);
    assert!(!gs.should_stop_at_track_end(tr, Some(&same_album_next), false, 1_005));
    assert!(gs.should_stop_at_track_end(tr, Some(&other_album_next), false, 1_005));
    assert!(gs.should_stop_at_track_end(tr, Some(&same_album_next), true, 1_005));

    // 4. Cross-dimensional omni search returns grouped Artists, Albums, and Tracks
    let omni = core
        .dispatch_command("library_search_omni", &json!({ "query": "Miles" }).to_string())
        .unwrap();
    assert_eq!(omni["artistsTotal"], json!(1));
    assert_eq!(omni["albumsTotal"], json!(1));
    assert_eq!(omni["tracksTotal"], json!(1));
}

// ============================================================================
// v9.0.0 Bidirectional Wireless Streaming, PC Home Library, ABX & Rip Log Suite
// ============================================================================

#[test]
fn v9_lan_28920_album_cover_http206_range_stream_and_favorites_sync() {
    use crate::ecosystem::lan_sync::{
        LanSyncServer, LAN_PIN_HEADER, LAN_PROTOCOL_VERSION, LIBRARY_FAVORITES_SYNCED_EVENT,
    };

    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_root = tmp.path().join("Music");
    fs::create_dir_all(&files_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();
    fs::create_dir_all(&music_root).unwrap();

    // 1. Standalone album with real WAV + valid PNG cover
    let jazz_dir = music_root.join("Miles Davis").join("Kind of Blue");
    fs::create_dir_all(&jazz_dir).unwrap();
    let wav_path = jazz_dir.join("01 So What.wav");
    write_synthetic_wav_16bit_44k1(&wav_path, 44_100 * 2);
    let wav_bytes = fs::read(&wav_path).unwrap();
    let mut cover_png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    cover_png.resize(2048, 0x42);
    fs::write(jazz_dir.join("cover.png"), &cover_png).unwrap();

    // 2. Virtual CUE album to verify /api/stream WAV slice support
    let cue_dir = music_root.join("Karajan - Mahler 5");
    fs::create_dir_all(&cue_dir).unwrap();
    let backing_wav = cue_dir.join("disc.wav");
    write_synthetic_wav_16bit_44k1(&backing_wav, 44_100 * 6);
    fs::write(
        cue_dir.join("disc.cue"),
        concat!(
            "PERFORMER \"Herbert von Karajan\"\n",
            "TITLE \"Mahler Symphony No. 5\"\n",
            "FILE \"disc.wav\" WAVE\n",
            "  TRACK 01 AUDIO\n",
            "    TITLE \"I. Trauermarsch\"\n",
            "    INDEX 01 00:00:00\n",
            "  TRACK 02 AUDIO\n",
            "    TITLE \"II. Sturmisch bewegt\"\n",
            "    INDEX 01 00:03:00\n",
        ),
    )
    .unwrap();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_root] }).to_string())
        .unwrap();

    let server = LanSyncServer::new(sink.clone());
    server.set_database(core.db.clone());
    server.set_device_identity(Some("FiiO M21 v9"), Some("dap-v9-test"));

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let st = server
            .start_with_discovery_port(music_root.clone(), 0, Some(0), None)
            .await
            .unwrap();
        let port = st.listen_port;
        let pin = server.pairing_pin();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // A. GET /api/library via ?pin= includes relativeDir == relativePath, folderName, hasCover
        let lib: serde_json::Value = client
            .get(format!("http://127.0.0.1:{port}/api/library?pin={pin}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lib["protocolVersion"], json!(LAN_PROTOCOL_VERSION));
        let albums = lib["albums"].as_array().unwrap();
        assert_eq!(albums.len(), 2);
        let jazz_alb = albums
            .iter()
            .find(|a| a["folderName"] == json!("Kind of Blue"))
            .expect("Kind of Blue album must report folderName");
        assert_eq!(jazz_alb["relativeDir"], jazz_alb["relativePath"]);
        assert_eq!(jazz_alb["relativePath"], json!("Miles Davis/Kind of Blue"));
        assert_eq!(jazz_alb["hasCover"], json!(true));
        let jazz_id = jazz_alb["id"].as_str().unwrap().to_string();

        // B. GET /api/album?id=<albumId> returns complete track metadata
        let detail: serde_json::Value = client
            .get(format!("http://127.0.0.1:{port}/api/album?id={jazz_id}&pin={pin}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["ok"], json!(true));
        let tracks = detail["tracks"].as_array().unwrap();
        assert_eq!(tracks.len(), 1);
        let track_id = tracks[0]["id"].as_str().unwrap().to_string();
        assert_eq!(tracks[0]["sampleRate"], json!(44_100));
        assert_eq!(tracks[0]["bitDepth"], json!(16));
        assert_eq!(tracks[0]["sizeBytes"], json!(wav_bytes.len()));

        // C. GET /api/cover?albumId=<albumId>&pin=<pin> streams exact PNG cover bytes
        let cov_resp = client
            .get(format!("http://127.0.0.1:{port}/api/cover?albumId={jazz_id}&pin={pin}"))
            .send()
            .await
            .unwrap();
        assert_eq!(cov_resp.status().as_u16(), 200);
        assert_eq!(
            cov_resp.headers().get(reqwest::header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        let cov_bytes = cov_resp.bytes().await.unwrap();
        assert_eq!(cov_bytes.as_ref(), cover_png.as_slice());

        // D. GET /api/stream?trackId=<id> supports HTTP 200 full + HTTP 206 Range + HTTP 416
        let full_resp = client
            .get(format!("http://127.0.0.1:{port}/api/stream?trackId={track_id}"))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(full_resp.status().as_u16(), 200);
        assert_eq!(full_resp.headers().get("accept-ranges").unwrap(), "bytes");
        assert_eq!(full_resp.bytes().await.unwrap().as_ref(), wav_bytes.as_slice());

        let part_resp = client
            .get(format!("http://127.0.0.1:{port}/api/stream?trackId={track_id}&pin={pin}"))
            .header(reqwest::header::RANGE, "bytes=44-1067")
            .send()
            .await
            .unwrap();
        assert_eq!(part_resp.status().as_u16(), 206);
        assert_eq!(
            part_resp.headers().get("content-range").unwrap().to_str().unwrap(),
            format!("bytes 44-1067/{}", wav_bytes.len())
        );
        assert_eq!(part_resp.bytes().await.unwrap().as_ref(), &wav_bytes[44..=1067]);

        let bad_range = client
            .get(format!("http://127.0.0.1:{port}/api/stream?trackId={track_id}&pin={pin}"))
            .header(reqwest::header::RANGE, format!("bytes={}-", wav_bytes.len() + 100))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_range.status().as_u16(), 416);

        // E. Virtual CUE track streams as bit-exact WAV slice with HTTP 206 support
        let cue_alb = albums
            .iter()
            .find(|a| a["folderName"] == json!("Karajan - Mahler 5"))
            .unwrap();
        let cue_detail: serde_json::Value = client
            .get(format!(
                "http://127.0.0.1:{port}/api/album?id={}&pin={pin}",
                cue_alb["id"].as_str().unwrap()
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let cue_t2_id = cue_detail["tracks"][1]["id"].as_str().unwrap();
        let cue_slice_resp = client
            .get(format!("http://127.0.0.1:{port}/api/stream?trackId={cue_t2_id}&pin={pin}"))
            .header(reqwest::header::RANGE, "bytes=0-127")
            .send()
            .await
            .unwrap();
        assert_eq!(cue_slice_resp.status().as_u16(), 206);
        let cue_slice = cue_slice_resp.bytes().await.unwrap();
        assert_eq!(&cue_slice[0..4], b"RIFF");
        assert_eq!(&cue_slice[8..12], b"WAVE");
        assert_eq!(cue_slice.len(), 128);

        // F. POST /api/favorites/sync merges incoming tracks/albums and emits library:favorites-synced
        let fav_resp: serde_json::Value = client
            .post(format!("http://127.0.0.1:{port}/api/favorites/sync"))
            .header(LAN_PIN_HEADER, &pin)
            .json(&json!({
                "tracks": [{ "relativePath": "Miles Davis/Kind of Blue/01 So What.wav", "title": "So What" }],
                "albums": [{ "relativePath": "Miles Davis/Kind of Blue", "title": "Kind of Blue" }]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(fav_resp["ok"], json!(true));
        assert_eq!(fav_resp["addedTracks"], json!(1));
        assert_eq!(fav_resp["addedAlbums"], json!(1));
        assert_eq!(fav_resp["tracks"].as_array().unwrap().len(), 1);
        assert_eq!(fav_resp["albums"].as_array().unwrap().len(), 1);
        assert!(
            sink.topics().iter().any(|t| t == LIBRARY_FAVORITES_SYNCED_EVENT),
            "favorites sync must broadcast library:favorites-synced"
        );

        let _ = server.stop();
    });
}

#[test]
fn v9_pc_home_library_28930_discovery_streaming_and_offline_album_download() {
    use crate::audio::decoder::{AudioDecoder, DecoderOpenOptions};
    use crate::audio::progressive_source::{ProgressiveCloudStager, ProgressiveStageRequest};
    use crate::ecosystem::lan_sync::LanSyncServer;
    use crate::ecosystem::pc_home_client::{PC_BEACON_MAGIC, PC_DISCOVER_PROBE_MAGIC};

    let tmp = tempdir().unwrap();
    let pc_files = tmp.path().join("pc_files");
    let pc_cache = tmp.path().join("pc_cache");
    let pc_music = tmp.path().join("PCMusic");
    let dap_files = tmp.path().join("dap_files");
    let dap_cache = tmp.path().join("dap_cache");
    let dap_music = tmp.path().join("DapMusic");
    for d in [&pc_files, &pc_cache, &pc_music, &dap_files, &dap_cache, &dap_music] {
        fs::create_dir_all(d).unwrap();
    }

    // Seed PC Home Library album with 2 WAV tracks + cover
    let pc_alb_dir = pc_music.join("Bill Evans").join("Sunday at the Village Vanguard");
    fs::create_dir_all(&pc_alb_dir).unwrap();
    let t1 = pc_alb_dir.join("01 Gloria's Step.wav");
    let t2 = pc_alb_dir.join("02 My Man's Gone Now.wav");
    write_synthetic_wav_16bit_44k1(&t1, 44_100 * 2);
    write_synthetic_wav_16bit_44k1(&t2, 44_100);
    let mut cov_jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
    cov_jpg.resize(2048, 0x55);
    fs::write(pc_alb_dir.join("cover.jpg"), &cov_jpg).unwrap();

    let pc_sink = Arc::new(CaptureSink::new());
    let pc_core = AppCore::new_in_memory(pc_files, pc_cache, pc_sink.clone()).unwrap();
    pc_core
        .dispatch_command("library_scan", &json!({ "roots": [&pc_music] }).to_string())
        .unwrap();

    let pc_server = LanSyncServer::new(pc_sink.clone());
    pc_server.set_database(pc_core.db.clone());
    pc_server.set_device_identity(Some("Studio PC Tower"), Some("pc-home-001"));

    let dap_sink = Arc::new(CaptureSink::new());
    let dap_core = AppCore::new_in_memory(dap_files, dap_cache.clone(), dap_sink.clone()).unwrap();

    dap_core.runtime.block_on(async {
        let st = pc_server
            .start_with_discovery_port(pc_music.clone(), 0, None, None)
            .await
            .unwrap();
        let http_port = st.listen_port;
        let pin = pc_server.pairing_pin();

        // Spawn mock PC UDP :28931 responder advertising HIRESDESK_PC_V1
        let udp_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_port = udp_sock.local_addr().unwrap().port();
        let udp_task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            for _ in 0..4 {
                if let Ok((n, peer)) = udp_sock.recv_from(&mut buf).await {
                    if buf[..n].starts_with(PC_DISCOVER_PROBE_MAGIC) {
                        let reply = json!({
                            "magic": PC_BEACON_MAGIC,
                            "deviceName": "Studio PC Tower",
                            "deviceId": "pc-home-001",
                            "httpPort": http_port,
                            "protocolVersion": 1,
                        });
                        let _ = udp_sock.send_to(reply.to_string().as_bytes(), peer).await;
                    }
                }
            }
        });

        // 1. UDP Discovery finds our mock PC
        let discovered = dap_core
            .pc_home
            .discover_pcs_sync(udp_port, std::time::Duration::from_millis(350))
            .unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].device_name, "Studio PC Tower");
        assert_eq!(discovered[0].http_port, http_port);
        udp_task.abort();

        // 2. Pair + encrypt credentials in kv_secrets + fetch PC library
        let snap = dap_core
            .pc_home
            .connect_and_fetch_library("127.0.0.1", Some(http_port), &pin, Some("Studio PC Tower"))
            .await
            .unwrap();
        assert!(snap.connected);
        assert_eq!(snap.albums.len(), 1);
        let pc_album = &snap.albums[0];
        assert!(pc_album.cover_url.as_deref().unwrap().contains("/api/cover"));
        assert!(dap_core.pc_home.load_saved_pairing().is_some());

        // 3. Fetch PC album tracks & verify progressive MediaSource HTTP 206 streaming + seek
        let detail = dap_core.pc_home.fetch_album_detail(&pc_album.id).await.unwrap();
        assert_eq!(detail.tracks.len(), 2);
        let stager = ProgressiveCloudStager::new(dap_cache.join("pc_prog_test")).unwrap();
        let req = ProgressiveStageRequest::new("pc_stream_t1", detail.tracks[0].stream_url.clone())
            .with_filename(detail.tracks[0].file_name.clone())
            .with_http_client(dap_core.pc_home.lan_http_client());
        let session = stager.start_or_attach(req).await.unwrap();
        session
            .wait_ready_timeout(std::time::Duration::from_secs(5))
            .await
            .unwrap();
        let mut dec = AudioDecoder::open(&session.staged_path(), &DecoderOpenOptions::default()).unwrap();
        assert_eq!(dec.spec().source_sample_rate, 44_100);
        assert!(dec.seek_secs(0.5).is_ok());
        let mut pcm_buf = vec![0u8; 4096];
        assert!(dec.pull_bytes(&mut pcm_buf).unwrap() > 0);

        // 4. 1-tap offline cache `下载至本机` writes Artist/Album + cover & imports into DAP DB
        let dl_res = dap_core
            .pc_home
            .download_album_to_local(&pc_album.id, &dap_music)
            .await
            .unwrap();
        assert_eq!(dl_res.downloaded_tracks, 2);
        assert!(dl_res.cover_saved);
        assert!(Path::new(&dl_res.dest_dir).join("cover.jpg").is_file());
        dap_core
            .library
            .scan_roots(&[std::path::PathBuf::from(&dl_res.dest_dir)])
            .unwrap();
        let imported = dap_core.db.list_local_albums(None, None, false).unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].track_count, 2);

        let _ = pc_server.stop();
    });
}

#[test]
fn v9_bilingual_lrc_20ms_cluster_and_multi_encoding_rip_log_decoder() {
    use crate::forensic::media_assets::{parse_lrc_text, scan_album_rip_logs};
    use encoding_rs::{GB18030, SHIFT_JIS};

    // 1. Bilingual LRC: timestamps within <= 20ms coalesce into ONE paired line; > 20ms stay separate
    let lrc = concat!(
        "[00:12.000]You are my sunshine\n",
        "[00:12.018]你是我的阳光\n",
        "[00:15.500]Second lyric line\n",
        "[00:15.550]Separate line at +50ms\n",
    );
    let (synced, plain) = parse_lrc_text(lrc);
    assert!(plain.is_none());
    assert_eq!(synced.len(), 3);
    assert_eq!(synced[0].text, "You are my sunshine\n你是我的阳光");
    assert_eq!(synced[1].text, "Second lyric line");
    assert_eq!(synced[2].text, "Separate line at +50ms");

    // 2. Multi-encoding EAC / XLD `.log` rip log discovery & decoding
    let dir = tempdir().unwrap();

    // UTF-16LE with BOM (classic Exact Audio Copy log)
    let eac_text = "Exact Audio Copy V1.6 from 23. October 2020\r\nEAC extraction logfile\r\n专辑：测试无损\r\n";
    let mut utf16le_bytes = vec![0xFFu8, 0xFEu8];
    for u in eac_text.encode_utf16() {
        utf16le_bytes.extend_from_slice(&u.to_le_bytes());
    }
    fs::write(dir.path().join("01_EAC_UTF16LE.log"), &utf16le_bytes).unwrap();

    // UTF-8 XLD log
    let xld_text = "X Lossless Decoder version 20240101\nXLD extraction logfile\nAll tracks accurately ripped\n";
    fs::write(dir.path().join("02_XLD_UTF8.log"), xld_text.as_bytes()).unwrap();

    // GB18030 Chinese log
    let (gb_bytes, _, _) = GB18030.encode("CUERipper 抓轨日志 中文编码检测通过\n");
    fs::write(dir.path().join("03_GB18030.log"), gb_bytes.as_ref()).unwrap();

    // Shift-JIS Japanese log
    let (sjis_bytes, _, _) = SHIFT_JIS.encode("Exact Audio Copy 日本語テストかなカナ\n");
    fs::write(dir.path().join("04_SJIS.log"), sjis_bytes.as_ref()).unwrap();

    let logs = scan_album_rip_logs(dir.path());
    assert_eq!(logs.len(), 4);
    assert_eq!(logs[0].ripper, "EAC");
    assert_eq!(logs[0].encoding, "UTF-16LE");
    assert!(logs[0].content.contains("专辑：测试无损"));
    assert_eq!(logs[1].ripper, "XLD");
    assert_eq!(logs[1].encoding, "UTF-8");
    assert_eq!(logs[2].ripper, "CUERipper");
    assert_eq!(logs[2].encoding, "GB18030");
    assert!(logs[2].content.contains("抓轨日志"));
    assert_eq!(logs[3].encoding, "Shift-JIS");
    assert!(logs[3].content.contains("日本語テスト"));
}

#[test]
fn v9_abx_double_blind_state_machine_trials_hits_and_reveal() {
    use crate::audio::ab_compare::AbComparator;

    let mut track_a = crate::models::LocalTrack::default();
    track_a.id = "track-a".to_string();
    track_a.title = "So What (1st Press CD)".to_string();
    track_a.file_path = "/music/cd/01.flac".to_string();
    track_a.format = "FLAC".to_string();
    track_a.sample_rate = 44_100;
    track_a.bit_depth = 16;
    track_a.duration_secs = 300.0;

    let mut track_b = track_a.clone();
    track_b.id = "track-b".to_string();
    track_b.title = "So What (24/192 Master)".to_string();
    track_b.file_path = "/music/hires/01.flac".to_string();
    track_b.sample_rate = 192_000;
    track_b.bit_depth = 24;

    let mut cmp = AbComparator::new();
    cmp.set_track_a(track_a, Some("CD".to_string()), true);
    cmp.set_track_b(track_b, Some("Hi-Res".to_string()), true);

    // Enable ABX double-blind mode -> hidden X never leaked while blind
    let enter_plan = cmp.set_abx_mode(true, 42.5).unwrap().unwrap();
    assert!(enter_plan.state.abx_mode);
    assert_eq!(enter_plan.state.abx_active_source, "X");
    assert_eq!(enter_plan.state.abx_revealed_x, None);
    assert!((enter_plan.seek_position_secs - 42.5).abs() < 1e-6);

    // Force hidden X = "B" deterministically for trial 1 (hit) and trial 2 (miss)
    cmp.set_abx_hidden_for_test("B");
    let p_a = cmp.plan_switch_to("A", 50.0).unwrap();
    assert_eq!(p_a.target_slot, "A");
    assert_eq!(p_a.state.abx_active_source, "A");
    let p_x = cmp.plan_switch_to("X", 51.0).unwrap();
    assert_eq!(p_x.target_slot, "B");
    assert_eq!(p_x.state.abx_active_source, "X");
    assert_eq!(p_x.state.abx_revealed_x, None);

    // Trial 1: guess "B" -> hit (1 / 1)
    let (st1, _) = cmp.submit_abx_guess("B", 52.0).unwrap();
    assert_eq!(st1.abx_trials, 1);
    assert_eq!(st1.abx_hits, 1);
    assert_eq!(st1.abx_last_guess_correct, Some(true));

    // Trial 2: force hidden X = "A", guess "B" -> miss (1 / 2)
    cmp.set_abx_hidden_for_test("A");
    let (st2, _) = cmp.submit_abx_guess("B", 53.0).unwrap();
    assert_eq!(st2.abx_trials, 2);
    assert_eq!(st2.abx_hits, 1);
    assert_eq!(st2.abx_last_guess_correct, Some(false));

    // Reveal exposes current hidden X cleanly
    cmp.set_abx_hidden_for_test("B");
    let rev = cmp.reveal();
    assert!(rev.blind_revealed);
    assert_eq!(rev.abx_revealed_x.as_deref(), Some("B"));

    // Reset clears trials/hits/reveal cleanly
    let (rst, _) = cmp.reset_abx(55.0).unwrap();
    assert_eq!(rst.abx_trials, 0);
    assert_eq!(rst.abx_hits, 0);
    assert_eq!(rst.abx_revealed_x, None);
    assert_eq!(rst.abx_last_guess_correct, None);
}

// ============================================================================
// v10.0.0 (Milestone X) Wireless DSD, HiRes Handoff, Album DR, DFF->DSF & Curation
// ============================================================================

fn write_synthetic_dsf_stereo(path: &Path, dsd_rate: u32, bytes_per_ch: usize) {
    let block_size = 4096usize;
    let superblocks = bytes_per_ch.div_ceil(block_size);
    let data_payload = (superblocks * block_size * 2) as u64;
    let total_size = 92 + data_payload;
    let sample_count = (bytes_per_ch as u64) * 8;
    let mut buf = Vec::with_capacity(total_size as usize);
    buf.extend_from_slice(b"DSD ");
    buf.extend_from_slice(&28u64.to_le_bytes());
    buf.extend_from_slice(&total_size.to_le_bytes());
    buf.extend_from_slice(&0u64.to_le_bytes());
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&52u64.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&2u32.to_le_bytes());
    buf.extend_from_slice(&2u32.to_le_bytes());
    buf.extend_from_slice(&dsd_rate.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&sample_count.to_le_bytes());
    buf.extend_from_slice(&(block_size as u32).to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&(12 + data_payload).to_le_bytes());
    for sb in 0..superblocks {
        for ch in 0..2usize {
            for i in 0..block_size {
                let idx = sb * block_size + i;
                if idx < bytes_per_ch {
                    let v = ((idx.wrapping_mul(13).wrapping_add(ch * 37) ^ 0x5A) & 0xFF) as u8;
                    buf.push(v);
                } else {
                    buf.push(0x69);
                }
            }
        }
    }
    fs::write(path, buf).unwrap();
}

fn write_synthetic_dff_stereo(
    path: &Path,
    dsd_rate: u32,
    bytes_per_ch: usize,
    title: Option<&str>,
    artist: Option<&str>,
) {
    let mut prop_body = Vec::new();
    prop_body.extend_from_slice(b"SND ");
    prop_body.extend_from_slice(b"FS  ");
    prop_body.extend_from_slice(&4u64.to_be_bytes());
    prop_body.extend_from_slice(&dsd_rate.to_be_bytes());
    prop_body.extend_from_slice(b"CHNL");
    prop_body.extend_from_slice(&10u64.to_be_bytes());
    prop_body.extend_from_slice(&2u16.to_be_bytes());
    prop_body.extend_from_slice(b"SLFTSRGT");
    prop_body.extend_from_slice(b"CMPR");
    prop_body.extend_from_slice(&4u64.to_be_bytes());
    prop_body.extend_from_slice(b"DSD ");

    let mut diin_body = Vec::new();
    if let Some(t) = title {
        let tb = t.as_bytes();
        let sz = (4 + tb.len()) as u64;
        diin_body.extend_from_slice(b"DITI");
        diin_body.extend_from_slice(&sz.to_be_bytes());
        diin_body.extend_from_slice(&(tb.len() as u32).to_be_bytes());
        diin_body.extend_from_slice(tb);
        if (sz & 1) == 1 {
            diin_body.push(0);
        }
    }
    if let Some(a) = artist {
        let ab = a.as_bytes();
        let sz = (4 + ab.len()) as u64;
        diin_body.extend_from_slice(b"DIAR");
        diin_body.extend_from_slice(&sz.to_be_bytes());
        diin_body.extend_from_slice(&(ab.len() as u32).to_be_bytes());
        diin_body.extend_from_slice(ab);
        if (sz & 1) == 1 {
            diin_body.push(0);
        }
    }

    let mut dsd_payload = Vec::with_capacity(bytes_per_ch * 2);
    for i in 0..bytes_per_ch {
        let l = ((i.wrapping_mul(17).wrapping_add(3) ^ 0xA5) & 0xFF) as u8;
        let r = ((i.wrapping_mul(29).wrapping_add(11) ^ 0x3C) & 0xFF) as u8;
        dsd_payload.push(l);
        dsd_payload.push(r);
    }

    let mut inner = Vec::new();
    inner.extend_from_slice(b"DSD ");
    inner.extend_from_slice(b"PROP");
    inner.extend_from_slice(&(prop_body.len() as u64).to_be_bytes());
    inner.extend_from_slice(&prop_body);
    if !diin_body.is_empty() {
        inner.extend_from_slice(b"DIIN");
        inner.extend_from_slice(&(diin_body.len() as u64).to_be_bytes());
        inner.extend_from_slice(&diin_body);
    }
    inner.extend_from_slice(b"DSD ");
    inner.extend_from_slice(&(dsd_payload.len() as u64).to_be_bytes());
    inner.extend_from_slice(&dsd_payload);

    let mut out = Vec::with_capacity(12 + inner.len());
    out.extend_from_slice(b"FRM8");
    out.extend_from_slice(&(inner.len() as u64).to_be_bytes());
    out.extend_from_slice(&inner);
    fs::write(path, out).unwrap();
}

#[test]
fn v10_wireless_progressive_dsf_and_dff_streaming_and_playlist_sync() {
    use crate::audio::decoder::{AudioDecoder, DecoderOpenOptions, OutputSampleFormat};
    use crate::audio::dop_stream::{DOP_MARKER_EVEN, DOP_MARKER_ODD};
    use crate::audio::progressive_source::{ProgressiveCloudStager, ProgressiveStageRequest};
    use crate::ecosystem::lan_sync::{LanSyncServer, LAN_PIN_HEADER};

    let tmp = tempdir().unwrap();
    let pc_files = tmp.path().join("pc_files");
    let pc_cache = tmp.path().join("pc_cache");
    let pc_music = tmp.path().join("PCMusic");
    let dap_files = tmp.path().join("dap_files");
    let dap_cache = tmp.path().join("dap_cache");
    for d in [&pc_files, &pc_cache, &pc_music, &dap_files, &dap_cache] {
        fs::create_dir_all(d).unwrap();
    }

    let alb_dir = pc_music.join("Audiophile DSD").join("Master Sessions");
    fs::create_dir_all(&alb_dir).unwrap();
    let dsf_path = alb_dir.join("01 Studio Reference.dsf");
    let dff_path = alb_dir.join("02 Midnight DSD.dff");
    write_synthetic_dsf_stereo(&dsf_path, 2_822_400, 88_200);
    write_synthetic_dff_stereo(
        &dff_path,
        2_822_400,
        88_200,
        Some("Midnight DSD"),
        Some("Audiophile DSD"),
    );

    let pc_sink = Arc::new(CaptureSink::new());
    let pc_core = AppCore::new_in_memory(pc_files, pc_cache, pc_sink.clone()).unwrap();
    pc_core
        .dispatch_command("library_scan", &json!({ "roots": [&pc_music] }).to_string())
        .unwrap();
    let pc_albums = pc_core.db.list_local_albums(None, None, false).unwrap();
    assert_eq!(pc_albums.len(), 1);
    let pc_tracks = pc_core.db.get_album_tracks(&pc_albums[0].id).unwrap();
    assert_eq!(pc_tracks.len(), 2);

    let pl = pc_core.db.create_playlist("Late Night DSD").unwrap();
    let tids: Vec<String> = pc_tracks.iter().map(|t| t.id.clone()).collect();
    pc_core.db.replace_playlist_tracks(&pl.id, &tids).unwrap();

    let pc_server = LanSyncServer::new(pc_sink.clone());
    pc_server.set_database(pc_core.db.clone());
    pc_server.set_device_identity(Some("Reference PC"), Some("pc-v10-dsd"));

    let dap_sink = Arc::new(CaptureSink::new());
    let dap_core = AppCore::new_in_memory(dap_files, dap_cache.clone(), dap_sink.clone()).unwrap();

    dap_core.runtime.block_on(async {
        let st = pc_server
            .start_with_discovery_port(pc_music.clone(), 0, None, None)
            .await
            .unwrap();
        let port = st.listen_port;
        let pin = pc_server.pairing_pin();

        let snap = dap_core
            .pc_home
            .connect_and_fetch_library("127.0.0.1", Some(port), &pin, Some("Reference PC"))
            .await
            .unwrap();
        assert!(snap.connected);
        assert_eq!(snap.playlists.len(), 1);
        assert_eq!(snap.playlists[0].name, "Late Night DSD");
        assert_eq!(snap.playlists[0].tracks.len(), 2);

        let sync_res = dap_core.pc_home.sync_playlists_with_pc().await.unwrap();
        assert_eq!(sync_res["ok"], json!(true));
        assert_eq!(sync_res["pulledPlaylists"], json!(1));

        let dap_playlists = dap_core.db.list_playlists().unwrap();
        assert!(dap_playlists.iter().any(|p| p.name == "Late Night DSD"));

        let detail = dap_core
            .pc_home
            .fetch_album_detail(&snap.albums[0].id)
            .await
            .unwrap();
        let stager = ProgressiveCloudStager::new(dap_cache.join("dsd_prog_test")).unwrap();

        for tr in &detail.tracks {
            let req = ProgressiveStageRequest::new(format!("prog_{}", tr.id), tr.stream_url.clone())
                .with_filename(tr.file_name.clone())
                .with_http_client(dap_core.pc_home.lan_http_client());
            let session = stager.start_or_attach(req).await.unwrap();
            session
                .wait_ready_timeout(std::time::Duration::from_secs(5))
                .await
                .unwrap();

            let dop_opts = DecoderOpenOptions {
                dsd_output_mode: "dop".to_string(),
                bit_perfect_mode: true,
                direct_or_exclusive: true,
                hardware_supports_dop: true,
                hardware_supports_native_dsd: false,
                prefer_32bit_container: true,
                ..DecoderOpenOptions::default()
            };
            let mut dop_dec = AudioDecoder::open(&session.staged_path(), &dop_opts).unwrap();
            assert!(dop_dec.spec().is_dsd);
            assert!(dop_dec.spec().is_dop);
            assert_eq!(dop_dec.spec().output_format, OutputSampleFormat::Dop32Le);
            assert_eq!(dop_dec.spec().output_sample_rate, 176_400);
            let mut dop_buf = vec![0u8; 8 * 16];
            let n = dop_dec.pull_bytes(&mut dop_buf).unwrap();
            assert_eq!(n, dop_buf.len());
            assert_eq!(dop_buf[3], DOP_MARKER_EVEN);
            assert_eq!(dop_buf[7], DOP_MARKER_EVEN);
            assert_eq!(dop_buf[11], DOP_MARKER_ODD);
            assert_eq!(dop_buf[15], DOP_MARKER_ODD);
            assert!(dop_dec.seek_secs(0.05).is_ok());
            assert!(dop_dec.pull_bytes(&mut dop_buf).unwrap() > 0);

            let fir_opts = DecoderOpenOptions {
                dsd_output_mode: "pcm".to_string(),
                direct_or_exclusive: false,
                hardware_supports_dop: false,
                dsd_pcm_target_rate: 176_400,
                ..DecoderOpenOptions::default()
            };
            let mut fir_dec = AudioDecoder::open(&session.staged_path(), &fir_opts).unwrap();
            assert!(fir_dec.spec().is_dsd);
            assert!(!fir_dec.spec().is_dop);
            assert_eq!(fir_dec.spec().output_sample_rate, 176_400);
            let mut pcm_buf = vec![0u8; 4096];
            assert!(fir_dec.pull_bytes(&mut pcm_buf).unwrap() > 0);
        }

        let unauth = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/api/playlists"))
            .header(LAN_PIN_HEADER, "0000")
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        let _ = pc_server.stop();
    });
}

#[test]
fn v10_cross_device_hires_handoff_local_match_and_http206_stream() {
    use crate::ecosystem::lan_sync::LAN_PIN_HEADER;

    let tmp = tempdir().unwrap();
    let a_files = tmp.path().join("a_files");
    let a_cache = tmp.path().join("a_cache");
    let a_music = tmp.path().join("AMusic");
    let b_files = tmp.path().join("b_files");
    let b_cache = tmp.path().join("b_cache");
    let b_music = tmp.path().join("BMusic");
    for d in [&a_files, &a_cache, &a_music, &b_files, &b_cache, &b_music] {
        fs::create_dir_all(d).unwrap();
    }

    let a_shared = a_music.join("Bill Evans").join("Waltz for Debby");
    let a_excl = a_music.join("Reference Label").join("Exclusive Tape");
    let b_shared = b_music.join("Bill Evans").join("Waltz for Debby");
    for d in [&a_shared, &a_excl, &b_shared] {
        fs::create_dir_all(d).unwrap();
    }
    write_synthetic_wav_16bit_44k1(&a_shared.join("01 My Foolish Heart.wav"), 44_100 * 4);
    write_synthetic_wav_16bit_44k1(&b_shared.join("01 My Foolish Heart.wav"), 44_100 * 4);
    write_synthetic_wav_16bit_44k1(&a_excl.join("01 Solo Piano.wav"), 44_100 * 4);

    let sink_a = Arc::new(CaptureSink::new());
    let core_a = AppCore::new_in_memory(a_files, a_cache, sink_a.clone()).unwrap();
    core_a
        .dispatch_command("library_scan", &json!({ "roots": [&a_music] }).to_string())
        .unwrap();

    let sink_b = Arc::new(CaptureSink::new());
    let core_b = AppCore::new_in_memory(b_files, b_cache, sink_b.clone()).unwrap();
    core_b
        .dispatch_command("library_scan", &json!({ "roots": [&b_music] }).to_string())
        .unwrap();

    let (port_a, pin_a, port_b, pin_b) = core_a.runtime.block_on(async {
        let st_a = core_a
            .lan_sync
            .start_with_discovery_port(a_music.clone(), 0, None, None)
            .await
            .unwrap();
        let st_b = core_b
            .lan_sync
            .start_with_discovery_port(b_music.clone(), 0, None, None)
            .await
            .unwrap();
        (
            st_a.listen_port,
            core_a.lan_sync.pairing_pin(),
            st_b.listen_port,
            core_b.lan_sync.pairing_pin(),
        )
    });

    core_b
        .dispatch_command(
            "pc_library_connect",
            &json!({ "host": "127.0.0.1", "port": port_a, "pin": pin_a }).to_string(),
        )
        .unwrap();

    let a_albs = core_a.db.list_local_albums(None, None, false).unwrap();
    let shared_alb = a_albs.iter().find(|a| a.title.contains("Waltz")).unwrap();
    let shared_tracks = core_a.db.get_album_tracks(&shared_alb.id).unwrap();
    core_a.audio.play_queue(shared_tracks.clone(), 0).unwrap();
    core_a.audio.seek(1.5).unwrap();

    let client = reqwest::Client::new();
    let np_json: serde_json::Value = core_a.runtime.block_on(async {
        client
            .get(format!("http://127.0.0.1:{port_a}/api/now-playing"))
            .header(LAN_PIN_HEADER, &pin_a)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    });
    assert_eq!(np_json["ok"], json!(true));
    assert!(np_json["currentTrack"]["title"]
        .as_str()
        .unwrap()
        .contains("Foolish"));

    let pickup_res = core_b
        .dispatch_command("pc_library_handoff_from_pc", "{}")
        .unwrap();
    assert_eq!(pickup_res["ok"], json!(true));
    assert_eq!(pickup_res["deliveryMode"], json!("local"));
    assert!(pickup_res["positionSecs"].as_f64().unwrap() >= 1.2);

    let excl_alb = a_albs.iter().find(|a| a.title.contains("Exclusive")).unwrap();
    let excl_tracks = core_a.db.get_album_tracks(&excl_alb.id).unwrap();
    core_a.audio.play_queue(excl_tracks.clone(), 0).unwrap();
    core_a.audio.seek(1.0).unwrap();

    let handoff_wireless_res: serde_json::Value = core_a.runtime.block_on(async {
        let np: serde_json::Value = client
            .get(format!("http://127.0.0.1:{port_a}/api/now-playing"))
            .header(LAN_PIN_HEADER, &pin_a)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        client
            .post(format!("http://127.0.0.1:{port_b}/api/handoff"))
            .header(LAN_PIN_HEADER, &pin_b)
            .json(&json!({
                "positionSecs": 1.0,
                "autoPlay": true,
                "loopMode": "list",
                "sourceBaseUrl": format!("http://127.0.0.1:{port_a}"),
                "sourcePin": pin_a,
                "currentTrack": np["currentTrack"],
                "queue": np["queue"],
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    });
    assert_eq!(handoff_wireless_res["ok"], json!(true));
    assert_eq!(handoff_wireless_res["deliveryMode"], json!("wirelessStream"));

    let b_albs = core_b.db.list_local_albums(None, None, false).unwrap();
    let b_tracks = core_b.db.get_album_tracks(&b_albs[0].id).unwrap();
    core_b.audio.play_queue(b_tracks, 0).unwrap();
    let push_res = core_b
        .dispatch_command("pc_library_handoff_to_pc", "{}")
        .unwrap();
    assert_eq!(push_res["ok"], json!(true));
    assert_eq!(push_res["direction"], json!("toPc"));
    assert!(!core_b.audio.is_playing_fast());

    let _ = core_a.lan_sync.stop();
    let _ = core_b.lan_sync.stop();
}

#[test]
fn v10_album_dr_measurement_cancellation_and_dr_report_txt_export() {
    use crate::forensic::{export_album_dr_report_txt, measure_album_dr, AlbumDrControl};

    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_dir = tmp.path().join("Music");
    let alb_dir = music_dir.join("Acoustic Lab").join("Dynamic Reference");
    for d in [&files_dir, &cache_dir, &alb_dir] {
        fs::create_dir_all(d).unwrap();
    }

    let write_dyn_wav = |path: &Path, loud_frac: f64| {
        let sr = 48_000u32;
        let frames = sr as usize * 3;
        let mut payload = Vec::with_capacity(frames * 2 * 3);
        for i in 0..frames {
            let t = (i as f64) / (sr as f64);
            let env = if (i % 24_000) < 2_400 { 0.90 } else { loud_frac };
            let s = (env * (std::f64::consts::TAU * 1000.0 * t).sin() * 8_388_607.0).round() as i32;
            let b = s.to_le_bytes();
            payload.extend_from_slice(&b[0..3]);
            payload.extend_from_slice(&b[0..3]);
        }
        let data_size = payload.len() as u32;
        let mut wav = Vec::with_capacity(44 + payload.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_size).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 6).to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_size.to_le_bytes());
        wav.extend_from_slice(&payload);
        fs::write(path, wav).unwrap();
    };
    write_dyn_wav(&alb_dir.join("01 Wide Dynamics.wav"), 0.12);
    write_dyn_wav(&alb_dir.join("02 Intimate Trio.wav"), 0.25);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_dir] }).to_string())
        .unwrap();
    let albums = core.db.list_local_albums(None, None, false).unwrap();
    assert_eq!(albums.len(), 1);
    let tracks = core.db.get_album_tracks(&albums[0].id).unwrap();
    assert_eq!(tracks.len(), 2);

    let dr_json = core
        .dispatch_command(
            "forensic_measure_album_dr",
            &json!({ "albumId": albums[0].id }).to_string(),
        )
        .unwrap();
    assert_eq!(dr_json["scannedTracks"], json!(2));
    assert!(dr_json["officialAlbumDr"].as_u64().unwrap() >= 1);
    let report_txt = dr_json["reportText"].as_str().unwrap();
    assert!(report_txt.contains("Official Album DR: DR"));
    assert!(report_txt.contains("Wide Dynamics"));
    assert!(report_txt.contains("Intimate Trio"));

    let saved = export_album_dr_report_txt(&alb_dir, report_txt).unwrap();
    assert!(saved.is_file());
    assert_eq!(saved.file_name().unwrap(), "DR_Report.txt");
    assert_eq!(fs::read_to_string(&saved).unwrap(), report_txt);

    let cancel_ctrl = AlbumDrControl::new();
    cancel_ctrl.cancel();
    let cancelled_rep = measure_album_dr(&albums[0], &tracks, &cancel_ctrl, |_| {}).unwrap();
    assert!(cancelled_rep.cancelled);
    assert_eq!(cancelled_rep.scanned_tracks, 0);
}

#[test]
fn v10_dff_to_dsf_1bit_remux_hash_parity_0x69_tail_and_id3_cover() {
    use crate::audio::dff_to_dsf::{
        convert_dff_to_dsf, inspect_dff_source, DffRemuxControl, DSF_BLOCK_SIZE_PER_CHANNEL,
        DSF_HEADER_BYTES, DSF_TAIL_PAD_BYTE,
    };
    use crate::audio::dop_stream::{open_and_parse_dsd_source, DsdContainerFormat};
    use lofty::config::ParseOptions;
    use lofty::file::{FileType, TaggedFileExt};
    use lofty::probe::Probe;
    use lofty::tag::{Accessor, TagType};

    let tmp = tempdir().unwrap();
    let alb_dir = tmp.path().join("Kind of Blue DFF");
    let out_dir = tmp.path().join("Kind of Blue [DSF]");
    fs::create_dir_all(&alb_dir).unwrap();

    let valid_bytes_per_ch = DSF_BLOCK_SIZE_PER_CHANNEL + 137;
    let dff_path = alb_dir.join("01 So What.dff");
    write_synthetic_dff_stereo(
        &dff_path,
        2_822_400,
        valid_bytes_per_ch,
        Some("So What"),
        Some("Miles Davis"),
    );
    let src_dff_bytes_before = fs::read(&dff_path).unwrap();

    let mut fake_jpg = vec![0xFFu8, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    fake_jpg.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    fake_jpg.resize(1024, 0x42);
    fake_jpg[1022] = 0xFF;
    fake_jpg[1023] = 0xD9;
    fs::write(alb_dir.join("cover.jpg"), &fake_jpg).unwrap();

    let preview = inspect_dff_source(&alb_dir).unwrap();
    assert_eq!(preview.tracks.len(), 1);
    assert!(preview.has_cover);
    assert_eq!(preview.tracks[0].title, "So What");
    assert_eq!(preview.tracks[0].artist, "Miles Davis");
    assert_eq!(preview.tracks[0].dsd_tier, "DSD64");

    let ctrl = DffRemuxControl::new();
    let mut progress_ticks = 0u32;
    let res = convert_dff_to_dsf(&alb_dir, Some(&out_dir), &ctrl, |_| {
        progress_ticks += 1;
    })
    .unwrap();
    assert!(!res.cancelled);
    assert_eq!(res.tracks_converted, 1);
    assert!(res.all_verified_bit_exact);
    assert!(res.cover_embedded);
    assert!(progress_ticks >= 2);
    assert_eq!(res.tracks[0].bitstream_hash_hex.len(), 32);

    assert_eq!(fs::read(&dff_path).unwrap(), src_dff_bytes_before);

    let out_dsf = std::path::PathBuf::from(&res.tracks[0].output_path);
    assert!(out_dsf.is_file());
    let (_, dsf_info) = open_and_parse_dsd_source(&out_dsf).unwrap();
    assert_eq!(dsf_info.container, DsdContainerFormat::Dsf);
    assert_eq!(dsf_info.block_size_per_channel, DSF_BLOCK_SIZE_PER_CHANNEL as u32);
    assert_eq!(dsf_info.sample_count, (valid_bytes_per_ch as u64) * 8);
    assert_eq!(dsf_info.valid_bytes_per_channel, valid_bytes_per_ch as u64);

    let dsf_bytes = fs::read(&out_dsf).unwrap();
    let sb2_offset = DSF_HEADER_BYTES + 2 * DSF_BLOCK_SIZE_PER_CHANNEL;
    let ch0_tail = &dsf_bytes[sb2_offset + 137..sb2_offset + DSF_BLOCK_SIZE_PER_CHANNEL];
    let ch1_tail = &dsf_bytes[sb2_offset + DSF_BLOCK_SIZE_PER_CHANNEL + 137
        ..sb2_offset + 2 * DSF_BLOCK_SIZE_PER_CHANNEL];
    assert!(ch0_tail.iter().all(|&b| b == DSF_TAIL_PAD_BYTE));
    assert!(ch1_tail.iter().all(|&b| b == DSF_TAIL_PAD_BYTE));

    let meta_ptr = u64::from_le_bytes(dsf_bytes[20..28].try_into().unwrap()) as usize;
    assert!(meta_ptr >= DSF_HEADER_BYTES && meta_ptr < dsf_bytes.len());
    let id3_slice = &dsf_bytes[meta_ptr..];
    assert!(id3_slice.starts_with(b"ID3"));

    let chunk_size = id3_slice.len() as u32;
    let padded_chunk = chunk_size + (chunk_size & 1);
    let mut wav_wrap = Vec::with_capacity(20 + padded_chunk as usize);
    wav_wrap.extend_from_slice(b"RIFF");
    wav_wrap.extend_from_slice(&(12u32 + padded_chunk).to_le_bytes());
    wav_wrap.extend_from_slice(b"WAVEID3 ");
    wav_wrap.extend_from_slice(&chunk_size.to_le_bytes());
    wav_wrap.extend_from_slice(id3_slice);
    if (chunk_size & 1) != 0 {
        wav_wrap.push(0);
    }
    let tagged = Probe::with_file_type(std::io::Cursor::new(&wav_wrap), FileType::Wav)
        .options(ParseOptions::new().read_properties(false))
        .read()
        .unwrap();
    let tag = tagged.tag(TagType::Id3v2).expect("DSF must carry ID3v2 tag");
    assert_eq!(tag.title().as_deref(), Some("So What"));
    assert_eq!(tag.artist().as_deref(), Some("Miles Davis"));
    assert_eq!(tag.pictures().len(), 1);
    assert_eq!(tag.pictures()[0].data(), fake_jpg.as_slice());
}

#[test]
fn v10_curation_quick_filters_dsd_native_hires96_and_unplayed() {
    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_dir = tmp.path().join("Music");
    let cd_dir = music_dir.join("Label A").join("Redbook CD");
    let hr_dir = music_dir.join("Label B").join("HiRes 96k Master");
    let dsd_dir = music_dir.join("Label C").join("Native DSD64");
    for d in [&files_dir, &cache_dir, &cd_dir, &hr_dir, &dsd_dir] {
        fs::create_dir_all(d).unwrap();
    }

    write_synthetic_wav_16bit_44k1(&cd_dir.join("01 CD Track.wav"), 44_100);
    {
        let sr = 96_000u32;
        let payload = vec![0u8; (sr as usize) * 6];
        let mut wav = Vec::with_capacity(44 + payload.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + payload.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&sr.to_le_bytes());
        wav.extend_from_slice(&(sr * 6).to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        wav.extend_from_slice(&payload);
        fs::write(hr_dir.join("01 Studio 96k.wav"), wav).unwrap();
    }
    write_synthetic_dsf_stereo(&dsd_dir.join("01 Pure DSD.dsf"), 2_822_400, 8192);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_dir] }).to_string())
        .unwrap();

    let all = core.db.list_local_albums(None, None, false).unwrap();
    assert_eq!(all.len(), 3);
    let cd_alb = all.iter().find(|a| a.title.contains("Redbook")).unwrap();
    core.db.record_album_play(&cd_alb.id).unwrap();

    let dsd_page = core
        .dispatch_command(
            "library_list_albums_paged",
            &json!({ "resTier": "dsd_native", "limit": 50, "offset": 0 }).to_string(),
        )
        .unwrap();
    assert_eq!(dsd_page["total"], json!(1));

    let hires96_page = core
        .dispatch_command(
            "library_list_albums_paged",
            &json!({ "resTier": "hires_96_plus", "limit": 50, "offset": 0 }).to_string(),
        )
        .unwrap();
    assert_eq!(hires96_page["total"], json!(2));

    let unplayed_page = core
        .dispatch_command(
            "library_list_albums_paged",
            &json!({ "resTier": "unplayed", "limit": 50, "offset": 0 }).to_string(),
        )
        .unwrap();
    assert_eq!(unplayed_page["total"], json!(2));
}

// ============================================================================
// v11.0.0 (Milestone XI) Flagship Tests:
//   1. SACD ISO Virtual .dsf HTTP 206 Streaming
//   2. v6 :28920 /api/transport + /api/playback/pause + volumeLockedBitPerfect
//   3. Gapless Wireless Pre-Staging (< 5ms promotion) & Mid-Block HTTP 206 Resume
//   4. Classical Composer / Label / Catalog Indexing & Omni-Search
//   5. Bidirectional Tag <-> Filename Normalizer (2-Phase Rename + DSF ID3v2.3)
//   6. Cross-Platform Listening Journal Zero-Secret Export & Idempotent MAX Merge
// ============================================================================

fn write_synthetic_uncompressed_sacd_iso_v11(path: &Path, catalog: &str, year: u16) {
    const SEC: usize = 2048;
    let total_sectors = 524usize;
    let mut img = vec![0u8; total_sectors * SEC];

    let pvd = &mut img[16 * SEC..17 * SEC];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");

    let mtoc = &mut img[510 * SEC..511 * SEC];
    mtoc[0..8].copy_from_slice(b"SACDMTOC");
    let cat_bytes = catalog.as_bytes();
    let copy_len = cat_bytes.len().min(16);
    mtoc[24..24 + copy_len].copy_from_slice(&cat_bytes[..copy_len]);
    mtoc[64..68].copy_from_slice(&512u32.to_be_bytes());
    mtoc[82..84].copy_from_slice(&4u16.to_be_bytes());
    mtoc[118..120].copy_from_slice(&year.to_be_bytes());

    let twoch = &mut img[512 * SEC..513 * SEC];
    twoch[0..8].copy_from_slice(b"TWOCHTOC");
    twoch[10..12].copy_from_slice(&4u16.to_be_bytes());
    twoch[16..20].copy_from_slice(&2_822_400u32.to_be_bytes());
    twoch[20] = 4; // DSD64
    twoch[21] = 2; // uncompressed DSD
    twoch[69] = 1; // 1 track

    let trl1 = &mut img[513 * SEC..514 * SEC];
    trl1[0..8].copy_from_slice(b"SACDTRL1");
    trl1[8..12].copy_from_slice(&516u32.to_be_bytes());
    trl1[8 + 255 * 4..8 + 255 * 4 + 4].copy_from_slice(&4u32.to_be_bytes());

    for sec in 516..520usize {
        let s = &mut img[sec * SEC..(sec + 1) * SEC];
        for pair in s.chunks_exact_mut(2) {
            pair[0] = 0xAA;
            pair[1] = 0x55;
        }
    }
    fs::write(path, &img).unwrap();
}

#[test]
fn v11_sacd_iso_virtual_dsf_streaming_http_206_range_contract() {
    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_dir = tmp.path().join("Music");
    let sacd_dir = music_dir.join("Esoteric SACD");
    for d in [&files_dir, &cache_dir, &sacd_dir] {
        fs::create_dir_all(d).unwrap();
    }
    let iso_path = sacd_dir.join("Mahler_Symphony_No5.iso");
    write_synthetic_uncompressed_sacd_iso_v11(&iso_path, "ESSG-90123", 2023);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_dir] }).to_string())
        .unwrap();

    let albums = core.db.list_local_albums(None, None, false).unwrap();
    assert_eq!(albums.len(), 1);
    let tracks = core.db.get_album_tracks(&albums[0].id).unwrap();
    assert_eq!(tracks.len(), 1);

    let lan_st = core
        .dispatch_command(
            "lan_sync_start",
            &json!({ "targetDir": &music_dir, "port": 0 }).to_string(),
        )
        .unwrap();
    let port = lan_st["listenPort"].as_u64().unwrap() as u16;
    let pin = core.lan_sync.pairing_pin();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let (album_json, status_full, ct_full, body_full, status_206, cr_206, body_206, status_416) =
        core.runtime.block_on(async {
            let alb_resp = client
                .get(format!("http://127.0.0.1:{port}/api/album?id={}&pin={pin}", albums[0].id))
                .send()
                .await
                .unwrap();
            let alb_json: serde_json::Value = alb_resp.json().await.unwrap();

            let full_resp = client
                .get(format!("http://127.0.0.1:{port}/api/stream?trackId={}&pin={pin}", tracks[0].id))
                .send()
                .await
                .unwrap();
            let st_full = full_resp.status().as_u16();
            let ct = full_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let full_bytes = full_resp.bytes().await.unwrap().to_vec();

            let r206 = client
                .get(format!("http://127.0.0.1:{port}/api/stream?trackId={}&pin={pin}", tracks[0].id))
                .header("Range", "bytes=0-91")
                .send()
                .await
                .unwrap();
            let st_206 = r206.status().as_u16();
            let cr = r206
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let b206 = r206.bytes().await.unwrap().to_vec();

            let r416 = client
                .get(format!("http://127.0.0.1:{port}/api/stream?trackId={}&pin={pin}", tracks[0].id))
                .header("Range", "bytes=999999999-")
                .send()
                .await
                .unwrap();
            let st_416 = r416.status().as_u16();

            (alb_json, st_full, ct, full_bytes, st_206, cr, b206, st_416)
        });

    assert_eq!(album_json["tracks"][0]["format"], json!("DSF"));
    assert!(album_json["tracks"][0]["fileName"]
        .as_str()
        .unwrap()
        .ends_with(".dsf"));
    assert_eq!(status_full, 200);
    assert_eq!(ct_full, "audio/x-dsf");
    assert_eq!(&body_full[0..4], b"DSD ");
    assert_eq!(status_206, 206);
    assert!(cr_206.starts_with("bytes 0-91/"));
    assert_eq!(body_206.len(), 92);
    assert_eq!(body_206.as_slice(), &body_full[0..92]);
    assert_eq!(status_416, 416);

    let _ = core.dispatch_command("lan_sync_stop", "{}").unwrap();
}

#[test]
fn v11_lan_v6_transport_and_playback_pause_alias_contract() {
    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_dir = tmp.path().join("Music");
    let alb_dir = music_dir.join("Bill Evans Trio");
    for d in [&files_dir, &cache_dir, &alb_dir] {
        fs::create_dir_all(d).unwrap();
    }
    write_synthetic_wav_16bit_44k1(&alb_dir.join("01 Waltz.wav"), 44_100 * 2);
    write_synthetic_wav_16bit_44k1(&alb_dir.join("02 My Foolish Heart.wav"), 44_100 * 2);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_dir] }).to_string())
        .unwrap();
    let albums = core.db.list_local_albums(None, None, false).unwrap();
    let album_id = albums[0].id.clone();

    let lan_st = core
        .dispatch_command(
            "lan_sync_start",
            &json!({ "targetDir": &music_dir, "port": 0 }).to_string(),
        )
        .unwrap();
    let port = lan_st["listenPort"].as_u64().unwrap() as u16;
    let pin = core.lan_sync.pairing_pin();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let (status_json, play_alb_snap, next_snap, pause_status, after_pause_snap) =
        core.runtime.block_on(async {
            let st_json: serde_json::Value = client
                .get(format!("http://127.0.0.1:{port}/api/status?pin={pin}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();

            let play_alb: serde_json::Value = client
                .post(format!("http://127.0.0.1:{port}/api/transport?pin={pin}"))
                .json(&json!({ "action": "playAlbum", "albumId": album_id, "startIndex": 0 }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();

            let next_res: serde_json::Value = client
                .post(format!("http://127.0.0.1:{port}/api/transport?pin={pin}"))
                .json(&json!({ "action": "next" }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();

            let pause_resp = client
                .post(format!("http://127.0.0.1:{port}/api/playback/pause?pin={pin}"))
                .send()
                .await
                .unwrap();
            let pause_st = pause_resp.status().as_u16();

            let after_pause: serde_json::Value = client
                .get(format!("http://127.0.0.1:{port}/api/now-playing?pin={pin}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();

            (st_json, play_alb, next_res, pause_st, after_pause)
        });

    assert_eq!(
        status_json["protocolVersion"],
        json!(crate::ecosystem::LAN_PROTOCOL_VERSION)
    );
    assert_eq!(play_alb_snap["isPlaying"], json!(true));
    assert_eq!(play_alb_snap["volumeLockedBitPerfect"], json!(true));
    assert_eq!(play_alb_snap["volumeScalar"], json!(1.0));
    assert_eq!(play_alb_snap["queueIndex"], json!(0));
    assert_eq!(next_snap["queueIndex"], json!(1));
    assert_eq!(pause_status, 200);
    assert_eq!(after_pause_snap["isPlaying"], json!(false));

    let _ = core.dispatch_command("playback_stop", "{}").unwrap();
    let _ = core.dispatch_command("lan_sync_stop", "{}").unwrap();
}

#[test]
fn v11_wireless_prestage_promotion_and_http_206_mid_block_resume_self_healing() {
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let tmp = tempdir().unwrap();
    let stager = Arc::new(
        crate::audio::progressive_source::ProgressiveCloudStager::with_limits(
            tmp.path().join("cloud_cache"),
            64 * 1024 * 1024,
            1024 * 1024,
        )
        .unwrap(),
    );

    let payload: Vec<u8> = (0..(384 * 1024)).map(|i| ((i * 31 + 17) & 0xFF) as u8).collect();
    let payload_arc = Arc::new(payload.clone());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let drops_remaining = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let srv_payload = Arc::clone(&payload_arc);
        let srv_drops = Arc::clone(&drops_remaining);

        let srv = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let data = Arc::clone(&srv_payload);
                let drops = Arc::clone(&srv_drops);
                tokio::spawn(async move {
                    let mut req_buf = [0u8; 4096];
                    let n = sock.read(&mut req_buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req_str = String::from_utf8_lossy(&req_buf[..n]);
                    let mut range_start = 0usize;
                    let mut range_end = data.len() - 1;
                    let mut has_range = false;
                    for line in req_str.lines() {
                        if let Some(rest) = line.strip_prefix("Range: bytes=").or_else(|| line.strip_prefix("range: bytes=")) {
                            if let Some((s, e)) = rest.trim().split_once('-') {
                                range_start = s.parse().unwrap_or(0);
                                range_end = e.parse().unwrap_or(data.len() - 1).min(data.len() - 1);
                                has_range = true;
                            }
                        }
                    }
                    let slice = &data[range_start..=range_end];
                    let total = data.len();
                    if has_range {
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range_start}-{range_end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            slice.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        if slice.len() > 4096
                            && drops.swap(0, std::sync::atomic::Ordering::SeqCst) > 0
                        {
                            let _ = sock.write_all(&slice[..20_000]).await;
                            let _ = sock.flush().await;
                            drop(sock);
                            return;
                        }
                        let _ = sock.write_all(slice).await;
                    } else {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&data).await;
                    }
                    let _ = sock.flush().await;
                });
            }
        });

        let url = format!("http://127.0.0.1:{port}/track2.flac");
        let req = crate::audio::progressive_source::ProgressiveStageRequest::new(
            "v11_next_track_key",
            url,
        )
        .with_filename("02_next.flac")
        .with_expected_size(payload.len() as u64);

        let pre = stager.prestage_next(req.clone()).await.unwrap();
        pre.wait_ready_timeout(Duration::from_secs(10)).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !pre.is_complete() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(pre.is_complete(), "mid-block drop must self-heal via HTTP 206 resume");

        let t0 = Instant::now();
        let promoted = stager.start_or_attach(req).await.unwrap();
        let promote_elapsed = t0.elapsed();
        assert!(
            promote_elapsed < Duration::from_millis(5),
            "prestage promotion took {:?}, expected < 5ms",
            promote_elapsed
        );
        assert!(promoted.is_complete());
        assert_eq!(fs::read(promoted.staged_path()).unwrap(), payload);

        srv.abort();
    });
}

#[test]
fn v11_classical_composer_label_catalog_indexing_and_omni_search() {
    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_dir = tmp.path().join("Music");
    let alb_dir = music_dir.join("Karajan_Beethoven_9");
    for d in [&files_dir, &cache_dir, &alb_dir] {
        fs::create_dir_all(d).unwrap();
    }

    let wav_path = alb_dir.join("Beethoven9.wav");
    write_synthetic_wav_16bit_44k1(&wav_path, 44_100 * 2);
    let cue_content = r#"REM DATE 1963
REM LABEL "Deutsche Grammophon"
REM COMPOSER "Ludwig van Beethoven"
CATALOG 4790555
PERFORMER "Herbert von Karajan"
TITLE "Symphony No. 9 in D minor"
FILE "Beethoven9.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Allegro ma non troppo"
    SONGWRITER "Ludwig van Beethoven"
    INDEX 01 00:00:00
"#;
    fs::write(alb_dir.join("Beethoven9.cue"), cue_content).unwrap();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_dir] }).to_string())
        .unwrap();

    let composers = core
        .dispatch_command(
            "library_list_artists_summary",
            r#"{"dimension":"composer","offset":0,"limit":50}"#,
        )
        .unwrap();
    assert_eq!(composers["total"], json!(1));
    assert_eq!(composers["items"][0]["artist"], json!("Ludwig van Beethoven"));

    let labels = core
        .dispatch_command(
            "library_list_artists_summary",
            r#"{"dimension":"label","offset":0,"limit":50}"#,
        )
        .unwrap();
    assert_eq!(labels["total"], json!(1));
    assert_eq!(labels["items"][0]["artist"], json!("Deutsche Grammophon"));

    let comp_albums = core
        .dispatch_command(
            "library_list_artist_albums",
            r#"{"dimension":"composer","artist":"Ludwig van Beethoven"}"#,
        )
        .unwrap();
    assert_eq!(comp_albums[0]["composer"], json!("Ludwig van Beethoven"));
    assert_eq!(comp_albums[0]["label"], json!("Deutsche Grammophon"));
    assert_eq!(comp_albums[0]["catalogNo"], json!("4790555"));
    assert_eq!(comp_albums[0]["releaseYear"], json!(1963));

    for q in ["4790555", "Deutsche Grammophon", "Beethoven"] {
        let omni = core
            .dispatch_command("library_search_omni", &json!({ "query": q }).to_string())
            .unwrap();
        assert_eq!(
            omni["albumsTotal"],
            json!(1),
            "omni search must match query '{q}'"
        );
    }
}

#[test]
fn v11_bidirectional_tag_filename_normalizer_and_dsf_audio_bit_exactness() {
    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_dir = tmp.path().join("Music");
    let alb_dir = music_dir.join("Norm Album");
    for d in [&files_dir, &cache_dir, &alb_dir] {
        fs::create_dir_all(d).unwrap();
    }

    let dsf_path = alb_dir.join("01 - Glenn Gould - Goldberg Aria.dsf");
    write_synthetic_dsf_stereo(&dsf_path, 2_822_400, 8192);
    let orig_dsf_bytes = fs::read(&dsf_path).unwrap();
    let orig_dsf_audio_payload = orig_dsf_bytes[92..].to_vec();

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_dir] }).to_string())
        .unwrap();
    let albums = core.db.list_local_albums(None, None, false).unwrap();
    let album_id = albums[0].id.clone();
    let orig_tracks = core.db.get_album_tracks(&album_id).unwrap();
    let orig_tid = orig_tracks[0].id.clone();

    core.db.set_tracks_favorite_batch(&[orig_tid.clone()], true).unwrap();
    let pl = core.db.create_playlist("Baroque Gems").unwrap();
    core.db.add_tracks_to_playlist_batch(&pl.id, &[orig_tid.clone()]).unwrap();

    let fn_prev = core
        .dispatch_command(
            "library_preview_tag_filename_norm",
            &json!({ "albumId": &album_id, "direction": "filename_to_tags" }).to_string(),
        )
        .unwrap();
    assert_eq!(fn_prev["changedCount"], json!(1));

    let fn_apply = core
        .dispatch_command(
            "library_apply_tag_filename_norm",
            &json!({ "albumId": &album_id, "direction": "filename_to_tags" }).to_string(),
        )
        .unwrap();
    assert_eq!(fn_apply["appliedCount"], json!(1));
    assert_eq!(fn_apply["failedCount"], json!(0));

    let after_dsf_bytes = fs::read(&dsf_path).unwrap();
    let meta_ptr = u64::from_le_bytes(after_dsf_bytes[20..28].try_into().unwrap()) as usize;
    assert_eq!(&after_dsf_bytes[92..meta_ptr], orig_dsf_audio_payload.as_slice());
    let parsed_id3 = crate::audio::scanner::read_dsf_id3_tags(&dsf_path, false).unwrap();
    assert_eq!(parsed_id3.title.as_deref(), Some("Goldberg Aria"));
    assert_eq!(parsed_id3.artist.as_deref(), Some("Glenn Gould"));
    assert_eq!(parsed_id3.track_no, Some(1));

    let rename_apply = core
        .dispatch_command(
            "library_apply_tag_filename_norm",
            &json!({
                "albumId": &album_id,
                "direction": "tags_to_filename",
                "template": "{track:02} {title}"
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(rename_apply["appliedCount"], json!(1));
    let expected_new_path = alb_dir.join("01 Goldberg Aria.dsf");
    assert!(expected_new_path.is_file());
    assert!(!dsf_path.exists());

    let migrated_tracks = core.db.get_album_tracks(&album_id).unwrap();
    assert_eq!(migrated_tracks.len(), 1);
    assert!(migrated_tracks[0].is_favorite);
    assert_eq!(
        std::path::PathBuf::from(&migrated_tracks[0].file_path),
        expected_new_path
    );
    let pl_tracks = core.db.get_playlist_tracks(&pl.id).unwrap();
    assert_eq!(pl_tracks.len(), 1);
    assert_eq!(pl_tracks[0].id, migrated_tracks[0].id);
}

#[test]
fn v11_listening_journal_zero_secret_export_and_idempotent_max_merge() {
    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music_dir = tmp.path().join("Music");
    let alb_dir = music_dir.join("Miles Davis - Kind of Blue");
    for d in [&files_dir, &cache_dir, &alb_dir] {
        fs::create_dir_all(d).unwrap();
    }
    write_synthetic_wav_16bit_44k1(&alb_dir.join("01 So What.wav"), 44_100);
    write_synthetic_wav_16bit_44k1(&alb_dir.join("02 Freddie Freeloader.wav"), 44_100);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(files_dir, cache_dir, sink).unwrap();
    core.db.set_secret("baidu_bduss", "SUPER_SECRET_BDUSS_TOKEN_999").unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [&music_dir] }).to_string())
        .unwrap();

    let albums = core.db.list_local_albums(None, None, false).unwrap();
    let tracks = core.db.get_album_tracks(&albums[0].id).unwrap();
    core.db.set_tracks_favorite_batch(&[tracks[0].id.clone()], true).unwrap();
    core.db.set_track_lyric_offset_ms(&tracks[0].id, -500).unwrap();

    let snap_path = tmp.path().join("test.hiressnap.json");
    core.dispatch_command(
        "backup_export_journal_snapshot",
        &json!({ "destPath": &snap_path, "deviceName": "FiiO M21" }).to_string(),
    )
    .unwrap();
    let snap_raw = fs::read_to_string(&snap_path).unwrap();
    assert!(!snap_raw.contains("SUPER_SECRET_BDUSS_TOKEN_999"));
    assert!(!snap_raw.contains("baidu_bduss"));

    let pc_bundle = crate::ecosystem::ListeningJournalBundle {
        format_version: 1,
        exported_at: 2_000_000_000,
        device_name: "Desktop PC".to_string(),
        favorite_tracks: vec![crate::ecosystem::JournalTrackRef {
            album_leaf: "Miles Davis - Kind of Blue".to_string(),
            file_name: "02 Freddie Freeloader.wav".to_string(),
            title: "Freddie Freeloader".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            track_no: 2,
            disc_no: 1,
            ..Default::default()
        }],
        favorite_albums: vec![crate::ecosystem::JournalAlbumRef {
            folder_leaf: "Miles Davis - Kind of Blue".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            ..Default::default()
        }],
        playlists: vec![crate::ecosystem::JournalPlaylistEntry {
            name: "Late Night Jazz".to_string(),
            tracks: vec![crate::ecosystem::JournalTrackRef {
                album_leaf: "Miles Davis - Kind of Blue".to_string(),
                file_name: "01 So What.wav".to_string(),
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                album: "Kind of Blue".to_string(),
                track_no: 1,
                disc_no: 1,
                ..Default::default()
            }],
            ..Default::default()
        }],
        track_play_stats: vec![crate::ecosystem::JournalTrackStatEntry {
            track: crate::ecosystem::JournalTrackRef {
                album_leaf: "Miles Davis - Kind of Blue".to_string(),
                file_name: "01 So What.wav".to_string(),
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                album: "Kind of Blue".to_string(),
                track_no: 1,
                disc_no: 1,
                ..Default::default()
            },
            play_count: 7,
            skip_count: 1,
            last_played_at: 1_900_000_000,
            total_listened_secs: 420.5,
        }],
        album_play_stats: vec![crate::ecosystem::JournalAlbumStatEntry {
            album: crate::ecosystem::JournalAlbumRef {
                folder_leaf: "Miles Davis - Kind of Blue".to_string(),
                title: "Kind of Blue".to_string(),
                artist: "Miles Davis".to_string(),
                ..Default::default()
            },
            play_count: 4,
            last_played_at: 1_900_000_000,
            official_dr: None,
        }],
        lyric_offsets: vec![crate::ecosystem::JournalLyricOffsetEntry {
            track: crate::ecosystem::JournalTrackRef {
                album_leaf: "Miles Davis - Kind of Blue".to_string(),
                file_name: "01 So What.wav".to_string(),
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                album: "Kind of Blue".to_string(),
                track_no: 1,
                disc_no: 1,
                ..Default::default()
            },
            offset_ms: 750,
            updated_at: 2_000_000_000,
        }],
        ..Default::default()
    };

    let pc_snap_path = tmp.path().join("pc.hiressnap.json");
    fs::write(&pc_snap_path, serde_json::to_vec_pretty(&pc_bundle).unwrap()).unwrap();

    let m1 = core
        .dispatch_command(
            "backup_import_journal_snapshot",
            &json!({ "srcPath": &pc_snap_path }).to_string(),
        )
        .unwrap();
    assert_eq!(m1["mergedFavorites"], json!(2));
    assert_eq!(m1["mergedPlaylists"], json!(1));

    let _m2 = core
        .dispatch_command(
            "backup_import_journal_snapshot",
            &json!({ "srcPath": &pc_snap_path }).to_string(),
        )
        .unwrap();

    let fav_tracks = core.db.list_favorite_tracks().unwrap();
    assert_eq!(fav_tracks.len(), 2);
    let stats = core.db.export_all_track_play_stats().unwrap();
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].play_count, 7, "MAX merge must be strictly idempotent");
    let alb_stats = core.db.list_album_play_stats().unwrap();
    assert_eq!(alb_stats[0].play_count, 4);
    assert_eq!(core.db.get_track_lyric_offset_ms(&tracks[0].id).unwrap(), 750);
    let pls = core.db.list_playlists().unwrap();
    let jazz_pl = pls.iter().find(|p| p.name == "Late Night Jazz").unwrap();
    assert_eq!(core.db.get_playlist_tracks(&jazz_pl.id).unwrap().len(), 1);
}

#[test]
fn v11_upgrade_from_user_version_6_migrates_classical_columns() {
    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("legacy_v10_user_ver_6.db");
    let now = chrono::Utc::now().timestamp();

    // Simulate a pre-v11 (v8.0-v10.0) SQLite database at user_version = 6
    // lacking composer / label / catalog_no / composer_sort_key / label_sort_key columns.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE local_albums (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                format_badge TEXT NOT NULL,
                sample_rate INTEGER NOT NULL DEFAULT 0,
                bit_depth INTEGER NOT NULL DEFAULT 0,
                cover_path TEXT,
                cover_updated_at INTEGER NOT NULL DEFAULT 0,
                folder_path TEXT NOT NULL,
                track_count INTEGER NOT NULL DEFAULT 0,
                total_duration_secs REAL NOT NULL DEFAULT 0.0,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                added_at INTEGER NOT NULL,
                album_artist TEXT NOT NULL DEFAULT '',
                edition TEXT NOT NULL DEFAULT '',
                release_year INTEGER,
                disc_count INTEGER NOT NULL DEFAULT 1,
                source_type TEXT NOT NULL DEFAULT 'folder',
                work_key TEXT NOT NULL DEFAULT '',
                res_tier TEXT NOT NULL DEFAULT '',
                container TEXT NOT NULL DEFAULT '',
                title_sort_key TEXT NOT NULL DEFAULT '',
                title_alpha_bucket TEXT NOT NULL DEFAULT '#',
                artist_sort_key TEXT NOT NULL DEFAULT '',
                artist_alpha_bucket TEXT NOT NULL DEFAULT '#',
                scan_generation INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE local_tracks (
                id TEXT PRIMARY KEY,
                album_id TEXT NOT NULL,
                disc_no INTEGER NOT NULL DEFAULT 1,
                track_no INTEGER NOT NULL DEFAULT 1,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                file_path TEXT NOT NULL,
                cue_path TEXT,
                start_secs REAL NOT NULL DEFAULT 0.0,
                end_secs REAL,
                duration_secs REAL NOT NULL DEFAULT 0.0,
                format TEXT NOT NULL DEFAULT '',
                sample_rate INTEGER NOT NULL DEFAULT 0,
                bit_depth INTEGER NOT NULL DEFAULT 0,
                channels INTEGER NOT NULL DEFAULT 2,
                bitrate_kbps INTEGER NOT NULL DEFAULT 0,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                cover_path TEXT,
                album_artist TEXT NOT NULL DEFAULT '',
                title_sort_key TEXT NOT NULL DEFAULT '',
                title_alpha_bucket TEXT NOT NULL DEFAULT '#',
                artist_sort_key TEXT NOT NULL DEFAULT '',
                artist_alpha_bucket TEXT NOT NULL DEFAULT '#',
                res_tier TEXT NOT NULL DEFAULT '',
                container TEXT NOT NULL DEFAULT ''
            );
            PRAGMA user_version = 6;
            "#,
        )
        .unwrap();
        conn.execute(
            "INSERT INTO local_albums (
                id, title, artist, format_badge, sample_rate, bit_depth,
                folder_path, track_count, total_duration_secs, is_favorite, added_at
             ) VALUES (
                'v10-existing-alb', 'Existing M21 Album', 'Aoi Teshima', 'FLAC 16bit/44.1kHz',
                44100, 16, '/storage/SD/Aoi', 1, 245.0, 1, ?1
             )",
            rusqlite::params![now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO local_tracks (
                id, album_id, disc_no, track_no, title, artist, file_path,
                duration_secs, format, sample_rate, bit_depth, channels
             ) VALUES (
                'v10-existing-tr', 'v10-existing-alb', 1, 1, 'Kokoro wo Komete', 'Aoi Teshima',
                '/storage/SD/Aoi/01.flac', 245.0, 'FLAC', 44100, 16, 2
             )",
            [],
        )
        .unwrap();
    }

    // Opening via v11 Database::open MUST migrate user_version 6 -> 7 in-place with zero data loss.
    let db = crate::db::Database::open(&db_path).unwrap();
    let (albums, total) = db
        .list_albums_paged_v3_enriched(None, None, None, None, false, Some("added"), 0, 50)
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].album.id, "v10-existing-alb");
    assert_eq!(albums[0].composer, "");
    assert_eq!(albums[0].label, "");
    assert_eq!(albums[0].catalog_no, "");

    let brief = db.get_album_brief("v10-existing-alb").unwrap().unwrap();
    assert_eq!(brief.title, "Existing M21 Album");
    assert_eq!(brief.composer, "");
    assert_eq!(brief.catalog_no, "");

    // Verify `local_tracks.composer` column also exists and is queryable.
    let by_track = std::collections::HashMap::from([(
        "v10-existing-tr".to_string(),
        "Joe Hisaishi".to_string(),
    )]);
    db.set_album_track_composers("v10-existing-alb", &by_track, "")
        .unwrap();
    let migrated_ver: i64 = {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap()
    };
    assert!(migrated_ver >= 8);
}

// ============================================================================
// v12.0.0 Flagship Regression Suite
// ============================================================================

#[test]
fn v12_upgrade_from_user_version_7_migrates_official_dr_and_smart_playlists() {
    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("legacy_v11_user_ver_7.db");
    let now = chrono::Utc::now().timestamp();

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE local_albums (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                format_badge TEXT NOT NULL,
                sample_rate INTEGER NOT NULL DEFAULT 0,
                bit_depth INTEGER NOT NULL DEFAULT 0,
                cover_path TEXT,
                cover_updated_at INTEGER NOT NULL DEFAULT 0,
                folder_path TEXT NOT NULL,
                track_count INTEGER NOT NULL DEFAULT 0,
                total_duration_secs REAL NOT NULL DEFAULT 0.0,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                added_at INTEGER NOT NULL,
                album_artist TEXT NOT NULL DEFAULT '',
                edition TEXT NOT NULL DEFAULT '',
                release_year INTEGER,
                disc_count INTEGER NOT NULL DEFAULT 1,
                source_type TEXT NOT NULL DEFAULT 'folder',
                work_key TEXT NOT NULL DEFAULT '',
                res_tier TEXT NOT NULL DEFAULT '',
                container TEXT NOT NULL DEFAULT '',
                title_sort_key TEXT NOT NULL DEFAULT '',
                title_alpha_bucket TEXT NOT NULL DEFAULT '#',
                artist_sort_key TEXT NOT NULL DEFAULT '',
                artist_alpha_bucket TEXT NOT NULL DEFAULT '#',
                composer TEXT NOT NULL DEFAULT '',
                label TEXT NOT NULL DEFAULT '',
                catalog_no TEXT NOT NULL DEFAULT '',
                composer_sort_key TEXT NOT NULL DEFAULT '',
                composer_alpha_bucket TEXT NOT NULL DEFAULT '#',
                label_sort_key TEXT NOT NULL DEFAULT '',
                label_alpha_bucket TEXT NOT NULL DEFAULT '#',
                scan_generation INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE album_play_stats (
                album_id TEXT PRIMARY KEY,
                play_count INTEGER NOT NULL DEFAULT 0,
                last_played_at INTEGER NOT NULL DEFAULT 0
            );
            PRAGMA user_version = 7;
            "#,
        )
        .unwrap();
        conn.execute(
            "INSERT INTO local_albums (
                id, title, artist, format_badge, sample_rate, bit_depth,
                folder_path, track_count, total_duration_secs, is_favorite, added_at,
                composer, label, catalog_no
             ) VALUES (
                'v11-m21-alb', 'Symphony No. 5', 'Karajan', 'FLAC 24bit/96kHz',
                96000, 24, '/storage/SD/Mahler5', 5, 4200.0, 1, ?1,
                'Gustav Mahler', 'Deutsche Grammophon', '479 1234'
             )",
            rusqlite::params![now],
        )
        .unwrap();
    }

    let db = crate::db::Database::open(&db_path).unwrap();
    let (albums, total) = db
        .list_albums_paged_v3_enriched(None, None, None, None, false, Some("added"), 0, 50)
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(albums[0].album.id, "v11-m21-alb");
    assert_eq!(albums[0].official_dr, 0);

    db.set_album_official_dr("v11-m21-alb", 15).unwrap();
    let brief = db.get_album_brief("v11-m21-alb").unwrap().unwrap();
    assert_eq!(brief.official_dr, 15);

    let smart_list = db.list_smart_collections().unwrap();
    let high_dr = smart_list.iter().find(|s| s.id == "preset:high_dr").unwrap();
    assert_eq!(high_dr.matching_albums, 1);

    let ver: i64 = rusqlite::Connection::open(&db_path)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert!(ver >= 8);
}

#[test]
fn v12_journal_cross_platform_desktop_album_leaf_and_journal_envelope_and_dr_sync() {
    use crate::ecosystem::{export_listening_journal, merge_listening_journal, ListeningJournalBundle};

    let tmp = tempdir().unwrap();
    let music = tmp.path().join("Music").join("Miles Davis - Kind of Blue");
    fs::create_dir_all(&music).unwrap();
    write_v3_pcm16_wav(&music.join("01 So What.wav"), 44_100, 4410, 12_000);

    let core = AppCore::new_in_memory(
        tmp.path().join("files"),
        tmp.path().join("cache"),
        Arc::new(CaptureSink::new()),
    )
    .unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [tmp.path().join("Music")] }).to_string())
        .unwrap();
    let albums = core.db.list_local_albums(None, None, false).unwrap();
    let alb_id = albums[0].id.clone();

    // Feed EXACT desktop CollectionJournalBundle JSON with `albumLeaf`, `relativeHint`, `officialDr`
    let desktop_json = json!({
        "formatVersion": 1,
        "exportedAt": 2_000_000_000,
        "deviceName": "Windows HiResDesk",
        "deviceId": "pc-win-01",
        "favoriteAlbums": [{
            "albumLeaf": "Miles Davis - Kind of Blue",
            "relativeHint": "Jazz/Miles Davis - Kind of Blue",
            "title": "Kind of Blue",
            "artist": "Miles Davis",
            "officialDr": 14
        }],
        "favoriteTracks": [],
        "playlists": [],
        "albumPlayStats": [{
            "album": {
                "albumLeaf": "Miles Davis - Kind of Blue",
                "title": "Kind of Blue",
                "artist": "Miles Davis"
            },
            "playCount": 9,
            "lastPlayedAt": 1_950_000_000,
            "officialDr": 14
        }],
        "trackPlayStats": [],
        "lyricOffsets": []
    });
    let incoming: ListeningJournalBundle = serde_json::from_value(desktop_json).unwrap();
    let summary = merge_listening_journal(&core.db, &incoming).unwrap();
    assert_eq!(summary.merged_favorite_albums, 1);
    assert_eq!(summary.merged_album_drs, 1);

    let brief = core.db.get_album_brief(&alb_id).unwrap().unwrap();
    assert_eq!(brief.official_dr, 14);
    assert!(brief.is_favorite);

    // Exported mobile bundle MUST serialize `"albumLeaf"` (desktop-compatible) and `"officialDr"`.
    let exported = export_listening_journal(&core.db, "FiiO M21").unwrap();
    let exported_val = serde_json::to_value(&exported).unwrap();
    assert_eq!(
        exported_val["favoriteAlbums"][0]["albumLeaf"],
        json!("Miles Davis - Kind of Blue")
    );
    assert_eq!(exported_val["favoriteAlbums"][0]["officialDr"], json!(14));
    assert_eq!(exported_val["albumDrs"][0]["officialDr"], json!(14));

    // Verify `:28920` POST /api/journal/sync accepts `{ "journal": ... }` and returns BOTH `"journal"` & `"bundle"`.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let server = crate::ecosystem::lan_sync::LanSyncServer::new(Arc::new(NoopEventSink));
        server.set_database(core.db.clone());
        let st = server.start(tmp.path().join("lan"), 0, None).await.unwrap();
        let pin = server.pairing_pin();
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("http://127.0.0.1:{}/api/journal/sync?pin={pin}", st.listen_port))
            .header(crate::ecosystem::lan_sync::LAN_PIN_HEADER, &pin)
            .json(&json!({ "journal": exported_val }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], json!(true));
        assert!(body.get("journal").is_some(), "response must include desktop-compatible `journal` key");
        assert!(body.get("bundle").is_some(), "response must keep backward-compatible `bundle` key");
        assert_eq!(body["journal"]["favoriteAlbums"][0]["albumLeaf"], json!("Miles Davis - Kind of Blue"));
        server.stop();
    });
}

fn build_verbatim_16bit_stereo_flac(frames: &[(i16, i16)], override_md5: Option<[u8; 16]>) -> Vec<u8> {
    use crate::forensic::Rfc1321Md5;

    let mut md5 = Rfc1321Md5::new();
    for &(l, r) in frames {
        md5.update(&l.to_le_bytes());
        md5.update(&r.to_le_bytes());
    }
    let md5_bytes = override_md5.unwrap_or_else(|| md5.finalize());

    let n = frames.len() as u16;
    assert!((16..=4096).contains(&n));

    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    // Last metadata block (0x80) | type 0 (STREAMINFO), length = 34
    out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&n.to_be_bytes()); // min blocksize
    si[2..4].copy_from_slice(&n.to_be_bytes()); // max blocksize
    // sample rate 44100 (20 bits), channels-1 = 1 (3 bits), bps-1 = 15 (5 bits), total_samples (36 bits)
    let sr: u32 = 44_100;
    si[10] = (sr >> 12) as u8;
    si[11] = ((sr >> 4) & 0xff) as u8;
    si[12] = (((sr & 0x0f) << 4) as u8) | (1 << 1) | ((15 >> 4) as u8);
    si[13] = (((15 & 0x0f) << 4) as u8) | (((frames.len() as u64) >> 32) as u8 & 0x0f);
    si[14..18].copy_from_slice(&(frames.len() as u32).to_be_bytes());
    si[18..34].copy_from_slice(&md5_bytes);
    out.extend_from_slice(&si);

    // Frame header: sync 0xFFF8 (fixed blocksize), blocksize code 0b0111 (16-bit explicit),
    // sr code 0b1001 (44.1kHz), ch 0b0001 (stereo independent), bps 0b100 (16-bit), sample/frame no = 0
    let mut fh = vec![0xFFu8, 0xF8, 0x79, 0x18, 0x00];
    fh.extend_from_slice(&(n - 1).to_be_bytes());
    // CRC-8 (poly 0x07)
    let mut crc8 = 0u8;
    for &b in &fh {
        crc8 ^= b;
        for _ in 0..8 {
            crc8 = if (crc8 & 0x80) != 0 { (crc8 << 1) ^ 0x07 } else { crc8 << 1 };
        }
    }
    fh.push(crc8);

    let frame_start = out.len();
    out.extend_from_slice(&fh);
    // Subframe 0 (Left): 0 | type 000001 (VERBATIM) | 0 (no wasted bits) = 0x02
    out.push(0x02);
    for &(l, _) in frames {
        out.extend_from_slice(&l.to_be_bytes());
    }
    // Subframe 1 (Right): VERBATIM = 0x02
    out.push(0x02);
    for &(_, r) in frames {
        out.extend_from_slice(&r.to_be_bytes());
    }
    // CRC-16 (poly 0x8005)
    let mut crc16 = 0u16;
    for &b in &out[frame_start..] {
        crc16 ^= (b as u16) << 8;
        for _ in 0..8 {
            crc16 = if (crc16 & 0x8000) != 0 { (crc16 << 1) ^ 0x8005 } else { crc16 << 1 };
        }
    }
    out.extend_from_slice(&crc16.to_be_bytes());
    out
}

#[test]
fn v12_integrity_verifier_flac_md5_mismatch_wav_truncation_dsf_and_eac_log_crc() {
    use crate::forensic::{md5_hex, parse_rip_log_track_crcs, verify_track_integrity, IeeeCrc32, Rfc1321Md5};

    // 1. RFC 1321 standard test vectors
    let mut m_empty = Rfc1321Md5::new();
    m_empty.update(b"");
    assert_eq!(md5_hex(&m_empty.finalize()), "d41d8cd98f00b204e9800998ecf8427e");
    let mut m_abc = Rfc1321Md5::new();
    m_abc.update(b"abc");
    assert_eq!(md5_hex(&m_abc.finalize()), "900150983cd24fb0d6963f7d28e17f72");
    let mut crc_vec = IeeeCrc32::new();
    crc_vec.update(b"123456789");
    assert_eq!(crc_vec.finalize(), 0xcbf4_3926);

    let tmp = tempdir().unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);

    // 2. Valid FLAC with real STREAMINFO MD5 + matching EAC .log Copy CRC
    let frames: Vec<(i16, i16)> = (0..512)
        .map(|i| (((i * 37) as i16).wrapping_mul(19), -((i * 29) as i16).wrapping_mul(17)))
        .collect();
    let flac_ok_path = tmp.path().join("01 Clean.flac");
    fs::write(&flac_ok_path, build_verbatim_16bit_stereo_flac(&frames, None)).unwrap();

    let mut crc_expect = IeeeCrc32::new();
    for &(l, r) in &frames {
        crc_expect.update(&l.to_le_bytes());
        crc_expect.update(&r.to_le_bytes());
    }
    let expect_hex = format!("{:08X}", crc_expect.finalize());
    fs::write(
        tmp.path().join("Album.log"),
        format!("Exact Audio Copy V1.6\nTrack  1\n     Copy CRC {expect_hex}\n     Copy OK\nTrack  2\n     Copy CRC DEADBEEF\n"),
    )
    .unwrap();
    let parsed_map = parse_rip_log_track_crcs(&fs::read_to_string(tmp.path().join("Album.log")).unwrap());
    assert_eq!(parsed_map.get(&1).unwrap()[0], expect_hex);

    let rep_ok = verify_track_integrity(
        flac_ok_path.to_str().unwrap(),
        Some(1),
        Some(tmp.path().to_str().unwrap()),
        &cancel,
    )
    .unwrap();
    assert_eq!(rep_ok.status, "verified");
    assert_eq!(rep_ok.verdict, "MD5 校验一致");
    assert_eq!(rep_ok.rip_crc_status, "matched");
    assert_eq!(rep_ok.rip_crc_label, "抓轨 CRC 吻合");

    // 3. Mismatched FLAC MD5 + mismatched rip log CRC on track 2
    let flac_bad_path = tmp.path().join("02 Tampered.flac");
    fs::write(&flac_bad_path, build_verbatim_16bit_stereo_flac(&frames, Some([0xAB; 16]))).unwrap();
    let rep_bad = verify_track_integrity(
        flac_bad_path.to_str().unwrap(),
        Some(2),
        Some(tmp.path().to_str().unwrap()),
        &cancel,
    )
    .unwrap();
    assert_eq!(rep_bad.status, "mismatch");
    assert_eq!(rep_bad.verdict, "MD5 不匹配或帧损坏");
    assert_eq!(rep_bad.rip_crc_status, "mismatch");

    // 4. Truncated WAV detected cleanly as corrupt
    let wav_trunc = tmp.path().join("03 Trunc.wav");
    write_v3_pcm16_wav(&wav_trunc, 44_100, 4096, 12_000);
    let mut raw_wav = fs::read(&wav_trunc).unwrap();
    raw_wav.truncate(raw_wav.len() / 2);
    fs::write(&wav_trunc, raw_wav).unwrap();
    let rep_wav = verify_track_integrity(wav_trunc.to_str().unwrap(), None, None, &cancel).unwrap();
    assert_eq!(rep_wav.status, "corrupt");

    // 5. Valid DSF container passes block integrity
    let dsf_ok = tmp.path().join("04 Master.dsf");
    write_synthetic_dsf(&dsf_ok, &[0x69; 4096], &[0x69; 4096]);
    let rep_dsf = verify_track_integrity(dsf_ok.to_str().unwrap(), None, None, &cancel).unwrap();
    assert_eq!(rep_dsf.status, "verified");
    assert_eq!(rep_dsf.verdict, "DSD 采样块完整");
}

#[test]
fn v12_dsd_audible_envelope_stereo_phase_correlation_crest_and_stage_visibility_gate() {
    use crate::audio::{
        compute_audible_meter_and_stereo_readonly, dop_marker_for_frame,
        pack_live_stereo_telemetry_u64, unpack_live_stereo_telemetry_u64, OutputSampleFormat,
        LIVE_METER_ACTIVE_BIT,
    };

    // 1. PCM16 mono (L == R) -> phase +1.00; inverted (L == -R) -> phase -1.00; crest ~3.0 dB on sine
    let mut pcm_mono = Vec::new();
    let mut pcm_inv = Vec::new();
    for i in 0..2048usize {
        let s = (2.0 * std::f64::consts::PI * 1000.0 * (i as f64) / 44_100.0).sin();
        let v = (s * 16_384.0) as i16;
        pcm_mono.extend_from_slice(&v.to_le_bytes());
        pcm_mono.extend_from_slice(&v.to_le_bytes());
        pcm_inv.extend_from_slice(&v.to_le_bytes());
        pcm_inv.extend_from_slice(&(-v).to_le_bytes());
    }
    let mono_snap = pcm_mono.clone();
    let (pl, pr, _rl, _rr, ph_mono, crest_mono) =
        compute_audible_meter_and_stereo_readonly(&pcm_mono, OutputSampleFormat::Pcm16Le, 2, false);
    assert_eq!(pcm_mono, mono_snap, "Redline #0: read-only meter must never mutate PCM bytes");
    assert!((ph_mono - 1.0).abs() < 0.01, "mono phase expected +1.0, got {ph_mono}");
    assert!((crest_mono - 3.01).abs() < 0.5, "sine crest expected ~3.0 dB, got {crest_mono}");
    assert!(pl > -7.0 && pr > -7.0);

    let (_, _, _, _, ph_inv, _) =
        compute_audible_meter_and_stereo_readonly(&pcm_inv, OutputSampleFormat::Pcm16Le, 2, false);
    assert!((ph_inv - (-1.0)).abs() < 0.01, "inverted phase expected -1.0, got {ph_inv}");

    // 2. Audible 2 kHz modulated DoP DSD64 produces non-floor dBFS envelope & exact stereo polarity
    let mut dop_in_phase = Vec::new();
    let mut dop_out_phase = Vec::new();
    for i in 0..256u64 {
        let marker = dop_marker_for_frame(i);
        // 32-frame (~180 µs half-cycle -> ~2.75 kHz audible square-modulated PDM)
        let pos_half = (i / 32) % 2 == 0;
        let b_pos = if pos_half { 0xFF } else { 0x00 };
        let b_neg = if pos_half { 0x00 } else { 0xFF };
        dop_in_phase.extend_from_slice(&[0x00, b_pos, b_pos, marker]);
        dop_in_phase.extend_from_slice(&[0x00, b_pos, b_pos, marker]);
        dop_out_phase.extend_from_slice(&[0x00, b_pos, b_pos, marker]);
        dop_out_phase.extend_from_slice(&[0x00, b_neg, b_neg, marker]);
    }
    let (dpl, dpr, _, _, dph_in, _) =
        compute_audible_meter_and_stereo_readonly(&dop_in_phase, OutputSampleFormat::Dop32Le, 2, false);
    assert!(dpl > -3.0 && dpr > -3.0, "audible DoP DSD64 must show active level, got ({dpl}, {dpr})");
    assert!(dph_in > 0.95, "in-phase DoP DSD64 expected phase ~+1.0, got {dph_in}");
    let (_, _, _, _, dph_out, _) =
        compute_audible_meter_and_stereo_readonly(&dop_out_phase, OutputSampleFormat::Dop32Le, 2, false);
    assert!(dph_out < -0.95, "inverted DoP DSD64 expected phase ~-1.0, got {dph_out}");

    // 3. Stereo telemetry bit-packing roundtrip
    let packed = pack_live_stereo_telemetry_u64(true, -0.456, 14.25);
    assert_ne!(packed & LIVE_METER_ACTIVE_BIT, 0);
    let (act, ph_u, cr_u) = unpack_live_stereo_telemetry_u64(packed);
    assert!(act);
    assert!((ph_u - (-0.456)).abs() < 0.002);
    assert!((cr_u - 14.25).abs() < 0.02);

    // 4. Foreground stage gate: when `set_meter_stage_visible(false)`, pull_audio_bytes skips meter updates
    let tmp = tempdir().unwrap();
    let wav = tmp.path().join("gate.wav");
    write_v3_pcm16_wav(&wav, 44_100, 16_384, 18_000);
    let core = AppCore::new_in_memory(tmp.path().join("f"), tmp.path().join("c"), Arc::new(CaptureSink::new())).unwrap();
    core.audio.set_meter_stage_visible(false);
    assert!(!core.audio.is_meter_stage_visible());
    assert_eq!(core.audio.read_live_level_meter_packed() & LIVE_METER_ACTIVE_BIT, 0);
    assert_eq!(core.audio.read_live_stereo_telemetry_packed() & LIVE_METER_ACTIVE_BIT, 0);
}

#[test]
fn v12_smart_collections_presets_and_custom_rules_sql_query() {
    use crate::db::AlbumV3Meta;
    use crate::models::{LocalAlbum, LocalTrack, SmartCollectionRule};

    let tmp = tempdir().unwrap();
    let core = AppCore::new_in_memory(
        tmp.path().join("files"),
        tmp.path().join("cache"),
        Arc::new(CaptureSink::new()),
    )
    .unwrap();
    let now = chrono::Utc::now().timestamp();

    core.db
        .upsert_local_album_v3(
            &LocalAlbum {
                id: "alb-dr15".to_string(),
                title: "Mahler 5".to_string(),
                artist: "Karajan".to_string(),
                format_badge: "FLAC 24bit/96kHz".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                folder_path: "/music/Mahler5".to_string(),
                track_count: 1,
                total_duration_secs: 600.0,
                is_favorite: true,
                added_at: now,
                ..Default::default()
            },
            &AlbumV3Meta {
                release_year: Some(1973),
                res_tier: "hires_96",
                container: "flac",
                composer: "Gustav Mahler",
                label: "Deutsche Grammophon",
                catalog_no: "479 1234",
                ..Default::default()
            },
        )
        .unwrap();
    core.db.set_album_official_dr("alb-dr15", 15).unwrap();
    core.db
        .replace_album_tracks(
            "alb-dr15",
            &[LocalTrack {
                id: "tr-m5-1".to_string(),
                album_id: "alb-dr15".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Adagietto".to_string(),
                artist: "Karajan".to_string(),
                file_path: "/music/Mahler5/01.flac".to_string(),
                duration_secs: 600.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();

    core.db
        .upsert_local_album_v3(
            &LocalAlbum {
                id: "alb-cd-pop".to_string(),
                title: "Loud Pop".to_string(),
                artist: "Pop Star".to_string(),
                format_badge: "FLAC 16bit/44.1kHz".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                folder_path: "/music/Pop".to_string(),
                track_count: 1,
                total_duration_secs: 200.0,
                is_favorite: false,
                added_at: now + 1,
                ..Default::default()
            },
            &AlbumV3Meta {
                release_year: Some(2023),
                res_tier: "cd",
                container: "flac",
                ..Default::default()
            },
        )
        .unwrap();
    core.db.set_album_official_dr("alb-cd-pop", 6).unwrap();

    let listed = core.dispatch_command("library_list_smart_collections", "{}").unwrap();
    let arr = listed.as_array().unwrap();
    assert!(arr.len() >= 4);
    assert_eq!(arr[0]["id"], json!("preset:high_dr"));
    assert_eq!(arr[0]["matchingAlbums"], json!(1));
    assert_eq!(arr[1]["id"], json!("preset:hires_master"));
    assert_eq!(arr[1]["matchingAlbums"], json!(1));
    assert_eq!(arr[2]["id"], json!("preset:unplayed_gems"));
    assert_eq!(arr[2]["matchingAlbums"], json!(2));

    // Save custom DG Mahler DR12+ smart collection and query its tracks
    let saved = core
        .dispatch_command(
            "library_save_smart_collection",
            &json!({
                "name": "DG 马勒高动态",
                "rules": SmartCollectionRule {
                    min_dr: 12,
                    composer_keyword: "Mahler".to_string(),
                    label_keyword: "Deutsche".to_string(),
                    favorites_only: true,
                    ..Default::default()
                }
            })
            .to_string(),
        )
        .unwrap();
    let custom_id = saved["id"].as_str().unwrap().to_string();
    let queried = core
        .dispatch_command("library_query_smart_collection", &json!({ "id": custom_id }).to_string())
        .unwrap();
    assert_eq!(queried["albums"].as_array().unwrap().len(), 1);
    assert_eq!(queried["albums"][0]["officialDr"], json!(15));
    assert_eq!(queried["tracks"].as_array().unwrap().len(), 1);
}

#[test]
fn v12_lan_v7_remote_lyrics_and_booklet_http206_range_stream_and_security() {
    use crate::ecosystem::lan_sync::{LanSyncServer, LAN_PIN_HEADER, LAN_PROTOCOL_VERSION};

    assert!(LAN_PROTOCOL_VERSION >= 8);

    let tmp = tempdir().unwrap();
    let music = tmp.path().join("Music").join("Beethoven - Eroica");
    fs::create_dir_all(&music).unwrap();
    let wav_path = music.join("01 Allegro.wav");
    write_v3_pcm16_wav(&wav_path, 44_100, 4410, 12_000);
    fs::write(
        music.join("01 Allegro.lrc"),
        "[00:01.00]First line\n[00:01.00]第一句中文翻译\n[00:05.50]Second line\n",
    )
    .unwrap();
    let pdf_bytes = b"%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n".to_vec();
    fs::write(music.join("Booklet.pdf"), &pdf_bytes).unwrap();
    fs::write(
        music.join("Eroica.log"),
        "Exact Audio Copy V1.6\nTrack  1\n     Copy CRC A1B2C3D4\n",
    )
    .unwrap();

    let core = AppCore::new_in_memory(
        tmp.path().join("files"),
        tmp.path().join("cache"),
        Arc::new(CaptureSink::new()),
    )
    .unwrap();
    core.dispatch_command("library_scan", &json!({ "roots": [tmp.path().join("Music")] }).to_string())
        .unwrap();
    let alb = core.db.list_local_albums(None, None, false).unwrap().remove(0);
    let tr = core.db.get_album_tracks(&alb.id).unwrap().remove(0);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let server = LanSyncServer::new(Arc::new(NoopEventSink));
        server.set_database(core.db.clone());
        let st = server.start(tmp.path().join("lan"), 0, None).await.unwrap();
        let pin = server.pairing_pin();
        let base = format!("http://127.0.0.1:{}", st.listen_port);
        let client = reqwest::Client::new();

        // 1. Missing PIN rejected with 401
        let unauth = client
            .get(format!("{base}/api/lyrics?trackId={}", tr.id))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        // 2. GET /api/lyrics returns bilingual synced lyrics
        let lyr_resp = client
            .get(format!("{base}/api/lyrics?trackId={}&pin={pin}", tr.id))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(lyr_resp.status().as_u16(), 200);
        let lyr_json: serde_json::Value = lyr_resp.json().await.unwrap();
        assert_eq!(lyr_json["hasLyrics"], json!(true));
        let first_line = lyr_json["syncedLyrics"][0]["text"].as_str().unwrap_or("");
        assert!(first_line.contains("First line") && first_line.contains("第一句中文翻译"));

        // 3. GET /api/booklet returns Booklet.pdf + Eroica.log
        let bk_resp = client
            .get(format!("{base}/api/booklet?albumId={}&pin={pin}", alb.id))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(bk_resp.status().as_u16(), 200);
        let bk_json: serde_json::Value = bk_resp.json().await.unwrap();
        assert_eq!(bk_json["booklets"][0]["fileName"], json!("Booklet.pdf"));
        assert_eq!(bk_json["booklets"][0]["kind"], json!("pdf"));
        assert_eq!(bk_json["ripLogs"].as_array().unwrap().len(), 1);

        // 4. GET /api/booklet/file rejects arbitrary path param (400) & out-of-bounds index (404)
        let bad_path = client
            .get(format!("{base}/api/booklet/file?albumId={}&index=0&path=/etc/passwd&pin={pin}", alb.id))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(bad_path.status().as_u16(), 400);

        let oob = client
            .get(format!("{base}/api/booklet/file?albumId={}&index=99&pin={pin}", alb.id))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(oob.status().as_u16(), 404);

        // 5. GET /api/booklet/file supports HTTP 206 byte-range streaming
        let range_resp = client
            .get(format!("{base}/api/booklet/file?albumId={}&index=0&pin={pin}", alb.id))
            .header(LAN_PIN_HEADER, &pin)
            .header("Range", "bytes=0-7")
            .send()
            .await
            .unwrap();
        assert_eq!(range_resp.status().as_u16(), 206);
        assert_eq!(range_resp.bytes().await.unwrap().as_ref(), &pdf_bytes[0..8]);

        server.stop();
    });
}

// ============================================================================
// v13.0.0 Flagship Regression Suite
// ============================================================================

#[test]
fn v13_db_migration_v8_to_v9_and_track_bookmarks_journal_merge() {
    use crate::db::Database;
    use crate::ecosystem::journal_sync::{
        export_listening_journal, merge_listening_journal, JournalTrackBookmarkEntry,
        JournalTrackRef, ListeningJournalBundle, JOURNAL_FORMAT_VERSION,
    };

    let tmp = tempdir().unwrap();
    let files_dir = tmp.path().join("files");
    let cache_dir = tmp.path().join("cache");
    let music = tmp.path().join("Music").join("Karajan - Mahler 5");
    fs::create_dir_all(&music).unwrap();
    let wav = music.join("04 Adagietto.wav");
    write_v3_pcm16_wav(&wav, 44_100, 4410, 12_000);

    // 1. Seed a real v8 database on disk (user_version = 8, NO track_bookmarks table yet)
    {
        let core = AppCore::new(
            files_dir.clone(),
            cache_dir.clone(),
            None,
            Arc::new(NoopEventSink),
        )
        .unwrap();
        core.dispatch_command(
            "library_scan",
            &json!({ "roots": [tmp.path().join("Music")] }).to_string(),
        )
        .unwrap();
    }
    let db_path = files_dir.join("hires_dap.db");
    {
        let raw_conn = rusqlite::Connection::open(&db_path).unwrap();
        raw_conn
            .execute("DROP TABLE IF EXISTS track_bookmarks", [])
            .unwrap();
        raw_conn.pragma_update(None, "user_version", 8).unwrap();
    }

    // 2. Re-open -> idempotent migration upgrades user_version 8 -> 9 preserving albums & adding track_bookmarks
    let db = Database::open(&db_path).unwrap();
    let ver: i64 = {
        let raw_conn = rusqlite::Connection::open(&db_path).unwrap();
        raw_conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(ver, 9);

    let albums = db.list_local_albums(None, None, false).unwrap();
    assert_eq!(albums.len(), 1);
    let tracks = db.get_album_tracks(&albums[0].id).unwrap();
    assert_eq!(tracks.len(), 1);
    let tid = tracks[0].id.clone();

    // 3. Upsert bookmark + 50ms proximity dedup + export + re-merge idempotency
    let bm1 = db.upsert_track_bookmark(&tid, 42.350, "华彩段").unwrap();
    let bm1_dup = db.upsert_track_bookmark(&tid, 42.365, "华彩高潮").unwrap();
    assert_eq!(bm1.id, bm1_dup.id, "within 50ms must update existing anchor in place");
    let listed = db.list_track_bookmarks(&tid).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].label, "华彩高潮");

    let exported = export_listening_journal(&db, "FiiO M21").unwrap();
    assert_eq!(exported.track_bookmarks.len(), 1);
    assert_eq!(exported.track_bookmarks[0].label, "华彩高潮");
    assert_eq!(exported.track_bookmarks[0].position_ms, Some(42_365));

    // Incoming cross-platform desktop bundle using `bookmarks` alias + `positionMs`
    let incoming_json = serde_json::json!({
        "formatVersion": JOURNAL_FORMAT_VERSION,
        "exportedAt": 1_760_000_000i64,
        "deviceName": "Desktop PC",
        "bookmarks": [
            {
                "track": {
                    "albumLeaf": "Karajan - Mahler 5",
                    "fileName": "04 Adagietto.wav",
                    "title": tracks[0].title,
                    "artist": tracks[0].artist
                },
                "positionMs": 95250,
                "label": "人声齿音测试",
                "createdAt": 1_760_000_000i64,
                "updatedAt": 1_760_000_000i64
            }
        ]
    });
    let incoming: ListeningJournalBundle = serde_json::from_value(incoming_json).unwrap();
    let summary = merge_listening_journal(&db, &incoming).unwrap();
    assert_eq!(summary.merged_bookmarks, 1);

    // Second merge is 100% idempotent
    let summary2 = merge_listening_journal(&db, &incoming).unwrap();
    assert_eq!(summary2.merged_bookmarks, 0);
    assert_eq!(db.list_track_bookmarks(&tid).unwrap().len(), 2);

    // Delete works cleanly
    assert!(db.delete_track_bookmark(&bm1.id).unwrap());
    assert_eq!(db.list_track_bookmarks(&tid).unwrap().len(), 1);
    let _ = JournalTrackBookmarkEntry::default();
    let _ = JournalTrackRef::default();
}

#[test]
fn v13_cross_platform_booklet_files_tool_hint_and_lyrics_time_ms_secs_parity() {
    use crate::ecosystem::lan_sync::{LanSyncServer, LAN_PIN_HEADER, LAN_PROTOCOL_VERSION};
    use crate::ecosystem::pc_home_client::{
        normalize_remote_booklet_payload, normalize_remote_lyrics_payload,
    };

    assert_eq!(LAN_PROTOCOL_VERSION, 8);

    // 1. Desktop `:28930` payload using `files` + `toolHint` + `timeMs` normalizes cleanly
    let desktop_booklet = serde_json::json!({
        "ok": true,
        "albumId": "pc-alb-1",
        "albumTitle": "Mahler 5",
        "files": [
            { "index": 0, "kind": "pdf", "fileName": "DG.pdf", "sizeBytes": 2048, "mimeType": "application/pdf", "url": "/api/booklet/file?albumId=pc-alb-1&index=0" }
        ],
        "ripLogs": [
            { "fileName": "EAC.log", "path": "EAC.log", "sizeBytes": 300, "toolHint": "Exact Audio Copy", "encoding": "UTF-8", "content": "Copy OK" }
        ]
    });
    let norm_bk = normalize_remote_booklet_payload(desktop_booklet);
    assert_eq!(norm_bk["booklets"][0]["fileName"], json!("DG.pdf"));
    assert_eq!(norm_bk["files"][0]["fileName"], json!("DG.pdf"));
    assert_eq!(norm_bk["ripLogs"][0]["ripper"], json!("Exact Audio Copy"));
    assert_eq!(norm_bk["ripLogs"][0]["toolHint"], json!("Exact Audio Copy"));

    let desktop_lyrics = serde_json::json!({
        "ok": true,
        "trackId": "t1",
        "hasLyrics": true,
        "syncedLyrics": [
            { "timeMs": 12500, "text": "From timeMs" },
            { "timeSecs": 24.75, "text": "From timeSecs" }
        ]
    });
    let norm_lyr = normalize_remote_lyrics_payload(desktop_lyrics);
    assert!((norm_lyr["syncedLyrics"][0]["timeSecs"].as_f64().unwrap() - 12.5).abs() < 1e-6);
    assert_eq!(norm_lyr["syncedLyrics"][1]["timeMs"], json!(24750));

    // 2. Live DAP `:28920` server outputs BOTH `booklets` & `files`, `ripper` & `toolHint`, `timeSecs` & `timeMs`
    let tmp = tempdir().unwrap();
    let music = tmp.path().join("Music").join("Beethoven - 9th");
    fs::create_dir_all(&music).unwrap();
    let wav = music.join("01 Allegro.wav");
    write_v3_pcm16_wav(&wav, 44_100, 4410, 12_000);
    fs::write(music.join("01 Allegro.lrc"), "[00:08.50]Freude schoener Goetterfunken\n").unwrap();
    fs::write(music.join("Booklet.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();
    fs::write(music.join("EAC.log"), "Exact Audio Copy V1.6\nCopy OK\n").unwrap();

    let core = AppCore::new_in_memory(
        tmp.path().join("files"),
        tmp.path().join("cache"),
        Arc::new(NoopEventSink),
    )
    .unwrap();
    core.dispatch_command(
        "library_scan",
        &json!({ "roots": [tmp.path().join("Music")] }).to_string(),
    )
    .unwrap();
    let alb = core.db.list_local_albums(None, None, false).unwrap().remove(0);
    let tr = core.db.get_album_tracks(&alb.id).unwrap().remove(0);

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let server = LanSyncServer::new(Arc::new(NoopEventSink));
        server.set_database(core.db.clone());
        let st = server.start(tmp.path().join("Music"), 0, None).await.unwrap();
        let base = format!("http://127.0.0.1:{}", st.listen_port);
        let pin = server.pairing_pin();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let bk: serde_json::Value = client
            .get(format!("{base}/api/booklet?albumId={}&pin={pin}", alb.id))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bk["booklets"][0]["fileName"], json!("Booklet.pdf"));
        assert_eq!(bk["files"][0]["fileName"], json!("Booklet.pdf"));
        assert!(bk["files"][0]["url"].as_str().unwrap().contains("/api/booklet/file?albumId="));
        assert_eq!(bk["ripLogs"][0]["ripper"], bk["ripLogs"][0]["toolHint"]);

        let lyr: serde_json::Value = client
            .get(format!("{base}/api/lyrics?trackId={}&pin={pin}", tr.id))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lyr["syncedLyrics"][0]["timeMs"], json!(8500));
        assert!((lyr["syncedLyrics"][0]["timeSecs"].as_f64().unwrap() - 8.5).abs() < 1e-6);

        server.stop();
    });
}

#[test]
fn v13_edition_diff_zero_padded_fake_24bit_clipping_and_coaxial_48bin_spectrum() {
    use crate::forensic::{compare_mastering_editions, EditionDiffTarget};

    let tmp = tempdir().unwrap();

    // Slot A: Genuine 16-bit / 44.1 kHz clean dynamic sine (-12 dBFS, 0 clipping)
    let clean_cd = tmp.path().join("01_first_press_cd.wav");
    write_v3_pcm16_wav(&clean_cd, 44_100, 44_100, 8_000);

    // Slot B: Zero-padded fake 24-bit / 96 kHz WAV (low byte == 0x00, clipped full-scale peaks!)
    let fake_24_path = tmp.path().join("01_remaster_fake24.wav");
    {
        let sample_rate = 96_000u32;
        let frames = 48_000usize;
        let data_bytes = (frames * 2 * 3) as u32;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&(36u32 + data_bytes).to_le_bytes());
        buf.extend_from_slice(b"WAVEfmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 6).to_le_bytes());
        buf.extend_from_slice(&6u16.to_le_bytes());
        buf.extend_from_slice(&24u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            // Hard-clipped square-ish wave padded with 0x00 LSB (16-bit shifted << 8 into 24-bit!)
            let s16: i16 = if (i / 48) % 2 == 0 { i16::MAX } else { -i16::MAX };
            let s24: i32 = (s16 as i32) << 8;
            let bytes = s24.to_le_bytes();
            buf.extend_from_slice(&bytes[0..3]);
            buf.extend_from_slice(&bytes[0..3]);
        }
        fs::write(&fake_24_path, buf).unwrap();
    }

    let report = compare_mastering_editions(
        &EditionDiffTarget {
            label: "日版首版 CD",
            title: "First Press",
            file_path: clean_cd.to_str().unwrap(),
            cue_path: None,
            start_secs: None,
            end_secs: None,
        },
        &EditionDiffTarget {
            label: "伪 24-bit 重制版",
            title: "Loud Remaster",
            file_path: fake_24_path.to_str().unwrap(),
            cue_path: None,
            start_secs: None,
            end_secs: None,
        },
    )
    .unwrap();

    assert_eq!(report.slot_a.container_bit_depth, 16);
    assert!(!report.slot_a.is_zero_padded_fake_bit_depth);
    assert_eq!(report.slot_a.clipped_samples, 0);

    assert_eq!(report.slot_b.container_bit_depth, 24);
    assert!(report.slot_b.effective_bit_depth <= 16);
    assert!(report.slot_b.is_zero_padded_fake_bit_depth);
    assert!(report.slot_b.clipped_samples > 100, "clipped remaster must report 0 dBFS clips");

    assert_eq!(report.aligned_bins_a.len(), 48);
    assert_eq!(report.aligned_bins_b.len(), 48);
    assert!(report.shared_max_freq_hz >= 48_000);
    // Above 22.05 kHz Nyquist, Slot A's coaxial bins must drop to -120.0 dBFS floor
    assert_eq!(*report.aligned_bins_a.last().unwrap(), -120.0);
    assert!(report.summary_verdict.contains("补零"));
}

#[test]
fn v13_dac_clock_domain_queue_coalescing_preserves_current_and_intra_domain_order() {
    use crate::audio::{classify_dac_clock_domain, count_upcoming_clock_switches};
    use crate::models::LocalTrack;

    fn mk_tr(id: &str, rate: u32, fmt: &str) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: "alb".to_string(),
            disc_no: 1,
            track_no: 1,
            title: id.to_string(),
            artist: "Art".to_string(),
            file_path: format!("/tmp/{id}.flac"),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 180.0,
            format: fmt.to_string(),
            sample_rate: rate,
            bit_depth: if rate >= 2_800_000 { 1 } else { 24 },
            channels: 2,
            bitrate_kbps: 1411,
            is_favorite: false,
            cover_path: None,
        }
    }

    assert_eq!(classify_dac_clock_domain(&mk_tr("a", 44_100, "FLAC")), (0, 44_100));
    assert_eq!(classify_dac_clock_domain(&mk_tr("b", 176_400, "FLAC")), (0, 176_400));
    assert_eq!(classify_dac_clock_domain(&mk_tr("c", 96_000, "FLAC")), (1, 96_000));
    assert_eq!(classify_dac_clock_domain(&mk_tr("d", 2_822_400, "DSF")), (2, 2_822_400));

    let mut queue = vec![
        mk_tr("cur_96k", 96_000, "FLAC"),
        mk_tr("dsd64_1", 2_822_400, "DSF"),
        mk_tr("pcm44_1", 44_100, "FLAC"),
        mk_tr("pcm192_1", 192_000, "FLAC"),
        mk_tr("pcm44_2", 44_100, "WAV"),
        mk_tr("pcm96_1", 96_000, "FLAC"),
        mk_tr("dsd128_1", 5_644_800, "DFF"),
        mk_tr("pcm88_1", 88_200, "FLAC"),
    ];
    let (before_sw, before_dom) = count_upcoming_clock_switches(&queue, 0);
    assert_eq!(before_sw, 7);
    assert!(before_dom >= 5);

    // Stable sort only the tail [1..], preserving current index 0 untouched!
    queue[1..].sort_by_key(classify_dac_clock_domain);
    assert_eq!(queue[0].id, "cur_96k");
    let ordered_ids: Vec<&str> = queue[1..].iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ordered_ids,
        vec![
            "pcm44_1",  // 44.1k #1 (stable order preserved!)
            "pcm44_2",  // 44.1k #2
            "pcm88_1",  // 88.2k
            "pcm96_1",  // 48k domain: 96k
            "pcm192_1", // 48k domain: 192k
            "dsd64_1",  // DSD domain: DSD64
            "dsd128_1", // DSD domain: DSD128
        ]
    );
    let (after_sw, after_dom) = count_upcoming_clock_switches(&queue, 0);
    assert!(after_sw < before_sw);
    assert!(after_dom <= 3);
}

#[test]
fn v13_reverse_wireless_archival_dap_to_pc_diff_64k_stream_cue_dedup_and_404_hint() {
    use crate::ecosystem::lan_sync::{LanSyncServer, LAN_PIN_HEADER};
    use crate::ecosystem::pc_home_client::{
        collect_local_album_archival_files, PcHomeLibraryClient,
    };

    let tmp = tempdir().unwrap();
    let dap_music = tmp.path().join("DapMusic").join("Miles Davis - Kind of Blue");
    let pc_dest = tmp.path().join("PcArchive");
    fs::create_dir_all(&dap_music).unwrap();
    fs::create_dir_all(&pc_dest).unwrap();

    // Create a monolithic WAV + CUE (2 virtual tracks sharing 1 WAV) + cover + junk `._*`
    let wav_path = dap_music.join("CDImage.wav");
    write_v3_pcm16_wav(&wav_path, 44_100, 44_100, 12_000);
    let cue_path = dap_music.join("CDImage.cue");
    fs::write(
        &cue_path,
        "PERFORMER \"Miles Davis\"\nTITLE \"Kind of Blue\"\nFILE \"CDImage.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"So What\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"Freddie Freeloader\"\n    INDEX 01 00:00:35\n",
    )
    .unwrap();
    fs::write(dap_music.join("cover.jpg"), &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).unwrap();
    fs::write(dap_music.join("._CDImage.wav"), b"macos_resource_fork_junk").unwrap();

    let core = AppCore::new_in_memory(
        tmp.path().join("files"),
        tmp.path().join("cache"),
        Arc::new(NoopEventSink),
    )
    .unwrap();
    core.dispatch_command(
        "library_scan",
        &json!({ "roots": [tmp.path().join("DapMusic")] }).to_string(),
    )
    .unwrap();
    let alb = core.db.list_local_albums(None, None, false).unwrap().remove(0);
    let tracks = core.db.get_album_tracks(&alb.id).unwrap();
    assert_eq!(tracks.len(), 2, "CUE must produce 2 virtual tracks");

    // 1. Archival file collector deduplicates shared CUE backing WAV & drops `._*` junk
    let files = collect_local_album_archival_files(&alb, &tracks);
    let names: Vec<String> = files
        .iter()
        .map(|(_, rel, _)| rel.rsplit('/').next().unwrap_or("").to_string())
        .collect();
    assert_eq!(names.iter().filter(|n| n.as_str() == "CDImage.wav").count(), 1);
    assert!(names.contains(&"CDImage.cue".to_string()));
    assert!(names.contains(&"cover.jpg".to_string()));
    assert!(!names.iter().any(|n| n.starts_with("._")));

    // 2. End-to-end reverse archival DAP -> PC (first run uploads all 3 files; second run skips all 3 via /api/diff!)
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let pc_server = LanSyncServer::new(Arc::new(NoopEventSink));
        pc_server.set_database(core.db.clone());
        let st = pc_server.start(pc_dest.clone(), 0, None).await.unwrap();
        let pc_pin = pc_server.pairing_pin();

        let client = PcHomeLibraryClient::new(core.db.clone(), Arc::new(NoopEventSink)).unwrap();
        let _ = client
            .connect_and_fetch_library("127.0.0.1", Some(st.listen_port), &pc_pin, Some("Studio PC"))
            .await
            .unwrap();

        let res1 = client.upload_local_album_to_pc(&alb.id).await.unwrap();
        assert_eq!(res1["uploadedFiles"], json!(3));
        assert_eq!(res1["skippedFiles"], json!(0));
        assert_eq!(res1["cancelled"], json!(false));

        // Second archival run: POST /api/diff detects identical existing files -> 0 uploaded, 3 skipped!
        let res2 = client.upload_local_album_to_pc(&alb.id).await.unwrap();
        assert_eq!(res2["uploadedFiles"], json!(0));
        assert_eq!(res2["skippedFiles"], json!(3));

        pc_server.stop();

        // 3. Old PC server returning 404 on /api/diff yields friendly v13.0 upgrade message
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let old_port = listener.local_addr().unwrap().port();
        let old_task = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let mut req_buf = vec![0u8; 4096];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&req_buf[..n]);
                if head.contains("POST /api/diff") {
                    let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let body = r#"{"ok":true,"deviceName":"Old PC","albums":[]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });
        let _ = client
            .connect_and_fetch_library("127.0.0.1", Some(old_port), "1234", Some("Old PC"))
            .await
            .unwrap();
        let err_msg = client
            .upload_local_album_to_pc(&alb.id)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err_msg.contains("v13.0"),
            "404 on /api/diff must display friendly v13.0 desktop upgrade hint, got: {err_msg}"
        );
        old_task.abort();
        let _ = LAN_PIN_HEADER;
    });
}

#[test]
fn v14_screen_off_and_stage_hidden_zero_meter_telemetry_gate() {
    use crate::models::LocalTrack;

    let tmp = tempdir().unwrap();
    let wav_path = tmp.path().join("tone_44k1.wav");
    write_v3_pcm16_wav(&wav_path, 44_100, 44_100, 24_000);

    let core = AppCore::new_in_memory(
        tmp.path().join("files"),
        tmp.path().join("cache"),
        Arc::new(NoopEventSink),
    )
    .unwrap();
    let tr = LocalTrack {
        id: "trk-v14-meter".to_string(),
        album_id: "alb-v14-meter".to_string(),
        disc_no: 1,
        track_no: 1,
        title: "Meter Gate Test".to_string(),
        artist: "Test".to_string(),
        file_path: wav_path.to_string_lossy().into_owned(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: 1.0,
        format: "WAV".to_string(),
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        bitrate_kbps: 1411,
        is_favorite: false,
        cover_path: None,
    };

    core.audio.play_track(tr).unwrap();
    core.audio.set_ui_visible(true);
    core.audio.set_meter_stage_visible(true);
    assert!(core.audio.is_meter_telemetry_active());

    let mut pcm_buf = vec![0u8; 4096];
    let n = core.audio.pull_audio_bytes(&mut pcm_buf);
    assert!(n > 0);
    assert_ne!(
        core.audio.read_live_level_meter_packed() >> 63,
        0,
        "Active foreground stage must populate live level meter"
    );

    // 1. Screen-off / ON_STOP (`set_ui_visible(false)`) immediately zeros meter active bit & bypasses math
    core.audio.set_ui_visible(false);
    assert!(!core.audio.is_meter_telemetry_active());
    assert_eq!(core.audio.read_live_level_meter_packed() >> 63, 0);
    assert_eq!(core.audio.read_live_stereo_telemetry_packed() >> 63, 0);
    let n2 = core.audio.pull_audio_bytes(&mut pcm_buf);
    assert!(n2 > 0, "Audio stream must continue Bit-Perfect while screen is off");
    assert_eq!(
        core.audio.read_live_level_meter_packed() >> 63,
        0,
        "Screen-off pull_audio_bytes must NOT run bypass meter math"
    );

    // 2. Wake up with peakMeterEnabled == false (`set_meter_stage_visible(false)`) stays at 0% meter CPU
    core.audio.set_ui_visible(true);
    core.audio.set_meter_stage_visible(false);
    assert!(!core.audio.is_meter_telemetry_active());
    let n3 = core.audio.pull_audio_bytes(&mut pcm_buf);
    assert!(n3 > 0);
    assert_eq!(core.audio.read_live_level_meter_packed() >> 63, 0);
}

#[test]
fn v14_batch_tracks_and_lan_manifest_generation_cache_eliminates_n_plus_1() {
    use crate::ecosystem::lan_sync::{LanSyncServer, LAN_PIN_HEADER};
    use crate::models::{LocalAlbum, LocalTrack};

    let tmp = tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir_all(&root).unwrap();

    let db_path = tmp.path().join("v14_batch.db");
    let db = crate::db::Database::open(&db_path).unwrap();
    let gen0 = db.library_generation();

    for a in 0..8usize {
        let aid = format!("alb-{a}");
        let alb_dir = root.join(format!("Album_{a}"));
        fs::create_dir_all(&alb_dir).unwrap();
        let alb = LocalAlbum {
            id: aid.clone(),
            title: format!("Album {a}"),
            artist: format!("Artist {a}"),
            format_badge: "FLAC 24/96".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: Some(alb_dir.join("cover.jpg").to_string_lossy().into_owned()),
            cover_updated_at: 100,
            folder_path: alb_dir.to_string_lossy().into_owned(),
            track_count: 3,
            total_duration_secs: 300.0,
            is_favorite: a % 2 == 0,
            added_at: 100 + a as i64,
        };
        db.upsert_local_album(&alb).unwrap();
        let mut trks = Vec::new();
        for t in 1..=3u32 {
            let fp = alb_dir.join(format!("{t:02}.flac"));
            trks.push(LocalTrack {
                id: format!("trk-{a}-{t}"),
                album_id: aid.clone(),
                disc_no: 1,
                track_no: t,
                title: format!("Track {a}-{t}"),
                artist: format!("Artist {a}"),
                file_path: fp.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 100.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 2800,
                is_favorite: t == 1,
                cover_path: None,
            });
            db.upsert_local_probe_cache_batch(&[(
                fp.to_string_lossy().into_owned(),
                10_000_000 + t as u64,
                100,
                "{}".to_string(),
            )])
            .unwrap();
        }
        db.replace_album_tracks(&aid, &trks).unwrap();
    }

    assert!(db.library_generation() > gen0);
    let grouped = db.list_all_tracks_by_album().unwrap();
    assert_eq!(grouped.len(), 8);
    assert_eq!(grouped.values().map(|v| v.len()).sum::<usize>(), 24);

    let probe_sizes = db.load_probe_file_sizes_map().unwrap();
    assert!(probe_sizes.len() >= 24);

    // Export & merge listening journal using batch query path
    let bundle = crate::ecosystem::journal_sync::export_listening_journal(&db, "M21").unwrap();
    assert_eq!(bundle.favorite_albums.len(), 4);
    assert_eq!(bundle.favorite_tracks.len(), 8);
    let merge_sum = crate::ecosystem::journal_sync::merge_listening_journal(&db, &bundle).unwrap();
    assert_eq!(merge_sum.unmatched_count, 0);

    // Verify LAN `/api/library` generation cache hit & invalidation upon mutation
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let srv = LanSyncServer::new(Arc::new(NoopEventSink));
        srv.set_database(db.clone());
        let st = srv.start(root.clone(), 0, None).await.unwrap();
        let pin = srv.pairing_pin();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://127.0.0.1:{}/api/library", st.listen_port);

        let r1: serde_json::Value = client
            .get(&url)
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r1["albumCount"], json!(8));
        assert_eq!(r1["trackCount"], json!(24));
        // Second call hits O(1) generation cache
        let r2: serde_json::Value = client
            .get(&url)
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r2["albumCount"], json!(8));

        // Mutate library (delete 1 album) -> bumps library_generation -> invalidates cache immediately
        db.delete_local_album("alb-7").unwrap();
        let r3: serde_json::Value = client
            .get(&url)
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r3["albumCount"], json!(7));
        assert_eq!(r3["trackCount"], json!(21));

        srv.stop();
    });
}

#[test]
fn v14_wal_concurrent_readers_do_not_block_behind_writer() {
    use crate::models::LocalAlbum;

    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("v14_wal_pool.db");
    let db = crate::db::Database::open(&db_path).unwrap();
    assert_eq!(
        db.wal_reader_count(),
        3,
        "File-backed WAL database must open 3 dedicated read-only reader connections"
    );

    for i in 0..30usize {
        db.upsert_local_album(&LocalAlbum {
            id: format!("wal-alb-{i}"),
            title: format!("Symphony {i}"),
            artist: "Berlin Phil".to_string(),
            format_badge: "FLAC 24/192".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: format!("/sdcard/Music/Sym_{i}"),
            track_count: 4,
            total_duration_secs: 1800.0,
            is_favorite: false,
            added_at: 1000 + i as i64,
        })
        .unwrap();
    }

    // Run 1 writer thread + 3 concurrent WAL reader threads simultaneously with zero deadlocks/errors
    let db_w = db.clone();
    let writer = std::thread::spawn(move || {
        for i in 30..50usize {
            db_w.upsert_local_album(&LocalAlbum {
                id: format!("wal-alb-{i}"),
                title: format!("Concerto {i}"),
                artist: "Vienna Phil".to_string(),
                format_badge: "FLAC 24/96".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                cover_path: None,
                cover_updated_at: 0,
                folder_path: format!("/sdcard/Music/Con_{i}"),
                track_count: 3,
                total_duration_secs: 1200.0,
                is_favorite: false,
                added_at: 2000 + i as i64,
            })
            .unwrap();
        }
    });

    let mut readers = Vec::new();
    for _ in 0..3 {
        let db_r = db.clone();
        readers.push(std::thread::spawn(move || {
            for _ in 0..25 {
                let (page, total) = db_r
                    .list_albums_paged(None, None, false, 0, 20)
                    .unwrap();
                assert!(total >= 30);
                assert!(!page.is_empty());
                let brief = db_r.get_album_brief("wal-alb-0").unwrap();
                assert!(brief.is_some());
            }
        }));
    }

    writer.join().unwrap();
    for r in readers {
        r.join().unwrap();
    }
    let (_, final_total) = db.list_albums_paged(None, None, false, 0, 10).unwrap();
    assert_eq!(final_total, 50);
}

#[test]
fn v14_cjk_utf8_char_boundary_safety_and_nan_guards() {
    // 1. Multi-byte CJK strings whose 3-byte UTF-8 chars straddle bytes 4, 6, 10, 11
    let cjk_paths = [
        "/无损母带/邓丽君.flac",
        "/曲库/蔡琴_机遇.wav",
        "华语母带/测试.dsf",
        "sacd-iso://中文目录/马勒第五.iso#track=1",
        "sacd-iso://日本語テスト/交響曲.iso",
    ];
    for p in &cjk_paths {
        let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(p);
        assert!(!phys.as_os_str().is_empty());
        let norm_audio = crate::audio::normalize_audio_path_for_match(p);
        assert!(!norm_audio.as_os_str().is_empty());
        let _ = crate::ecosystem::updater::parse_semver_tuple(p);
        // Must not panic in purity / waveform / media_assets even when file does not exist
        let _ = crate::forensic::purity::inspect_track_purity(Path::new(p));
        let _ = crate::forensic::waveform::compute_waveform_envelope(Path::new(p), 64);
        let _ = crate::forensic::media_assets::load_track_media_assets("trk-cjk", Path::new(p), None);
    }

    // 2. Non-ASCII Content-Range header must return Err cleanly instead of panicking on byte slice [..6]
    let cr_err = crate::pipeline::downloader::parse_and_validate_content_range(
        Some("字节 0-99/100"),
        0,
        Some(99),
        100,
    );
    assert!(cr_err.is_err());

    // 3. NaN / Inf guards on SQLite bookmark upsert & AudioEngine seek
    let tmp = tempdir().unwrap();
    let core = AppCore::new_in_memory(
        tmp.path().join("files"),
        tmp.path().join("cache"),
        Arc::new(NoopEventSink),
    )
    .unwrap();
    assert!(core.db.upsert_track_bookmark("trk-1", f64::NAN, "Bad").is_err());
    assert!(core.db.upsert_track_bookmark("trk-1", f64::INFINITY, "Bad").is_err());
    let seek_res = core.audio.seek(f64::NAN);
    assert!(seek_res.is_ok());
}

#[test]
fn v15_telemetry_zero_wakeup_idle_screen_off_and_atomic_sleep_timer_gate() {
    use crate::models::LocalTrack;
    use std::time::Duration;

    let dir = tempdir().unwrap();
    let music_dir = dir.path().join("music");
    let alb_dir = music_dir.join("Miles Davis - Zero Wakeup Test");
    fs::create_dir_all(&alb_dir).unwrap();
    let wav1 = alb_dir.join("01 Track One.wav");
    let wav2 = alb_dir.join("02 Track Two.wav");
    write_synthetic_wav_16bit_44k1(&wav1, 44_100 * 3);
    write_synthetic_wav_16bit_44k1(&wav2, 44_100 * 3);

    let sink = Arc::new(CaptureSink::new());
    let core = AppCore::new_in_memory(
        dir.path().join("files"),
        dir.path().join("cache"),
        sink.clone(),
    )
    .unwrap();

    // 1. Idle / paused with zero active playback: telemetry thread must have 0 periodic wakeups!
    std::thread::sleep(Duration::from_millis(180));
    let idle_w0 = core.audio.telemetry_wakeup_count();
    std::thread::sleep(Duration::from_millis(650));
    let idle_w1 = core.audio.telemetry_wakeup_count();
    assert_eq!(
        idle_w1, idle_w0,
        "idle/paused telemetry thread must sleep indefinitely with 0 wakeups (got delta={})",
        idle_w1 - idle_w0
    );

    // 2. Playing while screen-off (`ui_visible = false`) with no sleep timer: 0 periodic wakeups!
    let t1 = LocalTrack {
        id: "v15-tr-1".to_string(),
        album_id: "v15-alb".to_string(),
        title: "Track One".to_string(),
        artist: "Miles Davis".to_string(),
        file_path: wav1.to_string_lossy().into_owned(),
        format: "WAV".to_string(),
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        duration_secs: 3.0,
        ..Default::default()
    };
    let t2 = LocalTrack {
        id: "v15-tr-2".to_string(),
        album_id: "v15-alb".to_string(),
        title: "Track Two".to_string(),
        artist: "Miles Davis".to_string(),
        file_path: wav2.to_string_lossy().into_owned(),
        format: "WAV".to_string(),
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        duration_secs: 3.0,
        ..Default::default()
    };
    core.audio.play_queue(vec![t1, t2], 0).unwrap();
    core.audio.set_ui_visible(false);
    std::thread::sleep(Duration::from_millis(80));
    let so_w0 = core.audio.telemetry_wakeup_count();
    std::thread::sleep(Duration::from_millis(650));
    let so_w1 = core.audio.telemetry_wakeup_count();
    assert_eq!(
        so_w1, so_w0,
        "screen-off playing without sleep timer must have 0 telemetry wakeups (got delta={})",
        so_w1 - so_w0
    );

    // 3. Arm a 1-second sleep timer while screen-off: wakes ONCE when deadline expires,
    //    enforces ring truncation without busy-spinning while current track finishes!
    core.audio.arm_test_sleep_timer_secs(1);
    std::thread::sleep(Duration::from_millis(1_350));
    let after_exp_w0 = core.audio.telemetry_wakeup_count();
    std::thread::sleep(Duration::from_millis(450));
    let after_exp_w1 = core.audio.telemetry_wakeup_count();
    assert!(
        after_exp_w1 - after_exp_w0 <= 1,
        "post-deadline sleep timer must NOT busy-spin while final track plays out (delta={})",
        after_exp_w1 - after_exp_w0
    );

    // 4. Turning UI visible resumes 4 Hz progress immediately
    core.audio.set_ui_visible(true);
    std::thread::sleep(Duration::from_millis(400));
    let vis_w = core.audio.telemetry_wakeup_count();
    assert!(
        vis_w > after_exp_w1,
        "screen-on must immediately wake telemetry loop for 4 Hz progress"
    );
    core.audio.stop();
}

#[test]
fn v15_incremental_scan_batch_dir_cache_zero_audio_open_and_orphan_tmp_sweep() {
    use crate::audio::scanner::{
        is_ignorable_junk_file, may_have_appledouble_header, sweep_stale_orphan_temp_file,
    };

    let tmp = tempdir().unwrap();
    let music_root = tmp.path().join("Music");
    let alb_dir = music_root.join("Glenn Gould - Goldberg Variations");
    fs::create_dir_all(&alb_dir).unwrap();

    // Normal WAV > 4 KiB and normal CUE > 128 bytes must NOT trigger AppleDouble file open!
    let wav_path = alb_dir.join("01 Aria.wav");
    write_synthetic_wav_16bit_44k1(&wav_path, 44_100);
    let cue_path = alb_dir.join("Album.cue");
    fs::write(
        &cue_path,
        "REM GENRE Classical\nPERFORMER \"Glenn Gould\"\nTITLE \"Goldberg Variations\"\nFILE \"01 Aria.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"Aria\"\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    assert!(
        !may_have_appledouble_header(&wav_path, None),
        "normal audio file (> 4 KiB) without ._ prefix must skip AppleDouble File::open"
    );
    assert!(
        !may_have_appledouble_header(&cue_path, None),
        "normal CUE sheet (> 128 B) without ._ prefix must skip AppleDouble File::open"
    );

    // Real ._ AppleDouble and tiny 64-byte stub MUST still be detected
    let ad_dot = alb_dir.join("._01 Aria.wav");
    fs::write(&ad_dot, &[0x00, 0x05, 0x16, 0x07, 0x00, 0x02]).unwrap();
    assert!(may_have_appledouble_header(&ad_dot, None));
    assert!(is_ignorable_junk_file(&ad_dot));

    // Orphan cover temp file sweep test: fresh file kept, stale (age >= 0s) swept
    let stale_tmp = alb_dir.join(".cover_tmp_deadbeef1234");
    fs::write(&stale_tmp, b"partial-cover").unwrap();
    assert!(!sweep_stale_orphan_temp_file(&stale_tmp, 600));
    assert!(stale_tmp.exists(), "fresh .cover_tmp_* must not be deleted");
    assert!(sweep_stale_orphan_temp_file(&stale_tmp, 0));
    assert!(!stale_tmp.exists(), "stale .cover_tmp_* must be swept");

    // Batch scan_dir_cache + hot incremental rescan preserves album cleanly
    let db = crate::db::Database::new_in_memory().unwrap();
    let svc = crate::audio::LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
    let first = svc.scan_roots(&[music_root.clone()]).unwrap();
    assert_eq!(first.albums_count, 1);
    let albums1 = db.list_local_albums(None, None, false).unwrap();
    assert_eq!(albums1.len(), 1);
    let cache_map = db.load_all_scan_dir_cache_map().unwrap();
    assert!(
        !cache_map.is_empty(),
        "batch scan_dir_cache load must contain indexed folder"
    );
    let second = svc.scan_roots(&[music_root.clone()]).unwrap();
    assert_eq!(second.albums_count, 1);
    let albums2 = db.list_local_albums(None, None, false).unwrap();
    assert_eq!(albums2.len(), 1);
    assert_eq!(albums2[0].id, albums1[0].id);
    assert_eq!(albums2[0].track_count, albums1[0].track_count);
}

#[test]
fn v15_uac2_urb_reap_eintr_eagain_bounded_http_text_and_cleanup_guards() {
    use crate::ecosystem::pc_home_client::TempPartFileGuard;
    use crate::pipeline::downloader::collect_chunks_bounded;
    use crate::uac2_usb::reap_discarded_urbs_until_drained;

    // 1. UAC2 URB discard reap must retry EINTR and poll EAGAIN until all in-flight URBs drain
    let mut in_flight = [true, true, false, false];
    let mut fb_in_flight = true;
    let mut step = 0usize;
    let reaped = reap_discarded_urbs_until_drained(&mut in_flight, &mut fb_in_flight, true, || {
        step += 1;
        match step {
            1 => Err(std::io::Error::from(std::io::ErrorKind::Interrupted)),
            2 => Err(std::io::Error::from(std::io::ErrorKind::WouldBlock)),
            3 => Ok(Some(0)),
            4 => Err(std::io::Error::from(std::io::ErrorKind::WouldBlock)),
            5 => Ok(Some(1)),
            6 => Ok(Some(usize::MAX)), // FEEDBACK_URB_CTX
            _ => Ok(None),
        }
    });
    assert_eq!(reaped, 3);
    assert!(in_flight.iter().all(|&x| !x));
    assert!(!fb_in_flight);

    // 2. Bounded HTTP text collector caps multi-megabyte stream cleanly at 4 KiB
    let big_chunk = vec![b'A'; 1024 * 1024];
    let bounded = collect_chunks_bounded([big_chunk.as_slice(), big_chunk.as_slice()], 4096);
    assert_eq!(bounded.len(), 4096);

    // 3. TempPartFileGuard removes partial `.pcdlpart` on drop unless disarmed
    let tmp = tempdir().unwrap();
    let orphan = tmp.path().join(".01 Track.flac.pcdlpart");
    fs::write(&orphan, b"half-written").unwrap();
    {
        let _guard = TempPartFileGuard::new(orphan.clone());
    }
    assert!(
        !orphan.exists(),
        "TempPartFileGuard must delete incomplete .pcdlpart on drop/error/cancel"
    );

    let kept = tmp.path().join(".02 Track.flac.pcdlpart");
    fs::write(&kept, b"complete").unwrap();
    {
        let mut guard = TempPartFileGuard::new(kept.clone());
        guard.disarm();
    }
    assert!(kept.exists(), "disarmed TempPartFileGuard must keep file");
}

// ============================================================================
// v16.0.0 Hardening Regression Suite (5 Pillars + 6 Deep Hidden Bug Fixes)
// ============================================================================

#[test]
fn v16_sqlite_explain_query_plan_zero_temp_btree() {
    use crate::models::{LocalAlbum, LocalTrack};

    let db = crate::db::Database::new_in_memory().unwrap();
    let now = 1_760_000_000i64;
    let alb = LocalAlbum {
        id: "alb-eqp-1".to_string(),
        title: "Kind of Blue".to_string(),
        artist: "Miles Davis".to_string(),
        format_badge: "FLAC 24/96".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        cover_path: Some("/storage/SD/KoB/cover.jpg".to_string()),
        cover_updated_at: now,
        folder_path: "/storage/SD/KoB".to_string(),
        track_count: 1,
        total_duration_secs: 540.0,
        is_favorite: true,
        added_at: now,
    };
    let tr = LocalTrack {
        id: "trk-eqp-1".to_string(),
        album_id: "alb-eqp-1".to_string(),
        disc_no: 1,
        track_no: 1,
        title: "So What".to_string(),
        artist: "Miles Davis".to_string(),
        file_path: "/storage/SD/KoB/01.flac".to_string(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: 540.0,
        format: "FLAC".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        channels: 2,
        bitrate_kbps: 2800,
        is_favorite: true,
        cover_path: Some("/storage/SD/KoB/cover.jpg".to_string()),
    };
    db.upsert_local_album(&alb).unwrap();
    db.replace_album_tracks(&alb.id, &[tr]).unwrap();
    let pl = db.create_playlist("EQP Playlist").unwrap();
    db.replace_playlist_tracks(&pl.id, &["trk-eqp-1".to_string()])
        .unwrap();

    let queries: &[(&str, &str)] = &[
        (
            "albums_added",
            "SELECT id FROM local_albums ORDER BY added_at DESC, title_sort_key COLLATE NOCASE ASC, id ASC LIMIT 60",
        ),
        (
            "albums_title",
            "SELECT id FROM local_albums ORDER BY title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, id ASC LIMIT 60",
        ),
        (
            "albums_artist",
            "SELECT id FROM local_albums ORDER BY artist_alpha_bucket ASC, artist_sort_key COLLATE NOCASE ASC, title_sort_key COLLATE NOCASE ASC, id ASC LIMIT 60",
        ),
        (
            "albums_spec_desc",
            "SELECT id FROM local_albums ORDER BY sample_rate DESC, bit_depth DESC, title_sort_key COLLATE NOCASE ASC, id ASC LIMIT 60",
        ),
        (
            "albums_favorites_added",
            "SELECT id FROM local_albums WHERE is_favorite = 1 ORDER BY added_at DESC, title_sort_key COLLATE NOCASE ASC, id ASC LIMIT 60",
        ),
        (
            "albums_res_tier_added",
            "SELECT id FROM local_albums WHERE res_tier = 'hires' ORDER BY added_at DESC, title_sort_key COLLATE NOCASE ASC, id ASC LIMIT 60",
        ),
        (
            "albums_container_title",
            "SELECT id FROM local_albums WHERE container = 'flac' ORDER BY title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, id ASC LIMIT 60",
        ),
        (
            "tracks_title",
            "SELECT id FROM local_tracks ORDER BY title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, disc_no ASC, track_no ASC, id ASC LIMIT 80",
        ),
        (
            "tracks_artist",
            "SELECT id FROM local_tracks ORDER BY artist_alpha_bucket ASC, artist_sort_key COLLATE NOCASE ASC, title_sort_key COLLATE NOCASE ASC, disc_no ASC, track_no ASC, id ASC LIMIT 80",
        ),
        (
            "tracks_spec_desc",
            "SELECT id FROM local_tracks ORDER BY sample_rate DESC, bit_depth DESC, title_sort_key COLLATE NOCASE ASC, disc_no ASC, track_no ASC, id ASC LIMIT 80",
        ),
        (
            "tracks_res_tier_title",
            "SELECT id FROM local_tracks WHERE res_tier = 'hires' ORDER BY title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, disc_no ASC, track_no ASC, id ASC LIMIT 80",
        ),
        (
            "album_tracks",
            "SELECT id FROM local_tracks WHERE album_id = 'alb-eqp-1' ORDER BY disc_no ASC, track_no ASC, title COLLATE NOCASE ASC",
        ),
        (
            "playlist_tracks",
            "SELECT track_id FROM playlist_tracks WHERE playlist_id = 'pl-1' ORDER BY position ASC, added_at ASC",
        ),
        (
            "play_history",
            "SELECT id FROM play_history_log ORDER BY played_at DESC, id DESC LIMIT 50",
        ),
        (
            "most_played_tracks",
            "SELECT track_key FROM track_play_stats WHERE play_count > 0 ORDER BY play_count DESC, last_played_at DESC, track_key ASC LIMIT 50",
        ),
        (
            "artists_group_by",
            "SELECT TRIM(COALESCE(NULLIF(album_artist, ''), artist)) AS eff_artist, COUNT(1) FROM local_albums GROUP BY eff_artist",
        ),
    ];

    for &(label, sql) in queries {
        let plan = db.explain_query_plan_lines(sql).unwrap();
        let joined = plan.join(" | ");
        assert!(
            !joined.to_ascii_uppercase().contains("USE TEMP B-TREE FOR ORDER BY"),
            "SQLite EXPLAIN QUERY PLAN for `{label}` must NOT use TEMP B-TREE FOR ORDER BY; got: {joined}"
        );
        assert!(
            !joined.to_ascii_uppercase().contains("USE TEMP B-TREE FOR GROUP BY"),
            "SQLite EXPLAIN QUERY PLAN for `{label}` must NOT use TEMP B-TREE FOR GROUP BY; got: {joined}"
        );
    }

    // Verify enriched OwnedAlbumDigest includes folder_path, cover_path, track_count & aligned spec_score
    let digests = db.list_owned_album_digests().unwrap();
    assert_eq!(digests.len(), 1);
    assert_eq!(digests[0].folder_path, "/storage/SD/KoB");
    assert_eq!(digests[0].cover_path.as_deref(), Some("/storage/SD/KoB/cover.jpg"));
    assert_eq!(digests[0].track_count, 1);
    assert_eq!(digests[0].spec_score, 96_000 * 10 + 24);
}

#[test]
fn v16_hot_incremental_scan_loads_zero_probe_cache_rows() {
    let tmp = tempdir().unwrap();
    let music_root = tmp.path().join("Music");
    let album_dir = music_root.join("Miles Davis - Kind of Blue");
    fs::create_dir_all(&album_dir).unwrap();
    write_v3_pcm16_wav(&album_dir.join("01 So What.wav"), 44_100, 4_410, 6_000);
    write_v3_pcm16_wav(&album_dir.join("02 Freddie Freeloader.wav"), 44_100, 4_410, 6_000);

    let db = crate::db::Database::new_in_memory().unwrap();
    let svc = crate::audio::LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

    // Cold scan populates scan_dir_cache + local_file_probe_cache
    let first = svc.scan_roots(&[music_root.clone()]).unwrap();
    assert_eq!(first.albums_count, 1);
    assert_eq!(first.tracks_count, 2);

    // Hot 0-change incremental rescan MUST load 0 rows from local_file_probe_cache
    db.reset_probe_cache_rows_loaded();
    let second = svc.scan_roots(&[music_root.clone()]).unwrap();
    assert_eq!(second.albums_count, 1);
    assert_eq!(second.tracks_count, 2);
    assert_eq!(
        db.probe_cache_rows_loaded(),
        0,
        "0-change hot incremental rescan must read 0 rows from local_file_probe_cache (zero 25MB meta_json RAM bomb)"
    );
}

#[test]
fn v16_lan_scoped_album_cached_playlists_and_http_half_open_guardrails() {
    use crate::ecosystem::lan_sync::{
        read_request_head_with_budget, LanSyncServer, LAN_PIN_HEADER,
    };
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    let tmp = tempdir().unwrap();
    let music_root = tmp.path().join("Music");
    let alb1_dir = music_root.join("Album One");
    let alb2_dir = music_root.join("Album Two");
    fs::create_dir_all(&alb1_dir).unwrap();
    fs::create_dir_all(&alb2_dir).unwrap();
    write_v3_pcm16_wav(&alb1_dir.join("01 Track A.wav"), 44_100, 4_410, 5_000);
    write_v3_pcm16_wav(&alb2_dir.join("01 Track B.wav"), 44_100, 4_410, 5_000);

    let db = crate::db::Database::new_in_memory().unwrap();
    let svc = crate::audio::LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
    let summary = svc.scan_roots(&[music_root.clone()]).unwrap();
    assert_eq!(summary.albums_count, 2);
    let albums = db.list_local_albums(None, None, false).unwrap();
    let alb1_id = albums[0].id.clone();
    let alb1_tracks = db.get_album_tracks(&alb1_id).unwrap();
    let pl = db.create_playlist("V16 LAN Cached Playlist").unwrap();
    db.replace_playlist_tracks(&pl.id, &[alb1_tracks[0].id.clone()])
        .unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let server = LanSyncServer::new(Arc::new(NoopEventSink));
        server.set_database(db.clone());
        let st = server.start(music_root.clone(), 0, None).await.unwrap();
        let port = st.listen_port;
        let pin = server.pairing_pin();
        let client = reqwest::Client::new();

        // 1. GET /api/album must load ONLY scoped track paths (<= 1 row), NOT all 2+ albums in DB
        db.reset_probe_cache_rows_loaded();
        let resp = client
            .get(format!("http://127.0.0.1:{port}/api/album?id={alb1_id}"))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert!(
            db.probe_cache_rows_loaded() <= 1,
            "GET /api/album must query only that album's track paths, loaded={}",
            db.probe_cache_rows_loaded()
        );

        // 2. GET /api/playlists: first call populates generation cache, second hits cache (0 rows)
        db.reset_probe_cache_rows_loaded();
        let pl_resp1 = client
            .get(format!("http://127.0.0.1:{port}/api/playlists"))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(pl_resp1.status(), 200);
        let first_rows = db.probe_cache_rows_loaded();
        assert!(first_rows <= 1);

        db.reset_probe_cache_rows_loaded();
        let pl_resp2 = client
            .get(format!("http://127.0.0.1:{port}/api/playlists"))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(pl_resp2.status(), 200);
        assert_eq!(
            db.probe_cache_rows_loaded(),
            0,
            "second GET /api/playlists at same library_generation must hit generation cache"
        );

        // Mutating playlist bumps library_generation -> invalidates cache
        let gen_before = db.library_generation();
        let alb2_tracks = db.get_album_tracks(&albums[1].id).unwrap();
        db.add_tracks_to_playlist_batch(&pl.id, &[alb2_tracks[0].id.clone()])
            .unwrap();
        assert!(db.library_generation() > gen_before);
        let pl_resp3: serde_json::Value = client
            .get(format!("http://127.0.0.1:{port}/api/playlists"))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pl_resp3["playlists"][0]["trackCount"], json!(2));

        // 3. Oversized request line (>16 KiB without '\n') rejected deterministically (400)
        {
            let mut sock = TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
            let oversized = vec![b'A'; 20 * 1024];
            let _ = sock.write_all(&oversized).await;
            let mut reply = vec![0u8; 512];
            let n = tokio::time::timeout(Duration::from_secs(3), sock.read(&mut reply))
                .await
                .unwrap()
                .unwrap();
            let text = String::from_utf8_lossy(&reply[..n]);
            assert!(
                text.contains("400 Bad Request") || text.contains("431"),
                "oversized line without newline must return 400/431, got: {text}"
            );
        }

        // 4. Excessive header count (>128 headers) rejected with 431
        {
            let mut sock = TcpStream::connect(format!("127.0.0.1:{port}")).await.unwrap();
            let mut req = String::from("GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\n");
            for idx in 0..135 {
                req.push_str(&format!("X-H-{idx}: v\r\n"));
            }
            req.push_str("\r\n");
            let _ = sock.write_all(req.as_bytes()).await;
            let mut reply = vec![0u8; 512];
            let n = tokio::time::timeout(Duration::from_secs(3), sock.read(&mut reply))
                .await
                .unwrap()
                .unwrap();
            let text = String::from_utf8_lossy(&reply[..n]);
            assert!(
                text.contains("431"),
                ">128 HTTP headers must return 431, got: {text}"
            );
        }

        // 5. Slowloris header-trickle attack bounded by total head budget
        {
            let ln = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = ln.local_addr().unwrap();
            let trickle = tokio::spawn(async move {
                let mut cli = TcpStream::connect(addr).await.unwrap();
                let _ = cli.write_all(b"GET /api/status HTTP/1.1\r\n").await;
                for i in 0..10 {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    if cli
                        .write_all(format!("X-Slow-{i}: a\r\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
            let (srv_stream, _) = ln.accept().await.unwrap();
            let mut reader = BufReader::new(srv_stream);
            let res = read_request_head_with_budget(&mut reader, Duration::from_millis(200)).await;
            assert!(
                res.is_err(),
                "Slowloris trickle exceeding total head budget must error deterministically"
            );
            let _ = trickle.await;
        }

        server.stop();
    });
}

#[test]
fn v16_hidden_bugs_uac_mute_atomic_lrc_and_js_unescape() {
    use crate::forensic::media_assets::write_file_atomic_unique;
    use crate::site::parser::unescape_js_str;
    use crate::uac2_usb::{
        build_playback_feature_unit_unmute_packets, resolve_playback_mute_channels,
        UacDeviceTopology, UacFeatureUnit, UacInputTerminal, UacOutputTerminal, UacVersion,
    };

    // 1 & 2. UAC2 multi-hop playback FU unmute excludes capture/mic FU and resolves Ch0 master mute
    let topo = UacDeviceTopology {
        uac_version: UacVersion::Uac2,
        is_high_speed: true,
        configuration_value: 1,
        has_control_interface: true,
        control_interface: 0,
        streaming_interfaces: vec![1],
        clock_sources: Vec::new(),
        clock_selectors: Vec::new(),
        clock_multipliers: Vec::new(),
        input_terminals: vec![
            UacInputTerminal {
                terminal_id: 1,
                terminal_type: 0x0101, // USB Streaming (playback in)
                clock_source_id: 0,
                assoc_terminal: 0,
            },
            UacInputTerminal {
                terminal_id: 10,
                terminal_type: 0x0201, // Microphone (capture in)
                clock_source_id: 0,
                assoc_terminal: 0,
            },
        ],
        output_terminals: vec![
            UacOutputTerminal {
                terminal_id: 4,
                terminal_type: 0x0302, // Headphones (playback out)
                source_id: 3,          // Multi-hop: IT(1) -> FU(2) -> FU(3) -> OT(4)
                clock_source_id: 0,
            },
            UacOutputTerminal {
                terminal_id: 12,
                terminal_type: 0x0101, // USB Streaming (capture out)
                source_id: 11,
                clock_source_id: 0,
            },
        ],
        feature_units: vec![
            UacFeatureUnit {
                unit_id: 2,
                source_id: 1,
                has_master_mute: true,
                channel_mute_mask: 0,
                has_master_volume: false,
                channel_volume_mask: 0b11, // Per-channel L/R volume [1, 2], Master mute [0]
            },
            UacFeatureUnit {
                unit_id: 3,
                source_id: 2,
                has_master_mute: true,
                channel_mute_mask: 0,
                has_master_volume: false,
                channel_volume_mask: 0,
            },
            UacFeatureUnit {
                unit_id: 11,
                source_id: 10, // Capture mic FU — MUST NEVER be unmuted!
                has_master_mute: true,
                channel_mute_mask: 0,
                has_master_volume: true,
                channel_volume_mask: 0,
            },
        ],
        alt_settings: Vec::new(),
        supported_sample_rates: vec![44_100, 96_000],
        supports_dop: true,
        supports_native_dsd: false,
        max_bit_depth: 32,
        max_sample_rate: 96_000,
    };

    // Per-channel volume [1, 2] with Master mute [0] must resolve mute channel [0], NOT [1, 2]
    let mute_chs = resolve_playback_mute_channels(&topo, &[1, 2]);
    assert_eq!(mute_chs, vec![0]);

    // Multi-hop unmute packets must include FU(2) & FU(3), NEVER capture mic FU(11)
    let unmute_pkts = build_playback_feature_unit_unmute_packets(&topo);
    let unit_ids: Vec<u8> = unmute_pkts.iter().map(|p| (p.w_index >> 8) as u8).collect();
    assert!(unit_ids.contains(&2), "must unmute upstream playback FU 2");
    assert!(unit_ids.contains(&3), "must unmute downstream playback FU 3");
    assert!(
        !unit_ids.contains(&11),
        "must NEVER unmute microphone/capture FU 11"
    );

    // 3. Atomic unique temp file writer leaves 0 leftover `.tmp` files under concurrent writers
    let tmp = tempdir().unwrap();
    let target_lrc = tmp.path().join("01 Track.lrc");
    let mut handles = Vec::new();
    for idx in 0..8 {
        let p = target_lrc.clone();
        handles.push(std::thread::spawn(move || {
            for round in 0..4 {
                let body = format!("[00:0{round}.00]Line from worker {idx}\n");
                let _ = write_file_atomic_unique(&p, body.as_bytes());
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert!(target_lrc.is_file());
    let leftover_tmps: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "atomic writer must leave 0 orphan .tmp files, found: {leftover_tmps:?}"
    );

    // 4. Full JS unescaper handles general `\uXXXX` CJK, UTF-16 surrogates, `\u003f`/`\u003d`
    assert_eq!(unescape_js_str(r"\u6d4b\u8bd5\u6b4c\u66f2"), "测试歌曲");
    assert_eq!(
        unescape_js_str(r"https:\/\/cdn.example.com\/a.mp3\u003fsig\u003d123\u0026exp\u003d9"),
        "https://cdn.example.com/a.mp3?sig=123&exp=9"
    );
    assert_eq!(unescape_js_str(r"\uD83C\uDFB5"), "\u{1F3B5}");

    // 5. Embedded default SiteRules JSON must parse cleanly without fallback
    let parsed_rules: crate::site::SiteRules =
        serde_json::from_str(crate::site::DEFAULT_SITE_RULES_JSON).unwrap();
    assert!(!parsed_rules.base_url.is_empty());
}

#[test]
fn v17_scanner_2000_dir_parallel_determinism_and_hot_rescan_benchmark() {
    use crate::audio::scanner::LibraryService;
    use crate::db::Database;

    let tmp = tempdir().unwrap();
    let db = Database::open(&tmp.path().join("v17_scan2k.db")).unwrap();
    let root = tmp.path().join("MusicRoot");
    fs::create_dir_all(&root).unwrap();

    // Build 40 artist directories x 50 albums = 2,000 album directories, each with 1 WAV + 2 ignored
    // sidecars (.lrc & .log = 4,000 ignored files that incur 0 FUSE metadata stat calls).
    let wav_bytes = {
        let sample_wav = tmp.path().join("_template.wav");
        write_synthetic_wav_16bit_44k1(&sample_wav, 441);
        fs::read(&sample_wav).unwrap()
    };
    for artist_idx in 0..40 {
        let artist_dir = root.join(format!("Artist_{artist_idx:02}"));
        fs::create_dir_all(&artist_dir).unwrap();
        for album_idx in 0..50 {
            let alb_dir = artist_dir.join(format!("Album_{artist_idx:02}_{album_idx:02}"));
            fs::create_dir_all(&alb_dir).unwrap();
            fs::write(alb_dir.join("01 Track.wav"), &wav_bytes).unwrap();
            fs::write(alb_dir.join("01 Track.lrc"), b"[00:00.00]Lyrics\n").unwrap();
            fs::write(alb_dir.join("rip.log"), b"EAC extraction log\n").unwrap();
        }
    }

    let scanner = LibraryService::new(db.clone());
    let cold_start = std::time::Instant::now();
    let cold_summary = scanner.scan_roots(&[root.clone()]).unwrap();
    let cold_ms = cold_start.elapsed().as_millis();
    assert_eq!(cold_summary.albums_count, 2000);
    assert_eq!(cold_summary.tracks_count, 2000);

    let cold_albums = db.list_local_albums(None, None, false).unwrap();
    let mut cold_keys: Vec<(String, String, String)> = cold_albums
        .iter()
        .map(|a| (a.id.clone(), a.folder_path.clone(), a.title.clone()))
        .collect();
    cold_keys.sort();
    assert_eq!(cold_keys.len(), 2000);

    // 0-change hot incremental rescan must match 100% deterministically across 3 parallel workers
    let hot_start = std::time::Instant::now();
    let hot_summary = scanner.scan_roots(&[root.clone()]).unwrap();
    let hot_ms = hot_start.elapsed().as_millis();
    assert_eq!(hot_summary.albums_count, 2000);
    assert_eq!(hot_summary.tracks_count, 2000);

    let hot_albums = db.list_local_albums(None, None, false).unwrap();
    let mut hot_keys: Vec<(String, String, String)> = hot_albums
        .iter()
        .map(|a| (a.id.clone(), a.folder_path.clone(), a.title.clone()))
        .collect();
    hot_keys.sort();
    assert_eq!(
        cold_keys, hot_keys,
        "Parallel 3-worker subtree merge must yield 100% identical album IDs and paths"
    );
    eprintln!("[v17_bench] 2,000-dir cold={cold_ms}ms, hot_0change={hot_ms}ms");
}

#[test]
fn v17_http_streaming_byte_cap_rejects_oversized_chunked_body_and_reuses_lazy_clients() {
    use crate::artwork::{ArtworkService, MAX_COVER_SEARCH_JSON_BYTES};
    use crate::db::Database;
    use crate::ecosystem::updater::{
        UpdaterService, CURRENT_APP_VERSION, MAX_APK_DOWNLOAD_BYTES, MAX_GITHUB_RELEASE_JSON_BYTES,
    };
    use crate::forensic::media_assets::MAX_LRCLIB_JSON_BYTES;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    assert_eq!(CURRENT_APP_VERSION, "17.0.0");
    assert_eq!(MAX_GITHUB_RELEASE_JSON_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_COVER_SEARCH_JSON_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_LRCLIB_JSON_BYTES, 2 * 1024 * 1024);
    assert_eq!(MAX_APK_DOWNLOAD_BYTES, 256 * 1024 * 1024);

    let tmp = tempdir().unwrap();
    let db = Database::open(&tmp.path().join("v17_http.db")).unwrap();
    let _art = ArtworkService::new(db).unwrap();
    let _upd = UpdaterService::new(
        tmp.path().to_path_buf(),
        Arc::new(crate::models::NoopEventSink),
        None,
    )
    .unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(hdr.as_bytes()).await;
                let chunks = if idx == 0 { 16 } else { 2 }; // 128 KiB vs 16 KiB
                let payload = vec![b'A'; 8192];
                for _ in 0..chunks {
                    let _ = sock.write_all(b"2000\r\n").await;
                    if sock.write_all(&payload).await.is_err() {
                        break;
                    }
                    let _ = sock.write_all(b"\r\n").await;
                }
                let _ = sock.write_all(b"0\r\n\r\n").await;
                let _ = sock.shutdown().await;
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        // 1) Oversized chunked response (128 KiB, NO Content-Length) must be aborted at 32 KiB cap
        let resp_big = client
            .get(format!("http://{addr}/big"))
            .send()
            .await
            .unwrap();
        let err = crate::read_http_bytes_bounded(resp_big, 32 * 1024, "test_big")
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("超过上限"),
            "expected cap error, got: {err}"
        );

        // 2) Within-cap chunked response (16 KiB <= 32 KiB) must succeed completely
        let resp_ok = client
            .get(format!("http://{addr}/ok"))
            .send()
            .await
            .unwrap();
        let bytes = crate::read_http_bytes_bounded(resp_ok, 32 * 1024, "test_ok")
            .await
            .unwrap();
        assert_eq!(bytes.len(), 16 * 1024);

        let _ = server.await;
    });
}

#[test]
fn v17_dff_remux_error_path_cleans_up_part_files_and_dedup_isolates_shared_folder() {
    use crate::audio::dff_to_dsf::{convert_dff_to_dsf, DffRemuxControl};
    use crate::audio::full_dedup::build_cleanup_size_index;
    use crate::db::Database;
    use crate::models::{LocalAlbum, LocalTrack};

    let tmp = tempdir().unwrap();

    // 1. Force a post-write commit failure in `convert_dff_to_dsf` (final output path is an
    // existing non-empty directory so `fs::rename(part_dsf, final_dsf)` fails AFTER writing and
    // verifying `.dsf.part`), proving `PartFileCleanupGuard` unconditionally deletes `.dsf.part`.
    let dff_path = tmp.path().join("01 RemuxErr.dff");
    let out_dir = tmp.path().join("dsf_out");
    let blocking_dir = out_dir.join("01 RemuxErr.dsf");
    fs::create_dir_all(&blocking_dir).unwrap();
    fs::write(blocking_dir.join("sentinel.txt"), b"keep").unwrap();
    {
        let mut dff = Vec::new();
        let mut prop = Vec::new();
        prop.extend_from_slice(b"SND ");
        prop.extend_from_slice(b"FS  ");
        prop.extend_from_slice(&4u64.to_be_bytes());
        prop.extend_from_slice(&2_822_400u32.to_be_bytes());
        prop.extend_from_slice(b"CHNL");
        prop.extend_from_slice(&10u64.to_be_bytes());
        prop.extend_from_slice(&2u16.to_be_bytes());
        prop.extend_from_slice(b"SLFTSRGT");
        prop.extend_from_slice(b"CMPR");
        prop.extend_from_slice(&6u64.to_be_bytes());
        prop.extend_from_slice(b"DSD \x01 ");

        let dsd_bytes: u64 = 1024;
        let frm8_payload_size: u64 =
            4 + (12 + prop.len() as u64) + (12 + dsd_bytes);
        dff.extend_from_slice(b"FRM8");
        dff.extend_from_slice(&frm8_payload_size.to_be_bytes());
        dff.extend_from_slice(b"DSD ");
        dff.extend_from_slice(b"PROP");
        dff.extend_from_slice(&(prop.len() as u64).to_be_bytes());
        dff.extend_from_slice(&prop);
        dff.extend_from_slice(b"DSD ");
        dff.extend_from_slice(&dsd_bytes.to_be_bytes());
        dff.extend_from_slice(&[0x69u8; 1024]);
        fs::write(&dff_path, &dff).unwrap();
    }

    let ctrl = DffRemuxControl::new();
    let res = convert_dff_to_dsf(&dff_path, Some(&out_dir), &ctrl, |_| {});
    assert!(
        res.is_err(),
        "DFF remux must return Err when final destination is a non-empty directory"
    );
    let remaining_parts: Vec<_> = fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".part"))
        .collect();
    assert!(
        remaining_parts.is_empty(),
        "PartFileCleanupGuard must delete .dsf.part on error, found: {remaining_parts:?}"
    );

    // 2. Bug 5.5: build_cleanup_size_index on shared folder skips surviving sibling albums
    let db = Database::open(&tmp.path().join("v17_dedup.db")).unwrap();
    let shared_dir = tmp.path().join("SharedBox");
    fs::create_dir_all(&shared_dir).unwrap();
    let f1 = shared_dir.join("del_a.wav");
    let f2 = shared_dir.join("del_b.wav");
    let f_keep = shared_dir.join("keep_c.wav");
    write_synthetic_wav_16bit_44k1(&f1, 441);
    write_synthetic_wav_16bit_44k1(&f2, 441);
    write_synthetic_wav_16bit_44k1(&f_keep, 882);

    let folder_str = shared_dir.to_string_lossy().into_owned();
    for (aid, tid, fpath) in [
        ("alb-del-1", "trk-del-1", &f1),
        ("alb-del-2", "trk-del-2", &f2),
        ("alb-keep-3", "trk-keep-3", &f_keep),
    ] {
        let alb = LocalAlbum {
            id: aid.to_string(),
            title: aid.to_string(),
            artist: "Artist".to_string(),
            folder_path: folder_str.clone(),
            track_count: 1,
            format_badge: "WAV".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            ..Default::default()
        };
        let trk = LocalTrack {
            id: tid.to_string(),
            album_id: aid.to_string(),
            title: tid.to_string(),
            artist: "Artist".to_string(),
            file_path: fpath.to_string_lossy().into_owned(),
            format: "WAV".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            channels: 2,
            ..Default::default()
        };
        db.upsert_local_album(&alb).unwrap();
        db.replace_album_tracks(&alb.id, &[trk]).unwrap();
    }

    let size_idx = build_cleanup_size_index(
        &db,
        &["alb-del-1".to_string(), "alb-del-2".to_string()],
        false,
    )
    .unwrap();
    assert_eq!(
        size_idx.len(),
        2,
        "shared folder with surviving sibling must index ONLY the 2 deleted tracks, not keep_c.wav"
    );
}
