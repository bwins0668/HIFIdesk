pub mod downloader;
pub mod extractor;
pub mod manager;

pub use downloader::{
    build_dlink_url, build_segments, check_disk_space_for_download, compute_file_md5,
    download_files_resumable, get_available_disk_space, is_standard_md5_hex,
    verify_downloaded_file, DownloadCandidate, DownloadCheckpoint, DownloadFileSpec,
    DownloadOutcome, DownloadProgress, SegmentState, SegmentedCheckpoint, TaskControl,
    BAIDU_DLINK_USER_AGENT, MAX_CONCURRENT_FILES, MIN_PARALLEL_FILE_SIZE, PARALLEL_RANGE_WORKERS,
    STREAM_BUFFER_CAPACITY,
};
pub use extractor::{
    clean_promotional_junk_files, detect_archive_magic, discover_archive_groups,
    extract_7z_pure_rust, extract_and_organize, extract_archive_with_7z, extract_zip_pure_rust,
    filter_extracted_tracks_by_names, find_7z_executable, find_audio_files, find_flattened_root,
    fix_garbled_gbk_filenames, inspect_and_validate_archive, is_audio_file,
    is_wrong_password_output, parse_7z_slt_output, render_folder_template,
    sanitize_windows_filename, should_use_cp936_for_zip, validate_archive_entry_path,
    ArchiveEntryInfo, ArchiveGroup, ArchiveKind, ExtractionOptions, ExtractionResult,
    AUDIO_EXTENSIONS,
};
pub use manager::{
    extract_pwd_from_share_url, normalize_output_dir_path, task_work_dir, AlbumImportHook,
    CoverSaveHook, PipelineManager, PIPELINE_UPDATED_EVENT,
};
