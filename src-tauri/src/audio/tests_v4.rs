use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tempfile::tempdir;

use crate::audio::batch_ops::{
    batch_delete_albums, batch_delete_tracks, execute_batch_album_rename,
    preview_batch_album_rename, scan_duplicate_album_groups, BatchRenameRequest,
};
use crate::audio::batch_purity::{
    export_batch_purity_csv, run_batch_purity_audit, BatchPurityControl, BatchPurityProgressEvent,
};
use crate::audio::mpv::AudioService;
use crate::audio::playlist_ops::{
    batch_add_to_playlist, batch_delete_playlists, batch_export_playlists_m3u8,
    batch_remove_from_playlist, deduplicate_playlist, rename_playlist_checked, reorder_playlist,
    MAX_PLAYLIST_NAME_CHARS,
};
use crate::audio::queue_ops::{
    clear_played_before_active, deduplicate_queue_preserving_active, promote_indices_play_next,
    remove_indices_batch, QueueBatchRemoveOutcome,
};
use crate::audio::scanner::LibraryService;
use crate::audio::watcher::{inspect_library_roots_health, WatcherPauseController};
use crate::baidu::BaiduService;
use crate::dap::batch_ops::{
    batch_sync_albums_to_dap, DapBatchCancelToken, DapBatchProgressEvent,
};
use crate::dap::DapService;
use crate::db::Database;
use crate::models::{AppSettings, DownloadTask, LocalAlbum, LocalTrack, TaskStage};
use crate::pipeline::batch_manage::batch_submit_shared_password;
use crate::pipeline::PipelineManager;
use crate::updater::{format_display_version, parse_semver_tuple, CURRENT_APP_VERSION};

fn write_pcm_wav_stereo(
    path: &Path,
    sample_rate: u32,
    bits_per_sample: u16,
    pcm_payload: &[u8],
) -> u64 {
    let channels: u16 = 2;
    let bytes_per_sample = bits_per_sample / 8;
    let block_align = channels * bytes_per_sample;
    let byte_rate = sample_rate * u32::from(block_align);
    let data_size = pcm_payload.len() as u32;
    let riff_size = 36 + data_size;

    let mut file = File::create(path).expect("create synthetic WAV");
    file.write_all(b"RIFF").expect("write RIFF");
    file.write_all(&riff_size.to_le_bytes())
        .expect("write riff size");
    file.write_all(b"WAVE").expect("write WAVE");
    file.write_all(b"fmt ").expect("write fmt");
    file.write_all(&16u32.to_le_bytes())
        .expect("write fmt chunk size");
    file.write_all(&1u16.to_le_bytes())
        .expect("write PCM format tag");
    file.write_all(&channels.to_le_bytes())
        .expect("write channels");
    file.write_all(&sample_rate.to_le_bytes())
        .expect("write sample rate");
    file.write_all(&byte_rate.to_le_bytes())
        .expect("write byte rate");
    file.write_all(&block_align.to_le_bytes())
        .expect("write block align");
    file.write_all(&bits_per_sample.to_le_bytes())
        .expect("write bits per sample");
    file.write_all(b"data").expect("write data tag");
    file.write_all(&data_size.to_le_bytes())
        .expect("write data size");
    file.write_all(pcm_payload).expect("write PCM payload");

    44 + u64::from(data_size)
}

fn write_silent_pcm_wav(
    path: &Path,
    sample_rate: u32,
    bits_per_sample: u16,
    frames: usize,
) -> u64 {
    let frame_bytes = 2 * usize::from(bits_per_sample / 8);
    let payload = vec![0u8; frames * frame_bytes];
    write_pcm_wav_stereo(path, sample_rate, bits_per_sample, &payload)
}

fn write_24bit_stereo_tones_wav(
    path: &Path,
    sample_rate: u32,
    frames: usize,
    tones_hz_amp: &[(f64, f64)],
) {
    let sr = sample_rate as f64;
    let mut payload = Vec::with_capacity(frames * 6);
    for idx in 0..frames {
        let t = (idx as f64) / sr;
        let sample: f64 = tones_hz_amp
            .iter()
            .map(|&(hz, amp)| amp * (std::f64::consts::TAU * hz * t).sin())
            .sum();
        let mut quantized = (sample.clamp(-0.98, 0.98) * 8_388_607.0).round() as i32;
        if idx == 0 {
            quantized |= 1;
        }
        let le = quantized.to_le_bytes();
        payload.extend_from_slice(&le[0..3]);
        payload.extend_from_slice(&le[0..3]);
    }
    let _ = write_pcm_wav_stereo(path, sample_rate, 24, &payload);
}

fn make_queue_track(id: &str, title: &str) -> LocalTrack {
    LocalTrack {
        id: id.to_string(),
        album_id: "queue-album".to_string(),
        disc_no: 1,
        track_no: 1,
        title: title.to_string(),
        artist: "Queue Artist".to_string(),
        file_path: format!(r"E:\Music\Queue\{id}.flac"),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: 215.0,
        format: "FLAC".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        channels: 2,
        bitrate_kbps: 3100,
        is_favorite: false,
        cover_path: None,
        ..Default::default()
    }
}

fn make_pipeline_task(id: &str, target_dir: &Path, stage: TaskStage) -> DownloadTask {
    DownloadTask {
        id: id.to_string(),
        album_id: format!("album_{id}"),
        album_title: format!("Hi-Res Album {id}"),
        artist: "Reference Ensemble".to_string(),
        cover_url: String::new(),
        format_badge: "FLAC 24bit/96kHz".to_string(),
        share_url: format!("https://pan.baidu.com/s/1V4Test_{id}"),
        share_pwd: Some("hifi".to_string()),
        unzip_password: None,
        target_dir: target_dir.to_string_lossy().into_owned(),
        output_dir: None,
        stage,
        progress: if stage == TaskStage::Completed {
            100.0
        } else {
            0.0
        },
        speed_bytes_per_sec: 0,
        downloaded_bytes: 0,
        total_bytes: 4096,
        eta_seconds: None,
        message: String::new(),
        error_detail: None,
        cloud_temp_path: None,
        local_archive_paths: Vec::new(),
        selected_fs_ids: None,
        selected_track_names: None,
        sync_to_dap: false,
        dap_synced: false,
        created_at: 1_735_000_000,
        updated_at: 1_735_000_000,
    }
}

