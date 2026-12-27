use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use encoding_rs::GB18030;
use uuid::Uuid;

use crate::audio::cue::{
    decode_cue_bytes, parse_cue_file_with_duration_resolver, parse_cue_str, parse_cue_timestamp,
    resolve_cue_audio_file,
};
use crate::audio::mpv::{
    bit_depth_from_mpv_format, build_audio_signal_path, decide_error_recovery, format_codec_badge,
    is_likely_usb_dac, resolve_effective_audio_device, resolve_friendly_device_name, AudioService,
    ErrorRecoveryStep, MpvEngine, MpvLibrary, SignalPathInput,
};
use crate::audio::scanner::{
    has_appledouble_magic, is_junk_filename, is_protected_directory, parse_dff_header,
    parse_dsf_header, probe_audio_file, LibraryService, APPLEDOUBLE_MAGIC,
};
use crate::db::Database;
use crate::error::AppError;
use crate::models::{AppSettings, AudioDeviceInfo, LocalTrack};

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("hiresdesk_audio_test_{}_{}", prefix, Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create test temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Write a real, standards-compliant 24-bit PCM WAV file so `lofty` reads exact sample rate,
/// bit depth, channels, and duration cleanly in tests.
fn write_test_wav_24bit_96khz(path: &Path, duration_secs: u32) {
    let sample_rate: u32 = 96_000;
    let channels: u16 = 2;
    let bits_per_sample: u16 = 24;
    let bytes_per_sample = (bits_per_sample / 8) as u32;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * (channels as u32) * bytes_per_sample;
    let num_frames = sample_rate * duration_secs;
    let data_size = num_frames * (channels as u32) * bytes_per_sample;
    let riff_size = 36 + data_size;

    let mut f = File::create(path).expect("create test wav");
    f.write_all(b"RIFF").unwrap();
    f.write_all(&riff_size.to_le_bytes()).unwrap();
    f.write_all(b"WAVE").unwrap();
    f.write_all(b"fmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap(); // PCM fmt chunk size
    f.write_all(&1u16.to_le_bytes()).unwrap(); // PCM audio format
    f.write_all(&channels.to_le_bytes()).unwrap();
    f.write_all(&sample_rate.to_le_bytes()).unwrap();
    f.write_all(&byte_rate.to_le_bytes()).unwrap();
    f.write_all(&block_align.to_le_bytes()).unwrap();
    f.write_all(&bits_per_sample.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data_size.to_le_bytes()).unwrap();

    // Write silent 24-bit PCM payload in chunks so test stays fast.
    let chunk = vec![0u8; 65536];
    let mut remaining = data_size as usize;
    while remaining > 0 {
        let n = remaining.min(chunk.len());
        f.write_all(&chunk[..n]).unwrap();
        remaining -= n;
    }
}

/// Write a valid Sony `.dsf` file header for DSD64/128/256/512 testing.
fn write_test_dsf(path: &Path, sample_rate: u32, channels: u32, duration_secs: u64) {
    let sample_count = (sample_rate as u64) * duration_secs;
    let total_file_size: u64 = 28 + 52 + 12;

    let mut buf = Vec::with_capacity(92);
    // DSD chunk (28 bytes)
    buf.extend_from_slice(b"DSD ");
    buf.extend_from_slice(&28u64.to_le_bytes());
    buf.extend_from_slice(&total_file_size.to_le_bytes());
    buf.extend_from_slice(&0u64.to_le_bytes()); // no ID3v2 offset

    // fmt chunk (52 bytes)
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&52u64.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes()); // format version
    buf.extend_from_slice(&0u32.to_le_bytes()); // format ID = DSD raw
    buf.extend_from_slice(&2u32.to_le_bytes()); // channel type = stereo
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes()); // 1 bit per sample
    buf.extend_from_slice(&sample_count.to_le_bytes());
    buf.extend_from_slice(&4096u32.to_le_bytes()); // block size per channel
    buf.extend_from_slice(&0u32.to_le_bytes()); // reserved

    // Minimal data chunk header (12 bytes)
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&12u64.to_le_bytes());

    fs::write(path, &buf).expect("write test dsf");
}

/// Write a valid Philips DSDIFF (`.dff`) binary container header for testing.
fn write_test_dff(path: &Path, sample_rate: u32, channels: u16, duration_secs: u64) {
    let dsd_data_bytes = (sample_rate as u64 * channels as u64 * duration_secs) / 8;

    // Build PROP chunk payload: "SND " + FS + CHNL + CMPR
    let mut prop_body = Vec::new();
    prop_body.extend_from_slice(b"SND ");
    // FS chunk
    prop_body.extend_from_slice(b"FS  ");
    prop_body.extend_from_slice(&4u64.to_be_bytes());
    prop_body.extend_from_slice(&sample_rate.to_be_bytes());
    // CHNL chunk
    prop_body.extend_from_slice(b"CHNL");
    prop_body.extend_from_slice(&10u64.to_be_bytes());
    prop_body.extend_from_slice(&channels.to_be_bytes());
    prop_body.extend_from_slice(b"SLFTSRGT");
    // CMPR chunk
    prop_body.extend_from_slice(b"CMPR");
    prop_body.extend_from_slice(&4u64.to_be_bytes());
    prop_body.extend_from_slice(b"DSD ");

    // Build DIIN chunk with DIAR (artist) & DITI (title)
    let mut diin_body = Vec::new();
    let artist = b"Anne-Sophie Mutter";
    diin_body.extend_from_slice(b"DIAR");
    diin_body.extend_from_slice(&((4 + artist.len()) as u64).to_be_bytes());
    diin_body.extend_from_slice(&(artist.len() as u32).to_be_bytes());
    diin_body.extend_from_slice(artist);
    if artist.len() % 2 == 1 {
        diin_body.push(0);
    }

    let title = b"Carmen-Fantasie";
    diin_body.extend_from_slice(b"DITI");
    diin_body.extend_from_slice(&((4 + title.len()) as u64).to_be_bytes());
    diin_body.extend_from_slice(&(title.len() as u32).to_be_bytes());
    diin_body.extend_from_slice(title);
    if title.len() % 2 == 1 {
        diin_body.push(0);
    }

    // Assemble FRM8 container
    let mut chunks = Vec::new();
    chunks.extend_from_slice(b"DSD ");
    chunks.extend_from_slice(b"PROP");
    chunks.extend_from_slice(&(prop_body.len() as u64).to_be_bytes());
    chunks.extend_from_slice(&prop_body);

    chunks.extend_from_slice(b"DIIN");
    chunks.extend_from_slice(&(diin_body.len() as u64).to_be_bytes());
    chunks.extend_from_slice(&diin_body);

    // DSD audio chunk header claiming `dsd_data_bytes` (header-only test fixture is fine for parser)
    chunks.extend_from_slice(b"DSD ");
    chunks.extend_from_slice(&dsd_data_bytes.to_be_bytes());

    let mut buf = Vec::new();
    buf.extend_from_slice(b"FRM8");
    buf.extend_from_slice(&(chunks.len() as u64).to_be_bytes());
    buf.extend_from_slice(&chunks);

    fs::write(path, &buf).expect("write test dff");
}

#[test]
fn test_cue_timestamp_75fps_math() {
    assert!((parse_cue_timestamp("00:00:00").unwrap() - 0.0).abs() < 1e-9);
    assert!((parse_cue_timestamp("03:45:37").unwrap() - (225.0 + 37.0 / 75.0)).abs() < 1e-6);
    assert!((parse_cue_timestamp("105:12:74").unwrap() - (6312.0 + 74.0 / 75.0)).abs() < 1e-6);
    assert!(parse_cue_timestamp("01:60:00").is_none());
    assert!(parse_cue_timestamp("01:10:75").is_none());
    assert!(parse_cue_timestamp("bad").is_none());
}

