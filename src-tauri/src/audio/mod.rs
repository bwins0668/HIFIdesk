pub mod ab_compare;
pub mod batch_ops;
pub mod batch_purity;
pub mod channel_guard;
pub mod cue;
pub mod cue_splitter;
pub mod dac_caps;
pub mod dop_stream;
pub mod edition_diff;
pub mod full_dedup;
pub mod gapless_cue;
pub mod history;
pub mod idle_release;
pub mod integrity_verifier;
pub mod level_meter;
pub mod media_assets;
pub mod mpv;
pub mod os_guard;
pub mod parallel_scan;
pub mod playlist_ops;
pub mod purity;
pub mod queue_ops;
pub mod ram_buffer;
pub mod repackager;
pub mod sacd_export;
pub mod sacd_iso;
pub mod scanner;
pub mod session_store;
pub mod spectrum_audit;
pub mod tag_normalizer;
pub mod taskbar_thumb;
pub mod watcher;
pub mod waveform;
pub mod wireless_lookahead;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_v3;
#[cfg(test)]
mod tests_v4;

pub use cue::{
    decode_cue_bytes, finalize_track_timings, parse_cue_file_with_duration_resolver, parse_cue_str,
    parse_cue_timestamp, resolve_cue_audio_file, CueSheet, CueTrack,
};
pub use mpv::{
    bit_depth_from_mpv_format, candidate_libmpv_paths, dsd_tier_label, format_codec_badge,
    AudioService, MpvEngine, MpvLibrary,
};
pub use scanner::{
    build_album_format_badge, is_cue_file, is_supported_audio_file, parse_dff_header,
    parse_dsf_header, probe_audio_file, AudioFileMeta, DsdHeaderInfo, LibraryService,
};