#[test]
fn test_v4_playlist_single_tx_1500_tracks_reorder_dedup_rename_and_m3u8_batch_export() {
    let db = Database::new_in_memory().expect("in-memory database");

    let album = LocalAlbum {
        id: "alb-v4-1500".to_string(),
        title: "Symphonic Box Set".to_string(),
        artist: "Berlin Reference Orchestra".to_string(),
        format_badge: "FLAC 24bit/96kHz".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        cover_path: None,
        cover_updated_at: 0,
        folder_path: r"E:\Masters\Symphonic Box Set".to_string(),
        track_count: 1500,
        total_duration_secs: 1500.0 * 180.0,
        is_favorite: false,
        added_at: 1_735_000_000,
        ..Default::default()
    };
    db.upsert_local_album(&album).expect("upsert 1500-track album");

    let tracks: Vec<LocalTrack> = (1..=1500u32)
        .map(|i| LocalTrack {
            id: format!("trk-{i:04}"),
            album_id: album.id.clone(),
            disc_no: ((i - 1) / 100) + 1,
            track_no: i,
            title: format!("Movement {i:04}"),
            artist: "Berlin Reference Orchestra".to_string(),
            file_path: format!(r"E:\Masters\Symphonic Box Set\Track_{i:04}.flac"),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 180.0,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 3200,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        })
        .collect();
    db.replace_album_tracks(&album.id, &tracks)
        .expect("insert 1500 tracks in single transaction");

    let pl1 = db
        .create_playlist("Initial Queue Export")
        .expect("create playlist");

    // Mix portable-player `dap::*` virtual tracks, blanks, duplicates, and all 1,500 local tracks.
    let mut batch_ids = Vec::with_capacity(1506);
    batch_ids.push("   ".to_string());
    batch_ids.push("dap::fiio-m15::obj-1001".to_string());
    batch_ids.push("DAP::hiby-r6::obj-1002".to_string());
    for i in 1..=1500u32 {
        batch_ids.push(format!("trk-{i:04}"));
    }
    batch_ids.push("trk-0001".to_string());
    batch_ids.push("trk-1500".to_string());
    batch_ids.push("dap::shanling::obj-1003".to_string());

    let added = batch_add_to_playlist(&db, &pl1.id, &batch_ids)
        .expect("batch_add_to_playlist 1500 tracks in single WAL tx");
    assert_eq!(added, 1500);

    let loaded_initial = db.get_playlist_tracks(&pl1.id).expect("load 1500 tracks");
    assert_eq!(loaded_initial.len(), 1500);
    assert_eq!(loaded_initial[0].id, "trk-0001");
    assert_eq!(loaded_initial[1499].id, "trk-1500");

    // Checked rename validation (reject blank & > 120 chars, normalize whitespace/control chars).
    assert!(rename_playlist_checked(&db, &pl1.id, "  \t\n  ").is_err());
    let over_limit = "乐".repeat(MAX_PLAYLIST_NAME_CHARS + 1);
    assert!(rename_playlist_checked(&db, &pl1.id, &over_limit).is_err());

    let renamed = rename_playlist_checked(&db, &pl1.id, "  古典试音精选:2026?  ")
        .expect("rename_playlist_checked valid");
    assert_eq!(renamed.name, "古典试音精选:2026?");
    assert_eq!(renamed.track_count, 1500);

    // Reorder: move trk-1500 and trk-0750 to the top while keeping remaining 1,498 tracks in order.
    let reordered_count = reorder_playlist(
        &db,
        &pl1.id,
        &[
            "trk-1500".to_string(),
            "trk-0750".to_string(),
            "dap::ignored::99".to_string(),
            "trk-1500".to_string(),
        ],
    )
    .expect("reorder_playlist");
    assert_eq!(reordered_count, 1500);

    let after_reorder = db
        .get_playlist_tracks(&pl1.id)
        .expect("tracks after reorder");
    assert_eq!(after_reorder.len(), 1500);
    assert_eq!(after_reorder[0].id, "trk-1500");
    assert_eq!(after_reorder[1].id, "trk-0750");
    assert_eq!(after_reorder[2].id, "trk-0001");

    // Batch remove 2 tracks (with duplicate IDs in request) and verify position compaction.
    let removed_count = batch_remove_from_playlist(
        &db,
        &pl1.id,
        &[
            "trk-0750".to_string(),
            "trk-0002".to_string(),
            "trk-0750".to_string(),
        ],
    )
    .expect("batch_remove_from_playlist");
    assert_eq!(removed_count, 2);

    let after_remove = db
        .get_playlist_tracks(&pl1.id)
        .expect("tracks after batch remove");
    assert_eq!(after_remove.len(), 1498);
    assert_eq!(after_remove[0].id, "trk-1500");
    assert_eq!(after_remove[1].id, "trk-0001");
    assert_eq!(after_remove[2].id, "trk-0003");

    let dedup_removed = deduplicate_playlist(&db, &pl1.id).expect("deduplicate_playlist");
    assert_eq!(dedup_removed, 0);
    assert_eq!(
        db.get_playlist_tracks(&pl1.id)
            .expect("tracks after dedup")
            .len(),
        1498
    );

    // Create a second playlist whose Windows-sanitized stem collides with `pl1`
    // ("古典试音精选:2026?" -> "古典试音精选 - 2026_").
    let pl2 = db
        .create_playlist("古典试音精选 - 2026_")
        .expect("create colliding playlist");
    let added_pl2 = batch_add_to_playlist(
        &db,
        &pl2.id,
        &["trk-0001".to_string(), "trk-0002".to_string()],
    )
    .expect("populate pl2");
    assert_eq!(added_pl2, 2);

    let tmp = tempdir().expect("create tempdir for m3u8 export");
    let export_dir = tmp.path().join("PlaylistsM3u8");
    let export_res =
        batch_export_playlists_m3u8(&db, &[pl1.id.clone(), pl2.id.clone()], &export_dir)
            .expect("batch_export_playlists_m3u8");
    assert_eq!(export_res.playlists_exported, 2);
    assert_eq!(export_res.affected_count, 1500);
    assert_eq!(export_res.output_files.len(), 2);

    let out1 = PathBuf::from(&export_res.output_files[0]);
    let out2 = PathBuf::from(&export_res.output_files[1]);
    assert_eq!(
        out1.file_name().and_then(|s| s.to_str()),
        Some("古典试音精选 - 2026_.m3u8")
    );
    assert_eq!(
        out2.file_name().and_then(|s| s.to_str()),
        Some("古典试音精选 - 2026_ (2).m3u8")
    );

    for path in [&out1, &out2] {
        let raw = fs::read(path).expect("read exported m3u8");
        assert!(raw.starts_with(&[0xEF, 0xBB, 0xBF, b'#', b'E', b'X', b'T', b'M', b'3', b'U']));
        let text = String::from_utf8(raw).expect("valid utf-8 m3u8");
        assert!(text.starts_with("\u{FEFF}#EXTM3U\n"));
    }

    let deleted_playlists =
        batch_delete_playlists(&db, &[pl1.id.clone(), pl2.id.clone(), pl1.id])
            .expect("batch_delete_playlists");
    assert_eq!(deleted_playlists, 2);
    assert!(db.list_playlists().expect("playlists empty").is_empty());
}