#[test]
fn test_cue_utf8_and_gbk_decoding_and_wav_to_flac_fallback() {
    let tmp = TempDirGuard::new("cue_gbk");
    let flac_path = tmp.path().join("CDImage.flac");
    fs::write(&flac_path, b"dummy-flac-placeholder").unwrap();

    // Classic Chinese Hi-Res rip quirk: CUE is GBK-encoded and declares `CDImage.wav`,
    // while the actual file in the folder was re-encoded to `CDImage.flac`.
    let cue_text = concat!(
        "REM GENRE Vocal\r\n",
        "REM DATE 1996\r\n",
        "PERFORMER \"蔡琴\"\r\n",
        "TITLE \"民歌蔡琴 (XRCD母带)\"\r\n",
        "FILE \"D:\\Rip\\CDImage.wav\" WAVE\r\n",
        "  TRACK 01 AUDIO\r\n",
        "    TITLE \"被遗忘的时光\"\r\n",
        "    PERFORMER \"蔡琴\"\r\n",
        "    INDEX 01 00:00:00\r\n",
        "  TRACK 02 AUDIO\r\n",
        "    TITLE \"渡口\"\r\n",
        "    INDEX 00 03:15:00\r\n",
        "    INDEX 01 03:17:15\r\n",
        "  TRACK 03 AUDIO\r\n",
        "    TITLE \"恰似你的温柔\"\r\n",
        "    INDEX 01 06:40:30\r\n"
    );

    let (gbk_bytes, _, had_err) = GB18030.encode(cue_text);
    assert!(!had_err, "GB18030 encode should succeed");
    assert!(
        std::str::from_utf8(&gbk_bytes).is_err(),
        "GBK bytes must not be valid UTF-8"
    );

    // Verify decoder recovers Chinese characters cleanly
    let decoded = decode_cue_bytes(&gbk_bytes);
    assert!(decoded.contains("民歌蔡琴"));
    assert!(decoded.contains("被遗忘的时光"));
    assert!(decoded.contains("渡口"));

    let cue_path = tmp.path().join("CDImage.cue");
    fs::write(&cue_path, &gbk_bytes).unwrap();

    let sheet = parse_cue_file_with_duration_resolver(&cue_path, |_| Some(600.0))
        .expect("GBK CUE parse should succeed");

    assert_eq!(sheet.album_performer.as_deref(), Some("蔡琴"));
    assert_eq!(sheet.album_title.as_deref(), Some("民歌蔡琴 (XRCD母带)"));
    assert_eq!(sheet.genre.as_deref(), Some("Vocal"));
    assert_eq!(sheet.date.as_deref(), Some("1996"));
    assert_eq!(sheet.tracks.len(), 3);

    // Verify fuzzy `.wav` -> `.flac` fallback (even with embedded `D:\Rip\` prefix)
    assert_eq!(sheet.tracks[0].audio_file, flac_path);
    assert_eq!(
        resolve_cue_audio_file(tmp.path(), &cue_path, "CDImage.wav"),
        flac_path
    );

    // Track 1: 0.0 -> track 2's INDEX 00 (195.0)
    assert!((sheet.tracks[0].start_secs - 0.0).abs() < 1e-6);
    assert!((sheet.tracks[0].end_secs.unwrap() - 195.0).abs() < 1e-6);
    assert!((sheet.tracks[0].duration_secs - 195.0).abs() < 1e-6);

    // Track 2: INDEX 01 = 197.2 -> track 3's INDEX 01 = 400.4
    let expected_t2_start = 3.0 * 60.0 + 17.0 + 15.0 / 75.0;
    let expected_t3_start = 6.0 * 60.0 + 40.0 + 30.0 / 75.0;
    assert!((sheet.tracks[1].start_secs - expected_t2_start).abs() < 1e-6);
    assert!((sheet.tracks[1].end_secs.unwrap() - expected_t3_start).abs() < 1e-6);
    assert!((sheet.tracks[1].duration_secs - (expected_t3_start - expected_t2_start)).abs() < 1e-6);

    // Track 3 (last track): uses resolved total audio duration 600.0s
    assert!((sheet.tracks[2].start_secs - expected_t3_start).abs() < 1e-6);
    assert!((sheet.tracks[2].end_secs.unwrap() - 600.0).abs() < 1e-6);
    assert!((sheet.tracks[2].duration_secs - (600.0 - expected_t3_start)).abs() < 1e-6);

    // Also verify UTF-8 BOM parsing works identically
    let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
    utf8_bom.extend_from_slice(cue_text.as_bytes());
    let utf8_decoded = decode_cue_bytes(&utf8_bom);
    let sheet2 = parse_cue_str(&utf8_decoded, &cue_path, tmp.path()).unwrap();
    assert_eq!(sheet2.tracks.len(), 3);
    assert_eq!(sheet2.tracks[1].title, "渡口");
}

#[test]
fn test_dsf_and_dff_binary_header_parsing() {
    let tmp = TempDirGuard::new("dsd_headers");

    let dsf64 = tmp.path().join("01 - Nocturne.dsf");
    write_test_dsf(&dsf64, 2_822_400, 2, 185);
    let info64 = parse_dsf_header(&dsf64).expect("DSF64 header should parse");
    assert_eq!(info64.format, "DSD64");
    assert_eq!(info64.sample_rate, 2_822_400);
    assert_eq!(info64.bit_depth, 1);
    assert_eq!(info64.channels, 2);
    assert!((info64.duration_secs - 185.0).abs() < 1e-6);
    assert_eq!(info64.bitrate_kbps, 5644);

    let dsf128 = tmp.path().join("02 - Adagio.dsf");
    write_test_dsf(&dsf128, 5_644_800, 2, 240);
    let info128 = parse_dsf_header(&dsf128).expect("DSF128 header should parse");
    assert_eq!(info128.format, "DSD128");
    assert_eq!(info128.sample_rate, 5_644_800);
    assert_eq!(info128.bit_depth, 1);
    assert!((info128.duration_secs - 240.0).abs() < 1e-6);

    let probed = probe_audio_file(&dsf128, false);
    assert_eq!(probed.format, "DSD128");
    assert_eq!(probed.sample_rate, 5_644_800);
    assert_eq!(probed.bit_depth, 1);

    let dff64 = tmp.path().join("03 - Carmen.dff");
    write_test_dff(&dff64, 2_822_400, 2, 300);
    let dff_info = parse_dff_header(&dff64).expect("DFF header should parse");
    assert_eq!(dff_info.format, "DSD64");
    assert_eq!(dff_info.sample_rate, 2_822_400);
    assert_eq!(dff_info.channels, 2);
    assert_eq!(dff_info.bit_depth, 1);
    assert!((dff_info.duration_secs - 300.0).abs() < 1e-4);
    assert_eq!(dff_info.artist.as_deref(), Some("Anne-Sophie Mutter"));
    assert_eq!(dff_info.title.as_deref(), Some("Carmen-Fantasie"));
}

