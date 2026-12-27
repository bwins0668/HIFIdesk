use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use tempfile::tempdir;

use crate::audio::media_assets::load_track_media_assets;
use crate::audio::parallel_scan::parallel_probe_uncached_files;
use crate::audio::scanner::{is_ignorable_junk_file, is_supported_audio_file};
use crate::audio::session_store::{
    export_tracks_to_m3u8, load_playback_session_from, parse_m3u_file, save_playback_session_in,
    SavedPlaybackSession, MAX_SAVED_QUEUE_TRACKS,
};
use crate::audio::waveform::{
    build_dsd_audio_filter, compute_waveform_envelope, normalize_dsd_output_mode,
};
use crate::backup::{export_backup_to_path, import_backup_from_path};
use crate::dap::diff_sync::{compute_local_to_dap_diff, parse_leading_underscore_artist_title};
use crate::dap::scheduler::{should_prefetch_next_dap_track, DapIoScheduler};
use crate::db::Database;
use crate::models::{
    AppSettings, DapAlbum, DapDeviceInfo, DapLibrarySnapshot, DapStorageInfo, DapStorageKind,
    DapTransport, LocalAlbum, LocalTrack,
};

fn make_local_album(
    id: &str,
    artist: &str,
    title: &str,
    folder_path: &str,
    track_count: u32,
) -> LocalAlbum {
    LocalAlbum {
        id: id.to_string(),
        title: title.to_string(),
        artist: artist.to_string(),
        format_badge: "FLAC 24bit/96kHz".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        cover_path: None,
        cover_updated_at: 0,
        folder_path: folder_path.to_string(),
        track_count,
        total_duration_secs: 2400.0,
        is_favorite: false,
        added_at: Utc::now().timestamp(),
        ..Default::default()
    }
}

fn make_local_track(
    id: &str,
    album_id: &str,
    track_no: u32,
    artist: &str,
    title: &str,
    file_path: &str,
    duration_secs: f64,
) -> LocalTrack {
    LocalTrack {
        id: id.to_string(),
        album_id: album_id.to_string(),
        disc_no: 1,
        track_no,
        title: title.to_string(),
        artist: artist.to_string(),
        file_path: file_path.to_string(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs,
        format: "FLAC".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        channels: 2,
        bitrate_kbps: 3200,
        is_favorite: false,
        cover_path: None,
        ..Default::default()
    }
}

fn make_dap_album(
    id: &str,
    artist: &str,
    title: &str,
    folder_name: &str,
    track_count: u32,
) -> DapAlbum {
    DapAlbum {
        id: id.to_string(),
        device_id: "wpd::fiio-m21".to_string(),
        storage_id: "sd-writable".to_string(),
        storage_name: "MicroSD".to_string(),
        storage_kind: DapStorageKind::SdCard,
        folder_object_id: format!("obj-{id}"),
        parent_object_id: "root".to_string(),
        title: title.to_string(),
        artist: artist.to_string(),
        folder_name: folder_name.to_string(),
        relative_path: format!("Music/{folder_name}"),
        format_badge: "FLAC 24bit/96kHz".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        bitrate_kbps: 2800,
        track_count,
        total_bytes: 500_000_000,
        total_duration_secs: 2400.0,
        cover_path: None,
        cover_thumb_path: None,
        cover_updated_at: 0,
    }
}

fn write_minimal_flac(path: &Path) {
    let mut buf = Vec::with_capacity(48);
    buf.extend_from_slice(b"fLaC");
    buf.push(0x80);
    buf.extend_from_slice(&[0x00, 0x00, 34]);
    buf.extend_from_slice(&4096u16.to_be_bytes());
    buf.extend_from_slice(&4096u16.to_be_bytes());
    buf.extend_from_slice(&[0u8; 6]);
    let packed: u64 =
        ((96_000u64 & 0xF_FFFF) << 44) | (1u64 << 41) | ((23u64 & 0x1F) << 36) | 96_000;
    buf.extend_from_slice(&packed.to_be_bytes());
    buf.extend_from_slice(&[0u8; 16]);
    fs::write(path, &buf).expect("write minimal flac");
}

fn write_pcm16_wav(path: &Path, sample_rate: u32, samples: &[f64]) {
    let channels: u16 = 1;
    let bits_per_sample: u16 = 16;
    let bytes_per_sample: u32 = 2;
    let block_align: u16 = channels * (bits_per_sample / 8);
    let byte_rate: u32 = sample_rate * (channels as u32) * bytes_per_sample;
    let data_size: u32 = (samples.len() as u32) * bytes_per_sample;
    let riff_size: u32 = 36 + data_size;

    let mut file = File::create(path).expect("create pcm16 wav");
    file.write_all(b"RIFF").expect("write riff");
    file.write_all(&riff_size.to_le_bytes())
        .expect("write riff size");
    file.write_all(b"WAVE").expect("write wave");
    file.write_all(b"fmt ").expect("write fmt id");
    file.write_all(&16u32.to_le_bytes())
        .expect("write fmt size");
    file.write_all(&1u16.to_le_bytes())
        .expect("write pcm format");
    file.write_all(&channels.to_le_bytes())
        .expect("write channels");
    file.write_all(&sample_rate.to_le_bytes())
        .expect("write sample rate");
    file.write_all(&byte_rate.to_le_bytes())
        .expect("write byte rate");
    file.write_all(&block_align.to_le_bytes())
        .expect("write block align");
    file.write_all(&bits_per_sample.to_le_bytes())
        .expect("write bps");
    file.write_all(b"data").expect("write data id");
    file.write_all(&data_size.to_le_bytes())
        .expect("write data size");

    let mut payload = Vec::with_capacity(data_size as usize);
    for &sample in samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let pcm = (clamped * 32_767.0).round() as i16;
        payload.extend_from_slice(&pcm.to_le_bytes());
    }
    file.write_all(&payload).expect("write wav samples");
}

