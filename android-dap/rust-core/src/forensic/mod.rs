//! Strictly offline, read-only audio forensic diagnostics, waveform extraction, and media assets.
//!
//! ZERO audio playback pipeline intrusion (Redline #0).

pub mod edition_diff;
pub mod integrity_verifier;
pub mod media_assets;
pub mod purity;
pub mod spectrum_fft;
pub mod waveform;

pub use edition_diff::{
    compare_mastering_editions, resample_spectrum_to_shared_axis, EditionDiffReport,
    EditionDiffSlotReport, EditionDiffTarget,
};
pub use integrity_verifier::{
    md5_hex, parse_rip_log_track_crcs, verify_album_integrity, verify_track_integrity,
    AlbumIntegrityReport, IeeeCrc32, Rfc1321Md5, TrackIntegrityReport,
    FORENSIC_INTEGRITY_PROGRESS_EVENT,
};

pub use media_assets::{
    decode_text_bytes_auto, decode_text_bytes_with_encoding_label, load_track_media_assets,
    load_track_media_assets_with_cache, parse_lrc_text, scan_album_rip_logs, scan_booklet_images,
};
pub use purity::{
    build_album_dr_report_txt, compute_dynamic_range_dr, decode_ieee_extended_80, dsd_tier_label,
    export_album_dr_report_txt, inspect_track_purity, measure_album_dr, AlbumDrControl,
    ALBUM_DR_PROGRESS_EVENT,
};
pub use spectrum_fft::{
    analyze_file_spectrum, analyze_pcm_samples_spectrum, analyze_pcm_windows_spectrum,
    decode_flac_frames_from_slice, fft_radix2_in_place, FlacBasicInfo, FFT_SIZE,
    SPECTRUM_BIN_COUNT,
};
pub use waveform::{clear_waveform_cache, compute_waveform_envelope};
