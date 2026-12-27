pub mod batch_manage;
pub mod batch_queue;
pub mod downloader;
pub mod extractor;
pub mod manager;

#[cfg(test)]
mod tests;

pub use downloader::{
    build_dlink_url, check_disk_space_for_download, compute_file_md5, download_files_resumable,
    get_available_disk_space, is_standard_md5_hex, verify_downloaded_file, DownloadCheckpoint,
    DownloadFileSpec, DownloadOutcome, DownloadProgress, TaskControl, BAIDU_DLINK_USER_AGENT,
};
pub use extractor::{
    detect_archive_magic, discover_archive_groups, extract_and_organize,
    extract_and_organize_cancellable, find_7z_executable, find_audio_files, find_flattened_root,
    find_valid_non_empty_audio_files, fix_garbled_gbk_filenames, inspect_and_validate_archive,
    is_audio_file, is_wrong_password_output, parse_7z_slt_output, render_folder_template,
    sanitize_windows_filename, should_use_cp936_for_zip, validate_archive_entry_path,
    validate_archive_group_completeness, ArchiveEntryInfo, ArchiveGroup, ArchiveKind,
    ExtractionOptions, ExtractionResult, AUDIO_EXTENSIONS,
};
pub use manager::{
    extract_pwd_from_share_url, task_work_dir, AlbumImportHook, PipelineManager,
    PIPELINE_UPDATED_EVENT,
};