// ============================================================================
// 1. DapIoScheduler foreground preemption, junk cancel & DSD prefetch gating
// ============================================================================

#[test]
fn test_dap_scheduler_foreground_preemption_and_hotplug_yield() {
    let scheduler = Arc::new(DapIoScheduler::new(Arc::new(Mutex::new(()))));
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    {
        let hotplug = scheduler.try_acquire_hotplug();
        assert!(hotplug.is_some(), "hotplug should succeed when idle");
    }

    let bg1 = scheduler
        .acquire_background_slice()
        .expect("bg1 lock acquire");
    order.lock().expect("order lock").push("bg1");
    assert!(scheduler.try_acquire_hotplug().is_none());

    let fg_sched = Arc::clone(&scheduler);
    let fg_order = Arc::clone(&order);
    let fg_handle = thread::spawn(move || {
        let _fg_guard = fg_sched.acquire_foreground().expect("fg lock acquire");
        let acquired_at = Instant::now();
        fg_order.lock().expect("order lock").push("fg");
        thread::sleep(Duration::from_millis(25));
        acquired_at
    });

    let wait_start = Instant::now();
    while !scheduler.has_foreground_waiters() {
        assert!(
            wait_start.elapsed() < Duration::from_secs(2),
            "foreground thread did not register waiter in time"
        );
        thread::sleep(Duration::from_millis(2));
    }
    assert!(scheduler.try_acquire_hotplug().is_none());

    let released_at = Instant::now();
    drop(bg1);

    let bg2 = scheduler
        .acquire_background_slice()
        .expect("bg2 lock acquire");
    order.lock().expect("order lock").push("bg2");
    drop(bg2);

    let fg_acquired_at = fg_handle.join().expect("fg thread panicked");
    assert!(
        fg_acquired_at.saturating_duration_since(released_at) < Duration::from_secs(1),
        "foreground should acquire promptly after background slice yields"
    );
    assert_eq!(*order.lock().expect("order lock"), vec!["bg1", "fg", "bg2"]);
    assert!(!scheduler.has_foreground_waiters());
    assert!(scheduler.try_acquire_hotplug().is_some());
}

#[test]
fn test_dap_scheduler_junk_cancel_and_dsd_prefetch_gating() {
    let lock = Arc::new(Mutex::new(()));
    let scheduler = Arc::new(DapIoScheduler::new(Arc::clone(&lock)));

    assert!(!scheduler.is_junk_cancelled());
    scheduler.request_junk_cancel();
    assert!(scheduler.is_junk_cancelled());
    scheduler.reset_junk_cancel();
    assert!(!scheduler.is_junk_cancelled());

    let eighty_mib: u64 = 80 * 1024 * 1024;
    let dsd_track_bytes: u64 = 160 * 1024 * 1024;

    // <= 80 MiB tracks prefetch immediately when no foreground waiter is queued.
    assert!(should_prefetch_next_dap_track(
        40 * 1024 * 1024,
        0.0,
        240.0,
        false
    ));
    assert!(should_prefetch_next_dap_track(
        eighty_mib, 0.0, 240.0, false
    ));

    // > 80 MiB DSD tracks defer below 55% progress and allow at >= 55%.
    assert!(!should_prefetch_next_dap_track(
        eighty_mib + 1,
        54.9,
        100.0,
        false
    ));
    assert!(should_prefetch_next_dap_track(
        eighty_mib + 1,
        55.0,
        100.0,
        false
    ));
    assert!(!should_prefetch_next_dap_track(
        dsd_track_bytes,
        131.0,
        240.0,
        false
    ));
    assert!(should_prefetch_next_dap_track(
        dsd_track_bytes,
        132.0,
        240.0,
        false
    ));
    assert!(!should_prefetch_next_dap_track(
        dsd_track_bytes,
        180.0,
        0.0,
        false
    ));

    // Always false whenever foreground_waiters > 0 (verified with live scheduler state).
    let held = lock.lock().expect("hold raw lock");
    let fg_sched = Arc::clone(&scheduler);
    let fg_handle = thread::spawn(move || {
        let _fg = fg_sched.acquire_foreground().expect("fg acquire");
    });

    let wait_start = Instant::now();
    while !scheduler.has_foreground_waiters() {
        assert!(
            wait_start.elapsed() < Duration::from_secs(2),
            "foreground waiter did not register in time"
        );
        thread::sleep(Duration::from_millis(2));
    }

    assert!(!should_prefetch_next_dap_track(
        10 * 1024 * 1024,
        220.0,
        240.0,
        scheduler.has_foreground_waiters(),
    ));
    assert!(!should_prefetch_next_dap_track(
        dsd_track_bytes,
        220.0,
        240.0,
        scheduler.has_foreground_waiters(),
    ));

    drop(held);
    fg_handle.join().expect("fg thread panicked");
    assert!(!scheduler.has_foreground_waiters());
}

