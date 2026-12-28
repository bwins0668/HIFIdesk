use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;

use tempfile::tempdir;

use crate::artwork::ArtworkService;
use crate::audio::idle_release::{
    classify_output_device_fallback, clean_fallback_reason_text, sanitize_output_device_label,
    IdleExclusiveReleaseController, OutputFallbackKind, DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL,
    DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS,
};
use crate::db::{CachedOpticalDiscRecord, CachedOpticalTrackMeta, Database};
use crate::error::AppResult;
use crate::models::{AppSettings, PlaybackState};
use crate::optical::cdda_stream::{
    build_cdda_wav_header, OpticalCddaLoopbackServer, SectorReaderFn,
};
use crate::optical::data_disc::scan_data_optical_disc;
use crate::optical::metadata::{
    build_musicbrainz_toc_param, compute_freedb_disc_id, compute_musicbrainz_disc_id,
    merge_toc_and_cdtext, musicbrainz_base64_encode, sha1_digest,
};
use crate::optical::ripper::{
    crc32_fast, execute_optical_rip_with_reader, sanitize_windows_filename, OpticalRipCancelToken,
    OpticalRipJob, OpticalRipJobTrack, OpticalRipProgressEvent, OpticalRipRequest,
};
use crate::optical::win_ioctl::{
    decode_cdtext_packs, msf_to_lba, normalize_drive_letter, parse_raw_cdrom_toc_bytes,
    CdTextMetadata, RawCdToc, RawTocTrack, CDDA_SECTOR_BYTES,
};
use crate::optical::{
    OpticalDiscSnapshot, OpticalMediaState, OpticalService, OpticalTrack, OpticalUpdateMetaRequest,
};
use crate::updater::{format_display_version, parse_semver_tuple, CURRENT_APP_VERSION};

// ============================================================================
// Deterministic Synthetic Fixtures & Helpers
// ============================================================================

fn lba_to_msf(lba: u32) -> (u8, u8, u8) {
    let total_frames = lba + 150;
    let min = (total_frames / (60 * 75)) as u8;
    let rem = total_frames % (60 * 75);
    let sec = (rem / 75) as u8;
    let frame = (rem % 75) as u8;
    (min, sec, frame)
}

/// Build an exact 804-byte Win32 `CDROM_TOC` buffer (`[u8; 804]`) from `(track_no, control, start_lba)` descriptors.
fn build_804_byte_cdrom_toc(
    first_track: u8,
    last_track: u8,
    entries: &[(u8, u8, u32)],
) -> [u8; 804] {
    assert!(
        entries.len() <= 100,
        "CDROM_TOC holds at most 100 8-byte TRACK_DATA descriptors"
    );
    let mut buf = [0u8; 804];
    let declared_len = (2 + entries.len() * 8) as u16;
    buf[0..2].copy_from_slice(&declared_len.to_be_bytes());
    buf[2] = first_track;
    buf[3] = last_track;

    for (idx, &(track_no, control, start_lba)) in entries.iter().enumerate() {
        let (min, sec, frame) = lba_to_msf(start_lba);
        let base = 4 + idx * 8;
        buf[base] = 0;
        buf[base + 1] = 0x10 | (control & 0x0F);
        buf[base + 2] = track_no;
        buf[base + 3] = 0;
        buf[base + 4] = 0;
        buf[base + 5] = min;
        buf[base + 6] = sec;
        buf[base + 7] = frame;
    }
    buf
}

fn make_cdtext_pack(
    pack_type: u8,
    track_no: u8,
    seq_no: u8,
    block_char_pos: u8,
    payload: &[u8; 12],
) -> [u8; 18] {
    let mut pack = [0u8; 18];
    pack[0] = pack_type;
    pack[1] = track_no;
    pack[2] = seq_no;
    pack[3] = block_char_pos;
    pack[4..16].copy_from_slice(payload);
    pack[16] = 0xAA;
    pack[17] = 0x55;
    pack
}

/// Encode sequential null-delimited (or double-null DBCC) Red Book CD-TEXT fields for `pack_type`
/// starting at track `0` (album) into 18-byte CD-TEXT packs.
fn append_cdtext_fields_as_packs(
    out: &mut Vec<u8>,
    pack_type: u8,
    seq_no: &mut u8,
    block_flags: u8,
    fields: &[&[u8]],
    double_nul: bool,
) {
    let mut stream: Vec<(u8, u8, u8)> = Vec::new();
    for (idx, field) in fields.iter().enumerate() {
        let trk = idx as u8;
        for (char_idx, &b) in field.iter().enumerate() {
            stream.push((trk, (char_idx.min(15)) as u8, b));
        }
        let term_pos = (field.len().min(15)) as u8;
        stream.push((trk, term_pos, 0));
        if double_nul {
            stream.push((trk, term_pos, 0));
        }
    }

    let tail_track = fields.len() as u8;
    while stream.len() % 12 != 0 {
        stream.push((tail_track, 0, 0));
    }

    for chunk in stream.chunks_exact(12) {
        let first_trk = chunk[0].0;
        let first_pos = (chunk[0].1 & 0x0F) | block_flags;
        let mut payload = [0u8; 12];
        for (i, &(_, _, b)) in chunk.iter().enumerate() {
            payload[i] = b;
        }
        out.extend_from_slice(&make_cdtext_pack(
            pack_type,
            first_trk,
            *seq_no,
            first_pos,
            &payload,
        ));
        *seq_no = seq_no.wrapping_add(1);
    }
}

/// Generate a deterministic 2352-byte stereo 16-bit LE Red Book CD-DA PCM sector unique to `lba`.
fn generate_synthetic_cdda_sector(lba: u32) -> [u8; CDDA_SECTOR_BYTES] {
    let mut sector = [0u8; CDDA_SECTOR_BYTES];
    let mut byte_idx = 0usize;
    let mut sample_frame = 0u32;
    while byte_idx + 4 <= CDDA_SECTOR_BYTES {
        let left =
            ((lba.wrapping_mul(257)).wrapping_add(sample_frame.wrapping_mul(31)) & 0xFFFF) as i16;
        let right = left.wrapping_neg().wrapping_add((lba & 0x7F) as i16);
        let lb = left.to_le_bytes();
        let rb = right.to_le_bytes();
        sector[byte_idx] = lb[0];
        sector[byte_idx + 1] = lb[1];
        sector[byte_idx + 2] = rb[0];
        sector[byte_idx + 3] = rb[1];
        byte_idx += 4;
        sample_frame += 1;
    }
    sector
}

fn generate_synthetic_cdda_range(start_lba: u32, sector_count: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((sector_count as usize) * CDDA_SECTOR_BYTES);
    for offset in 0..sector_count {
        out.extend_from_slice(&generate_synthetic_cdda_sector(start_lba + offset));
    }
    out
}

// ============================================================================
// 1. Version & Settings / PlaybackState Defaults
// ============================================================================