#[test]
fn test_library_scanner_cue_dedup_favorites_and_playlist_crud() {
    let tmp = TempDirGuard::new("scanner_db");
    let db_path = tmp.path().join("test_library.db");
    let covers_dir = tmp.path().join("covers");
    let db = Database::open(&db_path).expect("open test sqlite db");
    let lib = LibraryService::with_covers_dir(db.clone(), covers_dir);

    // Album 1: Monolithic 24bit/96kHz WAV with a 3-track `.cue` sheet + folder `cover.jpg`
    let album1_dir = tmp.path().join("Bill Evans - Waltz for Debby [WAV 24bit-96kHz]");
    fs::create_dir_all(&album1_dir).unwrap();
    let wav_path = album1_dir.join("CDImage.wav");
    write_test_wav_24bit_96khz(&wav_path, 9); // 9-second real 24/96 WAV
    let cover_path = album1_dir.join("cover.jpg");
    fs::write(&cover_path, b"\xFF\xD8\xFF\xE0dummy-jpeg").unwrap();

    let cue_content = concat!(
        "PERFORMER \"Bill Evans Trio\"\n",
        "TITLE \"Waltz for Debby\"\n",
        "FILE \"CDImage.wav\" WAVE\n",
        "  TRACK 01 AUDIO\n",
        "    TITLE \"My Foolish Heart\"\n",
        "    INDEX 01 00:00:00\n",
        "  TRACK 02 AUDIO\n",
        "    TITLE \"Waltz for Debby\"\n",
        "    INDEX 01 00:03:00\n",
        "  TRACK 03 AUDIO\n",
        "    TITLE \"Detour Ahead\"\n",
        "    INDEX 01 00:06:00\n"
    );
    fs::write(album1_dir.join("CDImage.cue"), cue_content).unwrap();

    // Album 2: Standalone DSD64 album
    let album2_dir = tmp.path().join("Miles Davis - Kind of Blue [DSD64]");
    fs::create_dir_all(&album2_dir).unwrap();
    write_test_dsf(&album2_dir.join("01 - So What.dsf"), 2_822_400, 2, 120);
    write_test_dsf(
        &album2_dir.join("02 - Freddie Freeloader.dsf"),
        2_822_400,
        2,
        150,
    );

    let scanned = lib.scan_album_folder(tmp.path()).expect("scan should succeed");
    assert_eq!(scanned.len(), 2, "should index 2 distinct albums");

    let all_albums = lib.list_albums(None, None).unwrap();
    assert_eq!(all_albums.len(), 2);

    // Filter by DSD & verify standalone tracks keep `cue_path = None` and `end_secs = None`
    let dsd_albums = lib.list_albums(Some("dsd"), None).unwrap();
    assert_eq!(dsd_albums.len(), 1);
    assert_eq!(dsd_albums[0].format_badge, "DSD64");
    assert_eq!(dsd_albums[0].sample_rate, 2_822_400);
    assert_eq!(dsd_albums[0].bit_depth, 1);
    let dsd_tracks = lib.get_album_tracks(&dsd_albums[0].id).unwrap();
    assert_eq!(dsd_tracks.len(), 2);
    assert!(dsd_tracks.iter().all(|t| t.cue_path.is_none() && t.end_secs.is_none()));

    // Search by artist/title
    let bill_albums = lib.list_albums(None, Some("Waltz")).unwrap();
    assert_eq!(bill_albums.len(), 1);
    let bill = &bill_albums[0];
    assert_eq!(bill.title, "Waltz for Debby");
    assert_eq!(bill.artist, "Bill Evans Trio");
    assert_eq!(bill.sample_rate, 96_000);
    assert_eq!(bill.bit_depth, 24);
    assert_eq!(
        bill.cover_path.as_deref(),
        Some(cover_path.to_string_lossy().as_ref())
    );
    // CUE deduplication check: MUST have 3 split tracks (NOT 4 with monolithic CDImage.wav!)
    assert_eq!(bill.track_count, 3);

    let bill_tracks = lib.get_album_tracks(&bill.id).unwrap();
    assert_eq!(bill_tracks.len(), 3);
    assert_eq!(bill_tracks[0].title, "My Foolish Heart");
    assert!(bill_tracks[0].cue_path.is_some());
    assert!((bill_tracks[0].start_secs - 0.0).abs() < 1e-3);
    assert!((bill_tracks[0].end_secs.unwrap() - 3.0).abs() < 1e-3);
    assert!((bill_tracks[1].start_secs - 3.0).abs() < 1e-3);
    assert!((bill_tracks[1].end_secs.unwrap() - 6.0).abs() < 1e-3);
    assert!((bill_tracks[2].start_secs - 6.0).abs() < 1e-3);
    assert!((bill_tracks[2].end_secs.unwrap() - 9.0).abs() < 0.05);

    // Toggle favorites & confirm they survive a re-scan
    assert!(lib.toggle_album_favorite(&bill.id).unwrap());
    assert!(lib.toggle_track_favorite(&bill_tracks[1].id).unwrap());

    let fav_albums = lib.list_albums(Some("favorites"), None).unwrap();
    assert_eq!(fav_albums.len(), 1);
    assert_eq!(fav_albums[0].id, bill.id);

    lib.scan_album_folder(&album1_dir).unwrap();
    let rescan_tracks = lib.get_album_tracks(&bill.id).unwrap();
    assert!(rescan_tracks[1].is_favorite, "track favorite must survive re-scan");
    assert_eq!(lib.list_albums(Some("favorites"), None).unwrap().len(), 1);

    // Playlist CRUD
    let pl = lib.create_playlist("Late Night Jazz").unwrap();
    assert_eq!(pl.name, "Late Night Jazz");
    assert_eq!(pl.track_count, 0);

    lib.add_to_playlist(&pl.id, &bill_tracks[0].id).unwrap();
    lib.add_to_playlist(&pl.id, &bill_tracks[2].id).unwrap();

    let playlists = lib.list_playlists().unwrap();
    assert_eq!(playlists.len(), 1);
    assert_eq!(playlists[0].track_count, 2);

    let pl_tracks = lib.get_playlist_tracks(&pl.id).unwrap();
    assert_eq!(pl_tracks.len(), 2);
    assert_eq!(pl_tracks[0].id, bill_tracks[0].id);
    assert_eq!(pl_tracks[1].id, bill_tracks[2].id);

    lib.remove_from_playlist(&pl.id, &bill_tracks[0].id).unwrap();
    assert_eq!(lib.get_playlist_tracks(&pl.id).unwrap().len(), 1);

    lib.delete_playlist(&pl.id).unwrap();
    assert!(lib.list_playlists().unwrap().is_empty());
}

#[test]
fn test_libmpv_dynamic_load_initialize_and_device_enumeration() {
    // 1. Verify graceful error when loading a non-existent DLL path (never panics).
    let missing = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("nonexistent-libmpv-999.dll");
    let err = MpvLibrary::load_from_path(&missing).err().unwrap();
    assert!(matches!(err, AppError::AudioEngineUnavailable(_)));

    // 2. Verify real `src-tauri/resources/libmpv-2.dll` loads, initializes, and enumerates audio devices.
    let expected_dll = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("libmpv-2.dll");
    assert!(
        expected_dll.is_file(),
        "Expected bundled libmpv-2.dll at {}",
        expected_dll.display()
    );

    let engine = MpvEngine::new(false, Some("auto"))
        .expect("MpvEngine should initialize cleanly with bundled libmpv-2.dll");
    assert!(
        engine.loaded_dll_path().is_file(),
        "Loaded libmpv path should exist on disk"
    );

    let devices = engine
        .list_audio_devices()
        .expect("audio-device-list enumeration should succeed");
    assert!(
        !devices.is_empty(),
        "mpv must return at least one audio output device (including 'auto')"
    );
    assert!(
        devices.iter().any(|d| d.id == "auto" && d.is_default),
        "default 'auto' device should be present in {:?}",
        devices
    );

    // Verify property round-trip on live mpv handle
    engine.set_volume(72.0).unwrap();
    let vol = engine.get_property_f64("volume").unwrap_or(-1.0);
    assert!((vol - 72.0).abs() < 1.0, "expected mpv volume ~72, got {}", vol);

    // 3. Verify `AudioService` high-level lifecycle & controls with real `libmpv-2.dll`.
    let tmp = TempDirGuard::new("mpv_service");
    let db = Database::open(&tmp.path().join("audio_svc.db")).unwrap();
    let svc = AudioService::new(db);
    assert!(svc.is_engine_available());

    let svc_devices = svc.list_devices().unwrap();
    assert!(!svc_devices.is_empty());

    let st = svc.set_volume(65).unwrap();
    assert_eq!(st.volume, 65);
    assert!(!st.muted);

    let st = svc.set_muted(true).unwrap();
    assert!(st.muted);

    // Raising volume above 0 auto-unmutes cleanly without nested lock contention
    let st = svc.set_volume(75).unwrap();
    assert_eq!(st.volume, 75);
    assert!(!st.muted);

    let st = svc.set_loop_mode("shuffle").unwrap();
    assert_eq!(st.loop_mode, "shuffle");
    assert!(svc.set_loop_mode("invalid_mode").is_err());

    let st = svc.set_wasapi_exclusive(true).unwrap();
    assert!(st.wasapi_exclusive);
    let st = svc.set_wasapi_exclusive(false).unwrap();
    assert!(!st.wasapi_exclusive);
}

#[test]
fn test_codec_badge_and_bit_depth_helpers() {
    assert_eq!(bit_depth_from_mpv_format("s16"), Some(16));
    assert_eq!(bit_depth_from_mpv_format("s24p"), Some(24));
    assert_eq!(bit_depth_from_mpv_format("floatp"), Some(32));
    assert_eq!(format_codec_badge("flac", 192_000, 24, 2), "FLAC · 24bit/192kHz");
    assert_eq!(format_codec_badge("dsf", 2_822_400, 1, 2), "DSD64 · 1bit/2.8MHz");
    assert_eq!(format_codec_badge("dsd128", 5_644_800, 1, 2), "DSD128 · 1bit/5.6MHz");
}