#[test]
fn test_v4_batch_rename_dry_run_conflict_detection_execution_and_duplicate_editions() {
    let tmp = tempdir().expect("create tempdir");
    let db = Database::new_in_memory().expect("in-memory database");
    let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

    let root = tmp.path().join("library_root");
    let dir_cd = root.join("Miles Davis - Kind of Blue [16-44.1]");
    let dir_hires = root.join("Miles Davis - Kind of Blue [24-96]");
    let dir_third = root.join("Bill Evans - Waltz for Debby [Orig]");
    for dir in [&dir_cd, &dir_hires, &dir_third] {
        fs::create_dir_all(dir).expect("create album dir");
    }

    let _ = write_silent_pcm_wav(&dir_cd.join("01 - So What.wav"), 44_100, 16, 441);
    let _ = write_silent_pcm_wav(&dir_hires.join("01 - So What.wav"), 96_000, 24, 960);
    let _ = write_silent_pcm_wav(
        &dir_third.join("01 - My Foolish Heart.wav"),
        96_000,
        24,
        960,
    );

    let cd_album = library
        .scan_album_folder(&dir_cd)
        .expect("scan 16/44.1 edition")
        .remove(0);
    let hires_album = library
        .scan_album_folder(&dir_hires)
        .expect("scan 24/96 edition")
        .remove(0);
    let third_album = library
        .scan_album_folder(&dir_third)
        .expect("scan third album")
        .remove(0);

    assert_eq!(cd_album.sample_rate, 44_100);
    assert_eq!(cd_album.bit_depth, 16);
    assert_eq!(hires_album.sample_rate, 96_000);
    assert_eq!(hires_album.bit_depth, 24);

    // 1. Duplicate audiophile edition scanner must group the two Kind of Blue pressings
    //    and recommend keeping the 24-bit/96 kHz edition over the 16-bit/44.1 kHz edition.
    let dup_groups = scan_duplicate_album_groups(&db).expect("scan_duplicate_album_groups");
    assert_eq!(dup_groups.len(), 1);
    let group = &dup_groups[0];
    assert_eq!(group.normalized_title, "kind of blue");
    assert_eq!(group.editions.len(), 2);
    assert_eq!(group.editions[0].album.id, hires_album.id);
    assert!(group.editions[0].recommended_keep);
    assert_eq!(group.editions[1].album.id, cd_album.id);
    assert!(!group.editions[1].recommended_keep);
    assert!(group.editions[0].quality_score > group.editions[1].quality_score);

    // 2. Dry-run folder rename preview with `{artist} - {album}` renders both Kind of Blue
    //    editions to `Miles Davis - Kind of Blue`, flagging the second edition with a conflict
    //    while allowing the first edition and the third album to rename cleanly.
    let req = BatchRenameRequest {
        album_ids: vec![
            hires_album.id.clone(),
            cd_album.id.clone(),
            third_album.id.clone(),
        ],
        override_artist: None,
        folder_template: Some("{artist} - {album}".to_string()),
        rename_folders: true,
        update_embedded_tags: false,
    };

    let preview = preview_batch_album_rename(&db, &req).expect("preview_batch_album_rename");
    assert_eq!(preview.len(), 3);
    assert!(preview[0].will_rename_folder);
    assert!(preview[0].conflict.is_none());
    assert!(preview[1].will_rename_folder);
    assert!(
        preview[1].conflict.is_some(),
        "second edition rendering to identical target folder must report conflict"
    );
    assert!(preview[2].will_rename_folder);
    assert!(preview[2].conflict.is_none());

    // 3. Execute batch rename: non-conflicting folders rename cleanly, conflicting folder is skipped.
    let exec_res =
        execute_batch_album_rename(&library, &db, &req).expect("execute_batch_album_rename");
    assert_eq!(exec_res.updated_albums, 2);
    assert_eq!(exec_res.renamed_folders, 2);
    assert_eq!(exec_res.skipped_conflicts, 1);
    assert!(exec_res.errors.is_empty());

    let renamed_hires_dir = root.join("Miles Davis - Kind of Blue");
    let renamed_third_dir = root.join("Bill Evans - Waltz for Debby");
    assert!(renamed_hires_dir.is_dir());
    assert!(!dir_hires.exists());
    assert!(
        dir_cd.is_dir(),
        "conflicting 16/44.1 directory must remain untouched on disk"
    );
    assert!(renamed_third_dir.is_dir());
    assert!(!dir_third.exists());
}

