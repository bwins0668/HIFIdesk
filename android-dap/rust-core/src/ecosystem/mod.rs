//! Android DAP Ecosystem: Dual-Storage (Internal UFS + 1TB MicroSD) POSIX Junk Cleaner &
//! Native Dual-Volume File Manager, LAN Wi-Fi Diff-Sync HTTP/1.1 Receiver, Cross-Platform
//! `.hiresbackup` Backup/Restore, and GitHub `bwins0668/HIFIdesk` Verified APK Updater.

pub mod backup;
pub mod dual_storage;
pub mod file_manager;
pub mod journal_sync;
pub mod lan_sync;
pub mod pc_home_client;
pub mod updater;

pub use backup::{export_backup_to_path, import_backup_from_path};
pub use journal_sync::{
    export_journal_snapshot_to_path, export_listening_journal, import_journal_snapshot_from_path,
    merge_listening_journal, JournalAlbumRef, JournalAlbumStatEntry, JournalLyricOffsetEntry,
    JournalMergeSummary, JournalPlaylistEntry, JournalTrackRef, JournalTrackStatEntry,
    ListeningJournalBundle, JOURNAL_FORMAT_VERSION, LIBRARY_JOURNAL_SYNCED_EVENT,
};
pub use dual_storage::{
    auto_promote_removable_sd_in_place, clean_junk_files, discover_storage_volumes,
    get_mounted_storage_hints, infer_has_all_files_permission, inspect_dual_storage,
    parse_proc_mounts_sd_candidates, query_volume_space, register_mounted_storage_hints,
    scan_junk_summary, DualStorageService, FACTORY_INTERNAL_DOWNLOAD_DIR,
    MIN_AUTO_PROMOTE_SD_FREE_BYTES,
};
pub use file_manager::{
    collect_playable_files_in_folder, is_archive_extension, is_audio_extension,
    is_protected_storage_root, natural_str_cmp, validate_allowed_storage_path, FileManagerService,
    FsDeleteResult, FsDirListing, FsEntryItem, FsTransferProgress, FsTransferResult,
    STORAGE_TRANSFER_PROGRESS_EVENT,
};
pub use lan_sync::{
    detect_local_ipv4, sanitize_relative_sync_path, AutoScanCallback, HandoffRequestWire,
    HandoffTrackWire, LanAlbumImportedEvent, LanDiffRequest, LanDiffResponse, LanHandoffBridge,
    LanSyncServer, LanSyncStatusSnapshot, LanTransportCommandWire, NowPlayingWireSnapshot,
    DEFAULT_ALBUM_SCAN_DEBOUNCE_MS, DEFAULT_LAN_DISCOVERY_UDP_PORT, DEFAULT_LAN_SYNC_PORT,
    DISCOVER_PROBE_MAGIC, DISCOVER_REPLY_MAGIC, LAN_PROTOCOL_VERSION,
    LIBRARY_FAVORITES_SYNCED_EVENT, LIBRARY_LAN_IMPORTED_EVENT, LIBRARY_PLAYLISTS_SYNCED_EVENT,
    PLAYBACK_HANDOFF_RECEIVED_EVENT,
};
pub use pc_home_client::{
    PcDiscoveredHost, PcDownloadAlbumResult, PcHomeLibraryClient, PcLibrarySnapshot,
    PcRemoteAlbum, PcRemoteAlbumDetail, PcRemotePlaylist, PcRemoteTrack, PcSavedPairing,
    PC_BEACON_MAGIC, PC_DEFAULT_HTTP_PORT, PC_DISCOVERY_UDP_PORT, PC_DISCOVER_PROBE_MAGIC,
    PC_LIBRARY_DOWNLOAD_PROGRESS_EVENT, PC_PAIRING_SECRET_KEY,
};
pub use updater::{
    format_display_version, is_allowed_github_download_url, parse_github_sha256_digest,
    parse_semver_tuple, validate_downloaded_apk, ApkDownloadResult, Sha256, UpdaterService,
    CURRENT_APP_VERSION, GITHUB_OWNER, GITHUB_REPO,
};
