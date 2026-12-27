use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use reqwest::Client;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::baidu::oauth::{parse_file_metas_response, BaiduOAuthClient};
use crate::baidu::BaiduService;
use crate::db::Database;
use crate::error::AppError;
use crate::models::{DownloadTask, TaskStage};
use crate::pipeline::downloader::{
    build_dlink_url, build_segments, check_disk_space_for_download, compute_file_md5,
    download_files_resumable, is_standard_md5_hex, verify_downloaded_file, DownloadCandidate,
    DownloadFileSpec, DownloadOutcome, TaskControl, BAIDU_DLINK_USER_AGENT,
};
use crate::pipeline::extractor::{
    detect_archive_magic, discover_archive_groups, extract_and_organize, find_7z_executable,
    find_audio_files, inspect_and_validate_archive, render_folder_template,
    sanitize_windows_filename, should_use_cp936_for_zip, validate_archive_entry_path,
    ArchiveEntryInfo, ArchiveKind, ExtractionOptions,
};
use crate::pipeline::manager::{extract_pwd_from_share_url, task_work_dir, PipelineManager};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Helper: invoke real `7z.exe` to create test archives cleanly without flashing a console window.
fn run_7z_pack(seven_z: &Path, args: &[&str], cwd: &Path) {
    let mut cmd = Command::new(seven_z);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd.output().expect("failed to run 7z.exe to create test archive");
    assert!(
        out.status.success(),
        "7z pack failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Helper: build a minimal valid uncompressed ZIP file in memory with an arbitrary
/// entry filename (allowing us to construct a real Zip-Slip `../evil.flac` archive!).
fn create_raw_zip_with_entry(zip_path: &Path, entry_name: &str, data: &[u8]) {
    let name_bytes = entry_name.as_bytes();
    let crc = crc32_simple(data);
    let size = data.len() as u32;
    let name_len = name_bytes.len() as u16;

    let mut buf: Vec<u8> = Vec::new();
    // Local file header
    buf.extend_from_slice(&0x04034b50u32.to_le_bytes());
    buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
    buf.extend_from_slice(&0u16.to_le_bytes()); // flags
    buf.extend_from_slice(&0u16.to_le_bytes()); // compression = store
    buf.extend_from_slice(&0u16.to_le_bytes()); // mod time
    buf.extend_from_slice(&0u16.to_le_bytes()); // mod date
    buf.extend_from_slice(&crc.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&name_len.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
    buf.extend_from_slice(name_bytes);
    buf.extend_from_slice(data);

    let cd_offset = buf.len() as u32;
    // Central directory header
    buf.extend_from_slice(&0x02014b50u32.to_le_bytes());
    buf.extend_from_slice(&20u16.to_le_bytes()); // version made by
    buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
    buf.extend_from_slice(&0u16.to_le_bytes()); // flags
    buf.extend_from_slice(&0u16.to_le_bytes()); // compression
    buf.extend_from_slice(&0u16.to_le_bytes()); // mod time
    buf.extend_from_slice(&0u16.to_le_bytes()); // mod date
    buf.extend_from_slice(&crc.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&name_len.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
    buf.extend_from_slice(&0u16.to_le_bytes()); // comment len
    buf.extend_from_slice(&0u16.to_le_bytes()); // disk start
    buf.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
    buf.extend_from_slice(&0u32.to_le_bytes()); // external attrs
    buf.extend_from_slice(&0u32.to_le_bytes()); // local header offset
    buf.extend_from_slice(name_bytes);

    let cd_size = (buf.len() as u32) - cd_offset;
    // End of central directory
    buf.extend_from_slice(&0x06054b50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());

    fs::write(zip_path, buf).unwrap();
}

fn crc32_simple(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

// =============================================================================
// 1. Folder Template Rendering & Windows Path Sanitization
// =============================================================================

#[test]
fn folder_template_and_windows_sanitization() {
    assert_eq!(
        sanitize_windows_filename("AC/DC: Back*In?Black<>|\"...  "),
        "AC_DC - Back_In_Black____"
    );
    assert_eq!(sanitize_windows_filename("CON"), "CON_");
    assert_eq!(sanitize_windows_filename("nul.flac"), "nul.flac_");
    assert_eq!(sanitize_windows_filename("COM9"), "COM9_");
    assert_eq!(sanitize_windows_filename("   ...  "), "HiRes_Album");

    let rendered = render_folder_template(
        "{artist} - {album} [{format}]",
        "陈奕迅",
        "H3M: 24bit/96kHz?",
        "FLAC 24-96",
    );
    assert_eq!(
        rendered,
        PathBuf::from("陈奕迅 - H3M - 24bit_96kHz_ [FLAC 24-96]")
    );

    // Empty optional placeholders should not leave dangling brackets or leading hyphens
    let no_format = render_folder_template("{artist} - {album} [{format}]", "", "DSD Master", "");
    assert_eq!(no_format, PathBuf::from("DSD Master"));

    // Multi-level folder templates are supported & sanitized per segment
    let nested = render_folder_template("{artist}/{album} [{format}]", "Miles Davis", "Kind of Blue", "DSD64");
    assert_eq!(
        nested,
        PathBuf::from("Miles Davis").join("Kind of Blue [DSD64]")
    );
}

// =============================================================================
// 2. Multi-Volume Archive Grouping
// =============================================================================

#[test]
fn multi_volume_archive_grouping_avoids_duplicate_extraction() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();

    // Group 1: .part1.rar + .part2.rar + .part3.rar
    fs::write(dir.join("AlbumA.part1.rar"), b"Rar!\x1A\x07\x01\x00dummy1").unwrap();
    fs::write(dir.join("AlbumA.part2.rar"), b"dummy2").unwrap();
    fs::write(dir.join("AlbumA.part3.rar"), b"dummy3").unwrap();

    // Group 2: .7z.001 + .7z.002 + .7z.003
    fs::write(dir.join("AlbumB.7z.001"), b"\x37\x7A\xBC\xAF\x27\x1Cdummy1").unwrap();
    fs::write(dir.join("AlbumB.7z.002"), b"dummy2").unwrap();
    fs::write(dir.join("AlbumB.7z.003"), b"dummy3").unwrap();

    // Group 3: .z01 + .z02 + .zip
    fs::write(dir.join("AlbumC.z01"), b"PK\x07\x08dummy1").unwrap();
    fs::write(dir.join("AlbumC.z02"), b"dummy2").unwrap();
    fs::write(dir.join("AlbumC.zip"), b"PK\x03\x04dummy3").unwrap();

    // Group 4: legacy .rar + .r00 + .r01
    fs::write(dir.join("AlbumD.rar"), b"Rar!\x1A\x07\x00dummy").unwrap();
    fs::write(dir.join("AlbumD.r00"), b"dummy_r00").unwrap();
    fs::write(dir.join("AlbumD.r01"), b"dummy_r01").unwrap();

    // Non-archives & temp files must be ignored
    fs::write(dir.join("unfinished.7z.part"), b"\x37\x7A\xBC\xAF\x27\x1C").unwrap();
    fs::write(dir.join("unfinished.7z.meta.json"), b"{}").unwrap();
    fs::write(dir.join("notes.txt"), b"hello").unwrap();

    let groups = discover_archive_groups(dir).unwrap();
    assert_eq!(groups.len(), 4, "Expected exactly 4 grouped archive sets, got: {groups:?}");

    let g_a = groups
        .iter()
        .find(|g| g.primary_volume.file_name().unwrap() == "AlbumA.part1.rar")
        .expect("AlbumA.part1.rar should be primary");
    assert_eq!(g_a.all_volumes.len(), 3);
    assert_eq!(g_a.kind, ArchiveKind::Rar);

    let g_b = groups
        .iter()
        .find(|g| g.primary_volume.file_name().unwrap() == "AlbumB.7z.001")
        .expect("AlbumB.7z.001 should be primary");
    assert_eq!(g_b.all_volumes.len(), 3);
    assert_eq!(g_b.kind, ArchiveKind::SevenZip);

    let g_c = groups
        .iter()
        .find(|g| g.primary_volume.file_name().unwrap() == "AlbumC.zip")
        .expect("AlbumC.zip should be primary for .z01+.zip");
    assert_eq!(g_c.all_volumes.len(), 3);
    assert_eq!(g_c.kind, ArchiveKind::Zip);

    let g_d = groups
        .iter()
        .find(|g| g.primary_volume.file_name().unwrap() == "AlbumD.rar")
        .expect("AlbumD.rar should be primary for .rar+.r00");
    assert_eq!(g_d.all_volumes.len(), 3);
    assert_eq!(g_d.kind, ArchiveKind::Rar);
}

// =============================================================================
// 3. Magic-Byte Archive Detection (including disguised extensions)
// =============================================================================

#[test]
fn magic_byte_archive_detection_for_disguised_files() {
    let tmp = TempDir::new().unwrap();

    let zip_disguised = tmp.path().join("mystery_album.dat");
    fs::write(&zip_disguised, [0x50, 0x4B, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00]).unwrap();
    assert_eq!(detect_archive_magic(&zip_disguised), Some(ArchiveKind::Zip));

    let rar_disguised = tmp.path().join("album_renamed.bin");
    fs::write(&rar_disguised, [0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x01, 0x00]).unwrap();
    assert_eq!(detect_archive_magic(&rar_disguised), Some(ArchiveKind::Rar));

    let sz_disguised = tmp.path().join("no_extension_archive");
    fs::write(&sz_disguised, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0x00, 0x04]).unwrap();
    assert_eq!(detect_archive_magic(&sz_disguised), Some(ArchiveKind::SevenZip));

    // Real FLAC header must NOT be detected as an archive
    let real_flac = tmp.path().join("01.flac");
    fs::write(&real_flac, b"fLaC\x00\x00\x00\x22").unwrap();
    assert_eq!(detect_archive_magic(&real_flac), None);

    // .docx is ZIP-based but explicitly ignored so documents aren't extracted
    let docx = tmp.path().join("booklet.docx");
    fs::write(&docx, [0x50, 0x4B, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00]).unwrap();

    let groups = discover_archive_groups(tmp.path()).unwrap();
    assert_eq!(groups.len(), 3);
    assert!(groups.iter().any(|g| g.primary_volume == zip_disguised));
    assert!(groups.iter().any(|g| g.primary_volume == rar_disguised));
    assert!(groups.iter().any(|g| g.primary_volume == sz_disguised));
}

// =============================================================================
// 4. Zip-Slip / Path Traversal Rejection (Unit + Real 7z.exe Inspection)
// =============================================================================

#[test]
fn zip_slip_path_traversal_is_rejected() {
    // Valid safe relative paths
    assert!(validate_archive_entry_path("01 - Track.flac").is_ok());
    assert!(validate_archive_entry_path("Disc 1/02. 蓝雨.flac").is_ok());
    assert!(validate_archive_entry_path("Album..Live/track.dsf").is_ok());

    // Malicious traversal / absolute / drive / UNC paths
    assert!(validate_archive_entry_path("../evil.flac").is_err());
    assert!(validate_archive_entry_path("a/b/../../../evil.exe").is_err());
    assert!(validate_archive_entry_path(r"a\..\..\evil.dll").is_err());
    assert!(validate_archive_entry_path("/etc/passwd").is_err());
    assert!(validate_archive_entry_path(r"\\attacker\share\payload.exe").is_err());
    assert!(validate_archive_entry_path(r"C:\Windows\System32\evil.dll").is_err());
    assert!(validate_archive_entry_path("subdir/D:evil.txt").is_err());
    assert!(validate_archive_entry_path("track\0.flac").is_err());

    // End-to-end verification with real 7z.exe inspecting a crafted malicious ZIP
    let seven_z = find_7z_executable(None).expect("7z.exe must be available");
    let tmp = TempDir::new().unwrap();
    let evil_zip = tmp.path().join("evil_traversal.zip");
    create_raw_zip_with_entry(&evil_zip, "../../escaped_outside.flac", b"fLaC_evil");

    let err = inspect_and_validate_archive(&seven_z, &evil_zip, None)
        .expect_err("Real 7z inspection MUST reject Zip-Slip archive");
    assert!(
        matches!(err, AppError::SecurityViolation(_)),
        "Expected SecurityViolation, got: {err:?}"
    );
}

#[test]
fn cp936_legacy_zip_detection_heuristics() {
    let utf8_entries = vec![ArchiveEntryInfo {
        path: "陈奕迅/01.flac".to_string(),
        is_dir: false,
        encrypted: false,
        characteristics: "UTF8".to_string(),
    }];
    assert!(!should_use_cp936_for_zip(&utf8_entries));

    let unicode_path_extra_entries = vec![ArchiveEntryInfo {
        path: "陈奕迅/01.flac".to_string(),
        is_dir: false,
        encrypted: false,
        characteristics: "NTFS UP".to_string(),
    }];
    assert!(!should_use_cp936_for_zip(&unicode_path_extra_entries));

    let ascii_legacy_entries = vec![ArchiveEntryInfo {
        path: "Eason Chan/01 - Track.flac".to_string(),
        is_dir: false,
        encrypted: false,
        characteristics: "".to_string(),
    }];
    assert!(!should_use_cp936_for_zip(&ascii_legacy_entries));

    let garbled_entries = vec![ArchiveEntryInfo {
        path: "┬┼╬╚/01.flac".to_string(),
        is_dir: false,
        encrypted: false,
        characteristics: "".to_string(),
    }];
    assert!(should_use_cp936_for_zip(&garbled_entries));

    let halfwidth_katakana_entries = vec![ArchiveEntryInfo {
        path: "ｱﾙﾊﾞﾑ/01.flac".to_string(),
        is_dir: false,
        encrypted: false,
        characteristics: "".to_string(),
    }];
    assert!(should_use_cp936_for_zip(&halfwidth_katakana_entries));

    let cp950_oem_mojibake_cjk_entries = vec![ArchiveEntryInfo {
        path: "嚚娍/01.flac".to_string(),
        is_dir: false,
        encrypted: false,
        characteristics: "".to_string(),
    }];
    assert!(should_use_cp936_for_zip(&cp950_oem_mojibake_cjk_entries));
}

// =============================================================================
// 5. Real `7z.exe` End-to-End Encrypted Extraction, Wrong Password & Cleanup
// =============================================================================

#[tokio::test]
async fn real_7z_encrypted_extraction_pipeline_end_to_end() {
    let seven_z = find_7z_executable(None).expect("bundled or installed 7z.exe must exist");
    let tmp = TempDir::new().unwrap();

    // Prepare dummy album inside a redundant single wrapper folder to verify flattening too
    let src_dir = tmp.path().join("pack_src");
    let inner_wrapper = src_dir.join("RedundantWrapperDir");
    fs::create_dir_all(&inner_wrapper).unwrap();
    let dummy_flac_bytes = b"fLaC\x00\x00\x00\x22_DUMMY_HIRES_AUDIO_PAYLOAD_24BIT_192KHZ";
    fs::write(inner_wrapper.join("01 - HiRes Demo.flac"), dummy_flac_bytes).unwrap();
    fs::write(inner_wrapper.join("cover.jpg"), b"\xFF\xD8\xFF\xE0dummy_jpeg").unwrap();

    let target_root = tmp.path().join("MusicLibrary");
    fs::create_dir_all(&target_root).unwrap();

    // Create a Task in an in-memory SQLite DB with WRONG initial password
    let db = Database::new_in_memory().unwrap();
    let baidu = BaiduService::new(db.clone()).unwrap();
    let manager = PipelineManager::new(db.clone(), baidu);

    let imported_dirs: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let imported_clone = Arc::clone(&imported_dirs);
    manager.set_import_hook(Arc::new(move |dir: PathBuf| {
        imported_clone.lock().unwrap().push(dir);
        Ok(())
    }));

    let now = Utc::now().timestamp();
    let task_id = "task_real_7z_e2e".to_string();
    let mut task = DownloadTask {
        id: task_id.clone(),
        album_id: "alb_001".to_string(),
        album_title: "Kind of Blue: Remaster?".to_string(),
        artist: "Miles Davis".to_string(),
        cover_url: String::new(),
        format_badge: "FLAC 24-192".to_string(),
        share_url: "https://pan.baidu.com/s/1TestShare?pwd=hifi".to_string(),
        share_pwd: Some("hifi".to_string()),
        unzip_password: Some("WRONG_PWD".to_string()),
        target_dir: target_root.to_string_lossy().to_string(),
        output_dir: None,
        stage: TaskStage::Verifying,
        progress: 100.0,
        speed_bytes_per_sec: 0,
        downloaded_bytes: 1024,
        total_bytes: 1024,
        eta_seconds: None,
        message: String::new(),
        error_detail: None,
        cloud_temp_path: None,
        local_archive_paths: Vec::new(),
        selected_fs_ids: None,
        selected_track_names: None,
        sync_to_dap: false,
        dap_synced: false,
        created_at: now,
        updated_at: now,
    };

    let work_dir = task_work_dir(&task);
    fs::create_dir_all(&work_dir).unwrap();
    let archive_path = work_dir.join("MilesDavis_HiRes.7z");

    // Pack real AES-256 encrypted `.7z` with header encryption (`-mhe=on`) and password `hires2026`
    run_7z_pack(
        &seven_z,
        &[
            "a",
            "-t7z",
            "-phires2026",
            "-mhe=on",
            archive_path.to_str().unwrap(),
            "RedundantWrapperDir",
        ],
        &src_dir,
    );
    assert!(archive_path.is_file());

    task.local_archive_paths = vec![archive_path.to_string_lossy().to_string()];
    db.upsert_task(&task).unwrap();

    // Step A: Run extraction with WRONG password -> must enter NeedPassword & KEEP original archive!
    let after_wrong = manager.run_local_extraction_stage(&task_id).await.unwrap();
    assert_eq!(after_wrong.stage, TaskStage::NeedPassword);
    assert!(
        archive_path.is_file(),
        "Original archive MUST NOT be deleted on WrongArchivePassword"
    );
    assert!(imported_dirs.lock().unwrap().is_empty());

    // Also test direct extractor error variant explicitly
    let direct_err = extract_and_organize(
        &ExtractionOptions {
            archive_dir: work_dir.clone(),
            target_root_dir: target_root.clone(),
            folder_template: "{artist} - {album} [{format}]".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            format_badge: "FLAC".to_string(),
            password: Some("BAD_PASS".to_string()),
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    );
    assert!(matches!(direct_err, Err(AppError::WrongArchivePassword(_))));
    assert!(archive_path.is_file());

    // Step B: Update task with CORRECT password and re-run extraction!
    let mut updated_task = db.get_task(&task_id).unwrap().unwrap();
    updated_task.unzip_password = Some("hires2026".to_string());
    db.upsert_task(&updated_task).unwrap();

    let after_ok = manager.run_local_extraction_stage(&task_id).await.unwrap();
    assert_eq!(after_ok.stage, TaskStage::Completed);
    assert_eq!(after_ok.progress, 100.0);

    let out_dir = PathBuf::from(after_ok.output_dir.expect("output_dir should be set"));
    assert!(out_dir.is_dir());
    // Sanitized folder name (`:` -> ` - `, `?` -> `_`)
    assert_eq!(
        out_dir.file_name().unwrap().to_string_lossy(),
        "Miles Davis - Kind of Blue - Remaster_ [FLAC 24-192]"
    );

    // Flattened single wrapper folder -> `01 - HiRes Demo.flac` sits directly in `out_dir`!
    let extracted_flac = out_dir.join("01 - HiRes Demo.flac");
    assert!(extracted_flac.is_file(), "Flattened FLAC file should exist");
    assert_eq!(fs::read(&extracted_flac).unwrap(), dummy_flac_bytes);

    // Original archive deleted because audio verification succeeded & auto_delete_archives == true
    assert!(
        !archive_path.exists(),
        "Original archive should be cleaned up after verified audio extraction"
    );

    // Library auto-import hook must have been invoked with exact `output_dir`
    let imported = imported_dirs.lock().unwrap();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0], out_dir);
}

#[test]
fn real_7z_nested_archive_and_no_audio_archive_preservation() {
    let seven_z = find_7z_executable(None).expect("7z.exe must exist");
    let tmp = TempDir::new().unwrap();

    // --- Part 1: 1-level nested archive (outer.zip -> inner.7z -> 01.flac) ---
    let inner_src = tmp.path().join("inner_src");
    fs::create_dir_all(&inner_src).unwrap();
    fs::write(inner_src.join("01.flac"), b"fLaC_nested_payload").unwrap();

    let outer_src = tmp.path().join("outer_src");
    fs::create_dir_all(&outer_src).unwrap();
    let inner_7z = outer_src.join("disc1.7z");
    run_7z_pack(&seven_z, &["a", "-t7z", inner_7z.to_str().unwrap(), "01.flac"], &inner_src);

    let dl_dir = tmp.path().join("dl_nested");
    fs::create_dir_all(&dl_dir).unwrap();
    let outer_zip = dl_dir.join("outer_album.zip");
    run_7z_pack(
        &seven_z,
        &["a", "-tzip", outer_zip.to_str().unwrap(), "disc1.7z"],
        &outer_src,
    );

    let out_root = tmp.path().join("out_nested");
    let res = extract_and_organize(
        &ExtractionOptions {
            archive_dir: dl_dir.clone(),
            target_root_dir: out_root,
            folder_template: "{artist} - {album}".to_string(),
            artist: "TestArtist".to_string(),
            album: "NestedAlbum".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    )
    .expect("nested extraction should succeed");

    assert_eq!(res.audio_file_count, 1);
    assert_eq!(find_audio_files(&res.output_dir).len(), 1);
    assert!(!res.output_dir.join("disc1.7z").exists());
    assert!(!outer_zip.exists());

    // --- Part 2: Archive with NO audio files must fail and PRESERVE archive ---
    let no_audio_src = tmp.path().join("no_audio_src");
    fs::create_dir_all(&no_audio_src).unwrap();
    fs::write(no_audio_src.join("readme.txt"), b"just text, no audio").unwrap();

    let no_audio_dl = tmp.path().join("dl_no_audio");
    fs::create_dir_all(&no_audio_dl).unwrap();
    let text_zip = no_audio_dl.join("booklet_only.zip");
    run_7z_pack(
        &seven_z,
        &["a", "-tzip", text_zip.to_str().unwrap(), "readme.txt"],
        &no_audio_src,
    );

    let err = extract_and_organize(
        &ExtractionOptions {
            archive_dir: no_audio_dl,
            target_root_dir: tmp.path().join("out_no_audio"),
            folder_template: "{album}".to_string(),
            artist: "None".to_string(),
            album: "NoAudio".to_string(),
            format_badge: "TXT".to_string(),
            password: None,
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    );
    assert!(err.is_err());
    assert!(
        text_zip.is_file(),
        "Archive MUST be preserved if zero audio files were verified"
    );
}

// =============================================================================
// 6. Resumable Downloader: HTTP Range Resume, User-Agent, 401 Refresh, MD5 & Disk Check
// =============================================================================

#[tokio::test]
async fn resumable_downloader_range_resume_user_agent_and_401_refresh() {
    let payload: Vec<u8> = (0..65_536u32).map(|i| (i % 251) as u8).collect();
    let payload_for_srv = Arc::new(payload.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let saw_baidu_ua = Arc::new(AtomicUsize::new(0));
    let saw_range_header = Arc::new(AtomicUsize::new(0));
    let saw_refreshed_token = Arc::new(AtomicUsize::new(0));

    let ua_c = Arc::clone(&saw_baidu_ua);
    let range_c = Arc::clone(&saw_range_header);
    let tok_c = Arc::clone(&saw_refreshed_token);

    let server_task = tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut req_buf = vec![0u8; 4096];
            let n = sock.read(&mut req_buf).await.unwrap_or(0);
            let req_str = String::from_utf8_lossy(&req_buf[..n]).to_string();

            if req_str
                .to_ascii_lowercase()
                .contains(&format!("user-agent: {}", BAIDU_DLINK_USER_AGENT))
            {
                ua_c.fetch_add(1, Ordering::SeqCst);
            }

            // First request with `expired_tok` receives HTTP 401 to test auto-refresh
            if req_str.contains("access_token=expired_tok") {
                let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
                continue;
            }

            if req_str.contains("access_token=fresh_tok") {
                tok_c.fetch_add(1, Ordering::SeqCst);
            }

            // Parse `Range: bytes=<start>-`
            let mut start_offset: usize = 0;
            for line in req_str.lines() {
                if let Some(rest) = line.strip_prefix("Range: bytes=").or_else(|| line.strip_prefix("range: bytes=")) {
                    if let Some(num_str) = rest.split('-').next() {
                        if let Ok(off) = num_str.trim().parse::<usize>() {
                            start_offset = off;
                            range_c.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
            }

            let slice = &payload_for_srv[start_offset..];
            let header = if start_offset > 0 {
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    slice.len(),
                    start_offset,
                    payload_for_srv.len() - 1,
                    payload_for_srv.len()
                )
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                )
            };
            let _ = sock.write_all(header.as_bytes()).await;
            let _ = sock.write_all(slice).await;
            break;
        }
    });

    let tmp = TempDir::new().unwrap();
    let work_dir = tmp.path().join("dl");
    fs::create_dir_all(&work_dir).unwrap();

    // Seed first 20,000 bytes in `.part` to simulate resuming an interrupted download!
    let final_path = work_dir.join("album.7z");
    let part_path = PathBuf::from(format!("{}.part", final_path.display()));
    {
        let mut f = File::create(&part_path).unwrap();
        f.write_all(&payload[..20_000]).unwrap();
    }

    // Compute real MD5 of full payload
    let tmp_full = tmp.path().join("expected.bin");
    fs::write(&tmp_full, &payload).unwrap();
    let expected_md5 = compute_file_md5(&tmp_full).unwrap();
    assert!(is_standard_md5_hex(&expected_md5));

    let spec = DownloadFileSpec {
        fs_id: 42,
        filename: "album.7z".to_string(),
        relative_path: "album.7z".to_string(),
        dlink: format!("http://{addr}/file/42?fid=42"),
        size: payload.len() as u64,
        md5: Some(expected_md5.clone()),
        candidate_urls: Vec::new(),
    };

    let client = Client::new();
    let ctrl = Arc::new(TaskControl::new());

    let outcome = download_files_resumable(
        &client,
        &work_dir,
        &[spec],
        ctrl,
        || async { Ok("expired_tok".to_string()) },
        || async { Ok("fresh_tok".to_string()) },
        |_| {},
    )
    .await
    .expect("resumable download with 401 refresh + Range resume must succeed");

    let _ = server_task.await;

    assert_eq!(outcome, DownloadOutcome::Completed(vec![final_path.clone()]));
    assert!(saw_baidu_ua.load(Ordering::SeqCst) >= 2, "Must send User-Agent: pan.baidu.com");
    assert!(saw_range_header.load(Ordering::SeqCst) >= 1, "Must send Range: bytes=20000-");
    assert_eq!(saw_refreshed_token.load(Ordering::SeqCst), 1, "Must retry with refreshed token");
    assert_eq!(fs::read(&final_path).unwrap(), payload);
    assert!(!part_path.exists());

    // Verify non-standard Baidu chunk-hash MD5 does not fail verification
    assert!(verify_downloaded_file(&final_path, payload.len() as u64, Some("chunk-hash-not-32-hex"), false).is_ok());
    // Verify corrupted 32-hex MD5 fails for small files
    assert!(verify_downloaded_file(&final_path, payload.len() as u64, Some("00000000000000000000000000000000"), false).is_err());
}

#[test]
fn disk_space_preflight_dlink_url_and_baidu_json_parsing() {
    let tmp = TempDir::new().unwrap();
    // Small download must pass Windows GetDiskFreeSpaceExW check
    assert!(check_disk_space_for_download(tmp.path(), 1024 * 1024).is_ok());
    // Absurdly huge download must be rejected with DiskSpaceInsufficient
    let huge = check_disk_space_for_download(tmp.path(), u64::MAX / 4);
    assert!(matches!(huge, Err(AppError::DiskSpaceInsufficient { .. })));

    assert_eq!(
        build_dlink_url("https://d.pcs.baidu.com/file/abc?fid=1", "tok+1"),
        "https://d.pcs.baidu.com/file/abc?fid=1&access_token=tok%2B1"
    );
    assert_eq!(
        build_dlink_url("https://d.pcs.baidu.com/file/abc", "tok"),
        "https://d.pcs.baidu.com/file/abc?access_token=tok"
    );
    assert_eq!(
        extract_pwd_from_share_url("https://pan.baidu.com/s/1XyZ?pwd=8k9p#list"),
        Some("8k9p".to_string())
    );

    // OAuth URL & Baidu filemetas parsing verification
    let auth_url = BaiduOAuthClient::build_authorize_url(
        "demoKey",
        "http://127.0.0.1:9999/baidu/callback",
        Some("st1"),
    );
    assert!(auth_url.contains("client_id=demoKey"));
    assert!(auth_url.contains("scope=basic,netdisk"));

    let metas = parse_file_metas_response(
        r#"{"errno":0,"list":[{"fs_id":777,"filename":"DSD64.7z","path":"/apps/HiResDesk/DSD64.7z","size":2048,"md5":"9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d","dlink":"https://d.pcs.baidu.com/file/777","isdir":0}]}"#,
    )
    .unwrap();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].fs_id, 777);
    assert_eq!(metas[0].dlink.as_deref(), Some("https://d.pcs.baidu.com/file/777"));
}

// =============================================================================
// 7. Parallel Multi-Connection Range Downloader (>= 4 MiB) & Segmented Resume
// =============================================================================

#[tokio::test]
async fn parallel_multi_connection_range_download_and_segmented_checkpoint_resume() {
    use crate::pipeline::downloader::{SegmentState, SegmentedCheckpoint};

    // 5 MiB deterministic payload (>= 4 MiB threshold triggers 6-connection parallel engine)
    let total_len: usize = 5 * 1024 * 1024;
    let payload: Vec<u8> = (0..total_len)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(i >> 11)) & 0xFF) as u8)
        .collect();
    let payload_srv = Arc::new(payload.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let range_requests = Arc::new(AtomicUsize::new(0));
    let range_req_clone = Arc::clone(&range_requests);

    let server_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let data = Arc::clone(&payload_srv);
            let counter = Arc::clone(&range_req_clone);
            tokio::spawn(async move {
                let mut req_buf = vec![0u8; 4096];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let mut start: usize = 0;
                let mut end: usize = data.len() - 1;
                let mut has_range = false;

                for line in req_str.lines() {
                    if let Some(rest) = line
                        .strip_prefix("Range: bytes=")
                        .or_else(|| line.strip_prefix("range: bytes="))
                    {
                        let parts: Vec<&str> = rest.trim().split('-').collect();
                        if let Some(s_ok) = parts.first().and_then(|s| s.parse::<usize>().ok()) {
                            start = s_ok.min(data.len() - 1);
                            has_range = true;
                        }
                        if let Some(e_ok) = parts
                            .get(1)
                            .filter(|e| !e.is_empty())
                            .and_then(|e| e.parse::<usize>().ok())
                        {
                            end = e_ok.min(data.len() - 1);
                        }
                    }
                }

                if has_range {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let slice = &data[start..=end];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                        slice.len(),
                        start,
                        end,
                        data.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(slice).await;
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&data).await;
                }
            });
        }
    });

    let tmp = TempDir::new().unwrap();
    let work_dir = tmp.path().join("parallel_dl");
    fs::create_dir_all(&work_dir).unwrap();

    // Pre-populate `.part` + `.seg.json` with segment 0 already completed (1 MiB) to verify segmented resume!
    let final_path = work_dir.join("hires_dsd.7z");
    let part_path = PathBuf::from(format!("{}.part", final_path.display()));
    let seg_path = PathBuf::from(format!("{}.seg.json", final_path.display()));
    {
        let f = File::create(&part_path).unwrap();
        f.set_len(total_len as u64).unwrap();
        let mut f_write = OpenOptions::new().write(true).open(&part_path).unwrap();
        f_write.write_all(&payload[..1024 * 1024]).unwrap();
    }
    let pre_checkpoint = SegmentedCheckpoint {
        fs_id: 9001,
        total_size: total_len as u64,
        segments: vec![
            SegmentState {
                start: 0,
                end: 1024 * 1024 - 1,
                current: 1024 * 1024, // already completed!
            },
            SegmentState {
                start: 1024 * 1024,
                end: 2 * 1024 * 1024 - 1,
                current: 1024 * 1024,
            },
            SegmentState {
                start: 2 * 1024 * 1024,
                end: 3 * 1024 * 1024 - 1,
                current: 2 * 1024 * 1024,
            },
            SegmentState {
                start: 3 * 1024 * 1024,
                end: 4 * 1024 * 1024 - 1,
                current: 3 * 1024 * 1024,
            },
            SegmentState {
                start: 4 * 1024 * 1024,
                end: (total_len - 1) as u64,
                current: 4 * 1024 * 1024,
            },
        ],
        updated_at: Utc::now().to_rfc3339(),
    };
    fs::write(&seg_path, serde_json::to_string(&pre_checkpoint).unwrap()).unwrap();

    // Pass a fake Baidu slice-combined 32-hex MD5 that does NOT match whole-file MD5:
    // because file > 4 MiB, `verify_downloaded_file(..., strict_md5 = false)` must fast-pass exact size!
    let spec = DownloadFileSpec {
        fs_id: 9001,
        filename: "hires_dsd.7z".to_string(),
        relative_path: "hires_dsd.7z".to_string(),
        dlink: format!("http://{addr}/pcs/9001"),
        size: total_len as u64,
        md5: Some("11112222333344445555666677778888".to_string()),
        candidate_urls: Vec::new(),
    };

    let client = Client::new();
    let ctrl = Arc::new(TaskControl::new());

    let outcome = download_files_resumable(
        &client,
        &work_dir,
        &[spec],
        ctrl,
        || async { Ok("valid_tok".to_string()) },
        || async { Ok("valid_tok".to_string()) },
        |_| {},
    )
    .await
    .expect("6-connection parallel Range download must succeed");

    server_handle.abort();

    assert_eq!(outcome, DownloadOutcome::Completed(vec![final_path.clone()]));
    assert_eq!(
        range_requests.load(Ordering::SeqCst),
        4,
        "Expected exact 4 remaining 1-MiB segments requested via parallel Range (skipping pre-completed segment 0)"
    );
    assert_eq!(fs::read(&final_path).unwrap(), payload);
    assert!(!part_path.exists());
    assert!(!seg_path.exists());
}