#[test]
fn test_v4_batch_delete_albums_and_shared_cue_track_preservation() {
    let tmp = tempdir().expect("create tempdir");
    let db = Database::new_in_memory().expect("in-memory database");
    let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
    let audio = AudioService::new(db.clone());

    let root = tmp.path().join("library_root");
    let standalone_a = root.join("John Coltrane - Blue Train");
    let standalone_b = root.join("Chet Baker - Chet");
    let cue_dir = root.join("Keith Jarrett - The Koln Concert");
    for dir in [&standalone_a, &standalone_b, &cue_dir] {
        fs::create_dir_all(dir).expect("create album dir");
    }

    let bytes_a1 = write_silent_pcm_wav(&standalone_a.join("01 - Blue Train.wav"), 96_000, 24, 960);
    let bytes_a2 = write_silent_pcm_wav(
        &standalone_a.join("02 - Moment's Notice.wav"),
        96_000,
        24,
        640,
    );
    let bytes_b1 = write_silent_pcm_wav(&standalone_b.join("01 - Alone Together.wav"), 44_100, 16, 882);

    let cue_wav = cue_dir.join("CDImage.wav");
    let cue_wav_bytes = write_silent_pcm_wav(&cue_wav, 44_100, 16, 44_100 * 6);
    let cue_file = cue_dir.join("CDImage.cue");
    let cue_text = concat!(
        "PERFORMER \"Keith Jarrett\"\n",
        "TITLE \"The Koln Concert\"\n",
        "FILE \"CDImage.wav\" WAVE\n",
        "  TRACK 01 AUDIO\n",
        "    TITLE \"Part I\"\n",
        "    INDEX 01 00:00:00\n",
        "  TRACK 02 AUDIO\n",
        "    TITLE \"Part IIa\"\n",
        "    INDEX 01 00:02:00\n",
        "  TRACK 03 AUDIO\n",
        "    TITLE \"Part IIb\"\n",
        "    INDEX 01 00:04:00\n",
    );
    fs::write(&cue_file, cue_text).expect("write CUE sheet");
    let cue_sheet_bytes = fs::metadata(&cue_file).expect("cue metadata").len();

    let alb_a = library
        .scan_album_folder(&standalone_a)
        .expect("scan standalone A")
        .remove(0);
    let alb_b = library
        .scan_album_folder(&standalone_b)
        .expect("scan standalone B")
        .remove(0);
    let alb_cue = library
        .scan_album_folder(&cue_dir)
        .expect("scan CUE album")
        .remove(0);

    // 1. `batch_delete_albums` removes standalone folders & DB rows and tallies exact freed bytes.
    let del_albums = batch_delete_albums(
        &library,
        &audio,
        &[
            alb_a.id.clone(),
            alb_b.id.clone(),
            alb_a.id.clone(),
            "stale-nonexistent-id".to_string(),
        ],
        true,
    )
    .expect("batch_delete_albums");
    assert_eq!(del_albums.deleted_albums, 2);
    assert_eq!(del_albums.deleted_tracks, 3);
    assert_eq!(del_albums.freed_bytes, bytes_a1 + bytes_a2 + bytes_b1);
    assert!(!standalone_a.exists());
    assert!(!standalone_b.exists());
    assert!(db.get_local_album(&alb_a.id).expect("query A").is_none());
    assert!(db.get_local_album(&alb_b.id).expect("query B").is_none());

    // 2. `batch_delete_tracks` preserves shared `.cue` backing audio while any sibling track remains.
    let cue_tracks = library
        .get_album_tracks(&alb_cue.id)
        .expect("get CUE tracks");
    assert_eq!(cue_tracks.len(), 3);

    let partial_del = batch_delete_tracks(
        &library,
        &audio,
        &[cue_tracks[0].id.clone(), cue_tracks[1].id.clone()],
        true,
    )
    .expect("delete first two CUE tracks");
    assert_eq!(partial_del.deleted_tracks, 2);
    assert_eq!(partial_del.deleted_albums, 0);
    assert_eq!(partial_del.shared_cue_preserved, 2);
    assert_eq!(partial_del.freed_bytes, 0);
    assert!(
        cue_wav.is_file(),
        "shared CUE backing WAV must survive while track 3 still references it"
    );
    assert!(
        cue_file.is_file(),
        "shared CUE sheet must survive while track 3 still references it"
    );
    assert_eq!(
        library
            .get_album_tracks(&alb_cue.id)
            .expect("remaining CUE tracks")
            .len(),
        1
    );

    // 3. Removing the final remaining sibling track deletes the backing WAV + CUE and removes the album.
    let final_del = batch_delete_tracks(
        &library,
        &audio,
        std::slice::from_ref(&cue_tracks[2].id),
        true,
    )
    .expect("delete final CUE sibling track");
    assert_eq!(final_del.deleted_tracks, 1);
    assert_eq!(final_del.deleted_albums, 1);
    assert_eq!(final_del.shared_cue_preserved, 0);
    assert_eq!(final_del.freed_bytes, cue_wav_bytes + cue_sheet_bytes);
    assert!(!cue_wav.exists());
    assert!(!cue_file.exists());
    assert!(db
        .get_local_album(&alb_cue.id)
        .expect("query CUE album")
        .is_none());
}