#[test]
fn test_v5_version_and_settings_defaults() {
    assert_eq!(CURRENT_APP_VERSION, "17.0.0");
    assert_eq!(parse_semver_tuple(CURRENT_APP_VERSION), (17, 0, 0));
    assert_eq!(format_display_version(CURRENT_APP_VERSION), "17.0");

    let settings = AppSettings::default();
    assert!(settings.release_exclusive_on_pause);
    assert_eq!(settings.optical_auto_action, "notify");
    assert!(settings.optical_rip_target_dir.is_none());

    let playback = PlaybackState::default();
    assert!(playback.standby_device_name.is_none());
    assert!(!playback.idle_exclusive_released);
    assert!(playback.device_fallback_reason.is_none());

    let disc_snap = OpticalDiscSnapshot::default();
    assert_eq!(disc_snap.state, OpticalMediaState::NoDrive);
    assert!(!disc_snap.ripping);
    assert!(disc_snap.tracks.is_empty());

    let rip_req = OpticalRipRequest::default();
    assert!(rip_req.secure_double_read);
    assert!(!rip_req.sync_to_dap);

    // Backward-compatible serde defaults when loading pre-v5 persisted settings JSON
    let mut legacy_json = serde_json::to_value(&settings).expect("serialize AppSettings");
    let obj = legacy_json
        .as_object_mut()
        .expect("AppSettings JSON object");
    obj.remove("releaseExclusiveOnPause");
    obj.remove("opticalAutoAction");
    obj.remove("opticalRipTargetDir");

    let upgraded: AppSettings =
        serde_json::from_value(legacy_json).expect("deserialize legacy AppSettings");
    assert!(upgraded.release_exclusive_on_pause);
    assert_eq!(upgraded.optical_auto_action, "notify");
    assert!(upgraded.optical_rip_target_dir.is_none());
}

// ============================================================================
// 2. 804-Byte CDROM_TOC Parsing & Enhanced-CD Multisession Gap Handling
// ============================================================================