#[test]
fn light_progress_update_preserves_encrypted_passwords_without_dpapi_churn() {
    let db = Database::new_in_memory().unwrap();
    let now = Utc::now().timestamp();
    let mut task = DownloadTask {
        id: "task_light_01".to_string(),
        album_id: "alb_99".to_string(),
        album_title: "Audiophile Test".to_string(),
        artist: "Test Artist".to_string(),
        cover_url: String::new(),
        format_badge: "DSD256".to_string(),
        share_url: "https://pan.baidu.com/s/1LightTest?pwd=abcd".to_string(),
        share_pwd: Some("abcd".to_string()),
        unzip_password: Some("cnhifi_secret_2026".to_string()),
        target_dir: r"C:\Music".to_string(),
        output_dir: None,
        stage: TaskStage::Downloading,
        progress: 10.0,
        speed_bytes_per_sec: 1_000_000,
        downloaded_bytes: 100,
        total_bytes: 1000,
        eta_seconds: Some(10),
        message: "正在下载".to_string(),
        error_detail: None,
        cloud_temp_path: Some("/apps/HiResDesk/.tmp/task_light_01".to_string()),
        local_archive_paths: Vec::new(),
        selected_fs_ids: None,
        selected_track_names: None,
        sync_to_dap: false,
        dap_synced: false,
        created_at: now,
        updated_at: now,
    };

    db.upsert_task(&task).unwrap();

    // Update progress via lightweight hot-path SQL helper
    task.progress = 68.5;
    task.downloaded_bytes = 685;
    task.speed_bytes_per_sec = 25_000_000;
    task.message = "正在高速直链下载 (68.5%)".to_string();
    db.update_task_progress_light(&task).unwrap();

    let reloaded = db.get_task("task_light_01").unwrap().unwrap();
    assert!((reloaded.progress - 68.5).abs() < 0.01);
    assert_eq!(reloaded.downloaded_bytes, 685);
    assert_eq!(reloaded.speed_bytes_per_sec, 25_000_000);
    // DPAPI-encrypted passwords must remain completely intact!
    assert_eq!(reloaded.share_pwd.as_deref(), Some("abcd"));
    assert_eq!(
        reloaded.unzip_password.as_deref(),
        Some("cnhifi_secret_2026")
    );
}