// ============================================================================
// 2. diff_sync & _Artist-Title filename parsing
// ============================================================================

#[test]
fn test_diff_sync_underscore_filename_parsing_and_appledouble_rejection() {
    assert_eq!(
        parse_leading_underscore_artist_title("_Taylor Swift-Dancing With Our Hands Tied"),
        Some((
            "Taylor Swift".to_string(),
            "Dancing With Our Hands Tied".to_string()
        ))
    );
    assert_eq!(
        parse_leading_underscore_artist_title("._Taylor Swift-Delicate"),
        None
    );
    assert_eq!(
        parse_leading_underscore_artist_title("  ._Taylor Swift-Delicate"),
        None
    );
    assert_eq!(
        parse_leading_underscore_artist_title("__周杰伦-晴天"),
        Some(("周杰伦".to_string(), "晴天".to_string()))
    );
    assert_eq!(
        parse_leading_underscore_artist_title("01. Miles Davis - So What"),
        Some(("Miles Davis".to_string(), "So What".to_string()))
    );
    assert_eq!(
        parse_leading_underscore_artist_title("A-Ha - Take On Me"),
        Some(("A-Ha".to_string(), "Take On Me".to_string()))
    );
    assert_eq!(parse_leading_underscore_artist_title("CD1-Opening"), None);
    assert_eq!(
        parse_leading_underscore_artist_title("Disc 2 - Finale"),
        None
    );
}

#[test]
fn test_diff_sync_classification_storage_selection_and_missing_bytes() {
    let device = DapDeviceInfo {
        device_id: "wpd::fiio-m21".to_string(),
        name: "FiiO M21".to_string(),
        model: "M21".to_string(),
        manufacturer: "FiiO".to_string(),
        transport: DapTransport::WpdMtp,
        is_fiio_matched: true,
        connected: true,
        root_path_hint: None,
        storages: vec![
            DapStorageInfo {
                storage_id: "internal-rw".to_string(),
                name: "Internal Storage".to_string(),
                kind: DapStorageKind::Internal,
                file_system: "Generic".to_string(),
                total_bytes: 64_000_000_000,
                free_bytes: 18_000_000_000,
                used_bytes: 46_000_000_000,
                read_only: false,
            },
            DapStorageInfo {
                storage_id: "sd-readonly".to_string(),
                name: "Locked SD".to_string(),
                kind: DapStorageKind::SdCard,
                file_system: "exFAT".to_string(),
                total_bytes: 1_000_000_000_000,
                free_bytes: 900_000_000_000,
                used_bytes: 100_000_000_000,
                read_only: true,
            },
            DapStorageInfo {
                storage_id: "sd-writable".to_string(),
                name: "MicroSD".to_string(),
                kind: DapStorageKind::SdCard,
                file_system: "exFAT".to_string(),
                total_bytes: 512_000_000_000,
                free_bytes: 280_000_000_000,
                used_bytes: 232_000_000_000,
                read_only: false,
            },
        ],
    };

    let snapshot = DapLibrarySnapshot {
        device: Some(device),
        albums: vec![
            make_dap_album(
                "dap-synced",
                "Miles Davis",
                "Kind of Blue",
                "Miles Davis - Kind of Blue",
                5,
            ),
            make_dap_album(
                "dap-partial",
                "宇多田光",
                "First Love",
                "宇多田光 - First Love (FLAC 24-96)",
                7,
            ),
        ],
        ..Default::default()
    };

    let local_albums = vec![
        make_local_album(
            "loc-synced",
            "Miles Davis",
            "Kind of Blue",
            r"E:\Music\Miles Davis - Kind of Blue [24bit-96kHz]",
            5,
        ),
        make_local_album(
            "loc-partial",
            "宇多田光",
            "First Love",
            r"E:\Music\宇多田光 - First Love [DSD64]",
            12,
        ),
        make_local_album(
            "loc-missing-1",
            "Taylor Swift",
            "Reputation",
            r"E:\Music\Taylor Swift - Reputation [24bit-48kHz]",
            15,
        ),
        make_local_album(
            "loc-missing-2",
            "坂本龍一",
            "async",
            r"E:\Music\坂本龍一 - async [24bit-96kHz]",
            14,
        ),
    ];

    let mut bytes_map = HashMap::new();
    bytes_map.insert("loc-synced".to_string(), 600_000_000);
    bytes_map.insert("loc-partial".to_string(), 800_000_000);
    bytes_map.insert("loc-missing-1".to_string(), 950_000_000);
    bytes_map.insert("loc-missing-2".to_string(), 750_000_000);

    let summary = compute_local_to_dap_diff(&local_albums, &bytes_map, &snapshot, None);
    assert_eq!(summary.device_id, "wpd::fiio-m21");
    assert_eq!(summary.device_name, "FiiO M21");
    assert_eq!(summary.storage_id, "sd-writable");
    assert_eq!(summary.storage_name, "MicroSD");
    assert_eq!(summary.storage_free_bytes, 280_000_000_000);
    assert_eq!(summary.missing_albums_count, 2);
    assert_eq!(summary.partial_albums_count, 1);
    assert_eq!(summary.synced_albums_count, 1);
    assert_eq!(summary.missing_total_bytes, 1_700_000_000);

    assert_eq!(summary.items.len(), 4);
    assert_eq!(summary.items[0].status, "missingOnDap");
    assert_eq!(summary.items[1].status, "missingOnDap");
    assert_eq!(summary.items[2].local_album_id, "loc-partial");
    assert_eq!(summary.items[2].status, "partialOnDap");
    assert_eq!(summary.items[2].dap_track_count, 7);
    assert_eq!(summary.items[3].local_album_id, "loc-synced");
    assert_eq!(summary.items[3].status, "synced");
    assert_eq!(summary.items[3].dap_track_count, 5);

    // Explicitly requesting a read-only storage falls back to the writable SD card.
    let ro_fallback =
        compute_local_to_dap_diff(&local_albums, &bytes_map, &snapshot, Some("sd-readonly"));
    assert_eq!(ro_fallback.storage_id, "sd-writable");

    // Explicitly requesting writable internal storage honors the preference.
    let explicit_internal =
        compute_local_to_dap_diff(&local_albums, &bytes_map, &snapshot, Some("internal-rw"));
    assert_eq!(explicit_internal.storage_id, "internal-rw");
    assert_eq!(explicit_internal.storage_free_bytes, 18_000_000_000);
}

