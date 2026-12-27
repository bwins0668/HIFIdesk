use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::Utc;
use tempfile::TempDir;

use crate::audio::scanner::{probe_audio_file, LibraryService};
use crate::audio::AudioService;
use crate::dap::fs_backend;
use crate::dap::tags::{
    extract_audio_cover, probe_audio_header_prefix, read_dsf_id3_tags, write_audio_tags,
    AudioTagPatch,
};
use crate::dap::wpd::{is_wpd_transport_unavailable_error, list_wpd_devices, should_skip_wpd_pnp_id};
use crate::dap::{
    dap_track_meta_cache_key, ensure_dap_cache_budget_with_limit,
    estimate_unprobed_track_bitrate_and_duration, infer_filename_metadata, infer_folder_metadata,
    is_appledouble_or_hidden_junk, is_dap_audio_filename, is_dap_cover_image_filename,
    is_fiio_device_match, is_portable_dap_match, is_skipped_android_dir,
    parse_spec_hint_for_track, parse_spec_hint_from_text, select_target_storage, DapService,
};
use crate::db::Database;
use crate::error::AppError;
use crate::models::{
    AppSettings, CachedDapTrackMeta, DapAlbum, DapDeleteRequest, DapDeviceInfo,
    DapLibrarySnapshot, DapStorageInfo, DapStorageKind, DapSyncRequest, DapTrack, DapTransport,
    DapUpdateAlbumRequest, DapUpdateTrackRequest, DownloadTask, TaskStage,
};
use crate::pipeline::extractor;

/// Create a standards-compliant 24-bit / 96kHz stereo PCM WAV file for tag & scan tests.
fn write_test_wav(path: &Path, sample_rate: u32, duration_frames: u32) {
    let channels: u16 = 2;
    let bits_per_sample: u16 = 24;
    let bytes_per_sample = (bits_per_sample / 8) as u32;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * (channels as u32) * bytes_per_sample;
    let data_size = duration_frames * (channels as u32) * bytes_per_sample;
    let riff_size = 36 + data_size;

    let mut f = File::create(path).expect("create test wav");
    f.write_all(b"RIFF").unwrap();
    f.write_all(&riff_size.to_le_bytes()).unwrap();
    f.write_all(b"WAVE").unwrap();
    f.write_all(b"fmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&channels.to_le_bytes()).unwrap();
    f.write_all(&sample_rate.to_le_bytes()).unwrap();
    f.write_all(&byte_rate.to_le_bytes()).unwrap();
    f.write_all(&block_align.to_le_bytes()).unwrap();
    f.write_all(&bits_per_sample.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data_size.to_le_bytes()).unwrap();
    f.write_all(&vec![0u8; data_size as usize]).unwrap();
}

/// Create a minimal valid FLAC file (magic `fLaC` + 34-byte STREAMINFO metadata block)
/// that `lofty 0.22` parses and writes VorbisComments to cleanly.
fn write_test_flac(path: &Path, sample_rate: u32, bits_per_sample: u8, total_samples: u64) {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(b"fLaC");
    // Block header: bit 7 = last metadata block (1), bits 0..6 = STREAMINFO (0), length = 34
    buf.push(0x80);
    buf.extend_from_slice(&[0x00, 0x00, 34]);

    // STREAMINFO (34 bytes):
    // min_block_size (16b) = 4096, max_block_size (16b) = 4096
    buf.extend_from_slice(&4096u16.to_be_bytes());
    buf.extend_from_slice(&4096u16.to_be_bytes());
    // min_frame_size (24b) = 0, max_frame_size (24b) = 0
    buf.extend_from_slice(&[0u8; 6]);
    // Packed 64 bits:
    //   20 bits sample_rate
    //    3 bits (channels - 1) = 1 (stereo)
    //    5 bits (bits_per_sample - 1)
    //   36 bits total_samples
    let packed: u64 = ((sample_rate as u64 & 0xF_FFFF) << 44)
        | (1u64 << 41)
        | (((bits_per_sample.saturating_sub(1) as u64) & 0x1F) << 36)
        | (total_samples & 0xF_FFFF_FFFF);
    buf.extend_from_slice(&packed.to_be_bytes());
    // 16-byte MD5 signature (all zeros = unset)
    buf.extend_from_slice(&[0u8; 16]);

    fs::write(path, &buf).expect("write test flac");
}

/// Create a valid Sony `.dsf` file with recognizable audio payload bytes for non-destructive tag tests.
fn write_test_dsf(path: &Path, sample_rate: u32, payload: &[u8]) {
    let data_chunk_size: u64 = 12 + payload.len() as u64;
    let total_file_size: u64 = 28 + 52 + data_chunk_size;
    let sample_count: u64 = (sample_rate as u64) * 180; // 3 minutes

    let mut buf = Vec::with_capacity(total_file_size as usize);
    // DSD chunk (28 bytes)
    buf.extend_from_slice(b"DSD ");
    buf.extend_from_slice(&28u64.to_le_bytes());
    buf.extend_from_slice(&total_file_size.to_le_bytes());
    buf.extend_from_slice(&0u64.to_le_bytes()); // metadata_pointer = 0 initially

    // fmt chunk (52 bytes)
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&52u64.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&2u32.to_le_bytes());
    buf.extend_from_slice(&2u32.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&sample_count.to_le_bytes());
    buf.extend_from_slice(&4096u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());

    // data chunk
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_chunk_size.to_le_bytes());
    buf.extend_from_slice(payload);

    fs::write(path, &buf).expect("write test dsf");
}

// =============================================================================
// 1. FiiO M21 Device Classification, WPD Filter & Target Storage Preference
// =============================================================================

#[test]
fn fiio_m21_device_classification_and_storage_preference() {
    // Physical FiiO M21 connects on Windows via Android USB\VID_18D1&PID_4EE1 with FriendlyName "FiiO M21"
    assert!(is_fiio_device_match(
        r"wpd::\\?\usb#vid_18d1&pid_4ee1#fiio_serial#{6ac27878-a6fa-4155-ba85-f98f491d4f33}",
        "FiiO M21",
        "M21",
        "FiiO M21",
        "FiiO",
        None
    ));
    assert!(is_fiio_device_match(
        r"\\?\usb#vid_18d1&pid_4ee1#12345",
        "飞傲 M21",
        "Android",
        "MTP USB Device",
        "Google",
        None
    ));
    assert!(is_fiio_device_match(
        r"\\?\usb#vid_2972&pid_0099#abc",
        "Portable Player",
        "Unknown",
        "",
        "",
        None
    ));
    assert!(is_fiio_device_match(
        "wpd::custom-dev",
        "Generic Player",
        "DAP",
        "",
        "Other",
        Some("wpd::custom-dev")
    ));
    // Non-FiiO phone should not auto-match
    assert!(!is_fiio_device_match(
        r"wpd::\\?\usb#vid_04e8&pid_6860#galaxy",
        "Galaxy S25",
        "SM-S9310",
        "MTP Device",
        "Samsung",
        None
    ));

    // WPD shadow mass storage & Apple devices must be skipped
    assert!(should_skip_wpd_pnp_id(r"\\?\wpdbusenum#umb#2&37c186b&0&storage#volume"));
    assert!(should_skip_wpd_pnp_id(r"\\?\usbstor#disk&ven_generic&prod_sd_card"));
    assert!(should_skip_wpd_pnp_id(r"\\?\usb#vid_05ac&pid_12a8#iphone"));
    assert!(!should_skip_wpd_pnp_id(r"\\?\usb#vid_18d1&pid_4ee1#m21"));

    // Skipped non-music Android folders
    assert!(is_skipped_android_dir("Android"));
    assert!(is_skipped_android_dir("DCIM"));
    assert!(is_skipped_android_dir(".thumbnails"));
    assert!(is_skipped_android_dir("LOST.DIR"));
    assert!(is_skipped_android_dir("System Volume Information"));
    assert!(!is_skipped_android_dir("Music"));
    assert!(!is_skipped_android_dir("DSD"));
    assert!(!is_skipped_android_dir("HiRes"));

    // Target storage preference: largest writable SdCard wins over Internal
    let device = DapDeviceInfo {
        device_id: "wpd::fiio-m21".to_string(),
        name: "FiiO M21".to_string(),
        model: "FiiO M21".to_string(),
        manufacturer: "FiiO".to_string(),
        transport: DapTransport::WpdMtp,
        is_fiio_matched: true,
        connected: true,
        root_path_hint: None,
        storages: vec![
            DapStorageInfo {
                storage_id: "s10001".to_string(),
                name: "Internal shared storage".to_string(),
                kind: DapStorageKind::Internal,
                file_system: "Generic Hierarchical".to_string(),
                total_bytes: 64_000_000_000,
                free_bytes: 40_000_000_000,
                used_bytes: 24_000_000_000,
                read_only: false,
            },
            DapStorageInfo {
                storage_id: "s20001".to_string(),
                name: "MicroSD Card".to_string(),
                kind: DapStorageKind::SdCard,
                file_system: "exFAT".to_string(),
                total_bytes: 512_000_000_000,
                free_bytes: 320_000_000_000,
                used_bytes: 192_000_000_000,
                read_only: false,
            },
        ],
    };

    let auto_selected = select_target_storage(&device, None, None).unwrap();
    assert_eq!(auto_selected.storage_id, "s20001");
    assert_eq!(auto_selected.kind, DapStorageKind::SdCard);

    let explicit_internal = select_target_storage(&device, Some("s10001"), None).unwrap();
    assert_eq!(explicit_internal.storage_id, "s10001");
}

// =============================================================================
// 2. Folder & Filename Metadata Inference
// =============================================================================