// =============================================================================
// 8. HTTP/1.1 Parallel Range + 302 CDN URL Reuse + 403 Refresh + Tail Stealing + Multi-File
// =============================================================================

#[tokio::test]
async fn http1_parallel_range_302_cdn_url_reuse_and_403_refresh() {
    use std::time::Duration;

    // 6 MiB payload (>= 4 MiB triggers parallel segmented engine with 8 segments of 768 KiB)
    let total_len: usize = 6 * 1024 * 1024;
    let payload: Vec<u8> = (0..total_len)
        .map(|i| ((i.wrapping_mul(17).wrapping_add(i >> 9)) & 0xFF) as u8)
        .collect();
    let payload_cdn = Arc::new(payload.clone());

    let cdn_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cdn_addr = cdn_listener.local_addr().unwrap();

    let dlink_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dlink_addr = dlink_listener.local_addr().unwrap();

    let dlink_hits = Arc::new(AtomicUsize::new(0));
    let cdn_hits = Arc::new(AtomicUsize::new(0));
    let injected_403 = Arc::new(AtomicUsize::new(0));

    // Entry dlink server: returns 302 Found -> edge CDN URL with incrementing `sig=vN`
    let dlink_hits_srv = Arc::clone(&dlink_hits);
    let dlink_srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = dlink_listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&dlink_hits_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let seq = hits.fetch_add(1, Ordering::SeqCst) + 1;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{cdn_addr}/edge/track.flac?sig=v{seq}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    // Edge CDN server: serves Range requests directly; triggers one 403 on the 3rd request for `sig=v1`
    // to verify automatic CDN URL re-resolution via dlink!
    let cdn_hits_srv = Arc::clone(&cdn_hits);
    let inj_403_srv = Arc::clone(&injected_403);
    let cdn_srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = cdn_listener.accept().await else {
                break;
            };
            let data = Arc::clone(&payload_cdn);
            let hits = Arc::clone(&cdn_hits_srv);
            let inj = Arc::clone(&inj_403_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let hit_no = hits.fetch_add(1, Ordering::SeqCst) + 1;

                // Simulate a single expired CDN signature (403) on hit #3 with sig=v1
                if hit_no == 3 && req.contains("sig=v1") && inj.fetch_add(1, Ordering::SeqCst) == 0 {
                    let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                    return;
                }

                let mut start: usize = 0;
                let mut end: usize = data.len() - 1;
                for line in req.lines() {
                    if let Some(rest) = line
                        .strip_prefix("Range: bytes=")
                        .or_else(|| line.strip_prefix("range: bytes="))
                    {
                        let parts: Vec<&str> = rest.trim().split('-').collect();
                        if let Some(s) = parts.first().and_then(|s| s.parse::<usize>().ok()) {
                            start = s.min(data.len() - 1);
                        }
                        if let Some(e) = parts
                            .get(1)
                            .filter(|s| !s.is_empty())
                            .and_then(|s| s.parse::<usize>().ok())
                        {
                            end = e.min(data.len() - 1);
                        }
                    }
                }
                let slice = &data[start..=end];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    slice.len(),
                    start,
                    end,
                    data.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(slice).await;
            });
        }
    });

    let tmp = TempDir::new().unwrap();
    let work_dir = tmp.path().join("cdn_reuse");
    fs::create_dir_all(&work_dir).unwrap();

    let client = Client::builder()
        .http1_only()
        .pool_max_idle_per_host(32)
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let spec = DownloadFileSpec {
        fs_id: 5005,
        filename: "01 - Track.flac".to_string(),
        relative_path: "01 - Track.flac".to_string(),
        dlink: format!("http://{dlink_addr}/rest/2.0/pcs/file?method=download&fid=5005"),
        size: payload.len() as u64,
        md5: None,
        candidate_urls: Vec::new(),
    };

    let outcome = download_files_resumable(
        &client,
        &work_dir,
        &[spec],
        Arc::new(TaskControl::new()),
        || async { Ok("tok_ok".to_string()) },
        || async { Ok("tok_ok".to_string()) },
        |_| {},
    )
    .await
    .expect("HTTP/1.1 parallel Range with 302 CDN reuse and 403 refresh must succeed");

    dlink_srv.abort();
    cdn_srv.abort();

    let expected_path = work_dir.join("01 - Track.flac");
    assert_eq!(outcome, DownloadOutcome::Completed(vec![expected_path.clone()]));
    assert_eq!(fs::read(&expected_path).unwrap(), payload);

    // 1 initial 302 probe + at most 1 re-resolution after the injected 403 (never 8 separate dlink hits!)
    let total_dlink_hits = dlink_hits.load(Ordering::SeqCst);
    assert!(
        total_dlink_hits <= 2,
        "Expected dlink 302 endpoint to be hit at most twice (initial + 403 refresh), got {total_dlink_hits}"
    );
    assert!(
        cdn_hits.load(Ordering::SeqCst) >= 8,
        "Expected >= 8 direct edge CDN Range hits"
    );
}