#[test]
fn test_v5_toc_parsing_and_enhanced_cd_multisession_gap() {
    // Red Book MSF <-> LBA pregap (150 frames = 00:02:00) boundary checks
    assert_eq!(msf_to_lba(0, 0, 0), 0);
    assert_eq!(msf_to_lba(0, 2, 0), 0);
    assert_eq!(msf_to_lba(0, 2, 45), 45);
    assert_eq!(msf_to_lba(3, 14, 60), (3 * 60 + 14) * 75 + 60 - 150);
    assert_eq!(normalize_drive_letter(r"\\.\g:\").unwrap(), 'G');

    // A. 10-track pure Red Book Audio CD in an 804-byte CDROM_TOC buffer
    let pure_sector_lengths: [u32; 10] = [
        13_500, 15_750, 14_250, 18_000, 16_500, 12_750, 19_500, 15_000, 17_250, 21_000,
    ];
    let mut pure_entries: Vec<(u8, u8, u32)> = Vec::with_capacity(11);
    let mut cursor_lba: u32 = 0;
    for (idx, &len) in pure_sector_lengths.iter().enumerate() {
        let track_no = (idx + 1) as u8;
        let control = match track_no {
            5 => 0x01, // audio with pre-emphasis
            9 => 0x08, // 4-channel audio
            _ => 0x00, // standard 2-channel Red Book audio
        };
        pure_entries.push((track_no, control, cursor_lba));
        cursor_lba += len;
    }
    let pure_leadout_lba = cursor_lba; // 163,500 sectors
    pure_entries.push((0xAA, 0x00, pure_leadout_lba));

    let pure_toc_buf = build_804_byte_cdrom_toc(1, 10, &pure_entries);
    assert_eq!(pure_toc_buf.len(), 804);

    let pure_toc = parse_raw_cdrom_toc_bytes(&pure_toc_buf).expect("parse 10-track Audio CD TOC");
    assert_eq!(pure_toc.first_track, 1);
    assert_eq!(pure_toc.last_track, 10);
    assert_eq!(pure_toc.tracks.len(), 10);
    assert!(pure_toc.has_audio_tracks);
    assert!(!pure_toc.has_data_tracks);
    assert_eq!(pure_toc.leadout_lba, 163_500);
    assert_eq!(pure_toc.audio_leadout_lba, 163_500);

    let mut verify_lba = 0u32;
    for (idx, trk) in pure_toc.tracks.iter().enumerate() {
        assert_eq!(trk.track_no, (idx + 1) as u8);
        assert!(trk.is_audio);
        assert_eq!(trk.start_lba, verify_lba);
        assert_eq!(trk.sector_count, pure_sector_lengths[idx]);
        assert_eq!(trk.has_preemphasis, trk.track_no == 5);
        assert_eq!(trk.channels, if trk.track_no == 9 { 4 } else { 2 });
        verify_lba += pure_sector_lengths[idx];
    }

    // B. Mixed-Mode Enhanced CD: 8 audio tracks + 11,400-sector multisession gap + 1 data track
    let enhanced_audio_lengths: [u32; 8] = [
        14_000, 15_500, 13_200, 16_800, 15_000, 14_500, 17_000, 18_000,
    ];
    let mut enhanced_entries: Vec<(u8, u8, u32)> = Vec::with_capacity(10);
    let mut audio_cursor: u32 = 0;
    for (idx, &len) in enhanced_audio_lengths.iter().enumerate() {
        enhanced_entries.push(((idx + 1) as u8, 0x00, audio_cursor));
        audio_cursor += len;
    }
    let expected_audio_leadout = audio_cursor; // 124,000 sectors
    let multisession_gap: u32 = 11_400;
    let data_track_start_lba = expected_audio_leadout + multisession_gap; // 135,400
    let data_track_sectors: u32 = 45_000;
    let total_disc_leadout = data_track_start_lba + data_track_sectors; // 180,400

    enhanced_entries.push((9, 0x04, data_track_start_lba)); // control bit 0x04 => data track
    enhanced_entries.push((0xAA, 0x04, total_disc_leadout));

    let enhanced_toc_buf = build_804_byte_cdrom_toc(1, 9, &enhanced_entries);
    assert_eq!(enhanced_toc_buf.len(), 804);

    let enhanced_toc =
        parse_raw_cdrom_toc_bytes(&enhanced_toc_buf).expect("parse Enhanced CD multisession TOC");
    assert_eq!(enhanced_toc.first_track, 1);
    assert_eq!(enhanced_toc.last_track, 9);
    assert_eq!(enhanced_toc.tracks.len(), 9);
    assert!(enhanced_toc.has_audio_tracks);
    assert!(enhanced_toc.has_data_tracks);
    assert_eq!(enhanced_toc.audio_leadout_lba, expected_audio_leadout);
    assert_eq!(enhanced_toc.leadout_lba, total_disc_leadout);

    for (idx, &expected_len) in enhanced_audio_lengths.iter().enumerate() {
        let trk = &enhanced_toc.tracks[idx];
        assert_eq!(trk.track_no, (idx + 1) as u8);
        assert!(trk.is_audio);
        assert_eq!(
            trk.sector_count, expected_len,
            "audio track {} must exclude 11,400-sector multisession gap",
            trk.track_no
        );
    }

    let data_trk = &enhanced_toc.tracks[8];
    assert_eq!(data_trk.track_no, 9);
    assert!(!data_trk.is_audio);
    assert_eq!(data_trk.start_lba, data_track_start_lba);
    assert_eq!(data_trk.sector_count, data_track_sectors);
}

// ============================================================================
// 3. FIPS 180-4 SHA-1 & MusicBrainz / FreeDB DiscID + TOC/CD-TEXT Merge
// ============================================================================

#[test]
fn test_v5_sha1_and_musicbrainz_discid_official_vector() {
    // Official NIST FIPS 180-4 SHA-1 vectors: empty, "abc", 56-byte 2-block, and 112-byte 2-block
    assert_eq!(
        hex::encode(sha1_digest(b"")),
        "da39a3ee5e6b4b0d3255bfef95601890afd80709"
    );
    assert_eq!(
        hex::encode(sha1_digest(b"abc")),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        hex::encode(sha1_digest(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
    );
    assert_eq!(
        hex::encode(sha1_digest(
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
        )),
        "a49b2446a02c645bf419f995b67091253a04a259"
    );

    // MusicBrainz RFC-4648 variant alphabet (`+` -> `.`, `/` -> `_`, `=` -> `-`)
    assert_eq!(
        musicbrainz_base64_encode(&sha1_digest(b"")),
        "2jmj7l5rSw0yVb_vlWAYkK_YBwk-"
    );
    assert_eq!(
        musicbrainz_base64_encode(&sha1_digest(b"abc")),
        "qZk.NkcGgWq6PiVxeFDCbJzQ2J0-"
    );

    // Deterministic 2-track Red Book TOC & matching Enhanced CD TOC
    let pure_toc = RawCdToc {
        first_track: 1,
        last_track: 2,
        leadout_lba: 30_000,
        audio_leadout_lba: 30_000,
        tracks: vec![
            RawTocTrack {
                track_no: 1,
                start_lba: 0,
                sector_count: 15_000,
                is_audio: true,
                has_preemphasis: false,
                channels: 2,
            },
            RawTocTrack {
                track_no: 2,
                start_lba: 15_000,
                sector_count: 15_000,
                is_audio: true,
                has_preemphasis: false,
                channels: 2,
            },
        ],
        has_audio_tracks: true,
        has_data_tracks: false,
    };

    // Exact 804-ASCII-hex-character MusicBrainz specification preimage:
    // first="01", last="02", leadout=30150 (0x000075C6), t1=150 (0x00000096), t2=15150 (0x00003B2E), 97 * "00000000"
    let mut official_hex_preimage = String::from("0102000075C60000009600003B2E");
    for _ in 0..97 {
        official_hex_preimage.push_str("00000000");
    }
    assert_eq!(official_hex_preimage.len(), 804);
    let expected_mb_disc_id =
        musicbrainz_base64_encode(&sha1_digest(official_hex_preimage.as_bytes()));

    let computed_mb_id = compute_musicbrainz_disc_id(&pure_toc).expect("valid MusicBrainz DiscID");
    assert_eq!(computed_mb_id.len(), 28);
    assert_eq!(computed_mb_id, expected_mb_disc_id);
    assert_eq!(
        build_musicbrainz_toc_param(&pure_toc).as_deref(),
        Some("1 2 30150 150 15150")
    );

    // FreeDB DiscID: Track 1 abs=2s (sum=2), Track 2 abs=202s (sum=4) => checksum=0x06,
    // total_secs = 402 - 2 = 400 (0x0190), tracks = 0x02 => "06019002"
    let freedb_id = compute_freedb_disc_id(&pure_toc);
    assert_eq!(freedb_id, "06019002");

    // Enhanced CD with trailing data track after 11,400-sector gap must yield identical DiscIDs
    let mut enhanced_toc = pure_toc.clone();
    enhanced_toc.last_track = 3;
    enhanced_toc.leadout_lba = 72_000;
    enhanced_toc.has_data_tracks = true;
    enhanced_toc.tracks.push(RawTocTrack {
        track_no: 3,
        start_lba: 30_000 + 11_400,
        sector_count: 30_600,
        is_audio: false,
        has_preemphasis: false,
        channels: 0,
    });
    assert_eq!(
        compute_musicbrainz_disc_id(&enhanced_toc).unwrap(),
        computed_mb_id
    );
    assert_eq!(compute_freedb_disc_id(&enhanced_toc), "06019002");

    // Offline merge_toc_and_cdtext: TOC-only baseline vs. CD-TEXT enriched merge
    let toc_only_meta = merge_toc_and_cdtext(&enhanced_toc, None);
    assert_eq!(toc_only_meta.disc_id, computed_mb_id);
    assert_eq!(toc_only_meta.freedb_id, "06019002");
    assert_eq!(toc_only_meta.metadata_source, "toc");
    assert_eq!(toc_only_meta.album_title, "Audio CD");
    assert_eq!(toc_only_meta.artist, "Unknown Artist");
    assert_eq!(toc_only_meta.tracks.len(), 2);
    assert_eq!(toc_only_meta.tracks[0].title, "Track 01");
    assert_eq!(toc_only_meta.tracks[1].title, "Track 02");

    let mut track_titles = HashMap::new();
    track_titles.insert(1, "Waltz for Debby".to_string());
    let mut track_artists = HashMap::new();
    track_artists.insert(2, "Bill Evans Trio (Live)".to_string());
    let mut track_isrcs = HashMap::new();
    track_isrcs.insert(1, "USFI86100001".to_string());
    let cdtext = CdTextMetadata {
        album_title: Some("Waltz for Debby (1961)".to_string()),
        album_artist: Some("Bill Evans Trio".to_string()),
        upc_ean: Some("00025218939928".to_string()),
        track_titles,
        track_artists,
        track_isrcs,
    };

    let merged = merge_toc_and_cdtext(&enhanced_toc, Some(&cdtext));
    assert_eq!(merged.metadata_source, "cdtext");
    assert_eq!(merged.album_title, "Waltz for Debby (1961)");
    assert_eq!(merged.artist, "Bill Evans Trio");
    assert_eq!(merged.barcode.as_deref(), Some("00025218939928"));
    assert_eq!(merged.tracks.len(), 2);
    assert_eq!(merged.tracks[0].title, "Waltz for Debby");
    assert_eq!(merged.tracks[0].artist, "Bill Evans Trio");
    assert_eq!(merged.tracks[0].isrc.as_deref(), Some("USFI86100001"));
    assert_eq!(merged.tracks[1].title, "Track 02");
    assert_eq!(merged.tracks[1].artist, "Bill Evans Trio (Live)");
    assert!(merged.tracks[1].isrc.is_none());
}

// ============================================================================
// 4. Red Book 18-Byte CD-TEXT Pack Decoder
// ============================================================================

#[test]
fn test_v5_cdtext_18byte_pack_decoder() {
    let mut packs = Vec::new();
    let mut seq_no: u8 = 0;

    // 0x80: Multi-pack null-delimited Album Title + 3 Track Titles spanning 12-byte boundaries
    append_cdtext_fields_as_packs(
        &mut packs,
        0x80,
        &mut seq_no,
        0x00,
        &[
            b"Goldberg Variations (1981 Studio)",
            b"Aria",
            b"Variation 1 a 1 Clav.",
            b"Variation 2",
        ],
        false,
    );

    // 0x81: Performers with Red Book `\t` (0x09) repeat shorthand on Track 1 and Track 3
    append_cdtext_fields_as_packs(
        &mut packs,
        0x81,
        &mut seq_no,
        0x00,
        &[b"Glenn Gould", b"\t", b"Glenn Gould (Piano)", b"\t"],
        false,
    );

    // 0x8E: Album UPC/EAN (track 0) + per-track 12-char ISRCs (tracks 1..=3)
    append_cdtext_fields_as_packs(
        &mut packs,
        0x8E,
        &mut seq_no,
        0x00,
        &[
            b"074643777926",
            b"USSM18100001",
            b"USSM18100002",
            b"USSM18100003",
        ],
        false,
    );

    assert_eq!(packs.len() % 18, 0);
    let decoded = decode_cdtext_packs(&packs);
    assert_eq!(
        decoded.album_title.as_deref(),
        Some("Goldberg Variations (1981 Studio)")
    );
    assert_eq!(
        decoded.track_titles.get(&1).map(String::as_str),
        Some("Aria")
    );
    assert_eq!(
        decoded.track_titles.get(&2).map(String::as_str),
        Some("Variation 1 a 1 Clav.")
    );
    assert_eq!(
        decoded.track_titles.get(&3).map(String::as_str),
        Some("Variation 2")
    );

    assert_eq!(decoded.album_artist.as_deref(), Some("Glenn Gould"));
    assert_eq!(
        decoded.track_artists.get(&1).map(String::as_str),
        Some("Glenn Gould")
    );
    assert_eq!(
        decoded.track_artists.get(&2).map(String::as_str),
        Some("Glenn Gould (Piano)")
    );
    assert_eq!(
        decoded.track_artists.get(&3).map(String::as_str),
        Some("Glenn Gould (Piano)")
    );

    assert_eq!(decoded.upc_ean.as_deref(), Some("074643777926"));
    assert_eq!(
        decoded.track_isrcs.get(&1).map(String::as_str),
        Some("USSM18100001")
    );
    assert_eq!(
        decoded.track_isrcs.get(&2).map(String::as_str),
        Some("USSM18100002")
    );
    assert_eq!(
        decoded.track_isrcs.get(&3).map(String::as_str),
        Some("USSM18100003")
    );

    // Also verify 4-byte `IOCTL_CDROM_READ_TOC_EX` length-header envelope (`2 + packs.len()`)
    let toc_ex_len = (2 + packs.len()) as u16;
    let mut toc_ex_buf = Vec::with_capacity(4 + packs.len());
    toc_ex_buf.extend_from_slice(&toc_ex_len.to_be_bytes());
    toc_ex_buf.extend_from_slice(&[0x00, 0x00]);
    toc_ex_buf.extend_from_slice(&packs);
    assert_eq!(decode_cdtext_packs(&toc_ex_buf), decoded);

    // Verify DBCC double-byte Shift-JIS (`0x80` flag with double-NUL terminators)
    let (sjis_album, _, _) = encoding_rs::SHIFT_JIS.encode("坂本龍一");
    let (sjis_track1, _, _) = encoding_rs::SHIFT_JIS.encode("戦場のメリークリスマス");
    let mut sjis_packs = Vec::new();
    let mut sjis_seq = 0u8;
    append_cdtext_fields_as_packs(
        &mut sjis_packs,
        0x80,
        &mut sjis_seq,
        0x80,
        &[sjis_album.as_ref(), sjis_track1.as_ref()],
        true,
    );
    let sjis_decoded = decode_cdtext_packs(&sjis_packs);
    assert_eq!(sjis_decoded.album_title.as_deref(), Some("坂本龍一"));
    assert_eq!(
        sjis_decoded.track_titles.get(&1).map(String::as_str),
        Some("戦場のメリークリスマス")
    );
}

// ============================================================================
// 5. CD-DA HTTP/1.1 Loopback WAV Range Server & 2-Track RAM Prefetch Cache
// ============================================================================

#[tokio::test]
async fn test_v5_cdda_loopback_wav_range_and_ram_prefetch() {
    let reader_calls = Arc::new(AtomicUsize::new(0));
    let reader_calls_for_fn = Arc::clone(&reader_calls);

    let reader: SectorReaderFn = Arc::new(move |_drive, start_lba, sector_count| {
        reader_calls_for_fn.fetch_add(1, Ordering::SeqCst);
        Ok(generate_synthetic_cdda_range(start_lba, sector_count))
    });

    let server =
        OpticalCddaLoopbackServer::start_with_reader(reader).expect("start CD-DA loopback server");
    assert!(server.port() > 0);

    let disc_id = "v5-loopback-disc-001";
    let toc_tracks = vec![
        RawTocTrack {
            track_no: 1,
            start_lba: 0,
            sector_count: 4, // 9,408 PCM bytes => 9,452 total WAV bytes
            is_audio: true,
            has_preemphasis: false,
            channels: 2,
        },
        RawTocTrack {
            track_no: 2,
            start_lba: 4,
            sector_count: 30, // 70,560 PCM bytes (spans 26 + 4 sector bursts) => 70,604 WAV bytes
            is_audio: true,
            has_preemphasis: false,
            channels: 2,
        },
    ];
    server.register_disc_tracks(disc_id, "G:", &toc_tracks);

    let t1_pcm = generate_synthetic_cdda_range(0, 4);
    let t1_hdr = build_cdda_wav_header(t1_pcm.len() as u64, 2);
    let mut expected_t1_wav = Vec::with_capacity(44 + t1_pcm.len());
    expected_t1_wav.extend_from_slice(&t1_hdr);
    expected_t1_wav.extend_from_slice(&t1_pcm);

    let t2_pcm = generate_synthetic_cdda_range(4, 30);
    let t2_hdr = build_cdda_wav_header(t2_pcm.len() as u64, 2);
    let mut expected_t2_wav = Vec::with_capacity(44 + t2_pcm.len());
    expected_t2_wav.extend_from_slice(&t2_hdr);
    expected_t2_wav.extend_from_slice(&t2_pcm);

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build localhost HTTP client");

    let t1_url = server.track_stream_url(disc_id, 1);
    let t2_url = server.track_stream_url(disc_id, 2);

    // 1. Range: bytes=0-63 (44-byte RIFF WAVE header + first 20 PCM bytes)
    let resp_r1 = client
        .get(&t1_url)
        .header(reqwest::header::RANGE, "bytes=0-63")
        .send()
        .await
        .expect("GET Range bytes=0-63");
    assert_eq!(resp_r1.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp_r1
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 0-63/9452")
    );
    let body_r1 = resp_r1.bytes().await.expect("read Range 0-63 body");
    assert_eq!(body_r1.len(), 64);
    assert_eq!(&body_r1[0..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes([body_r1[4], body_r1[5], body_r1[6], body_r1[7]]),
        (t1_pcm.len() as u32) + 36
    );
    assert_eq!(&body_r1[8..12], b"WAVE");
    assert_eq!(&body_r1[12..16], b"fmt ");
    assert_eq!(
        u32::from_le_bytes([body_r1[16], body_r1[17], body_r1[18], body_r1[19]]),
        16
    );
    assert_eq!(u16::from_le_bytes([body_r1[20], body_r1[21]]), 1); // PCM
    assert_eq!(u16::from_le_bytes([body_r1[22], body_r1[23]]), 2); // 2 channels
    assert_eq!(
        u32::from_le_bytes([body_r1[24], body_r1[25], body_r1[26], body_r1[27]]),
        44_100
    );
    assert_eq!(
        u32::from_le_bytes([body_r1[28], body_r1[29], body_r1[30], body_r1[31]]),
        176_400
    );
    assert_eq!(u16::from_le_bytes([body_r1[32], body_r1[33]]), 4); // block_align
    assert_eq!(u16::from_le_bytes([body_r1[34], body_r1[35]]), 16); // 16-bit
    assert_eq!(&body_r1[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes([body_r1[40], body_r1[41], body_r1[42], body_r1[43]]),
        t1_pcm.len() as u32
    );
    assert_eq!(body_r1.as_ref(), &expected_t1_wav[0..=63]);

    // 2. Range: bytes=2350-4800 (crosses sector 0 -> sector 1 -> sector 2 boundaries)
    let resp_r2 = client
        .get(&t1_url)
        .header(reqwest::header::RANGE, "bytes=2350-4800")
        .send()
        .await
        .expect("GET Range bytes=2350-4800");
    assert_eq!(resp_r2.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp_r2
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 2350-4800/9452")
    );
    let body_r2 = resp_r2.bytes().await.expect("read Range 2350-4800 body");
    assert_eq!(body_r2.len(), 4800 - 2350 + 1);
    assert_eq!(body_r2.as_ref(), &expected_t1_wav[2350..=4800]);

    // 3. Full HTTP GET on Track 1 -> 200 OK with bit-exact 44-byte header + full PCM stream
    let resp_full = client.get(&t1_url).send().await.expect("full GET track 1");
    assert_eq!(resp_full.status(), reqwest::StatusCode::OK);
    let body_full = resp_full.bytes().await.expect("read full track 1 WAV");
    assert_eq!(body_full.as_ref(), expected_t1_wav.as_slice());

    // 4. Explicit async RAM prefetch on Track 2 -> populates `is_track_cached_in_ram`
    server.prefetch_track_async(disc_id, 2);
    for _ in 0..200 {
        if server.is_track_cached_in_ram(disc_id, 2) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        server.is_track_cached_in_ram(disc_id, 2),
        "Track 2 must be resident in RAM after prefetch_track_async"
    );

    // Serving Track 2 from RAM cache hits zero additional physical sector reads
    let reads_before_ram_hit = reader_calls.load(Ordering::SeqCst);
    let resp_t2_range = client
        .get(&t2_url)
        .header(reqwest::header::RANGE, "bytes=2350-4800")
        .send()
        .await
        .expect("GET cached Track 2 Range bytes=2350-4800");
    assert_eq!(resp_t2_range.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let body_t2_range = resp_t2_range.bytes().await.expect("cached Track 2 slice");
    assert_eq!(body_t2_range.as_ref(), &expected_t2_wav[2350..=4800]);
    assert_eq!(reader_calls.load(Ordering::SeqCst), reads_before_ram_hit);

    // 5. `clear_disc()` evicts RAM cache cleanly and unregisters tracks
    server.clear_disc();
    assert!(!server.is_track_cached_in_ram(disc_id, 1));
    assert!(!server.is_track_cached_in_ram(disc_id, 2));

    let resp_after_clear = client
        .get(&t2_url)
        .send()
        .await
        .expect("GET after clear_disc");
    assert_eq!(resp_after_clear.status(), reqwest::StatusCode::NOT_FOUND);
}

// ============================================================================
// 6. Optical Ripper Secure Double-Read 3-Pass CRC Recovery & Cancel Cleanup
// ============================================================================

#[test]
fn test_v5_optical_ripper_secure_double_read_and_cancel() {
    assert_eq!(crc32_fast(b"123456789"), 0xCBF4_3926);
    assert_eq!(
        sanitize_windows_filename("  Chopin: Ballade No. 1 / Op. 23? *Live*... "),
        "Chopin Ballade No. 1 Op. 23 Live"
    );

    let tmp = tempdir().expect("create ripper tempdir");

    // Part A: Secure Double-Read with simulated transient 1-pass sector corruption at LBA 204
    // AND transient corruption on pass 1 of the 3-pass retry so 2-of-3 CRC majority recovers bit-exact PCM!
    let burst_pass_count = Mutex::new(0u32);
    let single_retry_count = Mutex::new(0u32);

    let corrupting_reader = |_drive: &str, start_lba: u32, count: u32| -> AppResult<Vec<u8>> {
        let mut pcm = generate_synthetic_cdda_range(start_lba, count);
        if count == 26 && start_lba == 200 {
            let mut pass = burst_pass_count.lock().unwrap();
            *pass += 1;
            if *pass == 1 {
                // Corrupt sector offset 4 (LBA 204) during burst pass 1
                pcm[4 * CDDA_SECTOR_BYTES + 128] ^= 0xFF;
                pcm[4 * CDDA_SECTOR_BYTES + 1024] ^= 0x5A;
            }
        } else if count == 1 && start_lba == 204 {
            let mut retry_no = single_retry_count.lock().unwrap();
            *retry_no += 1;
            if *retry_no == 1 {
                // Also corrupt retry pass 1 of 3; retry passes 2 & 3 agree by CRC majority!
                pcm[64] ^= 0x01;
            }
        }
        Ok(pcm)
    };

    let secure_job = OpticalRipJob {
        disc_id: "v5-rip-disc-secure".to_string(),
        drive_letter: "G:".to_string(),
        album_title: " Chopin: 4 Ballades ".to_string(),
        artist: "Krystian Zimerman".to_string(),
        year: Some("1988".to_string()),
        cover_path: None,
        target_root_dir: tmp.path().join("secure_out"),
        secure_double_read: true,
        tracks: vec![OpticalRipJobTrack {
            track_no: 1,
            disc_no: 1,
            title: "Ballade No. 1 in G minor / Op. 23".to_string(),
            artist: "Krystian Zimerman".to_string(),
            isrc: Some("DEF058703201".to_string()),
            is_cdda: true,
            start_lba: 200,
            sector_count: 30, // 26-sector burst + 4-sector tail burst
            channels: 2,
            source_file_path: None,
            format: "CD-DA".to_string(),
        }],
    };

    let cancel_ok = OpticalRipCancelToken::new();
    let progress_log: Mutex<Vec<OpticalRipProgressEvent>> = Mutex::new(Vec::new());
    let rip_res = execute_optical_rip_with_reader(secure_job, &cancel_ok, corrupting_reader, |ev| {
        progress_log.lock().unwrap().push(ev);
    })
    .expect("secure double-read rip succeeds");

    assert!(!rip_res.cancelled);
    assert_eq!(rip_res.tracks_ripped, 1);
    assert!(rip_res.retried_sectors > 0);
    assert_eq!(rip_res.retried_sectors, 1);

    let out_dir = PathBuf::from(&rip_res.output_dir);
    let wav_path = out_dir.join("01 - Ballade No. 1 in G minor Op. 23.wav");
    let part_path = out_dir.join("01 - Ballade No. 1 in G minor Op. 23.wav.part");
    assert!(wav_path.is_file());
    assert!(!part_path.exists());

    // Verify 100% bit-exact recovered Red Book PCM payload
    let expected_pcm = generate_synthetic_cdda_range(200, 30);
    let wav_bytes = fs::read(&wav_path).expect("read ripped WAV");
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");
    assert_eq!(&wav_bytes[12..16], b"fmt ");
    assert_eq!(&wav_bytes[36..40], b"data");
    let data_chunk_len =
        u32::from_le_bytes([wav_bytes[40], wav_bytes[41], wav_bytes[42], wav_bytes[43]]) as usize;
    assert_eq!(data_chunk_len, expected_pcm.len());
    assert_eq!(
        &wav_bytes[44..44 + expected_pcm.len()],
        expected_pcm.as_slice()
    );

    let events = progress_log.lock().unwrap();
    let terminal_ev = events.last().expect("terminal rip progress event");
    assert!(!terminal_ev.running);
    assert_eq!(terminal_ev.verified_sectors, 30);
    assert_eq!(terminal_ev.retried_sectors, 1);

    // Also verify read-only Data-Disc inspection recognizes the bit-exact WAV folder deterministically
    let data_scan = scan_data_optical_disc(&out_dir).expect("scan synthetic data optical disc");
    assert!(data_scan.disc_id.starts_with("datadisc-"));
    assert_eq!(data_scan.tracks.len(), 1);
    assert_eq!(data_scan.sample_rate, 44_100);
    assert_eq!(data_scan.bit_depth, 16);

    // Part B: Mid-rip cancellation via `OpticalRipCancelToken` cleans up incomplete `.part` files
    let cancel_tok = OpticalRipCancelToken::new();
    let cancel_in_reader = cancel_tok.clone();
    let cancel_reader = move |_drive: &str, start_lba: u32, count: u32| -> AppResult<Vec<u8>> {
        if start_lba >= 26 {
            cancel_in_reader.cancel();
        }
        Ok(generate_synthetic_cdda_range(start_lba, count))
    };

    let cancel_job = OpticalRipJob {
        disc_id: "v5-rip-disc-cancel".to_string(),
        drive_letter: "G:".to_string(),
        album_title: "Cancel Verification".to_string(),
        artist: "Test Artist".to_string(),
        year: None,
        cover_path: None,
        target_root_dir: tmp.path().join("cancel_out"),
        secure_double_read: true,
        tracks: vec![OpticalRipJobTrack {
            track_no: 1,
            disc_no: 1,
            title: "Unfinished Track".to_string(),
            artist: "Test Artist".to_string(),
            isrc: None,
            is_cdda: true,
            start_lba: 0,
            sector_count: 78,
            channels: 2,
            source_file_path: None,
            format: "CD-DA".to_string(),
        }],
    };

    let cancel_res = execute_optical_rip_with_reader(cancel_job, &cancel_tok, cancel_reader, |_| {})
        .expect("cancelled rip returns clean Ok result");
    assert!(cancel_res.cancelled);
    assert_eq!(cancel_res.tracks_ripped, 0);

    let cancel_out_dir = PathBuf::from(&cancel_res.output_dir);
    assert!(
        !cancel_out_dir.exists(),
        "newly created empty cancel output dir must be removed on zero-track cancellation"
    );

    let cancel_out = tmp.path().join("cancel_out");
    if cancel_out.exists() {
        let leftover_parts: Vec<_> = fs::read_dir(&cancel_out)
            .expect("read cancel_out parent dir")
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                name.ends_with(".wav.part") || name.ends_with(".part")
            })
            .collect();
        assert!(
            leftover_parts.is_empty(),
            "no .wav.part or .part leftover files may remain under cancel_out after cancellation"
        );
    }
}

// ============================================================================
// 7. SQLite Optical Disc Cache, User-Edit Preservation & Virtual Playable Track
// ============================================================================

#[test]
fn test_v5_sqlite_optical_disc_cache_and_user_edit_persistence() {
    let db = Database::new_in_memory().expect("open in-memory SQLite");
    let tmp = tempdir().expect("create cover tempdir");
    let cover_a = tmp.path().join("optical_cover_a.jpg");
    let cover_b = tmp.path().join("optical_cover_b.png");
    fs::write(&cover_a, b"\xFF\xD8\xFF\xE0fake-jpeg-cover").expect("write cover_a");
    fs::write(&cover_b, b"\x89PNG\r\n\x1A\nfake-png-cover").expect("write cover_b");
    let cover_a_str = cover_a.to_string_lossy().into_owned();
    let cover_b_str = cover_b.to_string_lossy().into_owned();

    // Persist v5 AppSettings fields in SQLite and verify roundtrip
    let mut custom_settings = db.get_settings().expect("load default settings");
    assert!(custom_settings.release_exclusive_on_pause);
    assert_eq!(custom_settings.optical_auto_action, "notify");
    custom_settings.release_exclusive_on_pause = false;
    custom_settings.optical_auto_action = "play".to_string();
    custom_settings.optical_rip_target_dir = Some(r"D:\HiResOpticalRips".to_string());
    db.save_settings(&custom_settings).expect("save v5 settings");
    let reloaded_settings = db.get_settings().expect("reload v5 settings");
    assert!(!reloaded_settings.release_exclusive_on_pause);
    assert_eq!(reloaded_settings.optical_auto_action, "play");
    assert_eq!(
        reloaded_settings.optical_rip_target_dir.as_deref(),
        Some(r"D:\HiResOpticalRips")
    );

    let disc_id = "2jmj7l5rSw0yVb_vlWAYkK_YBwk-";
    assert!(db.get_optical_disc_cache(disc_id).unwrap().is_none());

    // 1. Pre-seeding cover via `update_optical_disc_cover` creates placeholder row
    db.update_optical_disc_cover(disc_id, Some(&cover_a_str), 1_710_000_100)
        .expect("seed optical disc cover");
    let seeded = db
        .get_optical_disc_cache(disc_id)
        .unwrap()
        .expect("seeded row");
    assert_eq!(seeded.cover_path.as_deref(), Some(cover_a_str.as_str()));
    assert_eq!(seeded.cover_updated_at, 1_710_000_100);
    assert!(!seeded.user_edited);

    // 2. Auto metadata upsert (`user_edited = false, cover_path = None`) preserves existing cover
    let mb_record = CachedOpticalDiscRecord {
        disc_id: disc_id.to_string(),
        title: "Kleiber: Beethoven Symphonies Nos. 5 & 7".to_string(),
        artist: "Carlos Kleiber / Wiener Philharmoniker".to_string(),
        year: Some("1975".to_string()),
        label: Some("Deutsche Grammophon".to_string()),
        catalog_no: Some("447 400-2".to_string()),
        release_mbid: Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string()),
        metadata_source: "musicbrainz".to_string(),
        tracks: vec![
            CachedOpticalTrackMeta {
                track_no: 1,
                title: "Symphony No. 5: I. Allegro con brio".to_string(),
                artist: "Carlos Kleiber".to_string(),
                isrc: Some("DEDG17500001".to_string()),
            },
            CachedOpticalTrackMeta {
                track_no: 2,
                title: "Symphony No. 5: II. Andante con moto".to_string(),
                artist: "Carlos Kleiber".to_string(),
                isrc: Some("DEDG17500002".to_string()),
            },
        ],
        cover_path: None,
        cover_updated_at: 0,
        user_edited: false,
        updated_at: 1_710_000_200,
    };
    db.upsert_optical_disc_cache(&mb_record)
        .expect("upsert auto optical disc cache");

    let after_mb = db
        .get_optical_disc_cache(disc_id)
        .unwrap()
        .expect("loaded mb record");
    assert_eq!(
        after_mb.title,
        "Kleiber: Beethoven Symphonies Nos. 5 & 7"
    );
    assert_eq!(after_mb.cover_path.as_deref(), Some(cover_a_str.as_str()));
    assert_eq!(after_mb.cover_updated_at, 1_710_000_100);
    assert!(!after_mb.user_edited);
    assert_eq!(after_mb.tracks.len(), 2);

    // 3. User metadata edit via `OpticalService::update_disc_meta` sets `user_edited = true`
    //    and preserves untouched tracks, `release_mbid`, and cached cover!
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread runtime");
    rt.block_on(async {
        let artwork = ArtworkService::new(db.clone()).expect("init ArtworkService");
        let noop_reader: SectorReaderFn = Arc::new(|_d, _lba, cnt| {
            Ok(vec![0u8; (cnt as usize) * CDDA_SECTOR_BYTES])
        });
        let cdda_srv =
            OpticalCddaLoopbackServer::start_with_reader(noop_reader).expect("init loopback");
        let optical_svc =
            OpticalService::with_cdda_server(db.clone(), artwork, cdda_srv).expect("init optical");

        optical_svc
            .update_disc_meta(OpticalUpdateMetaRequest {
                disc_id: disc_id.to_string(),
                album_title: "Beethoven: Symphonies Nos. 5 & 7 (Originals Remaster)".to_string(),
                artist: "Carlos Kleiber & Wiener Philharmoniker".to_string(),
                year: Some("1995".to_string()),
                label: Some("DG Originals".to_string()),
                catalog_no: Some("447 400-2".to_string()),
                track_titles: Some(vec![(
                    1,
                    "I. Allegro con brio (Remastered)".to_string(),
                    "Carlos Kleiber & Wiener Philharmoniker".to_string(),
                )]),
            })
            .await
            .expect("update_disc_meta persists user edits");
    });

    // 4. Subsequent `update_optical_disc_cover` updates cover WITHOUT clearing `user_edited` or custom tags
    db.update_optical_disc_cover(disc_id, Some(&cover_b_str), 1_710_000_500)
        .expect("update cover on user-edited disc");

    let user_cached = db
        .get_optical_disc_cache(disc_id)
        .unwrap()
        .expect("loaded user-edited record");
    assert!(user_cached.user_edited);
    assert_eq!(user_cached.metadata_source, "user");
    assert_eq!(
        user_cached.title,
        "Beethoven: Symphonies Nos. 5 & 7 (Originals Remaster)"
    );
    assert_eq!(
        user_cached.artist,
        "Carlos Kleiber & Wiener Philharmoniker"
    );
    assert_eq!(user_cached.year.as_deref(), Some("1995"));
    assert_eq!(user_cached.label.as_deref(), Some("DG Originals"));
    assert_eq!(
        user_cached.release_mbid.as_deref(),
        Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
    );
    assert_eq!(
        user_cached.cover_path.as_deref(),
        Some(cover_b_str.as_str())
    );
    assert_eq!(user_cached.cover_updated_at, 1_710_000_500);
    assert_eq!(user_cached.tracks.len(), 2);
    assert_eq!(
        user_cached.tracks[0].title,
        "I. Allegro con brio (Remastered)"
    );
    assert_eq!(
        user_cached.tracks[1].title,
        "Symphony No. 5: II. Andante con moto"
    );

    // 5. `OpticalTrack::to_playable_local_track` contract (`id = "optical::..."`, `album_id = "optical::..."`)
    let optical_track = OpticalTrack {
        id: format!("optical::{disc_id}::01"),
        disc_id: disc_id.to_string(),
        track_no: 1,
        disc_no: 1,
        title: user_cached.tracks[0].title.clone(),
        artist: user_cached.tracks[0].artist.clone(),
        isrc: user_cached.tracks[0].isrc.clone(),
        start_lba: 0,
        sector_count: 33_150,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: 442.0,
        format: "CD-DA".to_string(),
        sample_rate: 44_100,
        bit_depth: 16,
        channels: 2,
        bitrate_kbps: 1411,
        stream_url: format!("http://127.0.0.1:51234/optical/{disc_id}/01.wav"),
        cue_path: None,
        ram_cached: true,
    };

    let playable = optical_track.to_playable_local_track(user_cached.cover_path.as_deref());
    assert!(playable.id.starts_with("optical::"));
    assert_eq!(playable.id, format!("optical::{disc_id}::01"));
    assert!(playable.album_id.starts_with("optical::"));
    assert_eq!(playable.album_id, format!("optical::{disc_id}"));
    assert_eq!(playable.file_path, optical_track.stream_url);
    assert_eq!(playable.format, "CD-DA");
    assert_eq!(playable.sample_rate, 44_100);
    assert_eq!(playable.bit_depth, 16);
    assert_eq!(playable.channels, 2);
    assert_eq!(playable.bitrate_kbps, 1411);
    assert_eq!(playable.cover_path.as_deref(), Some(cover_b_str.as_str()));
    assert!(!playable.is_favorite);

    assert!(db.delete_optical_disc_cache(disc_id).unwrap());
    assert!(db.get_optical_disc_cache(disc_id).unwrap().is_none());
}

// ============================================================================
// 8. USB DAC Standby vs. Runtime Fallback & Pause-Idle WASAPI Exclusive Release
// ============================================================================

#[test]
fn test_v5_dac_standby_vs_runtime_fallback_and_idle_exclusive_release() {
    let raw_guid_id = "wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}";
    let chained_mmdev_id = "{0.0.0.00000000}.{0895ce88-4c5a-4d19-9e08-123456789abc}";

    // Never leak raw `{guid}` or `wasapi/{guid}` tokens
    assert_eq!(
        sanitize_output_device_label(raw_guid_id),
        DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL
    );
    assert_eq!(
        sanitize_output_device_label(chained_mmdev_id),
        DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL
    );
    assert_eq!(
        sanitize_output_device_label(&format!("xDuoo XD05 Pro ({raw_guid_id})")),
        "xDuoo XD05 Pro"
    );
    let scrubbed_err = clean_fallback_reason_text(
        &format!("独占初始化失败: {raw_guid_id} 正被其它进程占用"),
        Some("Topping D90 III"),
    );
    assert!(scrubbed_err.contains("Topping D90 III"));
    assert!(!scrubbed_err.contains('{'));
    assert!(!scrubbed_err.contains('}'));
    assert!(!scrubbed_err.to_ascii_lowercase().contains("wasapi/"));

    // A. `"auto"` or online matching external DAC -> `OutputFallbackKind::None`
    let auto_ok =
        classify_output_device_fallback("auto", None, "auto", true, false, false, None);
    assert_eq!(auto_ok.kind, OutputFallbackKind::None);
    assert!(auto_ok.standby_device_name.is_none());
    assert!(auto_ok.runtime_fallback_reason.is_none());

    let online_dac_ok = classify_output_device_fallback(
        raw_guid_id,
        Some("xDuoo USB Audio 2.0"),
        raw_guid_id,
        true,
        false,
        false,
        None,
    );
    assert_eq!(online_dac_ok.kind, OutputFallbackKind::None);
    assert!(online_dac_ok.standby_device_name.is_none());
    assert!(online_dac_ok.runtime_fallback_reason.is_none());

    // B. External USB DAC powered off at idle -> `StandbyOffline` with `runtime_fallback_reason == None`
    let idle_standby = classify_output_device_fallback(
        raw_guid_id,
        Some(&format!("xDuoo USB Audio 2.0 ({raw_guid_id})")),
        "auto",
        false,
        false,
        false,
        Some(&format!("设备 {raw_guid_id} 当前未连接")),
    );
    assert_eq!(idle_standby.kind, OutputFallbackKind::StandbyOffline);
    assert!(idle_standby.is_standby_offline());
    assert!(!idle_standby.is_runtime_fallback());
    assert_eq!(
        idle_standby.standby_device_name.as_deref(),
        Some("xDuoo USB Audio 2.0")
    );
    assert!(idle_standby.runtime_fallback_reason.is_none());

    let idle_standby_guid_only = classify_output_device_fallback(
        raw_guid_id,
        Some(chained_mmdev_id),
        "auto",
        false,
        false,
        false,
        None,
    );
    assert_eq!(
        idle_standby_guid_only.kind,
        OutputFallbackKind::StandbyOffline
    );
    assert_eq!(
        idle_standby_guid_only.standby_device_name.as_deref(),
        Some(DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL)
    );
    assert!(idle_standby_guid_only.runtime_fallback_reason.is_none());

    // C. Mid-playback USB drop & WASAPI Exclusive init failure -> `RuntimeFallback` (zero raw GUIDs)
    let mid_drop = classify_output_device_fallback(
        raw_guid_id,
        Some("xDuoo USB Audio 2.0"),
        "auto",
        false,
        true,
        false,
        Some(&format!("播放途中 {raw_guid_id} USB 断开，已回退默认输出")),
    );
    assert_eq!(mid_drop.kind, OutputFallbackKind::RuntimeFallback);
    assert!(mid_drop.is_runtime_fallback());
    assert!(mid_drop.standby_device_name.is_none());
    let drop_reason = mid_drop
        .runtime_fallback_reason
        .expect("mid-playback drop must populate runtime_fallback_reason");
    assert!(drop_reason.contains("xDuoo USB Audio 2.0"));
    assert!(!drop_reason.contains('{'));
    assert!(!drop_reason.contains('}'));
    assert!(!drop_reason.to_ascii_lowercase().contains("wasapi/"));

    let excl_fail = classify_output_device_fallback(
        raw_guid_id,
        None,
        raw_guid_id,
        true,
        false,
        true,
        None,
    );
    assert_eq!(excl_fail.kind, OutputFallbackKind::RuntimeFallback);
    assert!(excl_fail.standby_device_name.is_none());
    let excl_reason = excl_fail
        .runtime_fallback_reason
        .expect("exclusive failure reason");
    assert!(excl_reason.contains(DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL));
    assert!(!excl_reason.contains('{'));

    // D. `IdleExclusiveReleaseController`: 3000ms pause countdown -> seek update -> single-winner resume
    assert_eq!(DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS, 3);
    let ctrl = Arc::new(IdleExclusiveReleaseController::new(
        true,
        DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS,
    ));
    assert!(ctrl.is_enabled());
    assert_eq!(ctrl.threshold_ms(), 3_000);
    assert!(!ctrl.is_released());

    ctrl.notify_paused(10_000, r"D:\Music\Mahler_Sym5.flac", 64.25, 12.0, Some(420.0));
    // Subsequent poll-tick notify_paused must be idempotent and never push back the 10_000ms deadline
    ctrl.notify_paused(11_500, r"D:\Music\Mahler_Sym5.flac", 64.25, 12.0, Some(420.0));

    // Before 3000ms (2999ms elapsed) -> must NOT release yet
    assert!(ctrl.poll_should_release(12_999, true, false).is_none());
    assert!(!ctrl.is_released());
    // Shared mode (`wasapi_exclusive_active == false`) or actively playing (`is_playing == true`) -> no release
    assert!(ctrl.poll_should_release(13_500, false, false).is_none());
    assert!(ctrl.poll_should_release(13_500, true, true).is_none());

    // Exact 3000ms threshold (`now_ms = 13_000`) in WASAPI Exclusive pause -> releases lock once!
    let released_bm = ctrl
        .poll_should_release(13_000, true, false)
        .expect("should release WASAPI Exclusive lock at 3000ms");
    assert!(ctrl.is_released());
    assert_eq!(released_bm.file_path, r"D:\Music\Mahler_Sym5.flac");
    assert!((released_bm.position_secs - 64.25).abs() < 1e-9);
    assert!((released_bm.start_secs - 12.0).abs() < 1e-9);
    assert_eq!(released_bm.end_secs, Some(420.0));
    assert_eq!(released_bm.released_at_ms, 13_000);

    // Subsequent poll ticks while already released must return None
    assert!(ctrl.poll_should_release(13_250, true, false).is_none());

    // Seeking while suspended updates the bookmark position seamlessly
    ctrl.update_suspended_seek(188.5);
    let peeked = ctrl.peek_bookmark().expect("bookmark remains inspectable");
    assert!((peeked.position_secs - 188.5).abs() < 1e-9);

    // Single-winner `take_resume_bookmark` across 8 racing threads
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::with_capacity(8);
    for _ in 0..8 {
        let ctrl_c = Arc::clone(&ctrl);
        let bar_c = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            bar_c.wait();
            ctrl_c.take_resume_bookmark()
        }));
    }

    let winners: Vec<_> = handles
        .into_iter()
        .filter_map(|h| h.join().expect("thread join"))
        .collect();
    assert_eq!(
        winners.len(),
        1,
        "take_resume_bookmark must have strictly one winner"
    );
    assert_eq!(winners[0].file_path, r"D:\Music\Mahler_Sym5.flac");
    assert!((winners[0].position_secs - 188.5).abs() < 1e-9);
    assert!((winners[0].start_secs - 12.0).abs() < 1e-9);
    assert_eq!(winners[0].end_secs, Some(420.0));
    assert!(!ctrl.is_released());
    assert!(ctrl.peek_bookmark().is_none());
}

// ============================================================================
// 9. Compilation CD Tracklist Placeholder Detection & GnuDB XMCD Parser
// ============================================================================

#[test]
fn test_v5_cd_tracklist_placeholder_healing_and_gnudb_cddb_parser() {
    use crate::optical::metadata::{is_placeholder_track_title, parse_cddb_xmcd_record};

    assert!(is_placeholder_track_title("Track 01", 1));
    assert!(is_placeholder_track_title("Track 1", 1));
    assert!(is_placeholder_track_title("Track 38", 38));
    assert!(is_placeholder_track_title("", 2));
    assert!(!is_placeholder_track_title(
        "真夜中のドア〜stay with me（シングル・ヴァージョン)",
        2
    ));
    assert!(!is_placeholder_track_title("CITY POP LOVE Intro", 1));

    let toc = RawCdToc {
        first_track: 1,
        last_track: 3,
        leadout_lba: 35_114,
        audio_leadout_lba: 35_114,
        tracks: vec![
            RawTocTrack {
                track_no: 1,
                start_lba: 0,
                sector_count: 1_494,
                is_audio: true,
                has_preemphasis: false,
                channels: 2,
            },
            RawTocTrack {
                track_no: 2,
                start_lba: 1_494,
                sector_count: 15_133,
                is_audio: true,
                has_preemphasis: false,
                channels: 2,
            },
            RawTocTrack {
                track_no: 3,
                start_lba: 16_627,
                sector_count: 18_487,
                is_audio: true,
                has_preemphasis: false,
                channels: 2,
            },
        ],
        has_audio_tracks: true,
        has_data_tracks: false,
    };

    let xmcd = "\
210 misc 2d01d503 CD database entry follows (until terminating `.')
# xmcd
DTITLE=Various / シティポップ LOVE 〜Long Vacation〜
DYEAR=2023
TTITLE0=CITY POP LOVE Intro
TTITLE1=松原みき / 真夜中のドア〜stay with me
TTITLE2=EPO / 土曜の夜はパラダイス
EXTD=
.
";

    let parsed = parse_cddb_xmcd_record(xmcd, "disc-test", "2d01d503", &toc, None)
        .expect("parse GnuDB XMCD compilation record");
    assert_eq!(parsed.metadata_source, "gnudb");
    assert_eq!(parsed.album_title, "シティポップ LOVE 〜Long Vacation〜");
    assert_eq!(parsed.artist, "Various Artists");
    assert_eq!(parsed.year.as_deref(), Some("2023"));
    assert_eq!(parsed.tracks.len(), 3);
    assert_eq!(parsed.tracks[0].title, "CITY POP LOVE Intro");
    assert_eq!(parsed.tracks[0].artist, "Various Artists");
    assert_eq!(parsed.tracks[1].title, "真夜中のドア〜stay with me");
    assert_eq!(parsed.tracks[1].artist, "松原みき");
    assert_eq!(parsed.tracks[2].title, "土曜の夜はパラダイス");
    assert_eq!(parsed.tracks[2].artist, "EPO");
}