// ============================================================================
// 3. media_assets LRC & booklet scanning
// ============================================================================

#[test]
fn test_media_assets_lrc_multi_timestamp_and_booklet_scan() {
    let dir = tempdir().expect("create temp album dir");
    let flac_path = dir.path().join("01 Dancing.flac");
    write_minimal_flac(&flac_path);

    let lrc_path = dir.path().join("01 Dancing.lrc");
    let lrc_content = "\
[ti:Dancing]
[ar:Test Artist]
[00:30.00]Middle Verse
[00:12.50][01:02.10]Line
[00:04.25]Opening Line
";
    fs::write(&lrc_path, lrc_content.as_bytes()).expect("write utf8 lrc");

    let scans_dir = dir.path().join("scans");
    fs::create_dir_all(&scans_dir).expect("create scans dir");

    // Valid > 6 KiB JPEG inside scans/
    let mut valid_jpeg = vec![0xFFu8, 0xD8, 0xFF, 0xE0];
    valid_jpeg.resize(7 * 1024, 0xAB);
    fs::write(scans_dir.join("page01.jpg"), &valid_jpeg).expect("write valid jpeg");

    // AppleDouble ._fake.jpg (> 6 KiB) must be ignored
    let mut appledouble_bytes = vec![0x00u8, 0x05, 0x16, 0x07];
    appledouble_bytes.resize(7 * 1024, 0x00);
    fs::write(scans_dir.join("._fake.jpg"), &appledouble_bytes).expect("write ._fake.jpg");

    // Disguised AppleDouble header without ._ prefix must also be ignored
    fs::write(scans_dir.join("disguised.jpg"), &appledouble_bytes).expect("write disguised.jpg");

    // Tiny thumbnail (< 5 KiB) must be ignored
    let mut tiny_jpeg = vec![0xFFu8, 0xD8, 0xFF, 0xE0];
    tiny_jpeg.resize(1024, 0xCD);
    fs::write(scans_dir.join("tiny_thumb.jpg"), &tiny_jpeg).expect("write tiny jpeg");

    let assets = load_track_media_assets("track-assets-1", &flac_path, Some(dir.path()));
    assert_eq!(assets.track_id, "track-assets-1");
    assert_eq!(assets.lyric_source.as_deref(), Some("lrcFile"));
    assert!(assets.plain_lyrics.is_none());

    assert_eq!(assets.synced_lyrics.len(), 4);
    let expected = [
        (4.25, "Opening Line"),
        (12.50, "Line"),
        (30.00, "Middle Verse"),
        (62.10, "Line"),
    ];
    for (actual, (exp_time, exp_text)) in assets.synced_lyrics.iter().zip(expected.iter()) {
        assert!(
            (actual.time_secs - exp_time).abs() < 1e-6,
            "expected timestamp {exp_time}, got {}",
            actual.time_secs
        );
        assert_eq!(actual.text, *exp_text);
    }

    assert_eq!(assets.booklet_images.len(), 1);
    assert_eq!(assets.booklet_images[0].file_name, "page01.jpg");
    assert_eq!(assets.booklet_images[0].size_bytes, 7 * 1024);
    assert!(assets
        .booklet_images
        .iter()
        .all(|item| !item.file_name.starts_with("._")));
}

// ============================================================================
// 4. session_store & M3U8 round-trip
// ============================================================================