#[tokio::test]
async fn dynamic_tail_work_stealing_splits_slow_segment_accurately() {
    use crate::pipeline::downloader::{SegmentState, SegmentedCheckpoint};
    use std::time::Duration;

    // 9 MiB payload with ONE pre-seeded 9 MiB unsplit segment:
    // the server throttles requests starting at offset 0 so idle workers steal halves of the tail!
    let total_len: usize = 9 * 1024 * 1024;
    let payload: Vec<u8> = (0..total_len)
        .map(|i| ((i.wrapping_mul(131).wrapping_add(i >> 7)) & 0xFF) as u8)
        .collect();
    let payload_srv = Arc::new(payload.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let range_count = Arc::new(AtomicUsize::new(0));
    let range_count_srv = Arc::clone(&range_count);

    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let data = Arc::clone(&payload_srv);
            let cnt = Arc::clone(&range_count_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut start: usize = 0;
                let mut end: usize = data.len() - 1;
                for line in req.lines() {
                    if let Some(rest) = line
                        .strip_prefix("Range: bytes=")
                        .or_else(|| line.strip_prefix("range: bytes="))
                    {
                        let parts: Vec<&str> = rest.trim().split('-').collect();
                        if let Some(s) = parts.first().and_then(|s| s.parse::<usize>().ok()) {
                            start = s.min(data.len() - 1);
                        }
                        if let Some(e) = parts
                            .get(1)
                            .filter(|s| !s.is_empty())
                            .and_then(|s| s.parse::<usize>().ok())
                        {
                            end = e.min(data.len() - 1);
                        }
                    }
                }
                cnt.fetch_add(1, Ordering::SeqCst);
                let slice = &data[start..=end];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    slice.len(),
                    start,
                    end,
                    data.len()
                );
                if sock.write_all(hdr.as_bytes()).await.is_err() {
                    return;
                }

                // Throttle offset 0 stream slightly so sibling workers dynamically steal its back half
                if start == 0 {
                    for chunk in slice.chunks(128 * 1024) {
                        if sock.write_all(chunk).await.is_err() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(8)).await;
                    }
                } else {
                    let _ = sock.write_all(slice).await;
                }
            });
        }
    });

    let tmp = TempDir::new().unwrap();
    let work_dir = tmp.path().join("steal_test");
    fs::create_dir_all(&work_dir).unwrap();
    let final_path = work_dir.join("slow_tail.flac");
    let part_path = PathBuf::from(format!("{}.part", final_path.display()));
    let seg_path = PathBuf::from(format!("{}.seg.json", final_path.display()));

    // Seed `.part` + `.seg.json` with a single 9 MiB segment so only tail-stealing can split it
    {
        let f = File::create(&part_path).unwrap();
        f.set_len(total_len as u64).unwrap();
    }
    let cp = SegmentedCheckpoint {
        fs_id: 8080,
        total_size: total_len as u64,
        segments: vec![SegmentState {
            start: 0,
            end: (total_len - 1) as u64,
            current: 0,
        }],
        updated_at: Utc::now().to_rfc3339(),
    };
    fs::write(&seg_path, serde_json::to_string(&cp).unwrap()).unwrap();

    let client = Client::builder().http1_only().build().unwrap();
    let spec = DownloadFileSpec {
        fs_id: 8080,
        filename: "slow_tail.flac".to_string(),
        relative_path: "slow_tail.flac".to_string(),
        dlink: format!("http://{addr}/cdn/8080"),
        size: total_len as u64,
        md5: None,
        candidate_urls: Vec::new(),
    };

    let outcome = download_files_resumable(
        &client,
        &work_dir,
        &[spec],
        Arc::new(TaskControl::new()),
        || async { Ok("tok".to_string()) },
        || async { Ok("tok".to_string()) },
        |_| {},
    )
    .await
    .expect("tail-stealing parallel download must succeed");

    srv.abort();

    assert_eq!(outcome, DownloadOutcome::Completed(vec![final_path.clone()]));
    assert!(
        range_count.load(Ordering::SeqCst) >= 2,
        "Expected dynamic tail work-stealing to spawn >= 2 Range requests, got {}",
        range_count.load(Ordering::SeqCst)
    );
    assert_eq!(
        fs::read(&final_path).unwrap(),
        payload,
        "Final file bytes after dynamic tail work-stealing must match 100% byte-for-byte"
    );
}