#[test]
fn folder_and_filename_metadata_inference() {
    let (artist, album, hint) = infer_folder_metadata("Miles Davis - Kind of Blue [FLAC 24bit/192kHz]");
    assert_eq!(artist.as_deref(), Some("Miles Davis"));
    assert_eq!(album, "Kind of Blue");
    assert_eq!(hint.as_deref(), Some("FLAC 24bit/192kHz"));

    let (artist2, album2, hint2) = infer_folder_metadata("陈奕迅 - H3M [DSD64]");
    assert_eq!(artist2.as_deref(), Some("陈奕迅"));
    assert_eq!(album2, "H3M");
    assert_eq!(hint2.as_deref(), Some("DSD64"));

    let (artist3, album3, hint3) = infer_folder_metadata("Greatest Hits");
    assert_eq!(artist3, None);
    assert_eq!(album3, "Greatest Hits");
    assert_eq!(hint3, None);

    let (t1, title1, fmt1) = infer_filename_metadata("01 - So What.flac");
    assert_eq!(t1, Some(1));
    assert_eq!(title1, "So What");
    assert_eq!(fmt1, "FLAC");

    let (t2, title2, fmt2) = infer_filename_metadata("02. 富士山下.dsf");
    assert_eq!(t2, Some(2));
    assert_eq!(title2, "富士山下");
    assert_eq!(fmt2, "DSF");

    let (t3, title3, fmt3) = infer_filename_metadata("1-03 Autumn Leaves.wav");
    assert_eq!(t3, Some(3));
    assert_eq!(title3, "Autumn Leaves");
    assert_eq!(fmt3, "WAV");
}

// =============================================================================
// 3. FLAC / WAV / Sony DSF Tag Read + Write & DFF Graceful No-Op
// =============================================================================