#[test]
fn test_delete_album_dedicated_folder_removes_files_cover_cache_db_and_releases_mpv() {
    let tmp = TempDirGuard::new("del_album_dedicated");
    let library_root = tmp.path().join("Library");
    let covers_dir = tmp.path().join("covers");
    fs::create_dir_all(&library_root).unwrap();
    fs::create_dir_all(&covers_dir).unwrap();

    let db = Database::open(&tmp.path().join("del_dedicated.db")).unwrap();
    let mut settings = AppSettings::default();
    settings.default_download_dir = library_root.to_string_lossy().into_owned();
    db.save_settings(&settings).unwrap();

    let lib = LibraryService::with_covers_dir(db.clone(), covers_dir.clone());
    let audio = AudioService::new(db.clone());

    let album_dir = library_root.join("Keith Jarrett - The Koln Concert [WAV 24bit-96kHz]");
    fs::create_dir_all(&album_dir).unwrap();
    let wav1 = album_dir.join("01 - Part I.wav");
    let wav2 = album_dir.join("02 - Part IIa.wav");
    write_test_wav_24bit_96khz(&wav1, 3);
    write_test_wav_24bit_96khz(&wav2, 3);
    fs::write(album_dir.join("cover.jpg"), b"\xFF\xD8\xFF\xE0cover").unwrap();
    fs::write(album_dir.join("booklet.txt"), b"liner notes").unwrap();

    // Mark one file read-only to confirm Windows read-only clearing + retry works cleanly.
    let mut perms = fs::metadata(&wav2).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&wav2, perms).unwrap();

    let scanned = lib.scan_album_folder(&library_root).unwrap();
    assert_eq!(scanned.len(), 1);
    let album = &scanned[0];
    let tracks = lib.get_album_tracks(&album.id).unwrap();
    assert_eq!(tracks.len(), 2);

    // Seed a cached cover file inside `covers_dir` matching `<album_id>.jpg`
    let cached_cover = covers_dir.join(format!("{}.jpg", album.id));
    fs::write(&cached_cover, b"cached-cover-bytes").unwrap();
    assert!(cached_cover.is_file());

    // Add both tracks to a playlist so we can verify FK cascade on album deletion
    let pl = lib.create_playlist("Jazz Favorites").unwrap();
    lib.add_to_playlist(&pl.id, &tracks[0].id).unwrap();
    lib.add_to_playlist(&pl.id, &tracks[1].id).unwrap();
    assert_eq!(lib.get_playlist_tracks(&pl.id).unwrap().len(), 2);

    // Play track 1 via real libmpv so Windows holds an active file handle on wav1
    if audio.is_engine_available() {
        let st = audio.play_album(&album.id, Some(&tracks[0].id)).unwrap();
        assert!(st.is_playing);
        assert_eq!(
            st.current_track.as_ref().map(|t| t.id.as_str()),
            Some(tracks[0].id.as_str())
        );
        std::thread::sleep(std::time::Duration::from_millis(120));
    }

    let res = lib
        .delete_album(&album.id, true, Some(&audio))
        .expect("permanent album deletion should succeed even while playing");
    assert_eq!(res.deleted_album_id.as_deref(), Some(album.id.as_str()));
    assert!(res.deleted_track_id.is_none());
    assert!(res.album_removed);
    assert!(res.folder_removed);
    assert_eq!(res.files_deleted, 4);
    assert!(!res.shared_cue_preserved);

    // Disk folder, audio files, cached cover, DB rows, and playlist entries must all be gone
    assert!(!album_dir.exists(), "dedicated album folder must be deleted");
    assert!(!cached_cover.exists(), "cached cover art must be removed");
    assert!(library_root.is_dir(), "library root must stay intact");
    assert!(db.get_local_album(&album.id).unwrap().is_none());
    assert!(lib.get_album_tracks(&album.id).unwrap().is_empty());
    assert!(lib.get_playlist_tracks(&pl.id).unwrap().is_empty());

    // AudioService playback state must be reset and queue cleared — and stay cleared
    // across a 250ms mpv poller tick (regression check against stale FileLoaded / pause=no race).
    std::thread::sleep(std::time::Duration::from_millis(320));
    let after_state = audio.get_state();
    assert!(!after_state.is_playing);
    assert!(after_state.current_track.is_none());
    assert!(after_state.queue.is_empty());
    assert_eq!(after_state.sample_rate, 0);
    assert_eq!(after_state.bit_depth, 0);
    assert!(after_state.codec_info.is_empty());

    // Also verify empty non-protected disc wrapper parent (`BoxSet/CD1`) is cleaned up
    let boxset_dir = library_root.join("Glenn Gould - Goldberg Variations");
    let cd1_dir = boxset_dir.join("CD1");
    fs::create_dir_all(&cd1_dir).unwrap();
    write_test_dsf(&cd1_dir.join("01 - Aria.dsf"), 2_822_400, 2, 120);
    let disc_albums = lib.scan_album_folder(&boxset_dir).unwrap();
    assert_eq!(disc_albums.len(), 1);
    let disc_res = lib.delete_album(&disc_albums[0].id, true, None).unwrap();
    assert!(disc_res.folder_removed);
    assert!(!cd1_dir.exists());
    assert!(
        !boxset_dir.exists(),
        "empty non-protected disc wrapper parent should be removed"
    );
    assert!(library_root.is_dir());
}