#[tokio::test]
async fn multi_file_parallel_download_aggregates_bytes_and_preserves_order() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let payloads: Vec<Vec<u8>> = (0..4usize)
        .map(|idx| {
            (0..(256 * 1024))
                .map(|i| ((i + idx * 37) & 0xFF) as u8)
                .collect()
        })
        .collect();
    let payloads_srv = Arc::new(payloads.clone());

    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let data_list = Arc::clone(&payloads_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let idx: usize = first_line
                    .split("/track/")
                    .nth(1)
                    .and_then(|s| s.split(['?', ' ']).next())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let body = &data_list[idx];
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(body).await;
            });
        }
    });

    let tmp = TempDir::new().unwrap();
    let work_dir = tmp.path().join("multi_tracks");
    let specs: Vec<DownloadFileSpec> = payloads
        .iter()
        .enumerate()
        .map(|(i, p)| DownloadFileSpec {
            fs_id: (100 + i) as u64,
            filename: format!("0{}_track.flac", i + 1),
            relative_path: format!("0{}_track.flac", i + 1),
            dlink: format!("http://{addr}/track/{i}"),
            size: p.len() as u64,
            md5: None,
            candidate_urls: Vec::new(),
        })
        .collect();

    let client = Client::builder().http1_only().build().unwrap();
    let last_bytes = Arc::new(AtomicUsize::new(0));
    let last_bytes_cb = Arc::clone(&last_bytes);

    let outcome = download_files_resumable(
        &client,
        &work_dir,
        &specs,
        Arc::new(TaskControl::new()),
        || async { Ok("tok".to_string()) },
        || async { Ok("tok".to_string()) },
        move |prog| {
            last_bytes_cb.store(prog.downloaded_bytes as usize, Ordering::SeqCst);
        },
    )
    .await
    .expect("multi-file parallel download must succeed");

    srv.abort();

    let DownloadOutcome::Completed(paths) = outcome else {
        panic!("expected Completed");
    };
    assert_eq!(paths.len(), 4);
    for (i, p) in paths.iter().enumerate() {
        assert_eq!(fs::read(p).unwrap(), payloads[i]);
    }
    assert_eq!(last_bytes.load(Ordering::SeqCst), 4 * 256 * 1024);
}

// =============================================================================
// 9. Selective Track Download: DB Migration, Dedup & Archive Track Filtering
// =============================================================================

#[test]
fn db_migration_and_selected_fs_ids_dedup_and_archive_track_filtering() {
    use crate::models::EnqueueTaskRequest;
    use rusqlite::Connection;

    // Part 1: Verify legacy SQLite database without `selected_*` columns migrates smoothly
    let tmp = TempDir::new().unwrap();
    let legacy_db_path = tmp.path().join("legacy.db");
    {
        let conn = Connection::open(&legacy_db_path).unwrap();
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

    let db = Database::open(&legacy_db_path).unwrap();
    let now = Utc::now().timestamp();
    let task = DownloadTask {
        id: "task_sel_01".to_string(),
        album_id: "alb_sel".to_string(),
        album_title: "Selected Album".to_string(),
        artist: "Eason".to_string(),
        cover_url: String::new(),
        format_badge: "FLAC".to_string(),
        share_url: "https://pan.baidu.com/s/1Selected?pwd=abcd".to_string(),
        share_pwd: Some("abcd".to_string()),
        unzip_password: None,
        target_dir: tmp.path().to_string_lossy().to_string(),
        output_dir: None,
        stage: TaskStage::Paused,
        progress: 0.0,
        speed_bytes_per_sec: 0,
        downloaded_bytes: 0,
        total_bytes: 0,
        eta_seconds: None,
        message: String::new(),
        error_detail: None,
        cloud_temp_path: None,
        local_archive_paths: Vec::new(),
        selected_fs_ids: Some(vec![101, 202]),
        selected_track_names: Some(vec!["02. 富士山下".to_string()]),
        sync_to_dap: false,
        dap_synced: false,
        created_at: now,
        updated_at: now,
    };
    db.upsert_task(&task).unwrap();
    let reloaded = db.get_task("task_sel_01").unwrap().unwrap();
    assert_eq!(reloaded.selected_fs_ids, Some(vec![101, 202]));
    assert_eq!(
        reloaded.selected_track_names,
        Some(vec!["02. 富士山下".to_string()])
    );

    // Part 2: Verify archive extraction filters only selected tracks & preserves cover/CUE companions
    let seven_z = find_7z_executable(None).expect("7z.exe must exist");
    let src_dir = tmp.path().join("filter_src");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("01 - 十年.flac"), b"fLaC_track_1").unwrap();
    fs::write(src_dir.join("02 - 富士山下.flac"), b"fLaC_track_2").unwrap();
    fs::write(src_dir.join("03 - 浮夸.flac"), b"fLaC_track_3").unwrap();
    fs::write(src_dir.join("cover.jpg"), b"\xFF\xD8\xFF\xE0cover").unwrap();
    fs::write(src_dir.join("album.cue"), b"REM GENRE Pop\n").unwrap();

    let dl_dir = tmp.path().join("filter_dl");
    fs::create_dir_all(&dl_dir).unwrap();
    let archive = dl_dir.join("eason_album.7z");
    run_7z_pack(
        &seven_z,
        &[
            "a",
            "-t7z",
            archive.to_str().unwrap(),
            "01 - 十年.flac",
            "02 - 富士山下.flac",
            "03 - 浮夸.flac",
            "cover.jpg",
            "album.cue",
        ],
        &src_dir,
    );

    let out_root = tmp.path().join("filter_out");
    let extracted = extract_and_organize(
        &ExtractionOptions {
            archive_dir: dl_dir,
            target_root_dir: out_root,
            folder_template: "{artist} - {album}".to_string(),
            artist: "陈奕迅".to_string(),
            album: "精选集".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: Some(vec!["02. 富士山下".to_string()]),
            merge_existing_output: true,
        },
        |_, _| {},
    )
    .expect("selective track extraction must succeed");

    assert!(extracted.output_dir.join("02 - 富士山下.flac").is_file());
    assert!(extracted.output_dir.join("cover.jpg").is_file());
    assert!(extracted.output_dir.join("album.cue").is_file());
    assert!(!extracted.output_dir.join("01 - 十年.flac").exists());
    assert!(!extracted.output_dir.join("03 - 浮夸.flac").exists());

    // Part 3: Verify deduplication allows distinct selected_fs_ids on the same share_url
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mem_db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(mem_db.clone()).unwrap();
        let mgr = PipelineManager::new(mem_db.clone(), baidu);

        // Seed an active task for track 101 directly into DB so enqueue checks dedup without launching WebView2
        let t1 = DownloadTask {
            id: "t_track_101".to_string(),
            album_id: "alb_1".to_string(),
            album_title: "Album".to_string(),
            artist: "Artist".to_string(),
            cover_url: String::new(),
            format_badge: "FLAC".to_string(),
            share_url: "https://pan.baidu.com/s/1DedupTest".to_string(),
            share_pwd: None,
            unzip_password: None,
            target_dir: tmp.path().to_string_lossy().to_string(),
            output_dir: None,
            stage: TaskStage::Downloading,
            progress: 10.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 0,
            total_bytes: 100,
            eta_seconds: None,
            message: String::new(),
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: Vec::new(),
            selected_fs_ids: Some(vec![101]),
            selected_track_names: None,
            sync_to_dap: false,
            dap_synced: false,
            created_at: now,
            updated_at: now,
        };
        mem_db.upsert_task(&t1).unwrap();

        // Same share_url + same selected_fs_ids -> deduplicated!
        let dup = mgr
            .enqueue_album(EnqueueTaskRequest {
                album_id: "alb_1".to_string(),
                album_title: "Album".to_string(),
                artist: "Artist".to_string(),
                cover_url: String::new(),
                format_badge: "FLAC".to_string(),
                share_url: "https://pan.baidu.com/s/1DedupTest".to_string(),
                share_pwd: None,
                unzip_password: None,
                target_dir: Some(tmp.path().to_string_lossy().to_string()),
                selected_fs_ids: Some(vec![101]),
                selected_track_names: None,
                sync_to_dap: false,
            })
            .unwrap();
        assert_eq!(dup.id, "t_track_101");

        // Same share_url + DIFFERENT selected_fs_ids ([102]) -> MUST create a new distinct task!
        let t2 = mgr
            .enqueue_album(EnqueueTaskRequest {
                album_id: "alb_1".to_string(),
                album_title: "Album".to_string(),
                artist: "Artist".to_string(),
                cover_url: String::new(),
                format_badge: "FLAC".to_string(),
                share_url: "https://pan.baidu.com/s/1DedupTest".to_string(),
                share_pwd: None,
                unzip_password: None,
                target_dir: Some(tmp.path().to_string_lossy().to_string()),
                selected_fs_ids: Some(vec![102]),
                selected_track_names: None,
                sync_to_dap: false,
            })
            .unwrap();
        assert_ne!(t2.id, "t_track_101");
        assert_eq!(t2.selected_fs_ids, Some(vec![102]));
        let _ = mgr.cancel_task(&t2.id);
    });
}