#[test]
fn audio_tag_read_write_for_flac_wav_dsf_and_dff() {
    let tmp = TempDir::new().unwrap();

    // 1) FLAC VorbisComments write & read
    let flac_path = tmp.path().join("01 - Blue in Green.flac");
    write_test_flac(&flac_path, 192_000, 24, 192_000 * 60);
    let flac_written = write_audio_tags(
        &flac_path,
        &AudioTagPatch {
            title: Some("Blue in Green".to_string()),
            artist: Some("Miles Davis".to_string()),
            album: Some("Kind of Blue".to_string()),
            track_no: Some(3),
            disc_no: Some(1),
        },
    )
    .unwrap();
    assert!(flac_written);

    let flac_meta = probe_audio_file(&flac_path, false);
    assert_eq!(flac_meta.title.as_deref(), Some("Blue in Green"));
    assert_eq!(flac_meta.artist.as_deref(), Some("Miles Davis"));
    assert_eq!(flac_meta.album.as_deref(), Some("Kind of Blue"));
    assert_eq!(flac_meta.track_no, Some(3));
    assert_eq!(flac_meta.disc_no, Some(1));
    assert_eq!(flac_meta.sample_rate, 192_000);
    assert_eq!(flac_meta.bit_depth, 24);

    // 2) WAV ID3v2 tag write & read
    let wav_path = tmp.path().join("02 - Flamenco Sketches.wav");
    write_test_wav(&wav_path, 96_000, 9_600);
    let wav_written = write_audio_tags(
        &wav_path,
        &AudioTagPatch {
            title: Some("Flamenco Sketches".to_string()),
            artist: Some("Miles Davis".to_string()),
            album: Some("Kind of Blue".to_string()),
            track_no: Some(5),
            disc_no: Some(1),
        },
    )
    .unwrap();
    assert!(wav_written);

    let wav_meta = probe_audio_file(&wav_path, false);
    assert_eq!(wav_meta.title.as_deref(), Some("Flamenco Sketches"));
    assert_eq!(wav_meta.artist.as_deref(), Some("Miles Davis"));
    assert_eq!(wav_meta.album.as_deref(), Some("Kind of Blue"));
    assert_eq!(wav_meta.track_no, Some(5));
    assert_eq!(wav_meta.sample_rate, 96_000);
    assert_eq!(wav_meta.bit_depth, 24);

    // 3) Sony .dsf ID3v2 trailer write, binary audio preservation, and scanner integration
    let dsf_path = tmp.path().join("01 - Hotel California.dsf");
    let dsd_audio_pattern: Vec<u8> = (0..1024).map(|i| ((i * 37) & 0xFF) as u8).collect();
    write_test_dsf(&dsf_path, 2_822_400, &dsd_audio_pattern);
    let audio_end_expected = (28 + 52 + 12 + dsd_audio_pattern.len()) as u64;

    let dsf_written = write_audio_tags(
        &dsf_path,
        &AudioTagPatch {
            title: Some("Hotel California (DSD64)".to_string()),
            artist: Some("Eagles".to_string()),
            album: Some("Hotel California SACD".to_string()),
            track_no: Some(1),
            disc_no: Some(1),
        },
    )
    .unwrap();
    assert!(dsf_written);

    // Verify DSD header pointers and untouched audio payload
    let raw_dsf = fs::read(&dsf_path).unwrap();
    let total_sz_hdr = u64::from_le_bytes(raw_dsf[12..20].try_into().unwrap());
    let meta_ptr_hdr = u64::from_le_bytes(raw_dsf[20..28].try_into().unwrap());
    assert_eq!(total_sz_hdr, raw_dsf.len() as u64);
    assert_eq!(meta_ptr_hdr, audio_end_expected);
    assert_eq!(&raw_dsf[92..92 + dsd_audio_pattern.len()], dsd_audio_pattern.as_slice());
    assert_eq!(&raw_dsf[meta_ptr_hdr as usize..meta_ptr_hdr as usize + 3], b"ID3");

    // Verify both read_dsf_id3_tags AND scanner::probe_audio_file extract the ID3v2 tags
    let direct_id3 = read_dsf_id3_tags(&dsf_path, false).unwrap();
    assert_eq!(direct_id3.title.as_deref(), Some("Hotel California (DSD64)"));
    assert_eq!(direct_id3.artist.as_deref(), Some("Eagles"));
    assert_eq!(direct_id3.album.as_deref(), Some("Hotel California SACD"));
    assert_eq!(direct_id3.track_no, Some(1));

    let dsf_meta = probe_audio_file(&dsf_path, false);
    assert_eq!(dsf_meta.format, "DSD64");
    assert_eq!(dsf_meta.sample_rate, 2_822_400);
    assert_eq!(dsf_meta.title.as_deref(), Some("Hotel California (DSD64)"));
    assert_eq!(dsf_meta.artist.as_deref(), Some("Eagles"));
    assert_eq!(dsf_meta.album.as_deref(), Some("Hotel California SACD"));

    // Second partial DSF tag edit preserves unmodified fields (artist/album) & DSD bytes
    write_audio_tags(
        &dsf_path,
        &AudioTagPatch {
            title: Some("Hotel California (Live Remaster)".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let dsf_meta2 = probe_audio_file(&dsf_path, false);
    assert_eq!(
        dsf_meta2.title.as_deref(),
        Some("Hotel California (Live Remaster)")
    );
    assert_eq!(dsf_meta2.artist.as_deref(), Some("Eagles"));
    assert_eq!(dsf_meta2.album.as_deref(), Some("Hotel California SACD"));

    // 4) Philips .dff returns Ok(false) gracefully
    let dff_path = tmp.path().join("01 - Sample.dff");
    fs::write(&dff_path, b"FRM8\x00\x00\x00\x00\x00\x00\x00\x04DSD ").unwrap();
    let dff_res = write_audio_tags(
        &dff_path,
        &AudioTagPatch {
            title: Some("Ignored".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!dff_res);
}

// =============================================================================
// 4. End-to-End Simulated FiiO M21 TF-Card Lifecycle
//    bind -> scan -> browse/mkdir -> sync (with .cue + cover + idempotent skip)
//    -> update_track -> update_album -> delete (with root protection) -> import_to_local
// =============================================================================

#[test]
fn simulated_fiio_m21_tf_card_full_e2e_workflow() {
    let tmp = TempDir::new().unwrap();
    let local_lib_root = tmp.path().join("LocalLibrary");
    let tf_card_root = tmp.path().join("FiiO_M21_TF");
    let cache_dir = tmp.path().join("DapCache");
    let covers_dir = tmp.path().join("Covers");
    fs::create_dir_all(&local_lib_root).unwrap();
    fs::create_dir_all(&tf_card_root).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();

    // Seed an Android system dir on the simulated TF card that MUST be ignored during scanning
    let android_dir = tf_card_root.join("Android").join("data");
    fs::create_dir_all(&android_dir).unwrap();
    write_test_flac(&android_dir.join("ignored.flac"), 44_100, 16, 44_100);

    // Seed a local Hi-Res album with FLAC + WAV + companion .cue, .lrc, and cover.jpg
    let src_album_dir = local_lib_root.join("Miles Davis - Kind of Blue [FLAC 24-192]");
    fs::create_dir_all(&src_album_dir).unwrap();
    let t1_path = src_album_dir.join("01 - So What.flac");
    let t2_path = src_album_dir.join("02 - Freddie Freeloader.wav");
    write_test_flac(&t1_path, 192_000, 24, 192_000 * 120);
    write_test_wav(&t2_path, 96_000, 48_000);
    write_audio_tags(
        &t1_path,
        &AudioTagPatch {
            title: Some("So What".to_string()),
            artist: Some("Miles Davis".to_string()),
            album: Some("Kind of Blue".to_string()),
            track_no: Some(1),
            disc_no: Some(1),
        },
    )
    .unwrap();
    fs::write(src_album_dir.join("01 - So What.lrc"), "[00:00.00]So What").unwrap();
    fs::write(src_album_dir.join("album.cue"), "REM GENRE Jazz\nTITLE \"Kind of Blue\"\n").unwrap();
    fs::write(src_album_dir.join("cover.jpg"), b"\xFF\xD8\xFF\xE0mock_cover_jpg").unwrap();

    // Initialize isolated DB, LibraryService, AudioService, and DapService
    let db = Database::new_in_memory().unwrap();
    let mut settings = db.get_settings().unwrap();
    settings.default_download_dir = local_lib_root.to_string_lossy().into_owned();
    db.save_settings(&settings).unwrap();

    let library = LibraryService::with_covers_dir(db.clone(), covers_dir);
    let scanned_local = library.scan_album_folder(&src_album_dir).unwrap();
    assert_eq!(scanned_local.len(), 1);
    let local_album_id = scanned_local[0].id.clone();

    let audio = Arc::new(AudioService::new(db.clone()));
    let dap = DapService::with_cache_dir(db.clone(), library.clone(), audio, cache_dir);

    // Step 1: Bind simulated FiiO M21 TF card folder & scan
    let snap0 = dap
        .bind_custom_folder(&tf_card_root.to_string_lossy())
        .unwrap();
    let dev = snap0.device.as_ref().expect("bound TF card device should be active");
    assert_eq!(dev.transport, DapTransport::Filesystem);
    assert!(dev.is_fiio_matched);
    assert_eq!(snap0.total_tracks, 0, "Android/data audio must be skipped");
    let dev_id = dev.device_id.clone();
    let storage_id = dev.storages[0].storage_id.clone();

    // Step 2: Browse & create folder on the DAP
    let created_dir = dap
        .create_folder(&dev_id, &storage_id, None, "Music")
        .unwrap();
    assert!(created_dir.is_dir);
    assert_eq!(created_dir.name, "Music");

    let root_entries = dap.browse_folder(&dev_id, &storage_id, None).unwrap();
    assert!(root_entries.iter().any(|e| e.is_dir && e.name == "Music"));

    // Step 3: Sync local album to simulated FiiO M21 (includes .cue + .lrc + cover.jpg)
    let sync_res = dap
        .sync_to_player(DapSyncRequest {
            device_id: Some(dev_id.clone()),
            storage_id: Some(storage_id.clone()),
            target_root_dir: Some("Music".to_string()),
            local_album_id: Some(local_album_id.clone()),
            local_track_ids: None,
            download_task_id: None,
            local_paths: None,
            dest_subfolder_name: None,
            overwrite_existing: false,
        })
        .unwrap();
    assert_eq!(sync_res.files_copied, 5, "2 audio + .lrc + .cue + cover.jpg");
    assert_eq!(sync_res.files_skipped, 0);
    assert!(sync_res.bytes_transferred > 0);
    assert_eq!(sync_res.snapshot.total_albums, 1);
    assert_eq!(sync_res.snapshot.total_tracks, 2);

    let synced_album_dir = tf_card_root
        .join("Music")
        .join("Miles Davis - Kind of Blue [FLAC 24-192]");
    assert!(synced_album_dir.join("01 - So What.flac").is_file());
    assert!(synced_album_dir.join("02 - Freddie Freeloader.wav").is_file());
    assert!(synced_album_dir.join("01 - So What.lrc").is_file());
    assert!(synced_album_dir.join("album.cue").is_file());
    assert!(synced_album_dir.join("cover.jpg").is_file());

    // Step 4: Repeat sync with overwrite_existing = false -> 100% idempotent skip
    let sync_res2 = dap
        .sync_to_player(DapSyncRequest {
            device_id: Some(dev_id.clone()),
            storage_id: Some(storage_id.clone()),
            target_root_dir: Some("Music".to_string()),
            local_album_id: Some(local_album_id),
            local_track_ids: None,
            download_task_id: None,
            local_paths: None,
            dest_subfolder_name: None,
            overwrite_existing: false,
        })
        .unwrap();
    assert_eq!(sync_res2.files_copied, 0);
    assert_eq!(sync_res2.files_skipped, 5);
    assert_eq!(sync_res2.bytes_transferred, 0);

    // Step 5: Sync via download_task_id marks tasks.dap_synced = true
    let now = Utc::now().timestamp();
    let dl_task = DownloadTask {
        id: "task_dap_sync_test".to_string(),
        album_id: "alb_sync".to_string(),
        album_title: "Kind of Blue".to_string(),
        artist: "Miles Davis".to_string(),
        cover_url: String::new(),
        format_badge: "FLAC 24-192".to_string(),
        share_url: "https://pan.baidu.com/s/1mock".to_string(),
        share_pwd: None,
        unzip_password: None,
        target_dir: local_lib_root.to_string_lossy().into_owned(),
        output_dir: Some(src_album_dir.to_string_lossy().into_owned()),
        stage: TaskStage::Completed,
        progress: 100.0,
        speed_bytes_per_sec: 0,
        downloaded_bytes: 100,
        total_bytes: 100,
        eta_seconds: Some(0),
        message: "Done".to_string(),
        error_detail: None,
        cloud_temp_path: None,
        local_archive_paths: Vec::new(),
        selected_fs_ids: None,
        selected_track_names: None,
        sync_to_dap: true,
        dap_synced: false,
        created_at: now,
        updated_at: now,
    };
    db.upsert_task(&dl_task).unwrap();
    let task_sync = dap.auto_sync_completed_download(&dl_task, &src_album_dir).unwrap();
    assert!(task_sync);
    assert!(db.get_task("task_dap_sync_test").unwrap().unwrap().dap_synced);

    // Step 6: Update a single track's tags AND rename its file on the DAP
    let track1 = sync_res.snapshot.tracks
        .iter()
        .find(|t| t.file_name == "01 - So What.flac")
        .expect("track 1 present on DAP")
        .clone();
    let mod_track = dap
        .update_track(DapUpdateTrackRequest {
            device_id: dev_id.clone(),
            track_id: track1.id.clone(),
            object_id: track1.object_id.clone(),
            new_file_name: Some("01 - So What (Remastered)".to_string()),
            title: Some("So What (Remastered)".to_string()),
            artist: Some("Miles Davis Quintet".to_string()),
            album: Some("Kind of Blue (Deluxe)".to_string()),
            track_no: Some(1),
            disc_no: Some(1),
        })
        .unwrap();
    assert!(mod_track.tags_written);
    assert!(mod_track.renamed);
    assert_eq!(mod_track.updated_count, 1);
    let updated_t1 = mod_track
        .snapshot
        .tracks
        .iter()
        .find(|t| t.file_name == "01 - So What (Remastered).flac")
        .expect("extension preserved automatically and renamed track rescanned");
    assert_eq!(updated_t1.title, "So What (Remastered)");
    assert_eq!(updated_t1.artist, "Miles Davis Quintet");

    // Step 7: Batch-update album embedded tags AND rename album folder
    let dap_album = mod_track.snapshot.albums[0].clone();
    let mod_album = dap
        .update_album(DapUpdateAlbumRequest {
            device_id: dev_id.clone(),
            album_id: dap_album.id.clone(),
            folder_object_id: dap_album.folder_object_id.clone(),
            new_folder_name: Some("Miles Davis - Kind of Blue (SACD)".to_string()),
            album_title: Some("Kind of Blue (SACD)".to_string()),
            artist: Some("Miles Davis".to_string()),
            update_embedded_tags: true,
        })
        .unwrap();
    assert!(mod_album.tags_written);
    assert!(mod_album.renamed);
    assert_eq!(mod_album.updated_count, 2);
    assert_eq!(mod_album.snapshot.albums.len(), 1);
    assert_eq!(
        mod_album.snapshot.albums[0].folder_name,
        "Miles Davis - Kind of Blue (SACD)"
    );
    assert_eq!(mod_album.snapshot.albums[0].title, "Kind of Blue (SACD)");
    assert!(mod_album
        .snapshot
        .tracks
        .iter()
        .all(|t| t.album_title == "Kind of Blue (SACD)" && t.artist == "Miles Davis"));

    // Step 8: Root protection guard MUST reject deleting storage root or DEVICE
    let root_del_err = dap
        .delete_items(DapDeleteRequest {
            device_id: dev_id.clone(),
            object_ids: vec![storage_id.clone()],
        })
        .expect_err("deleting storage root MUST be rejected");
    assert!(matches!(root_del_err, AppError::SecurityViolation(_)));

    let device_del_err = dap
        .delete_items(DapDeleteRequest {
            device_id: dev_id.clone(),
            object_ids: vec!["DEVICE".to_string()],
        })
        .expect_err("deleting DEVICE MUST be rejected");
    assert!(matches!(device_del_err, AppError::SecurityViolation(_)));

    // Delete one track cleanly
    let wav_track = mod_album
        .snapshot
        .tracks
        .iter()
        .find(|t| t.file_name.ends_with(".wav"))
        .unwrap()
        .clone();
    let del_res = dap
        .delete_items(DapDeleteRequest {
            device_id: dev_id.clone(),
            object_ids: vec![wav_track.object_id.clone()],
        })
        .unwrap();
    assert_eq!(del_res.deleted_count, 1);
    assert!(del_res.freed_bytes > 0);
    assert_eq!(del_res.snapshot.total_tracks, 1);

    // Step 9: Import remaining DAP album into HiResDesk local library
    let remaining_album_oid = del_res.snapshot.albums[0].folder_object_id.clone();
    let import_res = dap
        .import_to_local(&dev_id, vec![remaining_album_oid])
        .unwrap();
    assert!(import_res.files_imported >= 1);
    assert!(import_res.bytes_copied > 0);
    assert_eq!(import_res.library_summary.albums_count, 1);
    assert_eq!(import_res.library_summary.tracks_count, 1);
    assert!(Path::new(&import_res.dest_dir).is_dir());

    // Step 10: Unbind custom folder cleans up settings
    let after_unbind = dap
        .unbind_custom_folder(&tf_card_root.to_string_lossy())
        .unwrap();
    let saved_settings = db.get_settings().unwrap();
    assert!(saved_settings.dap_custom_roots.is_empty());
    let custom_id = fs_backend::custom_folder_device_id(&tf_card_root);
    assert!(after_unbind
        .available_devices
        .iter()
        .all(|d| d.device_id != custom_id));
}

// =============================================================================
// 5. Backward Compatibility & Legacy Settings / SQLite Migration
// =============================================================================

#[test]
fn settings_backward_compatibility_and_tasks_dap_migration() {
    let legacy_json = r#"{
        "defaultDownloadDir": "C:\\Music\\HiResDesk",
        "folderTemplate": "{artist} - {album} [{format}]",
        "maxConcurrentDownloads": 2,
        "autoDeleteArchives": true,
        "autoCleanCloudTemp": true,
        "syncIntervalMinutes": 30,
        "wasapiExclusive": false,
        "audioDeviceId": "auto",
        "extraLibraryDirs": [],
        "baiduAppDirName": "HiResDesk"
    }"#;
    let parsed: AppSettings = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(parsed.preferred_dap_device_id, None);
    assert_eq!(parsed.dap_target_storage_id, None);
    assert_eq!(parsed.dap_target_root_dir, "Music");
    assert!(parsed.dap_custom_roots.is_empty());
    assert!(!parsed.auto_sync_downloads_to_dap);

    // Legacy tasks table without sync_to_dap / dap_synced columns migrates cleanly
    let tmp = TempDir::new().unwrap();
    let legacy_db = tmp.path().join("legacy_dap.db");
    {
        let conn = rusqlite::Connection::open(&legacy_db).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE tasks (
                id TEXT PRIMARY KEY,
                album_id TEXT NOT NULL,
                album_title TEXT NOT NULL,
                artist TEXT NOT NULL,
                cover_url TEXT NOT NULL,
                format_badge TEXT NOT NULL,
                share_url TEXT NOT NULL,
                share_pwd_enc TEXT,
                unzip_password_enc TEXT,
                target_dir TEXT NOT NULL,
                output_dir TEXT,
                stage TEXT NOT NULL,
                progress REAL NOT NULL DEFAULT 0.0,
                speed_bytes_per_sec INTEGER NOT NULL DEFAULT 0,
                downloaded_bytes INTEGER NOT NULL DEFAULT 0,
                total_bytes INTEGER NOT NULL DEFAULT 0,
                eta_seconds INTEGER,
                message TEXT NOT NULL DEFAULT '',
                error_detail TEXT,
                cloud_temp_path TEXT,
                local_archive_paths_json TEXT NOT NULL DEFAULT '[]',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            "#,
        )
        .unwrap();
    }
    let db = Database::open(&legacy_db).unwrap();
    let now = Utc::now().timestamp();
    let task = DownloadTask {
        id: "t_mig".to_string(),
        album_id: "a1".to_string(),
        album_title: "Migrated".to_string(),
        artist: "Artist".to_string(),
        cover_url: String::new(),
        format_badge: "FLAC".to_string(),
        share_url: "https://pan.baidu.com/s/1mig".to_string(),
        share_pwd: None,
        unzip_password: None,
        target_dir: r"C:\Music".to_string(),
        output_dir: None,
        stage: TaskStage::Queued,
        progress: 0.0,
        speed_bytes_per_sec: 0,
        downloaded_bytes: 0,
        total_bytes: 0,
        eta_seconds: None,
        message: String::new(),
        error_detail: None,
        cloud_temp_path: None,
        local_archive_paths: Vec::new(),
        selected_fs_ids: None,
        selected_track_names: None,
        sync_to_dap: true,
        dap_synced: false,
        created_at: now,
        updated_at: now,
    };
    db.upsert_task(&task).unwrap();
    assert!(db.get_task("t_mig").unwrap().unwrap().sync_to_dap);
    db.mark_task_dap_synced("t_mig", true).unwrap();
    assert!(db.get_task("t_mig").unwrap().unwrap().dap_synced);
}

// =============================================================================
// 6. Live Windows WPD COM Enumeration Smoke Test
// =============================================================================

#[test]
fn live_wpd_com_enumeration_smoke_test() {
    let devices = list_wpd_devices(None).expect("WPD COM enumeration must succeed cleanly");
    for dev in &devices {
        assert_eq!(dev.transport, DapTransport::WpdMtp);
        assert!(dev.device_id.starts_with("wpd::"));
        assert!(!dev.name.is_empty());
    }
}

#[test]
fn usb_diagnostic_and_khaje_matching_works() {
    use crate::dap::usb_diag::{classify_present_usb_ids, list_present_usb_ids};

    assert!(is_fiio_device_match(
        r"wpd::\\?\usb#vid_18d1&pid_4ee1#?",
        "MTP USB Device",
        "KHAJE-IDP_CID:043A_SN:72BF703B",
        "",
        "QUALCOMM",
        None
    ));

    let aoa_diag = classify_present_usb_ids(
        &[r"USB\VID_18D1&PID_2D00\?".to_string()],
        true,
    )
    .expect("must classify spacedesk AOA hijack");
    assert_eq!(aoa_diag.kind, "spacedeskHijacked");
    assert!(aoa_diag.auto_healed_spacedesk);

    let dac_diag = classify_present_usb_ids(
        &[r"USB\VID_2972&PID_0045\3FA90F5".to_string()],
        false,
    )
    .expect("must classify FiiO USB DAC mode");
    assert_eq!(dac_diag.kind, "usbDacMode");

    assert!(classify_present_usb_ids(&[r"USB\VID_5986&PID_11CC\0001".to_string()], false).is_none());

    // Live non-destructive CfgMgr32 smoke test
    let _present = list_present_usb_ids();
}

// =============================================================================
// 7. DAP Album Cover Scanning + set_album_cover_bytes (Filesystem DAP)
// =============================================================================

#[test]
fn dap_album_cover_scanning_and_set_album_cover_bytes() {
    let tmp = TempDir::new().unwrap();
    let tf_root = tmp.path().join("FiiO_TF_Covers");
    let cache_dir = tmp.path().join("dap_cache");
    let covers_dir = tmp.path().join("local_covers");
    fs::create_dir_all(&cache_dir).unwrap();

    // Album A: direct `folder.jpg` + 2 FLAC tracks (embed-capable)
    let alb_a_dir = tf_root.join("Music").join("Miles Davis - Kind of Blue [FLAC]");
    fs::create_dir_all(&alb_a_dir).unwrap();
    let flac1 = alb_a_dir.join("01 - So What.flac");
    let flac2 = alb_a_dir.join("02 - Freddie Freeloader.flac");
    write_test_flac(&flac1, 96_000, 24, 96_000 * 60);
    write_test_flac(&flac2, 96_000, 24, 96_000 * 60);
    fs::write(alb_a_dir.join("folder.jpg"), b"\xFF\xD8\xFF\xE0initial_folder_jpg").unwrap();

    // Album B: cover inside immediate `Artwork/` subfolder + 1 WAV track
    let alb_b_dir = tf_root.join("Music").join("Bill Evans - Waltz for Debby [WAV]");
    let art_sub = alb_b_dir.join("Artwork");
    fs::create_dir_all(&art_sub).unwrap();
    write_test_wav(&alb_b_dir.join("01 - My Foolish Heart.wav"), 96_000, 9_600);
    fs::write(art_sub.join("front.png"), b"\x89PNG\r\n\x1A\nsub_front_png").unwrap();

    let db = Database::new_in_memory().unwrap();
    let library = LibraryService::with_covers_dir(db.clone(), covers_dir);
    let audio = Arc::new(AudioService::new(db.clone()));
    let dap = DapService::with_cache_dir(db, library, audio, cache_dir);

    let snap = dap
        .bind_custom_folder(&tf_root.to_string_lossy())
        .unwrap();
    let dev_id = snap.device.as_ref().unwrap().device_id.clone();
    assert_eq!(snap.albums.len(), 2);

    let alb_a = snap
        .albums
        .iter()
        .find(|a| a.title.contains("Kind of Blue"))
        .expect("Album A scanned");
    assert!(
        alb_a
            .cover_path
            .as_deref()
            .is_some_and(|p| p.ends_with("folder.jpg")),
        "Album A should detect direct folder.jpg, got {:?}",
        alb_a.cover_path
    );
    assert!(alb_a.cover_updated_at > 0);

    let alb_b = snap
        .albums
        .iter()
        .find(|a| a.title.contains("Waltz for Debby"))
        .expect("Album B scanned");
    assert!(
        alb_b
            .cover_path
            .as_deref()
            .is_some_and(|p| p.ends_with("front.png")),
        "Album B should detect Artwork/front.png, got {:?}",
        alb_b.cover_path
    );
    assert!(alb_b.cover_updated_at > 0);

    // Replace Album A cover with PNG and embed into both FLAC tracks
    let mut png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    png_bytes.resize(1536, 0x5A);
    let res_png = dap
        .set_album_cover_bytes(&dev_id, &alb_a.id, &png_bytes, "png", true)
        .unwrap();
    assert_eq!(res_png.album_id, alb_a.id);
    assert!(res_png.written_to_folder);
    assert_eq!(res_png.embedded_tracks_updated, 2);
    assert!(res_png.cover_updated_at > 0);
    assert!(res_png
        .cover_path
        .as_deref()
        .is_some_and(|p| p.ends_with("cover.png")));
    assert_eq!(fs::read(alb_a_dir.join("cover.png")).unwrap(), png_bytes);

    // Embedded cover written cleanly into FLAC files
    let (ext_bytes, ext_fmt) = extract_audio_cover(&flac1).unwrap().expect("flac1 cover");
    assert_eq!(ext_fmt, "png");
    assert_eq!(ext_bytes, png_bytes);

    // In-memory snapshot updated immediately
    let snap_after_png = dap.get_snapshot().unwrap();
    let updated_a = snap_after_png
        .albums
        .iter()
        .find(|a| a.id == alb_a.id)
        .unwrap();
    assert_eq!(updated_a.cover_path, res_png.cover_path);
    assert_eq!(updated_a.cover_updated_at, res_png.cover_updated_at);

    // Replace cover.png with JPEG (must clean up old cover.png and win over folder.jpg on rescan)
    let mut jpg_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0];
    jpg_bytes.resize(1280, 0x3C);
    let res_jpg = dap
        .set_album_cover_bytes(&dev_id, &alb_a.id, &jpg_bytes, "jpeg", false)
        .unwrap();
    assert!(res_jpg.written_to_folder);
    assert_eq!(res_jpg.embedded_tracks_updated, 0);
    assert!(!alb_a_dir.join("cover.png").exists(), "old cover.png must be removed");
    assert_eq!(fs::read(alb_a_dir.join("cover.jpg")).unwrap(), jpg_bytes);

    let rescanned = dap.scan_library(Some(&dev_id)).unwrap();
    let rescanned_a = rescanned.albums.iter().find(|a| a.id == alb_a.id).unwrap();
    assert!(
        rescanned_a
            .cover_path
            .as_deref()
            .is_some_and(|p| p.ends_with("cover.jpg")),
        "cover.jpg must outrank folder.jpg on rescan, got {:?}",
        rescanned_a.cover_path
    );
}

// =============================================================================
// 8. dap_cache LRU Eviction, Cache Stats & Clear Cache
// =============================================================================

#[test]
fn dap_cache_lru_eviction_stats_and_clear_cache() {
    let tmp = TempDir::new().unwrap();
    let cache_dir = tmp.path().join("dap_cache");
    let covers_dir = tmp.path().join("covers");
    fs::create_dir_all(&cache_dir).unwrap();

    let db = Database::new_in_memory().unwrap();
    let library = LibraryService::with_covers_dir(db.clone(), covers_dir);
    let audio = Arc::new(AudioService::new(db.clone()));
    let dap = DapService::with_cache_dir(db, library, audio, cache_dir.clone());

    let now = SystemTime::now();
    let make_cached = |name: &str, size: usize, age_secs: u64| {
        let p = cache_dir.join(name);
        fs::write(&p, vec![0x11u8; size]).unwrap();
        let ts = now - Duration::from_secs(age_secs);
        OpenOptions::new()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(ts)
            .unwrap();
        p
    };

    let f_oldest_playing = make_cached("aaa_01.flac", 1000, 400);
    let f_second_oldest = make_cached("bbb_02.flac", 1000, 300);
    let f_third = make_cached("ccc_03.flac", 1000, 200);
    let f_newest = make_cached("ddd_04.flac", 1000, 100);
    // Transient download temp file must be ignored by cache stats and eviction
    let temp_file = cache_dir.join(".hrd_dl_active.tmp");
    fs::write(&temp_file, vec![0x22u8; 500]).unwrap();

    let stats0 = dap.get_cache_stats().unwrap();
    assert_eq!(stats0.files_count, 4);
    assert_eq!(stats0.total_bytes, 4000);

    // Prune down to 2000 bytes while protecting the oldest (currently playing) file
    let after_lru =
        ensure_dap_cache_budget_with_limit(&cache_dir, 2000, &[f_oldest_playing.as_path()])
            .unwrap();
    assert_eq!(after_lru.files_count, 2);
    assert_eq!(after_lru.total_bytes, 2000);
    assert!(f_oldest_playing.is_file(), "currently playing file must be protected");
    assert!(!f_second_oldest.exists(), "oldest unprotected file must be evicted");
    assert!(!f_third.exists(), "second oldest unprotected file must be evicted");
    assert!(f_newest.is_file(), "most recently used file must remain");
    assert!(temp_file.is_file(), "transient temp file must stay untouched");

    // clear_cache removes all remaining cached audio files
    let after_clear = dap.clear_cache().unwrap();
    assert_eq!(after_clear.files_count, 0);
    assert_eq!(after_clear.total_bytes, 0);
    assert!(!f_oldest_playing.exists());
    assert!(!f_newest.exists());
    assert!(temp_file.is_file());
}

// =============================================================================
// 9. Full-Album & Custom Queue Playback on Simulated FiiO M21
// =============================================================================

#[test]
fn dap_play_album_play_track_and_play_queue_build_full_album_queue_with_cover() {
    let tmp = TempDir::new().unwrap();
    let tf_root = tmp.path().join("FiiO_TF_Play");
    let cache_dir = tmp.path().join("dap_cache");
    let covers_dir = tmp.path().join("covers");
    let album_dir = tf_root.join("Music").join("Keith Jarrett - Standards [WAV]");
    fs::create_dir_all(&album_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();

    // Write 3 short valid 24/96 WAV files + album cover
    write_test_wav(&album_dir.join("01 - Meaning of the Blues.wav"), 96_000, 96_000);
    write_test_wav(&album_dir.join("02 - All the Things You Are.wav"), 96_000, 96_000);
    write_test_wav(&album_dir.join("03 - It Never Entered My Mind.wav"), 96_000, 96_000);
    let cover_file = album_dir.join("cover.jpg");
    fs::write(&cover_file, b"\xFF\xD8\xFF\xE0mock_cover").unwrap();

    let db = Database::new_in_memory().unwrap();
    let library = LibraryService::with_covers_dir(db.clone(), covers_dir);
    let audio = Arc::new(AudioService::new(db.clone()));
    let dap = DapService::with_cache_dir(db, library, Arc::clone(&audio), cache_dir);

    let snap = dap
        .bind_custom_folder(&tf_root.to_string_lossy())
        .unwrap();
    let dev_id = snap.device.as_ref().unwrap().device_id.clone();
    assert_eq!(snap.albums.len(), 1);
    assert_eq!(snap.tracks.len(), 3);
    let album = &snap.albums[0];
    assert!(album.cover_path.is_some());

    if !audio.is_engine_available() {
        return;
    }

    // 1) play_track builds full sorted sibling album queue (3 tracks) and populates cover_path
    let st_track = dap.play_track(&dev_id, &snap.tracks[1].id).unwrap();
    assert_eq!(st_track.queue.len(), 3);
    assert_eq!(st_track.queue_index, 1);
    assert_eq!(
        st_track.current_track.as_ref().map(|t| t.id.as_str()),
        Some(format!("dap::{}", snap.tracks[1].id).as_str())
    );
    assert!(st_track
        .queue
        .iter()
        .all(|t| t.cover_path == album.cover_path));

    // Clicking another track in the queue drawer routes cleanly via play_track_by_id
    let jumped = audio.play_track_by_id(&st_track.queue[2].id).unwrap();
    assert_eq!(jumped.queue_index, 2);
    assert_eq!(
        jumped.current_track.as_ref().map(|t| t.id.as_str()),
        Some(format!("dap::{}", snap.tracks[2].id).as_str())
    );

    // 2) play_album loads entire album queue starting at requested track
    let st_alb = dap
        .play_album(&dev_id, &album.id, Some(&snap.tracks[0].id))
        .unwrap();
    assert_eq!(st_alb.queue.len(), 3);
    assert_eq!(st_alb.queue_index, 0);
    assert_eq!(
        st_alb
            .current_track
            .as_ref()
            .and_then(|t| t.cover_path.as_deref()),
        album.cover_path.as_deref()
    );

    // 3) play_queue_tracks constructs custom ordered queue
    let st_custom = dap
        .play_queue_tracks(
            &dev_id,
            vec![snap.tracks[2].id.clone(), snap.tracks[0].id.clone()],
            &snap.tracks[0].id,
        )
        .unwrap();
    assert_eq!(st_custom.queue.len(), 2);
    assert_eq!(st_custom.queue_index, 1);
    assert_eq!(st_custom.queue[0].id, format!("dap::{}", snap.tracks[2].id));
    assert_eq!(st_custom.queue[1].id, format!("dap::{}", snap.tracks[0].id));

    let _ = audio.stop();
}

// =============================================================================
// 10. AppleDouble / Hidden Junk Filter + 1-Click Storage Cleaner + Extractor
// =============================================================================

#[test]
fn appledouble_hidden_junk_filter_and_clean_junk_files_workflow() {
    // Filename classification
    for junk in [
        "._01. Track.flac",
        "._cover.jpg",
        "._anything",
        ".DS_Store",
        ".ds_store",
        "Thumbs.db",
        "thumbs.db",
        "desktop.ini",
        "__MACOSX",
        ".Spotlight-V100",
        ".Trashes",
        ".fseventsd",
        ".TemporaryItems",
    ] {
        assert!(
            is_appledouble_or_hidden_junk(junk),
            "expected '{junk}' to be classified as hidden junk"
        );
    }

    assert!(!is_appledouble_or_hidden_junk("01. Track.flac"));
    assert!(!is_appledouble_or_hidden_junk("cover.jpg"));
    assert!(!is_appledouble_or_hidden_junk("Music"));

    assert!(!is_dap_audio_filename("._01. Track.flac"));
    assert!(is_dap_audio_filename("01. Track.flac"));
    assert!(!is_dap_cover_image_filename("._cover.jpg"));
    assert!(is_dap_cover_image_filename("cover.jpg"));

    // Simulated FS DAP containing real FLAC + AppleDouble + .DS_Store + Thumbs.db + __MACOSX
    let tmp = TempDir::new().unwrap();
    let dap_root = tmp.path().join("Player_SD");
    let cache_dir = tmp.path().join("dap_cache");
    let covers_dir = tmp.path().join("covers");
    let album_dir = dap_root
        .join("Music")
        .join("Miles Davis - Kind of Blue [KK 24-96]");
    let macosx_dir = dap_root.join("Music").join("__MACOSX");
    fs::create_dir_all(&album_dir).unwrap();
    fs::create_dir_all(&macosx_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();

    let real_flac = album_dir.join("01 - So What.flac");
    write_test_flac(&real_flac, 96_000, 24, 96_000 * 120);

    let mut appledouble_bytes = vec![0x00, 0x05, 0x16, 0x07];
    appledouble_bytes.resize(4096, 0x00);
    let junk_ad_audio = album_dir.join("._01 - So What.flac");
    let junk_ad_cover = album_dir.join("._cover.jpg");
    let junk_ds = album_dir.join(".DS_Store");
    let junk_thumbs = dap_root.join("Music").join("Thumbs.db");
    let junk_macosx_file = macosx_dir.join("._01 - So What.flac");

    fs::write(&junk_ad_audio, &appledouble_bytes).unwrap();
    fs::write(&junk_ad_cover, &appledouble_bytes).unwrap();
    fs::write(&junk_ds, vec![0x42u8; 6148]).unwrap();
    fs::write(&junk_thumbs, vec![0x55u8; 1024]).unwrap();
    fs::write(&junk_macosx_file, &appledouble_bytes).unwrap();

    let expected_junk_bytes: u64 = 4096 + 4096 + 6148 + 1024 + 4096;

    let db = Database::new_in_memory().unwrap();
    let library = LibraryService::with_covers_dir(db.clone(), covers_dir);
    let audio = Arc::new(AudioService::new(db.clone()));
    let dap = DapService::with_cache_dir(db.clone(), library, audio, cache_dir);

    let snap = dap
        .bind_custom_folder(&dap_root.to_string_lossy())
        .unwrap();
    let dev_id = snap.device.as_ref().unwrap().device_id.clone();

    assert_eq!(snap.total_albums, 1);
    assert_eq!(snap.total_tracks, 1, "._* AppleDouble files must be excluded from tracks");
    assert_eq!(snap.tracks[0].file_name, "01 - So What.flac");
    assert_eq!(snap.hidden_junk_count, 5);
    assert_eq!(snap.hidden_junk_bytes, expected_junk_bytes);

    let clean_res = dap.clean_junk_files(&dev_id).unwrap();
    assert!(clean_res.deleted_count >= 5);
    assert_eq!(clean_res.freed_bytes, expected_junk_bytes);
    assert_eq!(clean_res.snapshot.hidden_junk_count, 0);
    assert_eq!(clean_res.snapshot.hidden_junk_bytes, 0);

    // Real audio must remain untouched while every junk file/folder is removed
    assert!(real_flac.is_file(), "real audio track must never be deleted");
    assert!(!junk_ad_audio.exists());
    assert!(!junk_ad_cover.exists());
    assert!(!junk_ds.exists());
    assert!(!junk_thumbs.exists());
    assert!(!macosx_dir.exists());

    // Extractor post-extract junk cleanup must also strip ._* / .DS_Store / __MACOSX
    let ext_dir = tmp.path().join("Extracted");
    let ext_macosx = ext_dir.join("__MACOSX");
    fs::create_dir_all(&ext_macosx).unwrap();
    let ext_real = ext_dir.join("01 - Blue in Green.flac");
    let ext_ad = ext_dir.join("._01 - Blue in Green.flac");
    let ext_ds = ext_dir.join(".DS_Store");
    write_test_flac(&ext_real, 96_000, 24, 96_000 * 60);
    fs::write(&ext_ad, &appledouble_bytes).unwrap();
    fs::write(&ext_ds, b"dsstore").unwrap();
    fs::write(ext_macosx.join("._nested.flac"), &appledouble_bytes).unwrap();

    assert!(extractor::is_audio_file(&ext_real));
    assert!(!extractor::is_audio_file(&ext_ad));

    let removed = extractor::clean_promotional_junk_files(&ext_dir);
    assert!(removed >= 3);
    assert!(ext_real.is_file());
    assert!(!ext_ad.exists());
    assert!(!ext_ds.exists());
    assert!(!ext_macosx.exists());
}

// =============================================================================
// 11. Universal Multi-Brand Portable DAP Recognition
// =============================================================================

#[test]
fn universal_portable_dap_brand_recognition() {
    let dap_cases = [
        ("wpd::fiio-m21", "FiiO M21", "M21", "", "FiiO"),
        ("wpd::sony-zx", "WALKMAN", "NW-ZX707", "Portable Audio Player", "Sony"),
        ("wpd::sony-wm", "NW-WM1AM2", "NW-WM1AM2", "", "Sony Corporation"),
        ("wpd::sony-a", "NW-A306", "NW-A306", "", "Sony"),
        ("wpd::hiby-r6", "HiBy R6 Pro II", "R6", "", "HiBy"),
        ("wpd::hiby-cn", "海贝 RS8", "RS8", "", "HiBy"),
        ("wpd::shanling", "Shanling M3 Ultra", "M3U", "", "Shanling"),
        ("wpd::shanling-cn", "山灵播放器", "M6", "", "山灵"),
        ("wpd::ibasso", "iBasso DX180", "DX180", "", "iBasso"),
        ("wpd::ibasso-2", "DX260", "DX260", "", "艾巴索"),
        ("wpd::ak-sp", "A&ultima SP3000", "SP3000", "", "Astell&Kern"),
        ("wpd::ak-sr", "SR35", "SR35", "", "iriver"),
        ("wpd::ak-kann", "KANN Ultra", "KANN", "", "Astell&Kern"),
        ("wpd::cayin", "Cayin N7", "N7", "", "凯音"),
        ("wpd::lp", "乐彼 P6 Pro", "P6", "", "Luxury & Precision"),
        ("wpd::lotoo", "Lotoo PAW Gold Touch", "PAW", "", "Lotoo"),
        ("wpd::hidizs", "Hidizs AP80 Pro-X", "AP80", "", "Hidizs"),
        ("wpd::moondrop", "Moondrop MIAD01", "MIAD01", "", "Moondrop"),
        ("wpd::onix", "ONIX XM5", "XM5", "", "ONIX"),
        ("wpd::cowon", "Cowon Plenue L", "Plenue", "", "Cowon"),
    ];
    for (id, name, model, desc, mfr) in dap_cases {
        assert!(
            is_portable_dap_match(id, name, model, desc, mfr, None),
            "expected '{name}' ({mfr}) to match as portable DAP"
        );
        assert!(is_fiio_device_match(id, name, model, desc, mfr, None));
    }

    // Regular phones must NOT falsely match
    assert!(!is_portable_dap_match(
        r"wpd::\\?\usb#vid_04e8&pid_6860#galaxy",
        "Galaxy S25",
        "SM-S9310",
        "MTP Device",
        "Samsung",
        None
    ));
    assert!(!is_portable_dap_match(
        r"wpd::\\?\usb#vid_18d1&pid_4ee1#pixel",
        "Pixel 9 Pro",
        "Pixel 9 Pro",
        "Android MTP",
        "Google",
        None
    ));
}

// =============================================================================
// 12. Folder Shorthand Spec Parser
// =============================================================================

#[test]
fn parse_spec_hint_from_folder_text_cases() {
    assert_eq!(parse_spec_hint_from_text("陈奕迅 - H3M [KK 24-96]"), Some((96_000, 24)));
    assert_eq!(parse_spec_hint_from_text("Miles Davis - Kind of Blue [24-192]"), Some((192_000, 24)));
    assert_eq!(parse_spec_hint_from_text("Album [24_96]"), Some((96_000, 24)));
    assert_eq!(parse_spec_hint_from_text("CD Rip [16-44.1]"), Some((44_100, 16)));
    assert_eq!(parse_spec_hint_from_text("Master 24bit/96kHz"), Some((96_000, 24)));
    assert_eq!(parse_spec_hint_from_text("Master 24bit 192kHz"), Some((192_000, 24)));
    assert_eq!(parse_spec_hint_from_text("Album 16bit-44.1kHz"), Some((44_100, 16)));
    assert_eq!(parse_spec_hint_from_text("Hotel California [DSD64]"), Some((2_822_400, 1)));
    assert_eq!(parse_spec_hint_from_text("SACD DSD128"), Some((5_644_800, 1)));
    assert_eq!(parse_spec_hint_from_text("Master DSD256"), Some((11_289_600, 1)));
    assert_eq!(parse_spec_hint_from_text("Reference DSD512"), Some((22_579_200, 1)));
    assert_eq!(parse_spec_hint_from_text("Live Concert 2024-05-12"), None);
    assert_eq!(parse_spec_hint_from_text("Greatest Hits"), None);
}

// =============================================================================
// 13. Binary Stream Prefix Header Prober (FLAC + Cover, WAV, DSF, DFF, AppleDouble)
// =============================================================================

#[test]
fn probe_audio_header_prefix_flac_wav_dsf_dff_and_appledouble() {
    // 1) AppleDouble magic bytes must be rejected immediately
    let mut appledouble = vec![0x00, 0x05, 0x16, 0x07];
    appledouble.resize(4096, 0x00);
    assert!(probe_audio_header_prefix(&appledouble, 4096, "._01.flac").is_none());

    // 2) Synthetic FLAC with STREAMINFO + VORBIS_COMMENT + embedded JPEG PICTURE block
    let mut flac_buf = Vec::new();
    flac_buf.extend_from_slice(b"fLaC");

    // Block 0: STREAMINFO (not last -> 0x00, len = 34)
    flac_buf.push(0x00);
    flac_buf.extend_from_slice(&[0x00, 0x00, 34]);
    flac_buf.extend_from_slice(&4096u16.to_be_bytes());
    flac_buf.extend_from_slice(&4096u16.to_be_bytes());
    flac_buf.extend_from_slice(&[0u8; 6]);
    let sr: u64 = 96_000;
    let total_samples: u64 = sr * 180; // 180s
    let packed: u64 = ((sr & 0xF_FFFF) << 44)
        | (1u64 << 41) // 2 channels
        | ((23u64 & 0x1F) << 36) // 24-bit
        | (total_samples & 0xF_FFFF_FFFF);
    flac_buf.extend_from_slice(&packed.to_be_bytes());
    flac_buf.extend_from_slice(&[0u8; 16]);

    // Block 4: VORBIS_COMMENT (not last -> 0x04)
    let mut vc = Vec::new();
    let vendor = b"HiResDeskTest";
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    let comments = ["TITLE=So What", "ARTIST=Miles Davis", "ALBUM=Kind of Blue"];
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    flac_buf.push(0x04);
    flac_buf.extend_from_slice(&[
        ((vc.len() >> 16) & 0xFF) as u8,
        ((vc.len() >> 8) & 0xFF) as u8,
        (vc.len() & 0xFF) as u8,
    ]);
    flac_buf.extend_from_slice(&vc);

    // Block 6: PICTURE (last -> 0x86) with synthetic JPEG bytes
    let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    jpg.resize(2048, 0xAB);
    let mut pic = Vec::new();
    pic.extend_from_slice(&3u32.to_be_bytes()); // CoverFront
    let mime = b"image/jpeg";
    pic.extend_from_slice(&(mime.len() as u32).to_be_bytes());
    pic.extend_from_slice(mime);
    pic.extend_from_slice(&0u32.to_be_bytes()); // empty desc
    pic.extend_from_slice(&600u32.to_be_bytes()); // width
    pic.extend_from_slice(&600u32.to_be_bytes()); // height
    pic.extend_from_slice(&24u32.to_be_bytes()); // depth
    pic.extend_from_slice(&0u32.to_be_bytes()); // colors
    pic.extend_from_slice(&(jpg.len() as u32).to_be_bytes());
    pic.extend_from_slice(&jpg);

    let pic_block_start = flac_buf.len();
    flac_buf.push(0x86);
    flac_buf.extend_from_slice(&[
        ((pic.len() >> 16) & 0xFF) as u8,
        ((pic.len() >> 8) & 0xFF) as u8,
        (pic.len() & 0xFF) as u8,
    ]);
    flac_buf.extend_from_slice(&pic);
    let full_pic_end = flac_buf.len();

    let fake_total_size: u64 = 64_000_000;
    let flac_meta = probe_audio_header_prefix(&flac_buf, fake_total_size, "01 - So What.flac")
        .expect("FLAC prefix must parse cleanly");
    assert_eq!(flac_meta.sample_rate, 96_000);
    assert_eq!(flac_meta.bit_depth, 24);
    assert_eq!(flac_meta.channels, 2);
    assert!((flac_meta.duration_secs - 180.0).abs() < 0.01);
    assert_eq!(flac_meta.bitrate_kbps, 2844);
    assert_eq!(flac_meta.title.as_deref(), Some("So What"));
    assert_eq!(flac_meta.artist.as_deref(), Some("Miles Davis"));
    assert_eq!(flac_meta.album.as_deref(), Some("Kind of Blue"));
    let (cov_bytes, cov_ext) = flac_meta
        .embedded_cover
        .expect("embedded JPEG cover must be extracted from FLAC prefix");
    assert_eq!(cov_ext, "jpg");
    assert_eq!(cov_bytes, jpg);
    assert_eq!(flac_meta.needed_cover_prefix_bytes, None);

    // Truncated prefix before PICTURE block ends -> requests exact needed_cover_prefix_bytes
    let truncated = &flac_buf[..pic_block_start + 32];
    let flac_trunc = probe_audio_header_prefix(truncated, fake_total_size, "01 - So What.flac")
        .expect("truncated FLAC prefix must still parse STREAMINFO");
    assert_eq!(flac_trunc.sample_rate, 96_000);
    assert_eq!(flac_trunc.bit_depth, 24);
    assert!(flac_trunc.embedded_cover.is_none());
    assert_eq!(flac_trunc.needed_cover_prefix_bytes, Some(full_pic_end));

    // 3) Synthetic WAV header prefix (24-bit / 96kHz stereo, 10s PCM)
    let wav_sr: u32 = 96_000;
    let wav_ch: u16 = 2;
    let wav_bps: u16 = 24;
    let wav_byte_rate: u32 = wav_sr * (wav_ch as u32) * 3;
    let wav_data_size: u32 = wav_byte_rate * 10;
    let mut wav_prefix = Vec::new();
    wav_prefix.extend_from_slice(b"RIFF");
    wav_prefix.extend_from_slice(&(36 + wav_data_size).to_le_bytes());
    wav_prefix.extend_from_slice(b"WAVE");
    wav_prefix.extend_from_slice(b"fmt ");
    wav_prefix.extend_from_slice(&16u32.to_le_bytes());
    wav_prefix.extend_from_slice(&1u16.to_le_bytes());
    wav_prefix.extend_from_slice(&wav_ch.to_le_bytes());
    wav_prefix.extend_from_slice(&wav_sr.to_le_bytes());
    wav_prefix.extend_from_slice(&wav_byte_rate.to_le_bytes());
    wav_prefix.extend_from_slice(&6u16.to_le_bytes());
    wav_prefix.extend_from_slice(&wav_bps.to_le_bytes());
    wav_prefix.extend_from_slice(b"data");
    wav_prefix.extend_from_slice(&wav_data_size.to_le_bytes());
    wav_prefix.extend_from_slice(&[0u8; 64]);

    let wav_meta = probe_audio_header_prefix(
        &wav_prefix,
        (44 + wav_data_size) as u64,
        "02 - Test.wav",
    )
    .expect("WAV prefix must parse cleanly");
    assert_eq!(wav_meta.sample_rate, 96_000);
    assert_eq!(wav_meta.bit_depth, 24);
    assert_eq!(wav_meta.channels, 2);
    assert!((wav_meta.duration_secs - 10.0).abs() < 0.01);
    assert_eq!(wav_meta.bitrate_kbps, 4608);

    // 4) Synthetic DSF header prefix (DSD64 2,822,400 Hz, 1-bit stereo, 180s)
    let dsf_sr: u32 = 2_822_400;
    let dsf_samples: u64 = (dsf_sr as u64) * 180;
    let mut dsf_prefix = Vec::new();
    dsf_prefix.extend_from_slice(b"DSD ");
    dsf_prefix.extend_from_slice(&28u64.to_le_bytes());
    dsf_prefix.extend_from_slice(&127_000_000u64.to_le_bytes());
    dsf_prefix.extend_from_slice(&0u64.to_le_bytes());
    dsf_prefix.extend_from_slice(b"fmt ");
    dsf_prefix.extend_from_slice(&52u64.to_le_bytes());
    dsf_prefix.extend_from_slice(&1u32.to_le_bytes());
    dsf_prefix.extend_from_slice(&0u32.to_le_bytes());
    dsf_prefix.extend_from_slice(&2u32.to_le_bytes());
    dsf_prefix.extend_from_slice(&2u32.to_le_bytes());
    dsf_prefix.extend_from_slice(&dsf_sr.to_le_bytes());
    dsf_prefix.extend_from_slice(&1u32.to_le_bytes());
    dsf_prefix.extend_from_slice(&dsf_samples.to_le_bytes());
    dsf_prefix.extend_from_slice(&4096u32.to_le_bytes());
    dsf_prefix.extend_from_slice(&0u32.to_le_bytes());

    let dsf_meta = probe_audio_header_prefix(&dsf_prefix, 127_000_000, "01 - SACD.dsf")
        .expect("DSF prefix must parse cleanly");
    assert_eq!(dsf_meta.sample_rate, 2_822_400);
    assert_eq!(dsf_meta.bit_depth, 1);
    assert_eq!(dsf_meta.channels, 2);
    assert!((dsf_meta.duration_secs - 180.0).abs() < 0.01);
    assert_eq!(dsf_meta.bitrate_kbps, 5644);

    // 5) Synthetic DFF header prefix (DSD128 5,644,800 Hz, 1-bit stereo)
    let mut prop_body = Vec::new();
    prop_body.extend_from_slice(b"SND ");
    prop_body.extend_from_slice(b"FS  ");
    prop_body.extend_from_slice(&4u64.to_be_bytes());
    prop_body.extend_from_slice(&5_644_800u32.to_be_bytes());
    prop_body.extend_from_slice(b"CHNL");
    prop_body.extend_from_slice(&2u64.to_be_bytes());
    prop_body.extend_from_slice(&2u16.to_be_bytes());

    let dff_dsd_bytes: u64 = (5_644_800u64 * 2 / 8) * 60; // 60 seconds
    let mut dff_prefix = Vec::new();
    dff_prefix.extend_from_slice(b"FRM8");
    dff_prefix.extend_from_slice(&(dff_dsd_bytes + 100).to_be_bytes());
    dff_prefix.extend_from_slice(b"DSD ");
    dff_prefix.extend_from_slice(b"PROP");
    dff_prefix.extend_from_slice(&(prop_body.len() as u64).to_be_bytes());
    dff_prefix.extend_from_slice(&prop_body);
    dff_prefix.extend_from_slice(b"DSD ");
    dff_prefix.extend_from_slice(&dff_dsd_bytes.to_be_bytes());

    let dff_meta = probe_audio_header_prefix(&dff_prefix, dff_dsd_bytes + 128, "01 - DSD128.dff")
        .expect("DFF prefix must parse cleanly");
    assert_eq!(dff_meta.sample_rate, 5_644_800);
    assert_eq!(dff_meta.bit_depth, 1);
    assert_eq!(dff_meta.channels, 2);
    assert!((dff_meta.duration_secs - 60.0).abs() < 0.01);
    assert_eq!(dff_meta.bitrate_kbps, 11289);
}

// =============================================================================
// 14. SQLite DAP Snapshot + Track Meta Cache Round-Trip & <30ms Instant Hydration
// =============================================================================

#[test]
fn sqlite_dap_snapshot_and_track_meta_cache_roundtrip() {
    let db = Database::new_in_memory().unwrap();
    let dev_id = "wpd::test-dap-device";

    let track = DapTrack {
        id: "tr_1".to_string(),
        device_id: dev_id.to_string(),
        storage_id: "s20001".to_string(),
        storage_name: "SD Card".to_string(),
        object_id: "o100".to_string(),
        parent_object_id: "o50".to_string(),
        album_id: "alb_1".to_string(),
        album_title: "Kind of Blue".to_string(),
        title: "So What".to_string(),
        artist: "Miles Davis".to_string(),
        file_name: "01 - So What.flac".to_string(),
        relative_path: "Music/Kind of Blue/01 - So What.flac".to_string(),
        disc_no: 1,
        track_no: 1,
        duration_secs: 562.5,
        size_bytes: 200_000_000,
        format: "FLAC".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        channels: 2,
        bitrate_kbps: 2844,
        modified_at: 1_700_000_000,
        can_delete: true,
    };

    let album = DapAlbum {
        id: "alb_1".to_string(),
        device_id: dev_id.to_string(),
        storage_id: "s20001".to_string(),
        storage_name: "SD Card".to_string(),
        storage_kind: DapStorageKind::SdCard,
        folder_object_id: "o50".to_string(),
        parent_object_id: "s20001".to_string(),
        title: "Kind of Blue".to_string(),
        artist: "Miles Davis".to_string(),
        folder_name: "Miles Davis - Kind of Blue [24-96]".to_string(),
        relative_path: "Music/Kind of Blue".to_string(),
        format_badge: "FLAC 24bit/96kHz".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        bitrate_kbps: 2844,
        track_count: 1,
        total_bytes: 200_000_000,
        total_duration_secs: 562.5,
        cover_path: Some(r"C:\cache\cover.jpg".to_string()),
        cover_thumb_path: None,
        cover_updated_at: 1_700_000_100,
    };

    let snap = DapLibrarySnapshot {
        device: None,
        available_devices: Vec::new(),
        albums: vec![album],
        tracks: vec![track.clone()],
        total_albums: 1,
        total_tracks: 1,
        total_music_bytes: 200_000_000,
        scanned_at: 1_700_000_200,
        scanning: false,
        enriching: false,
        enrich_done: 1,
        enrich_total: 1,
        hidden_junk_count: 42,
        hidden_junk_bytes: 172_032,
        from_cache: false,
        usb_diagnostic: None,
    };

    db.save_dap_snapshot_cache(dev_id, &snap).unwrap();
    let loaded = db
        .load_dap_snapshot_cache(dev_id)
        .unwrap()
        .expect("cached snapshot must round-trip");
    assert_eq!(loaded.total_albums, 1);
    assert_eq!(loaded.total_tracks, 1);
    assert_eq!(loaded.albums[0].bitrate_kbps, 2844);
    assert_eq!(loaded.hidden_junk_count, 42);
    assert_eq!(loaded.hidden_junk_bytes, 172_032);

    // Track metadata cache batch round-trip
    let meta_key = dap_track_meta_cache_key(
        dev_id,
        &track.relative_path,
        track.size_bytes,
        track.modified_at,
    );
    let meta_item = CachedDapTrackMeta {
        cache_key: meta_key.clone(),
        device_id: dev_id.to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        channels: 2,
        duration_secs: 562.5,
        bitrate_kbps: 2844,
        cover_path: Some(r"C:\cache\cover.jpg".to_string()),
    };
    db.upsert_dap_track_meta_batch(&[meta_item]).unwrap();
    let meta_map = db.load_dap_track_meta_map(dev_id).unwrap();
    let hit = meta_map.get(&meta_key).expect("track meta must round-trip");
    assert_eq!(hit.sample_rate, 96_000);
    assert_eq!(hit.bit_depth, 24);
    assert_eq!(hit.channels, 2);
    assert!((hit.duration_secs - 562.5).abs() < 0.01);
    assert_eq!(hit.bitrate_kbps, 2844);
    assert_eq!(hit.cover_path.as_deref(), Some(r"C:\cache\cover.jpg"));

    // Instant <30ms hydration via DapService::get_snapshot() when preferred_dap_device_id is cached
    let tmp = TempDir::new().unwrap();
    let mut settings = db.get_settings().unwrap();
    settings.preferred_dap_device_id = Some(dev_id.to_string());
    db.save_settings(&settings).unwrap();

    let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
    let audio = Arc::new(AudioService::new(db.clone()));
    let dap = DapService::with_cache_dir(db, library, audio, tmp.path().join("dap_cache"));

    let t0 = std::time::Instant::now();
    let hydrated = dap.get_snapshot().unwrap();
    let elapsed_ms = t0.elapsed().as_millis();
    assert!(hydrated.from_cache, "initial snapshot should hydrate from SQLite cache");
    assert_eq!(hydrated.total_albums, 1);
    assert_eq!(hydrated.albums[0].bitrate_kbps, 2844);
    assert!(
        elapsed_ms < 200,
        "cached snapshot hydration must be instant, took {elapsed_ms}ms"
    );
}

// =============================================================================
// 15. Full-Path Spec Hint + Deterministic Acoustic Bitrate/Duration Estimation
//     + WPD Transport Unavailable Error Classifier
// =============================================================================

#[test]
fn full_path_spec_hint_and_unprobed_acoustic_bitrate_duration_estimation() {
    // Full-path nested parent folder spec extraction
    let rel_path = "[KK 24-96]NineOne/NARCHIVE [E] 2024/03. Next Story.flac";
    let (sr, bd) = parse_spec_hint_for_track(
        rel_path,
        "NARCHIVE [E] 2024",
        "NineOne",
        "NARCHIVE [E] 2024",
        "03. Next Story.flac",
    )
    .expect("must extract 24-96 spec from parent path segment");
    assert_eq!(sr, 96_000);
    assert_eq!(bd, 24);

    // FLAC 24/96 -> 2673 kbps + proportional duration (~200.5s for 67,000,000 bytes)
    let (f_sr, f_bd, f_br, f_dur) =
        estimate_unprobed_track_bitrate_and_duration("FLAC", 67_000_000, sr, bd, 2, 0.0);
    assert_eq!(f_sr, 96_000);
    assert_eq!(f_bd, 24);
    assert_eq!(f_br, 2673);
    let expected_flac_dur = (67_000_000.0 * 8.0) / (2673.0 * 1000.0);
    assert!((f_dur - expected_flac_dur).abs() < 0.01);

    // FLAC 16/44.1 -> 818 kbps
    let (_, _, flac16_br, _) =
        estimate_unprobed_track_bitrate_and_duration("FLAC", 25_000_000, 44_100, 16, 2, 0.0);
    assert_eq!(flac16_br, 818);

    // Unhinted FLAC keeps (0, 0) specs and uses 920 kbps lossless baseline for duration
    let (u_sr, u_bd, u_br, u_dur) =
        estimate_unprobed_track_bitrate_and_duration("FLAC", 23_000_000, 0, 0, 2, 0.0);
    assert_eq!(u_sr, 0);
    assert_eq!(u_bd, 0);
    assert_eq!(u_br, 920);
    assert!((u_dur - 200.0).abs() < 0.01);

    // DSF default DSD64 (2_822_400, 1) -> 5645 kbps
    let (dsf_sr, dsf_bd, dsf_br, dsf_dur) =
        estimate_unprobed_track_bitrate_and_duration("DSF", 127_012_500, 0, 0, 2, 0.0);
    assert_eq!(dsf_sr, 2_822_400);
    assert_eq!(dsf_bd, 1);
    assert_eq!(dsf_br, 5645);
    assert!((dsf_dur - 180.0).abs() < 0.05);

    // WAV default 16/44.1 -> 1411 kbps; WAV 24/96 -> 4608 kbps
    let (w16_sr, w16_bd, w16_br, w16_dur) =
        estimate_unprobed_track_bitrate_and_duration("WAV", 17_637_544, 0, 0, 2, 0.0);
    assert_eq!(w16_sr, 44_100);
    assert_eq!(w16_bd, 16);
    assert_eq!(w16_br, 1411);
    assert!((w16_dur - 100.0).abs() < 0.05);

    let (w24_sr, w24_bd, w24_br, w24_dur) =
        estimate_unprobed_track_bitrate_and_duration("WAV", 57_600_044, 96_000, 24, 2, 0.0);
    assert_eq!(w24_sr, 96_000);
    assert_eq!(w24_bd, 24);
    assert_eq!(w24_br, 4608);
    assert!((w24_dur - 100.0).abs() < 0.05);

    // Known duration always derives exact bitrate from file size
    let (_, _, exact_br, exact_dur) =
        estimate_unprobed_track_bitrate_and_duration("FLAC", 64_000_000, 96_000, 24, 2, 180.0);
    assert_eq!(exact_br, 2844);
    assert!((exact_dur - 180.0).abs() < 1e-6);

    // Lossy MP3 (320 kbps) and M4A/OGG/OPUS (256 kbps) fallbacks
    let (_, _, mp3_br, mp3_dur) =
        estimate_unprobed_track_bitrate_and_duration("MP3", 8_000_000, 0, 0, 2, 0.0);
    assert_eq!(mp3_br, 320);
    assert!((mp3_dur - 200.0).abs() < 0.01);

    let (_, _, ogg_br, ogg_dur) =
        estimate_unprobed_track_bitrate_and_duration("OGG", 6_400_000, 0, 0, 2, 0.0);
    assert_eq!(ogg_br, 256);
    assert!((ogg_dur - 200.0).abs() < 0.01);

    // WPD transport unavailable classifier must detect 0x80070141 & Chinese unreachable text
    assert!(is_wpd_transport_unavailable_error(&AppError::Io(
        "MTP 打开读取流失败 (o11A6): 0x80070141 无法连接至设备。".to_string()
    )));
    assert!(is_wpd_transport_unavailable_error(&AppError::Io(
        "ERROR_DEVICE_UNREACHABLE".to_string()
    )));
    assert!(!is_wpd_transport_unavailable_error(&AppError::Parse(
        "Invalid JPEG header".to_string()
    )));
}

#[test]
fn test_dap_delete_items_incremental_snapshot_prune_readonly_and_ghost_idempotence() {
    let tmp = TempDir::new().unwrap();
    let dap_root = tmp.path().join("fiio_m21_sd");
    let cache_dir = tmp.path().join("dap_cache");
    let covers_dir = tmp.path().join("dap_covers");

    let alb1_dir = dap_root.join("CD分轨").join("Muse Album [24-352]");
    let alb2_dir = dap_root.join("CD分轨").join("Momoe Best");
    fs::create_dir_all(&alb1_dir).unwrap();
    fs::create_dir_all(&alb2_dir).unwrap();

    let tr1_a = alb1_dir.join("01. Opening.wav");
    let tr1_b = alb1_dir.join("02. Finale.wav");
    let tr2_a = alb2_dir.join("01. Toshigoro.wav");
    write_test_wav(&tr1_a, 96_000, 9_600);
    write_test_wav(&tr1_b, 96_000, 9_600);
    write_test_wav(&tr2_a, 44_100, 4_410);

    // Mark tr1_a read-only to verify readonly-clearing retry on delete
    let mut perms = fs::metadata(&tr1_a).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&tr1_a, perms).unwrap();

    let db = Database::new_in_memory().unwrap();
    let library = LibraryService::new(db.clone());
    let audio = Arc::new(AudioService::new(db.clone()));
    let dap = DapService::with_cache_and_covers_dir(db.clone(), library, audio, cache_dir, covers_dir);

    let snap0 = dap
        .bind_custom_folder(dap_root.to_str().unwrap())
        .expect("bind dap folder");
    let dev_id = snap0.device.as_ref().unwrap().device_id.clone();
    assert_eq!(snap0.total_albums, 2);
    assert_eq!(snap0.total_tracks, 3);

    let muse_alb = snap0
        .albums
        .iter()
        .find(|a| a.folder_name.contains("Muse Album"))
        .unwrap()
        .clone();
    let momoe_alb = snap0
        .albums
        .iter()
        .find(|a| a.folder_name.contains("Momoe Best"))
        .unwrap()
        .clone();

    // 1. Delete whole readonly-containing album -> instant incremental prune updates totals & SQLite cache
    let del_muse = dap
        .delete_items(DapDeleteRequest {
            device_id: dev_id.clone(),
            object_ids: vec![muse_alb.folder_object_id.clone()],
        })
        .expect("delete muse album");
    assert!(!alb1_dir.exists());
    assert!(del_muse.freed_bytes > 0);
    assert_eq!(del_muse.snapshot.total_albums, 1);
    assert_eq!(del_muse.snapshot.total_tracks, 1);
    assert_eq!(del_muse.snapshot.albums[0].id, momoe_alb.id);

    let persisted = db
        .load_dap_snapshot_cache(&dev_id)
        .unwrap()
        .expect("persisted snapshot cache");
    assert_eq!(persisted.total_albums, 1);
    assert_eq!(persisted.total_tracks, 1);

    // 2. Simulate external deletion on device (ghost entry in snapshot) -> deleting ghost entry succeeds idempotently and prunes cache!
    fs::remove_dir_all(&alb2_dir).unwrap();
    let del_ghost = dap
        .delete_items(DapDeleteRequest {
            device_id: dev_id.clone(),
            object_ids: vec![momoe_alb.folder_object_id.clone()],
        })
        .expect("idempotent ghost album cleanup");
    assert_eq!(del_ghost.snapshot.total_albums, 0);
    assert_eq!(del_ghost.snapshot.total_tracks, 0);
}