#[test]
fn test_v4_batch_purity_audit_anomalies_cancel_and_utf8_bom_csv_export() {
    let tmp = tempdir().expect("create tempdir");
    let db = Database::new_in_memory().expect("in-memory database");

    let clean_dir = tmp.path().join("true_hires_album");
    let fake_dir = tmp.path().join("fake_upsampled_album");
    fs::create_dir_all(&clean_dir).expect("create clean_dir");
    fs::create_dir_all(&fake_dir).expect("create fake_dir");

    let clean_wav = clean_dir.join("01_true_96k.wav");
    let fake_wav = fake_dir.join("01_fake_96k.wav");

    // True Hi-Res 96 kHz / 24-bit WAV: 10 kHz audible fundamental + 34 kHz ultrasonic harmonic.
    write_24bit_stereo_tones_wav(&clean_wav, 96_000, 8192, &[(10_000.0, 0.35), (34_000.0, 0.18)]);
    // Fake-upsampled 96 kHz / 24-bit WAV: 12 kHz sine only (brickwall empty above 22 kHz).
    write_24bit_stereo_tones_wav(&fake_wav, 96_000, 8192, &[(12_000.0, 0.40)]);

    // Insert clean album first and fake-upsampled album second so we verify anomalies sort ahead of clean.
    let alb_clean = LocalAlbum {
        id: "alb-purity-clean".to_string(),
        title: "真高解析母带专辑".to_string(),
        artist: "发烧室内乐团".to_string(),
        format_badge: "WAV 24bit/96kHz".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        cover_path: None,
        cover_updated_at: 0,
        folder_path: clean_dir.to_string_lossy().into_owned(),
        track_count: 1,
        total_duration_secs: 60.0,
        is_favorite: false,
        added_at: 200,
        ..Default::default()
    };
    let alb_fake = LocalAlbum {
        id: "alb-purity-fake".to_string(),
        title: "伪高解析升频专辑".to_string(),
        artist: "测试艺人".to_string(),
        format_badge: "WAV 24bit/96kHz".to_string(),
        sample_rate: 96_000,
        bit_depth: 24,
        cover_path: None,
        cover_updated_at: 0,
        folder_path: fake_dir.to_string_lossy().into_owned(),
        track_count: 1,
        total_duration_secs: 60.0,
        is_favorite: false,
        added_at: 100,
        ..Default::default()
    };
    db.upsert_local_album(&alb_clean).expect("upsert clean album");
    db.upsert_local_album(&alb_fake).expect("upsert fake album");

    db.replace_album_tracks(
        &alb_clean.id,
        &[LocalTrack {
            id: "trk-true-hires".to_string(),
            album_id: alb_clean.id.clone(),
            disc_no: 1,
            track_no: 1,
            title: "原生超声泛音".to_string(),
            artist: alb_clean.artist.clone(),
            file_path: clean_wav.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 60.0,
            format: "WAV".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 4608,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        }],
    )
    .expect("insert clean track");

    db.replace_album_tracks(
        &alb_fake.id,
        &[LocalTrack {
            id: "trk-fake-upsample".to_string(),
            album_id: alb_fake.id.clone(),
            disc_no: 1,
            track_no: 1,
            title: "十二千赫升频".to_string(),
            artist: alb_fake.artist.clone(),
            file_path: fake_wav.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 60.0,
            format: "WAV".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 4608,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        }],
    )
    .expect("insert fake upsampled track");

    let control = BatchPurityControl::new();
    let progress_events: Mutex<Vec<BatchPurityProgressEvent>> = Mutex::new(Vec::new());
    let report = run_batch_purity_audit(
        &db,
        Some(&[alb_clean.id.clone(), alb_fake.id.clone()]),
        false,
        &control,
        |ev| {
            progress_events.lock().expect("lock progress").push(ev);
        },
    )
    .expect("run_batch_purity_audit");

    assert!(!report.cancelled);
    assert_eq!(report.scanned_tracks, 2);
    assert_eq!(report.upsample_count, 1);
    assert_eq!(report.clean_count, 1);
    assert_eq!(report.items.len(), 2);
    assert_eq!(report.items[0].track_id, "trk-fake-upsample");
    assert_eq!(report.items[0].anomaly_kind, "suspectedUpsample");
    assert_eq!(report.items[1].track_id, "trk-true-hires");
    assert_eq!(report.items[1].anomaly_kind, "clean");
    assert!(!progress_events.lock().expect("lock progress").is_empty());

    // Pre-cancelled BatchPurityControl must exit cleanly with `cancelled == true` and 0 scanned tracks.
    let pre_cancelled = BatchPurityControl::new();
    pre_cancelled.cancel();
    assert!(pre_cancelled.is_cancelled());
    let cancelled_report =
        run_batch_purity_audit(&db, None, false, &pre_cancelled, |_| {}).expect("cancelled audit");
    assert!(cancelled_report.cancelled);
    assert_eq!(cancelled_report.scanned_tracks, 0);

    // UTF-8 BOM + Chinese RFC 4180 CSV header verification.
    let csv_path = tmp.path().join("reports").join("purity_v4.csv");
    let exported_path =
        export_batch_purity_csv(&report.items, &csv_path).expect("export_batch_purity_csv");
    assert_eq!(Path::new(&exported_path), csv_path.as_path());

    let raw_csv = fs::read(&csv_path).expect("read exported csv");
    assert!(raw_csv.starts_with(&[0xEF, 0xBB, 0xBF]));
    let csv_text = String::from_utf8(raw_csv).expect("valid utf-8 csv");
    assert!(csv_text.starts_with(
        "\u{FEFF}专辑,艺人,曲目,格式,采样率(Hz),容器位深,有效位深,动态范围(DR),削波采样,频谱截断(Hz),检测结论,文件路径\r\n"
    ));
    assert!(csv_text.contains("伪高解析升频专辑,测试艺人,十二千赫升频,WAV,96000,24,24,"));
    assert!(csv_text.contains("真高解析母带专辑,发烧室内乐团,原生超声泛音,WAV,96000,24,24,"));
}