// =============================================================================
// 10. Multi-Edge-IP Pool: 403 Isolation, Slow-IP Straggler Eviction & Segment Sizing
// =============================================================================

#[test]
fn build_segments_scales_for_gigabit_file_sizes() {
    // > 256 MiB -> 8 MiB segments
    let segs_large = build_segments(300 * 1024 * 1024);
    assert_eq!(segs_large[0].end - segs_large[0].start + 1, 8 * 1024 * 1024);
    assert_eq!(segs_large.last().unwrap().end, 300 * 1024 * 1024 - 1);

    // 32..=256 MiB -> 4 MiB segments
    let segs_mid = build_segments(100 * 1024 * 1024);
    assert_eq!(segs_mid[0].end - segs_mid[0].start + 1, 4 * 1024 * 1024);
    assert_eq!(segs_mid.len(), 25);

    // <= 32 MiB -> (total_size / 16).max(512 KiB)
    let segs_small = build_segments(16 * 1024 * 1024);
    assert_eq!(segs_small[0].end - segs_small[0].start + 1, 1024 * 1024);
    assert_eq!(segs_small.len(), 16);

    let segs_tiny = build_segments(5 * 1024 * 1024);
    assert_eq!(segs_tiny[0].end - segs_tiny[0].start + 1, 512 * 1024);
    assert_eq!(segs_tiny.len(), 10);
}

#[tokio::test]
async fn multi_endpoint_pool_isolates_403_and_evicts_slow_straggler_cdn() {
    use std::time::Duration;

    // 6 MiB deterministic payload -> 12 x 512 KiB segments across 3 local mock CDN servers:
    // - Server 1: always 403 Forbidden (must be disabled immediately)
    // - Server 2: throttled to ~64 KB/s (< 100 KB/s; must be evicted by 2.5s straggler killer)
    // - Server 3: full-speed 206 Partial Content (completes all remaining bytes cleanly)
    let total_len: usize = 6 * 1024 * 1024;
    let payload: Vec<u8> = (0..total_len)
        .map(|i| ((i.wrapping_mul(73).wrapping_add(i >> 10)) & 0xFF) as u8)
        .collect();

    let tmp = TempDir::new().unwrap();
    let expected_file = tmp.path().join("expected.bin");
    fs::write(&expected_file, &payload).unwrap();
    let expected_md5 = compute_file_md5(&expected_file).unwrap();

    // Server 1: 403 Forbidden
    let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr1 = l1.local_addr().unwrap();
    let s1_hits = Arc::new(AtomicUsize::new(0));
    let s1_hits_c = Arc::clone(&s1_hits);
    let srv1 = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l1.accept().await else {
                break;
            };
            let cnt = Arc::clone(&s1_hits_c);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                cnt.fetch_add(1, Ordering::SeqCst);
                let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    // Server 2: Throttled < 100 KB/s (16 KiB every 250ms = 64 KiB/s)
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = l2.local_addr().unwrap();
    let s2_hits = Arc::new(AtomicUsize::new(0));
    let s2_hits_c = Arc::clone(&s2_hits);
    let payload_s2 = Arc::new(payload.clone());
    let srv2 = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l2.accept().await else {
                break;
            };
            let data = Arc::clone(&payload_s2);
            let cnt = Arc::clone(&s2_hits_c);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut start: usize = 0;
                let mut end: usize = data.len() - 1;
                for line in req.lines() {
                    if let Some(rest) = line
                        .strip_prefix("Range: bytes=")
                        .or_else(|| line.strip_prefix("range: bytes="))
                    {
                        let parts: Vec<&str> = rest.trim().split('-').collect();
                        if let Some(s) = parts.first().and_then(|s| s.parse::<usize>().ok()) {
                            start = s.min(data.len() - 1);
                        }
                        if let Some(e) = parts
                            .get(1)
                            .filter(|s| !s.is_empty())
                            .and_then(|s| s.parse::<usize>().ok())
                        {
                            end = e.min(data.len() - 1);
                        }
                    }
                }
                cnt.fetch_add(1, Ordering::SeqCst);
                let slice = &data[start..=end];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    slice.len(),
                    start,
                    end,
                    data.len()
                );
                if sock.write_all(hdr.as_bytes()).await.is_err() {
                    return;
                }
                for chunk in slice.chunks(16 * 1024) {
                    if sock.write_all(chunk).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            });
        }
    });

    // Server 3: Full-speed 206 Partial Content
    let l3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr3 = l3.local_addr().unwrap();
    let s3_hits = Arc::new(AtomicUsize::new(0));
    let s3_hits_c = Arc::clone(&s3_hits);
    let payload_s3 = Arc::new(payload.clone());
    let srv3 = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l3.accept().await else {
                break;
            };
            let data = Arc::clone(&payload_s3);
            let cnt = Arc::clone(&s3_hits_c);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut start: usize = 0;
                let mut end: usize = data.len() - 1;
                for line in req.lines() {
                    if let Some(rest) = line
                        .strip_prefix("Range: bytes=")
                        .or_else(|| line.strip_prefix("range: bytes="))
                    {
                        let parts: Vec<&str> = rest.trim().split('-').collect();
                        if let Some(s) = parts.first().and_then(|s| s.parse::<usize>().ok()) {
                            start = s.min(data.len() - 1);
                        }
                        if let Some(e) = parts
                            .get(1)
                            .filter(|s| !s.is_empty())
                            .and_then(|s| s.parse::<usize>().ok())
                        {
                            end = e.min(data.len() - 1);
                        }
                    }
                }
                cnt.fetch_add(1, Ordering::SeqCst);
                let slice = &data[start..=end];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    slice.len(),
                    start,
                    end,
                    data.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(slice).await;
            });
        }
    });

    let work_dir = tmp.path().join("multi_edge_dl");
    fs::create_dir_all(&work_dir).unwrap();

    let spec = DownloadFileSpec {
        fs_id: 77777,
        filename: "svip_album.flac".to_string(),
        relative_path: "svip_album.flac".to_string(),
        dlink: format!("http://{addr3}/fallback/77777"),
        size: payload.len() as u64,
        md5: Some(expected_md5.clone()),
        candidate_urls: vec![
            DownloadCandidate {
                url: format!("http://{addr1}/edge/403_node"),
                user_agent: crate::baidu::oauth::BAIDU_SVIP_P2SP_UA.to_string(),
            },
            DownloadCandidate {
                url: format!("http://{addr2}/edge/slow_node"),
                user_agent: crate::baidu::oauth::BAIDU_SVIP_P2SP_UA.to_string(),
            },
            DownloadCandidate {
                url: format!("http://{addr3}/edge/fast_node"),
                user_agent: crate::baidu::oauth::BAIDU_SVIP_P2SP_UA.to_string(),
            },
        ],
    };

    let client = Client::builder()
        .http1_only()
        .no_proxy()
        .pool_max_idle_per_host(64)
        .tcp_nodelay(true)
        .build()
        .unwrap();

    let started = std::time::Instant::now();
    let outcome = download_files_resumable(
        &client,
        &work_dir,
        &[spec],
        Arc::new(TaskControl::new()),
        || async { Ok("tok".to_string()) },
        || async { Ok("tok".to_string()) },
        |_| {},
    )
    .await
    .expect("multi-endpoint download must isolate 403 and evict slow node");
    let elapsed = started.elapsed();

    srv1.abort();
    srv2.abort();
    srv3.abort();

    let final_path = work_dir.join("svip_album.flac");
    assert_eq!(outcome, DownloadOutcome::Completed(vec![final_path.clone()]));
    assert_eq!(fs::metadata(&final_path).unwrap().len(), payload.len() as u64);
    assert_eq!(compute_file_md5(&final_path).unwrap(), expected_md5);
    assert_eq!(fs::read(&final_path).unwrap(), payload);

    // Must finish well under 7s (without straggler eviction, 512 KiB at 64 KiB/s takes >= 8s!)
    assert!(
        elapsed < Duration::from_secs(7),
        "Expected straggler eviction to finish well before slow node (<7s), took {elapsed:?}"
    );
    assert!(
        s1_hits.load(Ordering::SeqCst) >= 1,
        "403 node should have been probed and then disabled"
    );
    assert!(
        s2_hits.load(Ordering::SeqCst) >= 1,
        "Slow node should have been probed and then evicted"
    );
    assert!(
        s3_hits.load(Ordering::SeqCst) >= 8,
        "Fast node should serve the majority of segments (got {})",
        s3_hits.load(Ordering::SeqCst)
    );
}