#[test]
fn test_delete_album_protected_root_preserves_root_and_sibling_album() {
    let tmp = TempDirGuard::new("del_album_protected");
    let library_root = tmp.path().join("Library");
    let extra_root = tmp.path().join("ExtraLibrary");
    let covers_dir = tmp.path().join("covers");
    fs::create_dir_all(&library_root).unwrap();
    fs::create_dir_all(&extra_root).unwrap();

    let db = Database::open(&tmp.path().join("del_protected.db")).unwrap();
    let mut settings = AppSettings::default();
    settings.default_download_dir = library_root.to_string_lossy().into_owned();
    settings.extra_library_dirs = vec![extra_root.to_string_lossy().into_owned()];
    db.save_settings(&settings).unwrap();

    let lib = LibraryService::with_covers_dir(db.clone(), covers_dir);

    // Loose tracks placed directly inside `default_download_dir`
    let loose1 = library_root.join("01 - Loose Track One.dsf");
    let loose2 = library_root.join("02 - Loose Track Two.dsf");
    let unrelated_note = library_root.join("README.txt");
    write_test_dsf(&loose1, 2_822_400, 2, 100);
    write_test_dsf(&loose2, 2_822_400, 2, 110);
    fs::write(&unrelated_note, b"do not delete root notes").unwrap();

    // Sibling album subfolder inside `default_download_dir`
    let sibling_dir = library_root.join("Miles Davis - Kind of Blue [DSD64]");
    fs::create_dir_all(&sibling_dir).unwrap();
    let sibling_track = sibling_dir.join("01 - So What.dsf");
    write_test_dsf(&sibling_track, 2_822_400, 2, 150);

    // Direct checks on `is_protected_directory`
    assert!(is_protected_directory(Path::new(r"C:\"), &settings, &[]));
    assert!(is_protected_directory(Path::new(r"C:\Users"), &settings, &[]));
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let home_path = PathBuf::from(home);
        assert!(is_protected_directory(&home_path, &settings, &[]));
        assert!(is_protected_directory(&home_path.join("Desktop"), &settings, &[]));
        assert!(is_protected_directory(&home_path.join("Music"), &settings, &[]));
        assert!(is_protected_directory(&home_path.join("Downloads"), &settings, &[]));
        assert!(is_protected_directory(&home_path.join("Documents"), &settings, &[]));
    }
    assert!(is_protected_directory(&library_root, &settings, &[]));
    assert!(is_protected_directory(tmp.path(), &settings, &[]));
    assert!(is_protected_directory(&extra_root, &settings, &[]));
    assert!(is_protected_directory(
        &library_root,
        &AppSettings {
            default_download_dir: String::new(),
            extra_library_dirs: Vec::new(),
            ..AppSettings::default()
        },
        &[sibling_dir.clone()],
    ));
    assert!(!is_protected_directory(&sibling_dir, &settings, &[]));

    let scanned = lib.scan_album_folder(&library_root).unwrap();
    assert_eq!(scanned.len(), 2);

    let loose_album = scanned
        .iter()
        .find(|a| Path::new(&a.folder_path) == library_root.as_path())
        .expect("loose album directly in default_download_dir");
    let sibling_album = scanned
        .iter()
        .find(|a| Path::new(&a.folder_path) == sibling_dir.as_path())
        .expect("sibling album in subfolder");

    // Delete loose album with `delete_files = true`
    let res = lib.delete_album(&loose_album.id, true, None).unwrap();
    assert_eq!(res.deleted_album_id.as_deref(), Some(loose_album.id.as_str()));
    assert!(res.album_removed);
    assert!(
        !res.folder_removed,
        "protected default_download_dir MUST NOT be removed"
    );
    assert_eq!(res.files_deleted, 2);
    assert!(!res.shared_cue_preserved);

    // Loose audio files are gone, but root dir, unrelated note, and sibling album survive intact
    assert!(!loose1.exists());
    assert!(!loose2.exists());
    assert!(library_root.is_dir());
    assert!(unrelated_note.is_file());
    assert!(sibling_dir.is_dir());
    assert!(sibling_track.is_file());

    let remaining_albums = lib.list_albums(None, None).unwrap();
    assert_eq!(remaining_albums.len(), 1);
    assert_eq!(remaining_albums[0].id, sibling_album.id);
}

#[test]
fn test_delete_album_index_only_preserves_disk_files() {
    let tmp = TempDirGuard::new("del_album_index_only");
    let library_root = tmp.path().join("Library");
    let covers_dir = tmp.path().join("covers");
    fs::create_dir_all(&library_root).unwrap();
    fs::create_dir_all(&covers_dir).unwrap();

    let db = Database::open(&tmp.path().join("del_index_only.db")).unwrap();
    let mut settings = AppSettings::default();
    settings.default_download_dir = library_root.to_string_lossy().into_owned();
    db.save_settings(&settings).unwrap();

    let lib = LibraryService::with_covers_dir(db.clone(), covers_dir.clone());

    let album_dir = library_root.join("Chet Baker - Chet [WAV]");
    fs::create_dir_all(&album_dir).unwrap();
    let wav = album_dir.join("01 - Alone Together.wav");
    let folder_cover = album_dir.join("cover.jpg");
    write_test_wav_24bit_96khz(&wav, 2);
    fs::write(&folder_cover, b"\xFF\xD8\xFF\xE0folder-cover").unwrap();

    let scanned = lib.scan_album_folder(&library_root).unwrap();
    assert_eq!(scanned.len(), 1);
    let album = &scanned[0];

    let cached_cover = covers_dir.join(format!("{}.png", album.id));
    fs::write(&cached_cover, b"cached-png").unwrap();

    let res = lib.delete_album(&album.id, false, None).unwrap();
    assert_eq!(res.deleted_album_id.as_deref(), Some(album.id.as_str()));
    assert!(res.album_removed);
    assert_eq!(res.files_deleted, 0);
    assert!(!res.folder_removed);
    assert!(!res.shared_cue_preserved);

    // DB record & internal cover cache removed; all user files on disk untouched!
    assert!(db.get_local_album(&album.id).unwrap().is_none());
    assert!(lib.get_album_tracks(&album.id).unwrap().is_empty());
    assert!(!cached_cover.exists());
    assert!(album_dir.is_dir());
    assert!(wav.is_file());
    assert!(folder_cover.is_file());
}

#[test]
fn test_delete_track_standalone_and_shared_cue_protection() {
    let tmp = TempDirGuard::new("del_track_standalone_and_cue");
    let library_root = tmp.path().join("Library");
    let covers_dir = tmp.path().join("covers");
    fs::create_dir_all(&library_root).unwrap();
    fs::create_dir_all(&covers_dir).unwrap();

    let db = Database::open(&tmp.path().join("del_tracks.db")).unwrap();
    let mut settings = AppSettings::default();
    settings.default_download_dir = library_root.to_string_lossy().into_owned();
    db.save_settings(&settings).unwrap();

    let lib = LibraryService::with_covers_dir(db.clone(), covers_dir.clone());
    let audio = AudioService::new(db.clone());

    // --- Part A: Standalone tracks ---
    let solo_dir = library_root.join("John Coltrane - Blue Train [WAV]");
    fs::create_dir_all(&solo_dir).unwrap();
    let solo1 = solo_dir.join("01 - Blue Train.wav");
    let solo2 = solo_dir.join("02 - Moment's Notice.wav");
    write_test_wav_24bit_96khz(&solo1, 3);
    write_test_wav_24bit_96khz(&solo2, 4);
    fs::write(solo_dir.join("cover.jpg"), b"\xFF\xD8\xFF\xE0cover").unwrap();

    // --- Part B: Monolithic WAV + CUE with 3 virtual tracks ---
    let cue_dir = library_root.join("Bill Evans - Waltz for Debby [WAV]");
    fs::create_dir_all(&cue_dir).unwrap();
    let mono_wav = cue_dir.join("CDImage.wav");
    let cue_file = cue_dir.join("CDImage.cue");
    write_test_wav_24bit_96khz(&mono_wav, 9);
    let cue_content = concat!(
        "PERFORMER \"Bill Evans Trio\"\n",
        "TITLE \"Waltz for Debby\"\n",
        "FILE \"CDImage.wav\" WAVE\n",
        "  TRACK 01 AUDIO\n",
        "    TITLE \"My Foolish Heart\"\n",
        "    INDEX 01 00:00:00\n",
        "  TRACK 02 AUDIO\n",
        "    TITLE \"Waltz for Debby\"\n",
        "    INDEX 01 00:03:00\n",
        "  TRACK 03 AUDIO\n",
        "    TITLE \"Detour Ahead\"\n",
        "    INDEX 01 00:06:00\n"
    );
    fs::write(&cue_file, cue_content).unwrap();

    let scanned = lib.scan_album_folder(&library_root).unwrap();
    assert_eq!(scanned.len(), 2);

    let solo_album = scanned
        .iter()
        .find(|a| Path::new(&a.folder_path) == solo_dir.as_path())
        .unwrap();
    let solo_tracks = lib.get_album_tracks(&solo_album.id).unwrap();
    assert_eq!(solo_tracks.len(), 2);

    let pl = lib.create_playlist("Coltrane Mix").unwrap();
    lib.add_to_playlist(&pl.id, &solo_tracks[0].id).unwrap();
    lib.add_to_playlist(&pl.id, &solo_tracks[1].id).unwrap();

    // Play track 2 (index 1); deleting track 1 must keep track 2 playing and recompute queue_index -> 0
    if audio.is_engine_available() {
        let st = audio
            .play_album(&solo_album.id, Some(&solo_tracks[1].id))
            .unwrap();
        assert_eq!(st.queue_index, 1);
        assert_eq!(st.queue.len(), 2);
        std::thread::sleep(std::time::Duration::from_millis(80));
    }

    let r1 = lib
        .delete_track(&solo_tracks[0].id, true, Some(&audio))
        .unwrap();
    assert_eq!(r1.deleted_track_id.as_deref(), Some(solo_tracks[0].id.as_str()));
    assert!(r1.deleted_album_id.is_none());
    assert!(!r1.album_removed);
    assert_eq!(r1.files_deleted, 1);
    assert!(!r1.folder_removed);
    assert!(!r1.shared_cue_preserved);
    assert!(!solo1.exists());
    assert!(solo2.is_file());
    assert!(solo_dir.is_dir());

    let updated_solo = db.get_local_album(&solo_album.id).unwrap().unwrap();
    assert_eq!(updated_solo.track_count, 1);
    assert_eq!(lib.get_playlist_tracks(&pl.id).unwrap().len(), 1);

    if audio.is_engine_available() {
        let st = audio.get_state();
        assert_eq!(st.queue.len(), 1);
        assert_eq!(st.queue_index, 0);
        assert_eq!(
            st.current_track.as_ref().map(|t| t.id.as_str()),
            Some(solo_tracks[1].id.as_str())
        );
    }

    // Deleting the last standalone track removes the album, cover cache, and now-audio-free album folder
    let solo_cache = covers_dir.join(format!("{}.jpg", solo_album.id));
    fs::write(&solo_cache, b"solo-cache").unwrap();

    let r2 = lib
        .delete_track(&solo_tracks[1].id, true, Some(&audio))
        .unwrap();
    assert_eq!(r2.deleted_track_id.as_deref(), Some(solo_tracks[1].id.as_str()));
    assert_eq!(r2.deleted_album_id.as_deref(), Some(solo_album.id.as_str()));
    assert!(r2.album_removed);
    assert_eq!(r2.files_deleted, 1);
    assert!(r2.folder_removed);
    assert!(!r2.shared_cue_preserved);
    assert!(!solo_dir.exists(), "empty leftover album folder should be removed");
    assert!(!solo_cache.exists());
    assert!(db.get_local_album(&solo_album.id).unwrap().is_none());
    assert!(lib.get_playlist_tracks(&pl.id).unwrap().is_empty());
    assert!(audio.get_state().current_track.is_none());
    assert!(!audio.get_state().is_playing);

    // --- Part B: CUE virtual tracks protect shared monolithic `.wav` while siblings exist ---
    let cue_album = scanned
        .iter()
        .find(|a| Path::new(&a.folder_path) == cue_dir.as_path())
        .unwrap();
    let cue_tracks = lib.get_album_tracks(&cue_album.id).unwrap();
    assert_eq!(cue_tracks.len(), 3);

    // Delete 1st CUE virtual track -> monolithic WAV & CUE sheet MUST be preserved!
    let c1 = lib
        .delete_track(&cue_tracks[0].id, true, Some(&audio))
        .unwrap();
    assert_eq!(c1.deleted_track_id.as_deref(), Some(cue_tracks[0].id.as_str()));
    assert!(c1.deleted_album_id.is_none());
    assert!(!c1.album_removed);
    assert_eq!(c1.files_deleted, 0);
    assert!(!c1.folder_removed);
    assert!(c1.shared_cue_preserved);
    assert!(mono_wav.is_file(), "shared monolithic WAV must be preserved");
    assert!(cue_file.is_file(), "shared CUE file must be preserved");
    assert_eq!(db.get_local_album(&cue_album.id).unwrap().unwrap().track_count, 2);

    // Delete 2nd CUE virtual track -> still 1 sibling remaining, still preserved
    let c2 = lib
        .delete_track(&cue_tracks[1].id, true, Some(&audio))
        .unwrap();
    assert!(!c2.album_removed);
    assert_eq!(c2.files_deleted, 0);
    assert!(c2.shared_cue_preserved);
    assert!(mono_wav.is_file());
    assert!(cue_file.is_file());
    assert_eq!(db.get_local_album(&cue_album.id).unwrap().unwrap().track_count, 1);

    // Delete 3rd (last) CUE virtual track -> no sibling left, deletes monolithic WAV + CUE + folder!
    let c3 = lib
        .delete_track(&cue_tracks[2].id, true, Some(&audio))
        .unwrap();
    assert_eq!(c3.deleted_album_id.as_deref(), Some(cue_album.id.as_str()));
    assert!(c3.album_removed);
    assert!(!c3.shared_cue_preserved);
    assert_eq!(c3.files_deleted, 2);
    assert!(c3.folder_removed);
    assert!(!mono_wav.exists());
    assert!(!cue_file.exists());
    assert!(!cue_dir.exists());
    assert!(db.get_local_album(&cue_album.id).unwrap().is_none());
}

#[test]
fn test_wasapi_offline_device_fallback_and_error_recovery_stages() {
    let live_devices = vec![
        AudioDeviceInfo {
            id: "auto".to_string(),
            name: "Autoselect device".to_string(),
            is_default: true,
            is_usb_dac: false,
        },
        AudioDeviceInfo {
            id: "wasapi/{realtek-speaker-001}".to_string(),
            name: "Realtek Audio".to_string(),
            is_default: false,
            is_usb_dac: false,
        },
    ];

    // Default / empty stays "auto" with no fallback banner
    assert_eq!(
        resolve_effective_audio_device("auto", &live_devices),
        ("auto".to_string(), None)
    );
    assert_eq!(
        resolve_effective_audio_device("", &live_devices),
        ("auto".to_string(), None)
    );

    // Online saved device is preserved directly
    assert_eq!(
        resolve_effective_audio_device("wasapi/{realtek-speaker-001}", &live_devices),
        ("wasapi/{realtek-speaker-001}".to_string(), None)
    );

    // Disconnected FiiO USB DAC GUID falls back cleanly to "auto" with explanation
    let (eff, reason) =
        resolve_effective_audio_device("wasapi/{fiio-m21-dac-offline}", &live_devices);
    assert_eq!(eff, "auto");
    assert!(reason.is_some());

    // Error recovery state machine: Stage 0 -> 1 (non-auto -> auto) -> 2 (exclusive -> shared) -> 3 (fail)
    let (s1, step1) = decide_error_recovery(0, "wasapi/{dac-busy}", true, -13, Some("So What"));
    assert_eq!(s1, 1);
    assert!(matches!(step1, ErrorRecoveryStep::FallbackToAutoDevice { .. }));

    let (s2, step2) = decide_error_recovery(s1, "auto", true, -13, Some("So What"));
    assert_eq!(s2, 2);
    assert!(matches!(step2, ErrorRecoveryStep::FallbackToSharedMode { .. }));

    let (s3, step3) = decide_error_recovery(s2, "auto", false, -13, Some("So What"));
    assert_eq!(s3, 3);
    match step3 {
        ErrorRecoveryStep::Fail { message } => {
            assert!(message.contains("So What"));
            assert!(message.contains("-13"));
        }
        other => panic!("expected Fail on stage 3, got {:?}", other),
    }

    // When active device is already "auto" and exclusive=true, skip directly to Stage 2
    let (direct_s2, direct_step) = decide_error_recovery(0, "auto", true, -10, None);
    assert_eq!(direct_s2, 2);
    assert!(matches!(direct_step, ErrorRecoveryStep::FallbackToSharedMode { .. }));

    // Live AudioService startup with stale offline WASAPI GUID preserves DB preference while
    // activating "auto" so playback succeeds immediately.
    let tmp = TempDirGuard::new("wasapi_offline_fallback");
    let db = Database::open(&tmp.path().join("offline_dev.db")).unwrap();
    let mut settings = db.get_settings().unwrap();
    settings.audio_device_id = "wasapi/{offline-fiio-dac-9999}".to_string();
    db.save_settings(&settings).unwrap();

    let svc = AudioService::new(db.clone());
    if svc.is_engine_available() {
        let st = svc.get_state();
        assert_eq!(st.audio_device, "wasapi/{offline-fiio-dac-9999}");
        assert_eq!(st.active_audio_device, "auto");
        assert!(st.standby_device_name.is_some());
        assert!(st.device_fallback_reason.is_none());

        let st2 = svc.set_audio_device("wasapi/{another-offline-dac}").unwrap();
        assert_eq!(st2.audio_device, "wasapi/{another-offline-dac}");
        assert_eq!(st2.active_audio_device, "auto");
        assert!(st2.standby_device_name.is_some());
        assert!(st2.device_fallback_reason.is_none());
        assert_eq!(
            db.get_settings().unwrap().audio_device_id,
            "wasapi/{another-offline-dac}"
        );
    }
}

#[test]
fn test_dap_queue_routing_track_materializer_and_background_prefetch() {
    let tmp = TempDirGuard::new("dap_materializer");
    let db = Database::open(&tmp.path().join("dap_mat.db")).unwrap();
    let svc = AudioService::new(db);
    if !svc.is_engine_available() {
        return;
    }

    let wav1 = tmp.path().join("01.wav");
    let wav2 = tmp.path().join("02.wav");
    let wav3 = tmp.path().join("03.wav");
    write_test_wav_24bit_96khz(&wav1, 2);
    write_test_wav_24bit_96khz(&wav2, 2);
    write_test_wav_24bit_96khz(&wav3, 2);

    let materialized_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mat_log = Arc::clone(&materialized_ids);
    let p1 = wav1.clone();
    let p2 = wav2.clone();
    let p3 = wav3.clone();
    svc.set_track_materializer(Arc::new(move |track: &LocalTrack| {
        mat_log.lock().unwrap().push(track.id.clone());
        match track.id.as_str() {
            "dap::t1" => Ok(p1.clone()),
            "dap::t2" => Ok(p2.clone()),
            "dap::t3" => Ok(p3.clone()),
            other => Err(AppError::NotFound(format!("unknown track {other}"))),
        }
    }));

    let saw_buffering = Arc::new(Mutex::new(false));
    let saw_buf_clone = Arc::clone(&saw_buffering);
    svc.set_state_emitter(Arc::new(move |st| {
        if st.buffering && st.buffering_text.as_deref().is_some_and(|t| t.contains("Track One")) {
            *saw_buf_clone.lock().unwrap() = true;
        }
    }));

    let make_dap_track = |id: &str, no: u32, title: &str| LocalTrack {
        id: id.to_string(),
        album_id: "dap::alb1".to_string(),
        disc_no: 1,
        track_no: no,
        title: title.to_string(),
        artist: "FiiO Artist".to_string(),
        file_path: format!("dap-pending://wpd::mock/{id}"),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: 2.0,
        format: "WAV".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        channels: 2,
        bitrate_kbps: 4608,
        is_favorite: false,
        cover_path: Some(r"C:\mock\dap_cover.jpg".to_string()),
        ..Default::default()
    };

    let queue = vec![
        make_dap_track("dap::t1", 1, "Track One"),
        make_dap_track("dap::t2", 2, "Track Two"),
        make_dap_track("dap::t3", 3, "Track Three"),
    ];

    let st = svc.play_queue(queue, 0).unwrap();
    assert!(st.is_playing);
    assert!(!st.buffering);
    assert!(st.playback_error.is_none());
    assert_eq!(st.queue_index, 0);
    assert_eq!(
        st.current_track.as_ref().map(|t| t.file_path.as_str()),
        Some(wav1.to_string_lossy().as_ref())
    );
    assert_eq!(
        st.current_track
            .as_ref()
            .and_then(|t| t.cover_path.as_deref()),
        Some(r"C:\mock\dap_cover.jpg")
    );
    assert!(*saw_buffering.lock().unwrap(), "buffering state must emit before materialization");

    // Wait briefly for background prefetch of queue[1] (`dap::t2`)
    let mut prefetched = false;
    for _ in 0..20 {
        if svc.get_state().queue[1].file_path == wav2.to_string_lossy() {
            prefetched = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(prefetched, "next dap::* track should be prefetched in background");

    // Clicking `dap::t3` in Queue Drawer routes to active queue WITHOUT SQLite NotFound
    let st3 = svc.play_track_by_id("dap::t3").unwrap();
    assert_eq!(st3.queue_index, 2);
    assert_eq!(st3.queue.len(), 3);
    assert_eq!(
        st3.current_track.as_ref().map(|t| t.id.as_str()),
        Some("dap::t3")
    );
    assert_eq!(
        st3.current_track.as_ref().map(|t| t.file_path.as_str()),
        Some(wav3.to_string_lossy().as_ref())
    );
    assert_eq!(
        st3.current_track
            .as_ref()
            .and_then(|t| t.cover_path.as_deref()),
        Some(r"C:\mock\dap_cover.jpg")
    );

    // Unknown dap:: track returns NotFound cleanly
    assert!(matches!(
        svc.play_track_by_id("dap::missing"),
        Err(AppError::NotFound(_))
    ));

    let mat_ids = materialized_ids.lock().unwrap();
    assert!(mat_ids.iter().any(|id| id == "dap::t1"));
    assert!(mat_ids.iter().any(|id| id == "dap::t2"));
    assert!(mat_ids.iter().any(|id| id == "dap::t3"));

    let _ = svc.stop();
}

#[test]
fn test_build_audio_signal_path_modes() {
    // 1. 24-bit/96kHz FLAC -> WASAPI Exclusive s32 @ 96kHz + 100% Bit-Perfect => "bitPerfect"
    let bp = build_audio_signal_path(&SignalPathInput {
        active: true,
        is_dsd: false,
        source_codec: "flac",
        source_sample_rate: 96_000,
        source_bit_depth: 24,
        source_channels: 2,
        source_bitrate_kbps: 3120,
        decoder_name: "flac",
        dsp_state: "0.0 dB 源码直通",
        bit_perfect_active: true,
        exclusive_active: true,
        output_device_id: "wasapi/{fiio-k7}",
        output_device_name: "FiiO K7 USB DAC",
        output_sample_rate: 96_000,
        output_format_raw: "s32",
        output_channels: 2,
    });
    assert_eq!(bp.quality, "bitPerfect");
    assert_eq!(bp.summary_label, "源码直通 · Bit-Perfect");
    assert_eq!(bp.output_format, "s32 (24-bit MSB Zero-Padded)");
    assert!(bp.bit_perfect_active);
    assert!(bp.exclusive_active);
    assert_eq!(bp.source_codec, "FLAC");
    assert_eq!(bp.source_sample_rate, 96_000);
    assert_eq!(bp.source_bit_depth, 24);
    assert_eq!(bp.output_sample_rate, 96_000);

    // 2. Same 24-bit/96kHz FLAC in WASAPI Exclusive with software volume (bit_perfect_active = false)
    let sw_vol = build_audio_signal_path(&SignalPathInput {
        active: true,
        is_dsd: false,
        source_codec: "FLAC",
        source_sample_rate: 96_000,
        source_bit_depth: 24,
        source_channels: 2,
        source_bitrate_kbps: 3120,
        decoder_name: "flac",
        dsp_state: "软件音量 (85%)",
        bit_perfect_active: false,
        exclusive_active: true,
        output_device_id: "wasapi/{fiio-k7}",
        output_device_name: "FiiO K7 USB DAC",
        output_sample_rate: 96_000,
        output_format_raw: "s32",
        output_channels: 2,
    });
    assert_eq!(sw_vol.quality, "highQualityLossless");
    assert_eq!(sw_vol.summary_label, "WASAPI 独占 · 软件音量");
    assert!(!sw_vol.bit_perfect_active);
    assert!(sw_vol.exclusive_active);

    // 3. Shared OS Mixer mode at 48kHz => "osMixerResampled"
    let shared = build_audio_signal_path(&SignalPathInput {
        active: true,
        is_dsd: false,
        source_codec: "FLAC",
        source_sample_rate: 96_000,
        source_bit_depth: 24,
        source_channels: 2,
        source_bitrate_kbps: 3120,
        decoder_name: "flac",
        dsp_state: "0.0 dB 源码直通",
        bit_perfect_active: true,
        exclusive_active: false,
        output_device_id: "auto",
        output_device_name: "系统默认",
        output_sample_rate: 48_000,
        output_format_raw: "floatp",
        output_channels: 2,
    });
    assert_eq!(shared.quality, "osMixerResampled");
    assert_eq!(shared.summary_label, "系统混音输出");
    assert!(!shared.bit_perfect_active);
    assert!(!shared.exclusive_active);
    assert_eq!(shared.output_format, "floatp");

    // 4. DSD64 Exclusive => "highQualityLossless" ("DSD 无损高精度输出")
    let dsd = build_audio_signal_path(&SignalPathInput {
        active: true,
        is_dsd: true,
        source_codec: "DSD64",
        source_sample_rate: 2_822_400,
        source_bit_depth: 1,
        source_channels: 2,
        source_bitrate_kbps: 5644,
        decoder_name: "dsd_lsbf_planar",
        dsp_state: "DSD 转 PCM 176.4kHz (28-bit 线性相位)",
        bit_perfect_active: true,
        exclusive_active: true,
        output_device_id: "wasapi/{fiio-k7}",
        output_device_name: "FiiO K7 USB DAC",
        output_sample_rate: 176_400,
        output_format_raw: "s32",
        output_channels: 2,
    });
    assert_eq!(dsd.quality, "highQualityLossless");
    assert_eq!(dsd.summary_label, "DSD 无损高精度输出");
    assert!(!dsd.bit_perfect_active);
    assert!(dsd.exclusive_active);

    // 5. Exclusive with hardware rate adaptation (192kHz -> 96kHz)
    let adapted = build_audio_signal_path(&SignalPathInput {
        active: true,
        is_dsd: false,
        source_codec: "FLAC",
        source_sample_rate: 192_000,
        source_bit_depth: 24,
        source_channels: 2,
        source_bitrate_kbps: 5400,
        decoder_name: "flac",
        dsp_state: "0.0 dB 源码直通",
        bit_perfect_active: true,
        exclusive_active: true,
        output_device_id: "wasapi/{dac-96k}",
        output_device_name: "USB DAC",
        output_sample_rate: 96_000,
        output_format_raw: "s32",
        output_channels: 2,
    });
    assert_eq!(adapted.quality, "highQualityLossless");
    assert_eq!(adapted.summary_label, "WASAPI 独占 · 适配采样率");
    assert!(!adapted.bit_perfect_active);

    // 6. Idle state
    let idle = build_audio_signal_path(&SignalPathInput {
        active: false,
        output_device_id: "auto",
        output_device_name: "系统默认",
        ..SignalPathInput::default()
    });
    assert_eq!(idle.quality, "idle");
}

#[test]
fn test_is_likely_usb_dac_and_friendly_device_names() {
    // External Hi-Fi USB DACs => true
    assert!(is_likely_usb_dac("wasapi/{1}", "FiiO M21 USB DAC"));
    assert!(is_likely_usb_dac("wasapi/{2}", "FiiO K7"));
    assert!(is_likely_usb_dac("wasapi/{3}", "XMOS USB Audio 2.0"));
    assert!(is_likely_usb_dac("wasapi/{4}", "Topping E30 II"));
    assert!(is_likely_usb_dac("wasapi/{5}", "Chord Mojo 2"));
    assert!(is_likely_usb_dac("wasapi/{6}", "iFi Audio ZEN DAC V2"));
    assert!(is_likely_usb_dac("wasapi/{7}", "RME ADI-2 DAC"));
    assert!(is_likely_usb_dac("wasapi/{8}", "SMSL SU-9 Pro"));
    assert!(is_likely_usb_dac("wasapi/{9}", "Shanling UA4"));
    assert!(is_likely_usb_dac("wasapi/{10}", "Schiit Modius"));

    // Onboard, GPU, virtual, and default endpoints => false
    assert!(!is_likely_usb_dac("auto", "Autoselect device"));
    assert!(!is_likely_usb_dac("wasapi/{a}", "Speakers (Realtek(R) Audio)"));
    assert!(!is_likely_usb_dac("wasapi/{b}", "Realtek USB Audio"));
    assert!(!is_likely_usb_dac("wasapi/{c}", "Steam Streaming Speakers"));
    assert!(!is_likely_usb_dac("wasapi/{d}", "NVIDIA High Definition Audio"));
    assert!(!is_likely_usb_dac("wasapi/{e}", "AMD High Definition Audio Device"));
    assert!(!is_likely_usb_dac("wasapi/{f}", "CABLE Input (VB-Audio Virtual Cable)"));
    assert!(!is_likely_usb_dac("wasapi/{g}", "Intel(R) Display Audio"));
    assert!(!is_likely_usb_dac("wasapi/{h}", "WiFi Living Room Speaker"));

    // Friendly name resolution NEVER leaks raw WASAPI GUIDs
    let live = vec![AudioDeviceInfo {
        id: "wasapi/{0895ce88-1111-2222-3333-444455556666}".to_string(),
        name: "FiiO M21 USB DAC".to_string(),
        is_default: false,
        is_usb_dac: true,
    }];
    assert_eq!(resolve_friendly_device_name("auto", &live, None), "系统默认");
    assert_eq!(
        resolve_friendly_device_name(
            "wasapi/{0895ce88-1111-2222-3333-444455556666}",
            &live,
            None
        ),
        "FiiO M21 USB DAC"
    );
    assert_eq!(
        resolve_friendly_device_name(
            "wasapi/{99999999-aaaa-bbbb-cccc-dddddddddddd}",
            &live,
            Some("Topping D90SE")
        ),
        "Topping D90SE"
    );
    let fallback = resolve_friendly_device_name(
        "wasapi/{99999999-aaaa-bbbb-cccc-dddddddddddd}",
        &live,
        None,
    );
    assert_eq!(fallback, "系统默认");
    assert!(!fallback.contains('{'));
}

#[test]
fn test_bit_perfect_mode_audiophile_settings_and_no_raw_guid_display() {
    let tmp = TempDirGuard::new("audiophile_ctrl");
    let db = Database::open(&tmp.path().join("audiophile.db")).unwrap();
    let svc = AudioService::new(db.clone());
    if !svc.is_engine_available() {
        return;
    }

    // Default settings enable bit_perfect_mode = true
    let initial = svc.get_state();
    assert!(initial.bit_perfect_mode);
    assert_eq!(initial.active_device_name, "系统默认");
    assert_eq!(initial.configured_device_name, "系统默认");
    assert_eq!(initial.signal_path.quality, "idle");

    // Setting volume while bit_perfect_mode == true preserves user slider value in state
    let st_locked = svc.set_volume(70).unwrap();
    assert_eq!(st_locked.volume, 70);
    assert!(st_locked.bit_perfect_mode);

    // Disabling bit_perfect_mode persists and unlocks software volume
    let st_unlocked = svc.set_bit_perfect_mode(false).unwrap();
    assert!(!st_unlocked.bit_perfect_mode);
    assert_eq!(st_unlocked.volume, 70);
    assert!(!db.get_settings().unwrap().bit_perfect_mode);

    let st_relocked = svc.set_bit_perfect_mode(true).unwrap();
    assert!(st_relocked.bit_perfect_mode);
    assert!(db.get_settings().unwrap().bit_perfect_mode);

    // Applying audiophile settings updates & persists all 3 settings
    let _ = svc
        .apply_audiophile_settings(false, 250, 352_800)
        .unwrap();
    let saved = db.get_settings().unwrap();
    assert!(!saved.auto_switch_usb_dac);
    assert_eq!(saved.dac_lock_delay_ms, 250);
    assert_eq!(saved.dsd_target_sample_rate, 352_800);

    // Selecting an offline GUID never exposes raw GUID in friendly names
    let st_dev = svc
        .set_audio_device("wasapi/{0895ce88-1111-2222-3333-444455556666}")
        .unwrap();
    assert!(!st_dev.active_device_name.contains('{'));
    assert!(!st_dev.configured_device_name.contains('{'));
    assert_eq!(st_dev.active_device_name, "系统默认");
}

#[test]
fn test_scanner_skips_appledouble_junk_and_uses_incremental_probe_cache() {
    let tmp = TempDirGuard::new("appledouble_cache");
    let db = Database::open(&tmp.path().join("scanner_cache.db")).unwrap();
    let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

    let album_dir = tmp.path().join("Diana Krall - Live in Paris [WAV 24bit-96kHz]");
    let macosx_dir = album_dir.join("__MACOSX");
    fs::create_dir_all(&macosx_dir).unwrap();

    // Real 24-bit/96kHz WAV track
    let real_wav = album_dir.join("01 - I Love Being Here With You.wav");
    write_test_wav_24bit_96khz(&real_wav, 2);

    // 4KB AppleDouble junk file (`._01. Track.flac`) with authentic AppleDouble magic header
    let mut appledouble_bytes = vec![0u8; 4096];
    appledouble_bytes[0..4].copy_from_slice(&APPLEDOUBLE_MAGIC);
    let junk_dot_underscore = album_dir.join("._01. Track.flac");
    fs::write(&junk_dot_underscore, &appledouble_bytes).unwrap();

    // Renamed AppleDouble file (no `._` prefix) that still carries AppleDouble magic header
    let junk_magic_only = album_dir.join("02 - Ghost AppleDouble.flac");
    fs::write(&junk_magic_only, &appledouble_bytes).unwrap();

    // Other macOS/Windows junk files & `__MACOSX` hidden real WAV
    fs::write(album_dir.join(".DS_Store"), b"ds-store-junk").unwrap();
    fs::write(album_dir.join("Thumbs.db"), b"thumbs-junk").unwrap();
    fs::write(album_dir.join("._cover.jpg"), &appledouble_bytes).unwrap();
    write_test_wav_24bit_96khz(&macosx_dir.join("03 - Hidden Inside MacOSX.wav"), 2);

    assert!(is_junk_filename("._01. Track.flac"));
    assert!(is_junk_filename(".DS_Store"));
    assert!(is_junk_filename("Thumbs.db"));
    assert!(has_appledouble_magic(&junk_dot_underscore));
    assert!(has_appledouble_magic(&junk_magic_only));
    assert!(!has_appledouble_magic(&real_wav));

    // 1st scan: MUST import ONLY the 1 real WAV track and ignore all AppleDouble / OS junk
    let scanned1 = lib.scan_album_folder(tmp.path()).unwrap();
    assert_eq!(scanned1.len(), 1, "should skip __MACOSX and index only 1 album");
    assert_eq!(scanned1[0].track_count, 1);
    assert!(
        scanned1[0].cover_path.is_none(),
        "._cover.jpg must never be selected as album artwork"
    );
    let tracks1 = lib.get_album_tracks(&scanned1[0].id).unwrap();
    assert_eq!(tracks1.len(), 1);
    assert_eq!(tracks1[0].sample_rate, 96_000);
    assert_eq!(tracks1[0].bit_depth, 24);

    // Verify SQLite incremental probe cache was populated for the real WAV file
    let cache_map = db.load_local_probe_cache_map().unwrap();
    assert_eq!(cache_map.len(), 1, "probe cache should contain 1 real track entry");
    let (cache_key, (cached_size, cached_mtime, cached_json)) =
        cache_map.into_iter().next().unwrap();

    // Mutate cached JSON with sentinel values while keeping identical `(size_bytes, modified_at)`
    // so the 2nd scan proves 100% deterministically that it reused the cache without opening lofty.
    let mut parsed_json: serde_json::Value = serde_json::from_str(&cached_json).unwrap();
    parsed_json["title"] = serde_json::json!("Incremental Cache Hit Title");
    parsed_json["bitrate_kbps"] = serde_json::json!(7777);
    let poisoned_json = serde_json::to_string(&parsed_json).unwrap();
    db.upsert_local_probe_cache_batch(&[(cache_key, cached_size, cached_mtime, poisoned_json)])
        .unwrap();

    // 2nd scan: MUST hit the incremental probe cache
    let scanned2 = lib.scan_album_folder(tmp.path()).unwrap();
    assert_eq!(scanned2.len(), 1);
    let tracks2 = lib.get_album_tracks(&scanned2[0].id).unwrap();
    assert_eq!(tracks2.len(), 1);
    assert_eq!(tracks2[0].title, "Incremental Cache Hit Title");
    assert_eq!(tracks2[0].bitrate_kbps, 7777);

    // Modify file size on disk (4s WAV instead of 2s) -> 3rd scan MUST invalidate cache & re-probe
    write_test_wav_24bit_96khz(&real_wav, 4);
    let scanned3 = lib.scan_album_folder(tmp.path()).unwrap();
    assert_eq!(scanned3.len(), 1);
    let tracks3 = lib.get_album_tracks(&scanned3[0].id).unwrap();
    assert_eq!(tracks3.len(), 1);
    assert_ne!(tracks3[0].title, "Incremental Cache Hit Title");
    assert!((tracks3[0].duration_secs - 4.0).abs() < 0.1);
}