#[test]
fn test_v4_watcher_pause_guard_refcount_dirty_coalescing_and_root_health() {
    // 1. Nested RAII pause guards & single coalesced dirty signal after final guard drop.
    let ctl = WatcherPauseController::new();
    assert!(!ctl.is_paused());
    assert!(!ctl.take_dirty());

    let guard_outer = ctl.pause();
    assert!(ctl.is_paused());
    assert!(!ctl.take_dirty());

    let guard_mid = ctl.pause();
    let guard_inner = ctl.pause();
    assert!(ctl.is_paused());

    drop(guard_inner);
    assert!(ctl.is_paused(), "must stay paused while 2 guards remain");
    assert!(
        !ctl.take_dirty(),
        "take_dirty must return false while still paused"
    );

    drop(guard_mid);
    assert!(ctl.is_paused(), "must stay paused while outer guard remains");
    assert!(!ctl.take_dirty());

    drop(guard_outer);
    assert!(!ctl.is_paused(), "must unpause once all guards drop");
    assert!(
        ctl.take_dirty(),
        "take_dirty must fire true once after final guard drop"
    );
    assert!(
        !ctl.take_dirty(),
        "coalesced dirty flag must clear after first take_dirty"
    );

    // 2. `inspect_library_roots_health`: online default root + missing/offline extra root.
    let tmp = tempdir().expect("create tempdir");
    let online_root = tmp.path().join("online_master_root");
    let offline_root = tmp.path().join("unplugged_nas_root");
    let covers_dir = tmp.path().join("covers");
    fs::create_dir_all(&online_root).expect("create online_root");
    fs::create_dir_all(&offline_root).expect("create offline_root");

    let online_alb1 = online_root.join("Miles Davis - Kind of Blue");
    let online_alb2 = online_root.join("John Coltrane - A Love Supreme");
    let offline_alb = offline_root.join("Glenn Gould - Goldberg Variations");
    for dir in [&online_alb1, &online_alb2, &offline_alb] {
        fs::create_dir_all(dir).expect("create album folder");
    }

    let b1 = write_silent_pcm_wav(&online_alb1.join("01.wav"), 96_000, 24, 500);
    let b2 = write_silent_pcm_wav(&online_alb1.join("02.wav"), 96_000, 24, 500);
    let b3 = write_silent_pcm_wav(&online_alb2.join("01.wav"), 44_100, 16, 500);
    let _ = write_silent_pcm_wav(&offline_alb.join("01.wav"), 96_000, 24, 500);

    let db = Database::new_in_memory().expect("in-memory db");
    let mut settings = AppSettings::default();
    settings.default_download_dir = online_root.to_string_lossy().into_owned();
    settings.extra_library_dirs = vec![offline_root.to_string_lossy().into_owned()];
    db.save_settings(&settings).expect("save settings");

    let library = LibraryService::with_covers_dir(db.clone(), covers_dir);
    let _ = library
        .scan_album_folder(&online_root)
        .expect("scan online_root");
    let _ = library
        .scan_album_folder(&offline_root)
        .expect("scan offline_root");

    // Simulate external drive / NAS disconnection after albums were indexed.
    fs::remove_dir_all(&offline_root).expect("remove offline_root to simulate offline drive");

    let health = inspect_library_roots_health(&db).expect("inspect_library_roots_health");
    assert_eq!(health.len(), 2);

    assert!(health[0].is_default);
    assert!(health[0].online);
    assert_eq!(health[0].album_count, 2);
    assert_eq!(health[0].track_count, 3);
    assert_eq!(health[0].total_bytes, b1 + b2 + b3);

    assert!(!health[1].is_default);
    assert!(!health[1].online);
    assert_eq!(health[1].album_count, 1);
    assert_eq!(health[1].track_count, 1);
    assert_eq!(health[1].total_bytes, 0);
}