// =============================================================================
// 11. Promotional Junk File Cleanup (.url & Spam Ads Removed; Audio/CUE/Cover Preserved)
// =============================================================================

#[test]
fn extraction_cleans_promotional_url_and_spam_files_while_preserving_music_assets() {
    use crate::pipeline::extractor::clean_promotional_junk_files;

    let tmp = TempDir::new().unwrap();
    let sample_dir = tmp.path().join("promo_cleanup_unit");
    let artwork_dir = sample_dir.join("Artwork");
    let promo_subdir = sample_dir.join("AdsOnly");
    fs::create_dir_all(&artwork_dir).unwrap();
    fs::create_dir_all(&promo_subdir).unwrap();

    // Legitimate music & companion files (including a normal booklet txt & a flac with keyword in name!)
    let flac_ok = sample_dir.join("01 - Cerulean Verge.flac");
    let flac_kw = sample_dir.join("02 - cnhifi_test_track.flac");
    let cue_ok = sample_dir.join("album.cue");
    let log_ok = sample_dir.join("rip.log");
    let m3u_ok = sample_dir.join("playlist.m3u");
    let lrc_ok = sample_dir.join("01 - Cerulean Verge.lrc");
    let cover_ok = sample_dir.join("cover.jpg");
    let artwork_ok = artwork_dir.join("front.png");
    let booklet_txt = sample_dir.join("liner_notes.txt");

    fs::write(&flac_ok, b"fLaC_audio_1").unwrap();
    fs::write(&flac_kw, b"fLaC_audio_2").unwrap();
    fs::write(&cue_ok, b"TITLE \"Cerulean Verge\"\n").unwrap();
    fs::write(&log_ok, b"EAC extraction log").unwrap();
    fs::write(&m3u_ok, b"01 - Cerulean Verge.flac\n").unwrap();
    fs::write(&lrc_ok, b"[00:00.00]Lyrics").unwrap();
    fs::write(&cover_ok, b"\xFF\xD8\xFF\xE0cover").unwrap();
    fs::write(&artwork_ok, b"\x89PNGfront").unwrap();
    fs::write(&booklet_txt, b"Track credits and recording notes").unwrap();

    // Promotional junk files that MUST be removed
    let url_1 = sample_dir.join("唯一官网 hr.cnhifi.net.url");
    let url_2 = artwork_dir.join("click_here.URL");
    let promo_txt_1 = sample_dir.join("CNDSD_禁止搬运倒卖.txt");
    let promo_txt_2 = sample_dir.join("解压密码说明.txt");
    let promo_html = sample_dir.join("防失联地址.html");
    let promo_htm = promo_subdir.join("cnhifi_home.htm");
    let promo_lnk = promo_subdir.join("唯一官网.lnk");

    for junk in [
        &url_1,
        &url_2,
        &promo_txt_1,
        &promo_txt_2,
        &promo_html,
        &promo_htm,
        &promo_lnk,
    ] {
        fs::write(junk, b"spam content").unwrap();
    }

    let removed = clean_promotional_junk_files(&sample_dir);
    assert_eq!(removed, 7, "All 7 promotional .url/.txt/.html/.htm/.lnk files must be removed");

    // Junk files & ads-only empty subdir must be gone
    for junk in [
        &url_1,
        &url_2,
        &promo_txt_1,
        &promo_txt_2,
        &promo_html,
        &promo_htm,
        &promo_lnk,
    ] {
        assert!(!junk.exists(), "Promo file should be removed: {}", junk.display());
    }
    assert!(!promo_subdir.exists(), "Empty promo-only subfolder should be removed");

    // All legitimate music, companion, cover, and normal booklet files MUST remain intact
    for keep in [
        &flac_ok,
        &flac_kw,
        &cue_ok,
        &log_ok,
        &m3u_ok,
        &lrc_ok,
        &cover_ok,
        &artwork_ok,
        &booklet_txt,
    ] {
        assert!(keep.is_file(), "Legitimate file must be preserved: {}", keep.display());
    }

    // End-to-end 7z extraction verifies junk removal runs automatically & enables folder flattening
    let seven_z = find_7z_executable(None).expect("7z.exe must exist");
    let pack_src = tmp.path().join("pack_promo");
    let inner_album = pack_src.join("WENDY_Wrapper");
    fs::create_dir_all(&inner_album).unwrap();
    fs::write(inner_album.join("01.flac"), b"fLaC_wendy").unwrap();
    fs::write(inner_album.join("album.cue"), b"TITLE \"Cerulean Verge\"").unwrap();
    fs::write(inner_album.join("cover.jpg"), b"\xFF\xD8\xFF\xE0jpg").unwrap();
    fs::write(inner_album.join("唯一官网.url"), b"[InternetShortcut]\nURL=https://hr.cnhifi.net").unwrap();
    fs::write(pack_src.join("CNHiFi防失联.url"), b"[InternetShortcut]\nURL=https://hr.cnhifi.net").unwrap();
    fs::write(inner_album.join("禁止搬运_倒卖必究.txt"), b"promo").unwrap();

    let dl_dir = tmp.path().join("dl_promo");
    fs::create_dir_all(&dl_dir).unwrap();
    let archive_path = dl_dir.join("wendy.7z");
    run_7z_pack(
        &seven_z,
        &[
            "a",
            "-t7z",
            archive_path.to_str().unwrap(),
            "WENDY_Wrapper",
            "CNHiFi防失联.url",
        ],
        &pack_src,
    );

    let out_root = tmp.path().join("out_promo");
    let res = extract_and_organize(
        &ExtractionOptions {
            archive_dir: dl_dir,
            target_root_dir: out_root,
            folder_template: "{artist} - {album}".to_string(),
            artist: "WENDY".to_string(),
            album: "Cerulean Verge".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    )
    .expect("extraction with promo cleanup must succeed");

    // Flattened cleanly after removing top-level .url sibling!
    assert!(res.output_dir.join("01.flac").is_file());
    assert!(res.output_dir.join("album.cue").is_file());
    assert!(res.output_dir.join("cover.jpg").is_file());
    assert!(!res.output_dir.join("唯一官网.url").exists());
    assert!(!res.output_dir.join("CNHiFi防失联.url").exists());
    assert!(!res.output_dir.join("禁止搬运_倒卖必究.txt").exists());
}

#[tokio::test]
async fn post_download_auto_saves_task_cover_url_before_import_hook() {
    use crate::artwork::ArtworkService;

    let mut jpg_payload = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    jpg_payload.resize(2048, 0x5A);
    let payload_srv = Arc::new(jpg_payload.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = vec![0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload_srv.len()
            );
            let _ = sock.write_all(hdr.as_bytes()).await;
            let _ = sock.write_all(&payload_srv).await;
        }
    });

    let tmp = TempDir::new().unwrap();
    let target_root = tmp.path().join("MusicOut");
    fs::create_dir_all(&target_root).unwrap();

    let db = Database::new_in_memory().unwrap();
    let baidu = BaiduService::new(db.clone()).unwrap();
    let artwork = Arc::new(ArtworkService::new(db.clone()).unwrap());
    let manager = PipelineManager::new(db.clone(), baidu);
    manager.set_artwork_service(artwork);

    let cover_existed_at_import = Arc::new(AtomicUsize::new(0));
    let cover_flag = Arc::clone(&cover_existed_at_import);
    manager.set_import_hook(Arc::new(move |dir: PathBuf| {
        if dir.join("cover.jpg").is_file() {
            cover_flag.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }));

    let now = Utc::now().timestamp();
    let task_id = "task_cover_autosave".to_string();
    let task = DownloadTask {
        id: task_id.clone(),
        album_id: "alb_cov".to_string(),
        album_title: "Cerulean Verge".to_string(),
        artist: "WENDY".to_string(),
        cover_url: format!("http://{addr}/cover.jpg"),
        format_badge: "FLAC".to_string(),
        share_url: "https://pan.baidu.com/s/1CoverTest".to_string(),
        share_pwd: None,
        unzip_password: None,
        target_dir: target_root.to_string_lossy().into_owned(),
        output_dir: None,
        stage: TaskStage::Verifying,
        progress: 100.0,
        speed_bytes_per_sec: 0,
        downloaded_bytes: 128,
        total_bytes: 128,
        eta_seconds: None,
        message: String::new(),
        error_detail: None,
        cloud_temp_path: None,
        local_archive_paths: Vec::new(),
        selected_fs_ids: None,
        selected_track_names: None,
        sync_to_dap: false,
        dap_synced: false,
        created_at: now,
        updated_at: now,
    };

    let work_dir = task_work_dir(&task);
    fs::create_dir_all(&work_dir).unwrap();
    fs::write(work_dir.join("01 - Fireproof.flac"), b"fLaC_loose_audio").unwrap();
    db.upsert_task(&task).unwrap();

    let finished = manager.run_local_extraction_stage(&task_id).await.unwrap();
    srv.abort();

    assert_eq!(finished.stage, TaskStage::Completed);
    let out_dir = PathBuf::from(finished.output_dir.unwrap());
    let saved_cover = out_dir.join("cover.jpg");
    assert!(saved_cover.is_file(), "cover.jpg must be auto-saved from task.cover_url");
    assert_eq!(fs::read(&saved_cover).unwrap(), jpg_payload);
    assert_eq!(
        cover_existed_at_import.load(Ordering::SeqCst),
        1,
        "cover.jpg must exist BEFORE import_hook runs"
    );
}