#[test]
fn test_session_store_roundtrip_and_2000_track_cap() {
    let dir = tempdir().expect("create session temp dir");
    assert!(load_playback_session_from(dir.path()).is_none());

    let session = SavedPlaybackSession {
        queue_track_ids: vec![
            "t1".to_string(),
            "t2".to_string(),
            "t3".to_string(),
            "t4".to_string(),
        ],
        queue_index: 2,
        position_secs: 123.45,
        loop_mode: "single".to_string(),
        saved_at: 1_740_000_000,
    };
    save_playback_session_in(dir.path(), &session).expect("save session");

    let loaded = load_playback_session_from(dir.path()).expect("load saved session");
    assert_eq!(loaded.queue_track_ids, session.queue_track_ids);
    assert_eq!(loaded.queue_index, 2);
    assert!((loaded.position_secs - 123.45).abs() < 1e-9);
    assert_eq!(loaded.loop_mode, "single");
    assert_eq!(loaded.saved_at, 1_740_000_000);

    // Cap >2000 tracks while keeping an active track beyond index 2000 in bounds.
    let oversized_ids: Vec<String> = (0..2600).map(|i| format!("track-{i:04}")).collect();
    let tail_session = SavedPlaybackSession {
        queue_track_ids: oversized_ids.clone(),
        queue_index: 2450,
        position_secs: 77.5,
        loop_mode: "shuffle".to_string(),
        saved_at: 1_740_000_500,
    };
    save_playback_session_in(dir.path(), &tail_session).expect("save oversized tail session");

    let loaded_tail = load_playback_session_from(dir.path()).expect("load capped tail session");
    assert_eq!(loaded_tail.queue_track_ids.len(), MAX_SAVED_QUEUE_TRACKS);
    assert!(loaded_tail.queue_index < MAX_SAVED_QUEUE_TRACKS);
    assert_eq!(
        loaded_tail.queue_track_ids[loaded_tail.queue_index],
        "track-2450"
    );
    assert!((loaded_tail.position_secs - 77.5).abs() < 1e-9);

    // Cap >2000 tracks when active track is near the front.
    let head_session = SavedPlaybackSession {
        queue_track_ids: oversized_ids,
        queue_index: 12,
        position_secs: 15.0,
        loop_mode: "list".to_string(),
        saved_at: 1_740_000_900,
    };
    save_playback_session_in(dir.path(), &head_session).expect("save oversized head session");

    let loaded_head = load_playback_session_from(dir.path()).expect("load capped head session");
    assert_eq!(loaded_head.queue_track_ids.len(), MAX_SAVED_QUEUE_TRACKS);
    assert_eq!(loaded_head.queue_index, 12);
    assert_eq!(loaded_head.queue_track_ids[12], "track-0012");

    // Ensure atomic replacement left no stray .tmp files.
    let stray_tmps: Vec<_> = fs::read_dir(dir.path())
        .expect("read session dir")
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("tmp"))
        .collect();
    assert!(stray_tmps.is_empty());
}

#[test]
fn test_m3u8_roundtrip_relative_paths_and_utf8_bom() {
    let dir = tempdir().expect("create m3u8 temp dir");
    let albums_dir = dir.path().join("Albums");
    let playlists_dir = dir.path().join("Playlists");
    fs::create_dir_all(&albums_dir).expect("create albums dir");
    fs::create_dir_all(&playlists_dir).expect("create playlists dir");

    let track1_path = albums_dir.join("01 So What.flac");
    let track2_path = albums_dir.join("02 坂本龍一 - Aqua.dsf");
    let tracks = vec![
        make_local_track(
            "m1",
            "alb-1",
            1,
            "Miles Davis",
            "So What",
            &track1_path.to_string_lossy(),
            562.4,
        ),
        make_local_track(
            "m2",
            "alb-1",
            2,
            "坂本龍一",
            "Aqua",
            &track2_path.to_string_lossy(),
            268.6,
        ),
    ];

    let exported_path = playlists_dir.join("audiophile_roundtrip.m3u8");
    let written =
        export_tracks_to_m3u8("Hi-Res 精选", &tracks, &exported_path).expect("export m3u8");
    assert_eq!(written, 2);

    let (parsed_name, parsed_paths) =
        parse_m3u_file(&exported_path).expect("parse exported m3u8");
    assert_eq!(parsed_name, "Hi-Res 精选");
    assert_eq!(parsed_paths, vec![track1_path.clone(), track2_path]);

    // UTF-8 BOM + CRLF + relative path resolution against m3u parent directory.
    let bom_m3u_path = playlists_dir.join("Portable Mix.m3u8");
    let mut bom_bytes = vec![0xEFu8, 0xBB, 0xBF];
    bom_bytes.extend_from_slice(
        b"#EXTM3U\r\n#PLAYLIST:BOM Relative Mix\r\n# comment to skip\r\n#EXTINF:562,Miles Davis - So What\r\n../Albums/01 So What.flac\r\n./Sub/03 Bonus.wav\r\n",
    );
    fs::write(&bom_m3u_path, &bom_bytes).expect("write bom m3u8");

    let (bom_name, bom_paths) = parse_m3u_file(&bom_m3u_path).expect("parse bom m3u8");
    assert_eq!(bom_name, "BOM Relative Mix");
    assert_eq!(
        bom_paths,
        vec![
            track1_path,
            playlists_dir.join("Sub").join("03 Bonus.wav"),
        ]
    );
}