#[test]
fn test_v4_queue_hygiene_batch_remove_promote_dedup_and_clear_played() {
    let ids_of = |q: &[LocalTrack]| -> Vec<String> { q.iter().map(|t| t.id.clone()).collect() };

    // 1. `remove_indices_batch`: out-of-bounds noop, before/after active, at active, and emptying queue.
    let mut q = vec![
        make_queue_track("t0", "Track 0"),
        make_queue_track("t1", "Track 1"),
        make_queue_track("t2", "Track 2"),
        make_queue_track("t3", "Track 3"),
        make_queue_track("t4", "Track 4"),
        make_queue_track("t5", "Track 5"),
    ];
    let mut active_idx = 3usize; // "t3"

    assert_eq!(
        remove_indices_batch(&mut q, &mut active_idx, &[42, 99]),
        QueueBatchRemoveOutcome::Noop
    );
    assert_eq!(active_idx, 3);

    // Remove before (0, 2) and after (5) active while keeping "t3" pinned as active.
    assert_eq!(
        remove_indices_batch(&mut q, &mut active_idx, &[5, 0, 2, 0]),
        QueueBatchRemoveOutcome::UpdatedKeepActive { removed_count: 3 }
    );
    assert_eq!(ids_of(&q), vec!["t1", "t3", "t4"]);
    assert_eq!(active_idx, 1);
    assert_eq!(q[active_idx].id, "t3");

    // Remove the active slot (1 -> "t3"); playback transitions cleanly to clamped slot 1 ("t4").
    assert_eq!(
        remove_indices_batch(&mut q, &mut active_idx, &[1]),
        QueueBatchRemoveOutcome::RemovedActivePlayIndex {
            removed_count: 1,
            next_index: 1,
        }
    );
    assert_eq!(ids_of(&q), vec!["t1", "t4"]);
    assert_eq!(active_idx, 1);
    assert_eq!(q[active_idx].id, "t4");

    // Remove remaining tail active slot (1 -> "t4"); clamps to index 0 ("t1").
    assert_eq!(
        remove_indices_batch(&mut q, &mut active_idx, &[1]),
        QueueBatchRemoveOutcome::RemovedActivePlayIndex {
            removed_count: 1,
            next_index: 0,
        }
    );
    assert_eq!(ids_of(&q), vec!["t1"]);
    assert_eq!(active_idx, 0);

    // Remove all remaining tracks -> QueueEmptied resets index to 0.
    assert_eq!(
        remove_indices_batch(&mut q, &mut active_idx, &[0]),
        QueueBatchRemoveOutcome::QueueEmptied { removed_count: 1 }
    );
    assert!(q.is_empty());
    assert_eq!(active_idx, 0);

    // Exhaustive combinatoric check over lengths 1..=5, every active slot, and every subset mask.
    let base_ids = ["q0", "q1", "q2", "q3", "q4"];
    for len in 1..=base_ids.len() {
        for cur in 0..len {
            for mask in 0..(1usize << len) {
                let mut cq: Vec<LocalTrack> = base_ids[..len]
                    .iter()
                    .map(|id| make_queue_track(id, id))
                    .collect();
                let mut cidx = cur;
                let active_id = cq[cur].id.clone();
                let batch: Vec<usize> = (0..len).filter(|b| (mask & (1 << b)) != 0).collect();

                let outcome = remove_indices_batch(&mut cq, &mut cidx, &batch);
                if batch.is_empty() {
                    assert_eq!(outcome, QueueBatchRemoveOutcome::Noop);
                    assert_eq!(cidx, cur);
                } else if batch.len() == len {
                    assert_eq!(
                        outcome,
                        QueueBatchRemoveOutcome::QueueEmptied {
                            removed_count: len
                        }
                    );
                    assert!(cq.is_empty());
                    assert_eq!(cidx, 0);
                } else if (mask & (1 << cur)) != 0 {
                    assert!(matches!(
                        outcome,
                        QueueBatchRemoveOutcome::RemovedActivePlayIndex { removed_count, next_index }
                        if removed_count == batch.len() && next_index == cidx
                    ));
                    assert!(cidx < cq.len());
                } else {
                    assert_eq!(
                        outcome,
                        QueueBatchRemoveOutcome::UpdatedKeepActive {
                            removed_count: batch.len()
                        }
                    );
                    assert_eq!(cq[cidx].id, active_id);
                }
            }
        }
    }

    // 2. `promote_indices_play_next`: promotes tracks from before & after active in ascending order.
    let mut pq = vec![
        make_queue_track("p0", "P0"),
        make_queue_track("p1", "P1"),
        make_queue_track("p2", "P2"),
        make_queue_track("p3", "P3"),
        make_queue_track("p4", "P4"),
        make_queue_track("p5", "P5"),
    ];
    let mut pidx = 2usize; // "p2"
    let promoted = promote_indices_play_next(&mut pq, &mut pidx, &[5, 0, 2, 4, 88, 0]);
    assert_eq!(promoted, 3);
    assert_eq!(pidx, 1);
    assert_eq!(pq[pidx].id, "p2");
    assert_eq!(ids_of(&pq), vec!["p1", "p2", "p0", "p4", "p5", "p3"]);

    // 3. `deduplicate_queue_preserving_active`: active slot MUST survive over an earlier duplicate ID.
    let mut dq = vec![
        make_queue_track("dup-hero", "Earlier Played Copy"),
        make_queue_track("alpha", "Alpha First"),
        make_queue_track("beta", "Beta"),
        make_queue_track("dup-hero", "Active Playing Copy"),
        make_queue_track("alpha", "Alpha Later"),
        make_queue_track("dup-hero", "Later Queued Copy"),
        make_queue_track("gamma", "Gamma"),
    ];
    let mut didx = 3usize; // points to "Active Playing Copy"
    let dedup_removed = deduplicate_queue_preserving_active(&mut dq, &mut didx);
    assert_eq!(dedup_removed, 3);
    assert_eq!(ids_of(&dq), vec!["alpha", "beta", "dup-hero", "gamma"]);
    assert_eq!(didx, 2);
    assert_eq!(dq[didx].id, "dup-hero");
    assert_eq!(
        dq[didx].title, "Active Playing Copy",
        "exact active slot instance must survive even when an earlier slot shared its track ID"
    );

    // 4. `clear_played_before_active`: clears slots strictly before `didx` and resets `didx` to 0.
    let cleared = clear_played_before_active(&mut dq, &mut didx);
    assert_eq!(cleared, 2);
    assert_eq!(didx, 0);
    assert_eq!(ids_of(&dq), vec!["dup-hero", "gamma"]);
    assert_eq!(dq[0].title, "Active Playing Copy");
    assert_eq!(clear_played_before_active(&mut dq, &mut didx), 0);
}