// =============================================================================
// 12. v7.0 Hardening: Multi-Volume Gap Detection, Zip-Slip ADS/Trailing Dots,
//     Zero-Byte Audio Premature Deletion Guard & 7z Zombie-Free Cancellation
// =============================================================================

#[test]
fn multi_volume_gap_detection_rejects_incomplete_sets_and_preserves_archives() {
    use crate::pipeline::extractor::validate_archive_group_completeness;

    let tmp = TempDir::new().unwrap();

    // 1. RAR `.part1.rar` + `.part3.rar` (missing intermediate `.part2.rar`)
    let rar_gap_dir = tmp.path().join("rar_gap");
    fs::create_dir_all(&rar_gap_dir).unwrap();
    let p1 = rar_gap_dir.join("Album.part1.rar");
    let p3 = rar_gap_dir.join("Album.part3.rar");
    fs::write(&p1, b"Rar!\x1A\x07\x01\x00vol1").unwrap();
    fs::write(&p3, b"Rar!\x1A\x07\x01\x00vol3").unwrap();
    let groups = discover_archive_groups(&rar_gap_dir).unwrap();
    assert_eq!(groups.len(), 1);
    assert!(validate_archive_group_completeness(&groups[0]).is_err());

    // `extract_and_organize` must fail pre-flight AND preserve both downloaded volumes
    let out_dir = tmp.path().join("out_rar_gap");
    let err = extract_and_organize(
        &ExtractionOptions {
            archive_dir: rar_gap_dir.clone(),
            target_root_dir: out_dir,
            folder_template: "{artist} - {album}".to_string(),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    )
    .expect_err("Missing intermediate RAR volume must abort before extraction");
    assert!(matches!(err, AppError::InvalidInput(_)));
    assert!(p1.is_file() && p3.is_file(), "Downloaded volumes must never be deleted on gap");

    // 2. RAR `.part2.rar` + `.part3.rar` (missing first `.part1.rar`)
    let rar_no_first = tmp.path().join("rar_no_first");
    fs::create_dir_all(&rar_no_first).unwrap();
    fs::write(rar_no_first.join("Suite.part2.rar"), b"Rar!vol2").unwrap();
    fs::write(rar_no_first.join("Suite.part3.rar"), b"Rar!vol3").unwrap();
    let g_nf = discover_archive_groups(&rar_no_first).unwrap();
    assert_eq!(g_nf.len(), 1);
    assert!(validate_archive_group_completeness(&g_nf[0]).is_err());

    // 3. 7z `.7z.001` + `.7z.003` (missing `.7z.002`) and `.7z.002` (missing `.7z.001`)
    let sz_gap_dir = tmp.path().join("sz_gap");
    fs::create_dir_all(&sz_gap_dir).unwrap();
    fs::write(sz_gap_dir.join("Master.7z.001"), b"\x37\x7A\xBC\xAF\x27\x1Cvol1").unwrap();
    fs::write(sz_gap_dir.join("Master.7z.003"), b"vol3").unwrap();
    let g_sz = discover_archive_groups(&sz_gap_dir).unwrap();
    assert_eq!(g_sz.len(), 1);
    assert!(validate_archive_group_completeness(&g_sz[0]).is_err());

    let sz_no_first = tmp.path().join("sz_no_first");
    fs::create_dir_all(&sz_no_first).unwrap();
    fs::write(sz_no_first.join("Master.7z.002"), b"vol2").unwrap();
    let g_sz_nf = discover_archive_groups(&sz_no_first).unwrap();
    assert_eq!(g_sz_nf.len(), 1);
    assert!(validate_archive_group_completeness(&g_sz_nf[0]).is_err());

    // 4. Split ZIP `.z01` + `.z02` missing `.zip` AND `.z01` + `.z03` + `.zip` missing `.z02`
    let zip_no_master = tmp.path().join("zip_no_master");
    fs::create_dir_all(&zip_no_master).unwrap();
    fs::write(zip_no_master.join("Concert.z01"), b"PK\x07\x08z01").unwrap();
    fs::write(zip_no_master.join("Concert.z02"), b"z02").unwrap();
    let g_znm = discover_archive_groups(&zip_no_master).unwrap();
    assert_eq!(g_znm.len(), 1);
    assert!(validate_archive_group_completeness(&g_znm[0]).is_err());

    let zip_gap = tmp.path().join("zip_gap");
    fs::create_dir_all(&zip_gap).unwrap();
    fs::write(zip_gap.join("Concert.z01"), b"PK\x07\x08z01").unwrap();
    fs::write(zip_gap.join("Concert.z03"), b"z03").unwrap();
    fs::write(zip_gap.join("Concert.zip"), b"PK\x03\x04zip").unwrap();
    let g_zg = discover_archive_groups(&zip_gap).unwrap();
    assert_eq!(g_zg.len(), 1);
    assert!(validate_archive_group_completeness(&g_zg[0]).is_err());

    // 5. Complete multi-volume set passes validation
    let ok_dir = tmp.path().join("ok_set");
    fs::create_dir_all(&ok_dir).unwrap();
    fs::write(ok_dir.join("Complete.7z.001"), b"\x37\x7A\xBC\xAF\x27\x1Cv1").unwrap();
    fs::write(ok_dir.join("Complete.7z.002"), b"v2").unwrap();
    let g_ok = discover_archive_groups(&ok_dir).unwrap();
    assert_eq!(g_ok.len(), 1);
    assert!(validate_archive_group_completeness(&g_ok[0]).is_ok());
}

#[test]
fn zip_slip_rejects_ntfs_ads_drive_letters_unc_and_trailing_dots_or_spaces() {
    // Windows NTFS Alternate Data Streams (ADS)
    assert!(validate_archive_entry_path("01 - Track.flac:Zone.Identifier").is_err());
    assert!(validate_archive_entry_path("01 - Track.flac:$DATA").is_err());
    assert!(validate_archive_entry_path("Disc1:stream/01.flac").is_err());

    // Drive prefixes & UNC
    assert!(validate_archive_entry_path(r"C:\Users\Public\evil.dll").is_err());
    assert!(validate_archive_entry_path("D:relative_drive.flac").is_err());
    assert!(validate_archive_entry_path(r"\\127.0.0.1\c$\evil.exe").is_err());

    // Trailing dots/spaces & disguised Win32 `.. ` / `...` traversal segments
    assert!(validate_archive_entry_path(".. /escaped.flac").is_err());
    assert!(validate_archive_entry_path(".../escaped.flac").is_err());
    assert!(validate_archive_entry_path("Album./01.flac").is_err());
    assert!(validate_archive_entry_path("Album /01.flac").is_err());
    assert!(validate_archive_entry_path("01.flac.").is_err());
    assert!(validate_archive_entry_path("01.flac ").is_err());

    // Legitimate Hi-Res album paths remain valid
    assert!(validate_archive_entry_path("./Disc 1/01. So What (24-192).flac").is_ok());
    assert!(validate_archive_entry_path("Album..Live/02 - 陈奕迅.dsf").is_ok());
}

#[test]
fn zero_byte_extracted_audio_never_deletes_source_archive_and_cancel_leaves_no_zombie() {
    use crate::pipeline::extractor::extract_and_organize_cancellable;
    use std::sync::atomic::AtomicBool;

    let seven_z = find_7z_executable(None).expect("7z.exe must exist");
    let tmp = TempDir::new().unwrap();

    // 1. Archive containing ONLY a 0-byte `.flac` stub must NOT delete the original archive!
    let empty_src = tmp.path().join("empty_audio_src");
    fs::create_dir_all(&empty_src).unwrap();
    fs::write(empty_src.join("01_corrupt_zero.flac"), b"").unwrap();

    let dl_zero = tmp.path().join("dl_zero");
    fs::create_dir_all(&dl_zero).unwrap();
    let zero_7z = dl_zero.join("zero_audio.7z");
    run_7z_pack(
        &seven_z,
        &["a", "-t7z", zero_7z.to_str().unwrap(), "01_corrupt_zero.flac"],
        &empty_src,
    );
    assert!(zero_7z.is_file());

    let err = extract_and_organize(
        &ExtractionOptions {
            archive_dir: dl_zero.clone(),
            target_root_dir: tmp.path().join("out_zero"),
            folder_template: "{artist} - {album}".to_string(),
            artist: "Test".to_string(),
            album: "Zero".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    )
    .expect_err("0-byte extracted audio file must be rejected before archive deletion");
    assert!(err.to_string().contains("保留原压缩包"));
    assert!(zero_7z.is_file(), "Original archive MUST be preserved when extracted audio is 0 bytes");

    // 2. Cancellable extraction kills/reaps 7z cleanly, deletes staging, and unlocks work dir
    let valid_src = tmp.path().join("valid_src");
    fs::create_dir_all(&valid_src).unwrap();
    fs::write(valid_src.join("01_valid.flac"), vec![0x42u8; 64 * 1024]).unwrap();

    let dl_cancel = tmp.path().join("dl_cancel");
    fs::create_dir_all(&dl_cancel).unwrap();
    let cancel_7z = dl_cancel.join("cancellable.7z");
    run_7z_pack(
        &seven_z,
        &["a", "-t7z", cancel_7z.to_str().unwrap(), "01_valid.flac"],
        &valid_src,
    );

    let cancel_flag = AtomicBool::new(false);
    let cancel_res = extract_and_organize_cancellable(
        &ExtractionOptions {
            archive_dir: dl_cancel.clone(),
            target_root_dir: tmp.path().join("out_cancel"),
            folder_template: "{artist} - {album}".to_string(),
            artist: "Test".to_string(),
            album: "Cancel".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        Some(&cancel_flag),
        |_pct, _msg| {
            // Trigger cancellation as soon as inspection/extraction progress callback fires
            cancel_flag.store(true, Ordering::Release);
        },
    );
    assert!(matches!(cancel_res, Err(AppError::Cancelled)));
    assert!(cancel_7z.is_file(), "Cancelled extraction must preserve original archive");
    // Work dir must have zero locked files so immediate directory deletion succeeds on Windows!
    fs::remove_dir_all(&dl_cancel).expect("No zombie 7z.exe lock may remain on dl_cancel");
}