// ============================================================================
// 5. waveform & DSD output mode
// ============================================================================

#[test]
fn test_waveform_16bit_wav_envelope_and_dsd_output_modes() {
    let dir = tempdir().expect("create waveform temp dir");
    let wav_path = dir.path().join("dynamic_16bit.wav");

    let total_samples = 65_536usize;
    let samples: Vec<f64> = (0..total_samples)
        .map(|i| {
            let amp = if i < total_samples / 4 {
                0.08
            } else if i < total_samples / 2 {
                0.35
            } else if i < (total_samples * 3) / 4 {
                0.95
            } else {
                0.12
            };
            amp * ((i as f64) * 0.17).sin()
        })
        .collect();
    write_pcm16_wav(&wav_path, 44_100, &samples);

    let envelope = compute_waveform_envelope(&wav_path, 64).expect("compute waveform");
    assert_eq!(envelope.peaks.len(), 64);
    assert!(envelope
        .peaks
        .iter()
        .all(|&p| p.is_finite() && (0.0..=1.0).contains(&p)));

    let min_peak = envelope.peaks.iter().copied().fold(f32::INFINITY, f32::min);
    let max_peak = envelope
        .peaks
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        (max_peak - min_peak) > 0.4,
        "expected non-flat waveform envelope, min={min_peak}, max={max_peak}"
    );

    let quiet_q1: f32 = envelope.peaks[2..14].iter().sum::<f32>() / 12.0;
    let loud_q3: f32 = envelope.peaks[34..46].iter().sum::<f32>() / 12.0;
    assert!(
        loud_q3 > quiet_q1 + 0.35,
        "expected loud Q3 ({loud_q3}) to clearly exceed quiet Q1 ({quiet_q1})"
    );

    // DSD output mode normalization & libmpv filter construction.
    assert_eq!(normalize_dsd_output_mode("native"), "native");
    assert_eq!(normalize_dsd_output_mode("  NATIVE "), "native");
    assert_eq!(normalize_dsd_output_mode("DoP"), "native");
    assert_eq!(normalize_dsd_output_mode("pcm"), "pcm");
    assert_eq!(normalize_dsd_output_mode("unknown"), "pcm");

    assert_eq!(build_dsd_audio_filter("native", 176_400, true), "");
    assert_eq!(build_dsd_audio_filter("native", 352_800, false), "");

    let pcm_soxr = build_dsd_audio_filter("pcm", 176_400, true);
    assert!(pcm_soxr.contains("soxr:precision=28"));
    assert_eq!(
        pcm_soxr,
        "lavfi=[volume=-6dB,lowpass=f=30000:p=2,lowpass=f=30000:p=2,aresample=176400:resampler=soxr:precision=28:cheby=0:cutoff=0.95]"
    );
    assert_eq!(
        build_dsd_audio_filter("pcm", 352_800, true),
        "lavfi=[volume=-6dB,lowpass=f=30000:p=2,lowpass=f=30000:p=2,aresample=352800:resampler=soxr:precision=28:cheby=0:cutoff=0.95]"
    );
    assert_eq!(
        build_dsd_audio_filter("pcm", 48_000, true),
        "lavfi=[volume=-6dB,lowpass=f=30000:p=2,lowpass=f=30000:p=2,aresample=176400:resampler=soxr:precision=28:cheby=0:cutoff=0.95]"
    );

    let pcm_no_soxr = build_dsd_audio_filter("pcm", 176_400, false);
    assert_eq!(
        pcm_no_soxr,
        "lavfi=[volume=-6dB,lowpass=f=30000:p=2,lowpass=f=30000:p=2,aresample=176400]"
    );
    assert!(!pcm_no_soxr.contains("soxr"));
}

// ============================================================================
// 6. backup export/import round-trip & zero-secret guarantee
// ============================================================================