#[tokio::test]
async fn test_v4_pipeline_live_concurrency_clear_empty_and_batch_shared_password() {
    let tmp = tempdir().expect("create tempdir");
    let db = Database::new_in_memory().expect("in-memory db");
    let baidu = BaiduService::new(db.clone()).expect("init BaiduService");
    let pipeline = PipelineManager::new(db.clone(), baidu);

    // Bug #4 regression: live `set_max_concurrency` hot-reload without app restart.
    assert_eq!(pipeline.max_concurrency(), 2);
    pipeline.set_max_concurrency(3);
    assert_eq!(pipeline.max_concurrency(), 3);
    pipeline.set_max_concurrency(1);
    assert_eq!(pipeline.max_concurrency(), 1);
    pipeline.set_max_concurrency(0);
    assert_eq!(pipeline.max_concurrency(), 1);
    pipeline.set_max_concurrency(99);
    assert_eq!(pipeline.max_concurrency(), 3);
    pipeline.set_max_concurrency(1);
    assert_eq!(pipeline.max_concurrency(), 1);

    // Bug #3 regression: `clear_completed()` removes all completed tasks cleanly when list becomes empty.
    db.upsert_task(&make_pipeline_task("done-1", tmp.path(), TaskStage::Completed))
        .expect("insert done-1");
    db.upsert_task(&make_pipeline_task("done-2", tmp.path(), TaskStage::Completed))
        .expect("insert done-2");
    assert_eq!(pipeline.list_tasks().expect("list before clear").len(), 2);

    let cleared = pipeline
        .clear_completed()
        .expect("clear_completed to empty");
    assert_eq!(cleared, 2);
    assert!(pipeline
        .list_tasks()
        .expect("list empty after clear")
        .is_empty());
    pipeline.emit_all_tasks_snapshot();
    assert_eq!(
        pipeline
            .clear_completed()
            .expect("clear_completed on empty list"),
        0
    );

    // Batch shared archive password unlocks multiple `TaskStage::NeedPassword` tasks in one call.
    db.upsert_task(&make_pipeline_task(
        "need-pwd-1",
        tmp.path(),
        TaskStage::NeedPassword,
    ))
    .expect("insert need-pwd-1");
    db.upsert_task(&make_pipeline_task(
        "need-pwd-2",
        tmp.path(),
        TaskStage::NeedPassword,
    ))
    .expect("insert need-pwd-2");
    db.upsert_task(&make_pipeline_task(
        "need-pwd-3",
        tmp.path(),
        TaskStage::NeedPassword,
    ))
    .expect("insert need-pwd-3");
    db.upsert_task(&make_pipeline_task(
        "paused-untouched",
        tmp.path(),
        TaskStage::Paused,
    ))
    .expect("insert paused-untouched");

    let pwd_res = batch_submit_shared_password(&pipeline, "  hires-master-2026  ", None)
        .expect("batch_submit_shared_password");
    assert_eq!(pwd_res.affected_count, 3);
    assert_eq!(pwd_res.failed_count, 0);

    for id in ["need-pwd-1", "need-pwd-2", "need-pwd-3"] {
        let task = pipeline
            .get_task(id)
            .expect("query unlocked task")
            .expect("task exists");
        assert_eq!(task.unzip_password.as_deref(), Some("hires-master-2026"));
        assert_eq!(task.stage, TaskStage::Queued);
        pipeline
            .cancel_task(id)
            .expect("clean up spawned test runner");
    }

    let untouched = pipeline
        .get_task("paused-untouched")
        .expect("query paused task")
        .expect("paused task exists");
    assert_eq!(untouched.stage, TaskStage::Paused);
    assert!(untouched.unzip_password.is_none());
}

#[test]
fn test_v4_dap_batch_cancel_token_and_app_version_4_0() {
    // Verify v11.0 release version constants & display formatter.
    assert_eq!(CURRENT_APP_VERSION, "11.0.0");
    assert_eq!(format_display_version(CURRENT_APP_VERSION), "11.0");
    assert_eq!(parse_semver_tuple(CURRENT_APP_VERSION), (11, 0, 0));

    // Verify DapBatchCancelToken shared atomic state & pre-cancelled batch safety (Bug #6 / Redline #1).
    let token = DapBatchCancelToken::new();
    assert!(!token.is_cancelled());
    let cloned = token.clone();
    token.cancel();
    assert!(token.is_cancelled());
    assert!(cloned.is_cancelled());

    let tmp = tempdir().expect("create tempdir");
    let local_root = tmp.path().join("local_lib");
    let album_dir = local_root.join("Miles Davis - Kind of Blue");
    let dap_sd = tmp.path().join("dap_sd_card");
    let dap_cache = tmp.path().join("dap_cache");
    let covers_dir = tmp.path().join("covers");
    for dir in [&album_dir, &dap_sd, &dap_cache] {
        fs::create_dir_all(dir).expect("create test dir");
    }
    let _ = write_silent_pcm_wav(&album_dir.join("01 - So What.wav"), 96_000, 24, 960);

    let db = Database::new_in_memory().expect("in-memory db");
    let library = LibraryService::with_covers_dir(db.clone(), covers_dir);
    let local_album = library
        .scan_album_folder(&album_dir)
        .expect("scan local album")
        .remove(0);

    let audio = Arc::new(AudioService::new(db.clone()));
    let dap = DapService::with_cache_dir(db.clone(), library, audio, dap_cache);
    let snap = dap
        .bind_custom_folder(&dap_sd.to_string_lossy())
        .expect("bind custom dap folder");
    let dev_id = snap
        .device
        .as_ref()
        .expect("bound device info")
        .device_id
        .clone();

    let events: Mutex<Vec<DapBatchProgressEvent>> = Mutex::new(Vec::new());
    let sync_res = batch_sync_albums_to_dap(
        &dap,
        &db,
        std::slice::from_ref(&local_album.id),
        Some(&dev_id),
        None,
        Some("Music"),
        false,
        &token,
        |ev| {
            events.lock().expect("lock dap events").push(ev);
        },
    )
    .expect("pre-cancelled batch_sync_albums_to_dap");

    assert!(sync_res.cancelled);
    assert_eq!(sync_res.succeeded_count, 0);
    assert_eq!(sync_res.skipped_count, 0);
    assert_eq!(sync_res.failed_count, 0);
    assert_eq!(sync_res.bytes_transferred, 0);
    assert!(!dap_sd.join("Music").exists());

    let captured = events.lock().expect("lock dap events");
    assert_eq!(captured.len(), 1);
    assert!(!captured[0].running);
    assert!(captured[0].cancelled);
    drop(captured);

    cloned.reset();
    assert!(!token.is_cancelled());
    assert!(!cloned.is_cancelled());
}