#[test]
fn test_backup_export_import_roundtrip_and_zero_secret_guarantee() {
    let dir = tempdir().expect("create backup temp dir");
    let db1_path = dir.path().join("source.sqlite");
    let db2_path = dir.path().join("target.sqlite");
    let backup_path = dir.path().join("hiresdesk_backup.json");

    let db1 = Database::open(&db1_path).expect("open source db");

    let mut settings = AppSettings::default();
    settings.wasapi_exclusive = true;
    settings.bit_perfect_mode = true;
    settings.dsd_output_mode = "native".to_string();
    settings.dsd_target_sample_rate = 352_800;
    settings.max_concurrent_downloads = 4;
    db1.save_settings(&settings).expect("save source settings");

    let secret_access = "TOP_SECRET_BAIDU_ACCESS_TOKEN_987654";
    let secret_cookie = "TOP_SECRET_SITE_COOKIE_123456";
    db1.set_secret("baidu_access_token", secret_access)
        .expect("store baidu_access_token");
    db1.set_secret("site_cookie", secret_cookie)
        .expect("store site_cookie");
    assert_eq!(
        db1.get_secret("baidu_access_token")
            .expect("read stored secret")
            .as_deref(),
        Some(secret_access)
    );

    let src_folder = r"E:\Music\Miles Davis - Kind of Blue";
    let src_track1 = r"E:\Music\Miles Davis - Kind of Blue\01 So What.flac";
    let src_track2 = r"E:\Music\Miles Davis - Kind of Blue\02 Blue in Green.flac";

    let album1 = make_local_album("alb-src-1", "Miles Davis", "Kind of Blue", src_folder, 2);
    db1.upsert_local_album(&album1).expect("upsert source album");
    db1.replace_album_tracks(
        "alb-src-1",
        &[
            make_local_track(
                "tr-src-1",
                "alb-src-1",
                1,
                "Miles Davis",
                "So What",
                src_track1,
                562.0,
            ),
            make_local_track(
                "tr-src-2",
                "alb-src-1",
                2,
                "Miles Davis",
                "Blue in Green",
                src_track2,
                337.0,
            ),
        ],
    )
    .expect("seed source tracks");

    assert!(db1
        .toggle_album_favorite("alb-src-1")
        .expect("favorite source album"));
    assert!(db1
        .toggle_track_favorite("tr-src-1")
        .expect("favorite source track"));

    let playlist = db1
        .create_playlist("Reference Audiophile")
        .expect("create source playlist");
    db1.add_to_playlist(&playlist.id, "tr-src-1")
        .expect("add track 1 to playlist");
    db1.add_to_playlist(&playlist.id, "tr-src-2")
        .expect("add track 2 to playlist");

    let rules = Some(r#"{"version":1,"baseUrl":"https://hr.cnhifi.net"}"#.to_string());
    let exported_bytes =
        export_backup_to_path(&db1, rules.clone(), &backup_path).expect("export backup");
    let raw_json = fs::read_to_string(&backup_path).expect("read exported backup json");
    assert_eq!(exported_bytes, raw_json.len() as u64);
    assert!(raw_json.contains("\"formatVersion\": 1"));
    assert!(
        !raw_json.contains(secret_access),
        "exported backup must not contain baidu_access_token value"
    );
    assert!(
        !raw_json.contains(secret_cookie),
        "exported backup must not contain site_cookie value"
    );
    assert!(
        !raw_json.contains("baidu_access_token"),
        "exported backup must not contain kv_secrets keys"
    );

    // Restore into a second isolated DB containing the same local tracks under normalized paths.
    let db2 = Database::open(&db2_path).expect("open target db");
    let album2 = make_local_album(
        "alb-dst-99",
        "Miles Davis",
        "Kind of Blue",
        "e:/music/miles davis - kind of blue/",
        2,
    );
    db2.upsert_local_album(&album2).expect("upsert target album");
    db2.replace_album_tracks(
        "alb-dst-99",
        &[
            make_local_track(
                "tr-dst-101",
                "alb-dst-99",
                1,
                "Miles Davis",
                "So What",
                "e:/music/MILES DAVIS - KIND OF BLUE/01 so what.flac",
                562.0,
            ),
            make_local_track(
                "tr-dst-102",
                "alb-dst-99",
                2,
                "Miles Davis",
                "Blue in Green",
                "e:/music/MILES DAVIS - KIND OF BLUE/02 BLUE IN GREEN.FLAC",
                337.0,
            ),
        ],
    )
    .expect("seed target tracks");

    let (summary, restored_rules) =
        import_backup_from_path(&db2, &backup_path).expect("import backup");
    assert!(summary.settings_restored);
    assert_eq!(summary.restored_favorites, 2);
    assert_eq!(summary.restored_playlists, 1);
    assert_eq!(summary.restored_tracks_linked, 2);
    assert_eq!(restored_rules, rules);

    let restored_settings = db2.get_settings().expect("read restored settings");
    assert!(restored_settings.wasapi_exclusive);
    assert!(restored_settings.bit_perfect_mode);
    assert_eq!(restored_settings.dsd_output_mode, "native");
    assert_eq!(restored_settings.dsd_target_sample_rate, 352_800);
    assert_eq!(restored_settings.max_concurrent_downloads, 4);

    assert!(
        db2.get_local_album("alb-dst-99")
            .expect("get restored album")
            .expect("restored album exists")
            .is_favorite
    );
    assert!(
        db2.get_local_track("tr-dst-101")
            .expect("get restored track 1")
            .expect("restored track 1 exists")
            .is_favorite
    );
    assert!(
        !db2.get_local_track("tr-dst-102")
            .expect("get restored track 2")
            .expect("restored track 2 exists")
            .is_favorite
    );

    let restored_playlists = db2.list_playlists().expect("list restored playlists");
    assert_eq!(restored_playlists.len(), 1);
    assert_eq!(restored_playlists[0].name, "Reference Audiophile");
    let linked_tracks = db2
        .get_playlist_tracks(&restored_playlists[0].id)
        .expect("get restored playlist tracks");
    let linked_ids: Vec<&str> = linked_tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(linked_ids, vec!["tr-dst-101", "tr-dst-102"]);
    assert!(db2
        .get_secret("baidu_access_token")
        .expect("verify no secrets imported")
        .is_none());

    drop(db2);
    drop(db1);
}

// ============================================================================
// 7. parallel_scan cancellation & Database::list_all_local_tracks
// ============================================================================

#[test]
fn test_parallel_scan_cancel_and_list_all_local_tracks_filter_limit() {
    let dir = tempdir().expect("create parallel_scan temp dir");

    let mut flac_paths: Vec<PathBuf> = Vec::new();
    for idx in 1..=6u32 {
        let p = dir.path().join(format!("{idx:02} - Test Track {idx}.flac"));
        write_minimal_flac(&p);
        assert!(is_supported_audio_file(&p));
        assert!(!is_ignorable_junk_file(&p));
        flac_paths.push(p);
    }

    let junk_path = dir.path().join("._01 - Ghost.flac");
    fs::write(&junk_path, [0x00u8, 0x05, 0x16, 0x07, 0x00, 0x02, 0x00, 0x00])
        .expect("write appledouble junk");
    assert!(!is_supported_audio_file(&junk_path));
    assert!(is_ignorable_junk_file(&junk_path));

    // Pre-set cancel_flag = true aborts immediately without probing any files.
    let cancel_flag = AtomicBool::new(true);
    let mut cancelled_batch = flac_paths.clone();
    cancelled_batch.push(dir.path().join("does_not_exist.flac"));
    let aborted = parallel_probe_uncached_files(&cancelled_batch, &cancel_flag, 4);
    assert!(
        aborted.is_empty(),
        "parallel_probe_uncached_files must return empty immediately when pre-cancelled"
    );

    // Clearing cancel_flag probes all valid FLAC files accurately across workers.
    cancel_flag.store(false, Ordering::SeqCst);
    let probed = parallel_probe_uncached_files(&flac_paths, &cancel_flag, 4);
    assert_eq!(probed.len(), flac_paths.len());
    for path in &flac_paths {
        let meta = probed
            .get(path)
            .expect("every valid flac file should be probed");
        assert_eq!(meta.format, "FLAC");
        assert_eq!(meta.sample_rate, 96_000);
        assert_eq!(meta.bit_depth, 24);
        assert_eq!(meta.channels, 2);
    }

    // Verify Database::list_all_local_tracks case-insensitive filtering & limit.
    let db = Database::open(&dir.path().join("tracks_query.sqlite")).expect("open tracks db");
    let alb_a = make_local_album("alb-a", "Miles Davis", "Kind of Blue", r"E:\Lib\KOB", 3);
    let alb_b = make_local_album("alb-b", "Taylor Swift", "Reputation", r"E:\Lib\Rep", 1);
    db.upsert_local_album(&alb_a).expect("upsert alb-a");
    db.upsert_local_album(&alb_b).expect("upsert alb-b");

    db.replace_album_tracks(
        "alb-a",
        &[
            make_local_track(
                "ta-1",
                "alb-a",
                1,
                "Miles Davis",
                "So What",
                r"E:\Lib\KOB\01 So What.flac",
                562.0,
            ),
            make_local_track(
                "ta-2",
                "alb-a",
                2,
                "Miles Davis",
                "Freddie Freeloader",
                r"E:\Lib\KOB\02 Freddie Freeloader.flac",
                586.0,
            ),
            make_local_track(
                "ta-3",
                "alb-a",
                3,
                "Miles Davis",
                "Blue in Green",
                r"E:\Lib\KOB\03 Blue in Green.flac",
                337.0,
            ),
        ],
    )
    .expect("seed alb-a tracks");

    db.replace_album_tracks(
        "alb-b",
        &[make_local_track(
            "tb-1",
            "alb-b",
            1,
            "Taylor Swift",
            "Dancing With Our Hands Tied",
            r"E:\Lib\Rep\_Taylor Swift-Dancing With Our Hands Tied.dsf",
            211.0,
        )],
    )
    .expect("seed alb-b tracks");

    let all = db.list_all_local_tracks(None, None).expect("list all tracks");
    assert_eq!(all.len(), 4);

    let limited = db
        .list_all_local_tracks(None, Some(2))
        .expect("list limited tracks");
    assert_eq!(limited.len(), 2);

    let by_artist_ci = db
        .list_all_local_tracks(Some("MILES DAVIS"), None)
        .expect("filter artist case-insensitive");
    assert_eq!(by_artist_ci.len(), 3);

    let by_artist_limited = db
        .list_all_local_tracks(Some("mIlEs DaViS"), Some(1))
        .expect("filter artist with limit");
    assert_eq!(by_artist_limited.len(), 1);
    assert_eq!(by_artist_limited[0].id, "ta-1");

    let by_title_ci = db
        .list_all_local_tracks(Some("BLUE IN GREEN"), None)
        .expect("filter title case-insensitive");
    assert_eq!(by_title_ci.len(), 1);
    assert_eq!(by_title_ci[0].id, "ta-3");

    let by_album_ci = db
        .list_all_local_tracks(Some("KIND OF BLUE"), None)
        .expect("filter album case-insensitive");
    assert_eq!(by_album_ci.len(), 3);

    let by_path_ci = db
        .list_all_local_tracks(Some("HANDS TIED.DSF"), None)
        .expect("filter path case-insensitive");
    assert_eq!(by_path_ci.len(), 1);
    assert_eq!(by_path_ci[0].id, "tb-1");

    let empty = db
        .list_all_local_tracks(Some("no-such-track-xyz"), None)
        .expect("filter empty");
    assert!(empty.is_empty());

    drop(db);
}
