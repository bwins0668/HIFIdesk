use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use tempfile::tempdir;

use crate::audio::ab_compare::AbCompareManager;
use crate::audio::channel_guard::{
    evaluate_channel_guard, format_channel_layout_label, ChannelGuardDecision,
    MPV_AUDIO_CHANNELS_AUTO_SAFE, MPV_AUDIO_CHANNELS_STEREO,
};
use crate::audio::cue_splitter::{
    align_cue_frame_index, execute_cue_split, preview_cue_split, CueSplitControl,
};
use crate::audio::dac_caps::{
    match_mpv_device_guid, select_nearest_integer_rate, wave_format_extensible_size, WaveFormatEx,
    WaveFormatExtensible,
};
use crate::audio::purity::inspect_track_purity;
use crate::audio::sacd_export::{extract_sacd_iso_to_dsf, SacdExportControl};
use crate::audio::sacd_iso::{
    bit_reverse_byte, format_sacd_track_uri, inspect_sacd_iso, is_sacd_iso_file,
    parse_sacd_track_uri, SacdLoopbackServer, SacdVirtualDsfReader,
};
use crate::audio::scanner::parse_dsf_header;
use crate::audio::spectrum_audit::SPECTRUM_BIN_COUNT;
use crate::audio::taskbar_thumb::{
    compute_taskbar_progress_permille, map_thumb_button_id, TaskbarMediaAction, THUMB_BTN_NEXT_ID,
    THUMB_BTN_PLAY_PAUSE_ID, THUMB_BTN_PREV_ID,
};
use crate::dap::tags::read_dsf_id3_tags;
use crate::models::{LocalAlbum, LocalTrack};
use crate::pipeline::batch_queue::{
    compare_online_vs_local_spec, normalize_album_match_key, score_format_spec, LocalSpecMatchKind,
};
use crate::updater::{format_display_version, parse_semver_tuple, CURRENT_APP_VERSION};

const SACD_SECTOR_BYTES: usize = 2048;
const SACD_MASTER_TOC_LSN: usize = 510;
const SACD_MAX_TRACKS: usize = 255;
const SACD_DSD64_RATE: u32 = 2_822_400;

fn write_sector(image: &mut [u8], lsn: usize, payload: &[u8; SACD_SECTOR_BYTES]) {
    let off = lsn * SACD_SECTOR_BYTES;
    image[off..off + SACD_SECTOR_BYTES].copy_from_slice(payload);
}

fn synth_tones(sample_rate: u32, len: usize, tones: &[(f64, f64)]) -> Vec<f64> {
    let sr = sample_rate as f64;
    (0..len)
        .map(|n| {
            let t = (n as f64) / sr;
            let sum: f64 = tones
                .iter()
                .map(|&(hz, amp)| amp * (std::f64::consts::TAU * hz * t).sin())
                .sum();
            sum.clamp(-1.0, 1.0)
        })
        .collect()
}

fn write_pcm_wav_stereo(path: &Path, sample_rate: u32, bits_per_sample: u16, pcm_payload: &[u8]) {
    let channels: u16 = 2;
    let bytes_per_sample = bits_per_sample / 8;
    let block_align = channels * bytes_per_sample;
    let byte_rate = sample_rate * (block_align as u32);
    let data_size = pcm_payload.len() as u32;
    let riff_size = 36 + data_size;

    let mut f = File::create(path).expect("create synthetic WAV");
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
    f.write_all(pcm_payload).unwrap();
}

fn write_wav_24bit_stereo_from_mono(path: &Path, sample_rate: u32, mono: &[f64]) {
    let mut payload = Vec::with_capacity(mono.len() * 6);
    for &s in mono {
        let v = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
        let b = v.to_le_bytes();
        payload.extend_from_slice(&b[0..3]);
        payload.extend_from_slice(&b[0..3]);
    }
    write_pcm_wav_stereo(path, sample_rate, 24, &payload);
}

fn write_wav_16bit_stereo_from_mono(path: &Path, sample_rate: u32, mono: &[f64]) {
    let mut payload = Vec::with_capacity(mono.len() * 4);
    for &s in mono {
        let v = (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
        let b = v.to_le_bytes();
        payload.extend_from_slice(&b);
        payload.extend_from_slice(&b);
    }
    write_pcm_wav_stereo(path, sample_rate, 16, &payload);
}

fn extract_wav_data_chunk(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).expect("read WAV file");
    assert!(bytes.len() >= 44, "WAV too small: {}", bytes.len());
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let start = pos + 8;
        let end = start + chunk_size;
        if chunk_id == b"data" {
            return bytes[start..end].to_vec();
        }
        pos = end + (chunk_size & 1);
    }
    panic!("WAV file {} missing data chunk", path.display());
}

fn http_get_loopback(url: &str) -> (String, Vec<u8>) {
    let rest = url
        .strip_prefix("http://")
        .expect("loopback URL must start with http://");
    let (host_port, path) = rest.split_once('/').expect("loopback URL must have path");
    let mut stream = TcpStream::connect(host_port).expect("connect to loopback server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");

    let req = format!("GET /{path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).expect("write request");
    stream.flush().expect("flush request");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read response");

    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response missing CRLFCRLF header terminator");
    let headers = String::from_utf8(raw[..sep].to_vec()).expect("valid UTF-8 HTTP headers");
    let body = raw[sep + 4..].to_vec();
    (headers, body)
}

fn make_ab_track(
    id: &str,
    title: &str,
    file_path: &str,
    format: &str,
    sample_rate: u32,
    bit_depth: u16,
    duration_secs: f64,
) -> LocalTrack {
    LocalTrack {
        id: id.to_string(),
        album_id: format!("album-{id}"),
        disc_no: 1,
        track_no: 1,
        title: title.to_string(),
        artist: "Reference Artist".to_string(),
        file_path: file_path.to_string(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs,
        format: format.to_string(),
        sample_rate,
        bit_depth,
        channels: 2,
        bitrate_kbps: 0,
        is_favorite: false,
        cover_path: None,
        ..Default::default()
    }
}

fn make_local_album(
    id: &str,
    title: &str,
    artist: &str,
    format_badge: &str,
    sample_rate: u32,
    bit_depth: u16,
) -> LocalAlbum {
    LocalAlbum {
        id: id.to_string(),
        title: title.to_string(),
        artist: artist.to_string(),
        format_badge: format_badge.to_string(),
        sample_rate,
        bit_depth,
        cover_path: None,
        cover_updated_at: 0,
        folder_path: format!(r"E:\Music\{artist} - {title}"),
        track_count: 8,
        total_duration_secs: 2400.0,
        is_favorite: false,
        added_at: 0,
        ..Default::default()
    }
}

#[test]
fn test_v3_dac_caps_layout_guid_matching_and_integer_rate_selection() {
    // Packed WAVEFORMATEXTENSIBLE must be exactly 40 bytes (18B WAVEFORMATEX + 22B ext) for WASAPI.
    assert_eq!(wave_format_extensible_size(), 40);
    assert_eq!(std::mem::size_of::<WaveFormatExtensible>(), 40);
    assert_eq!(std::mem::size_of::<WaveFormatEx>(), 18);

    // Case-insensitive mpv WASAPI GUID matching and mismatch / invalid-prefix rejection.
    let endpoint = "{0.0.0.00000000}.{0895CE88-1234-4ABC-9DEF-0123456789AB}";
    assert!(match_mpv_device_guid(
        "wasapi/{0895ce88-1234-4abc-9def-0123456789ab}",
        endpoint
    ));
    assert!(match_mpv_device_guid(
        "WASAPI/{0895CE88-1234-4ABC-9DEF-0123456789AB}",
        endpoint
    ));
    assert!(match_mpv_device_guid(
        "wasapi/0895ce88-1234-4abc-9def-0123456789ab",
        endpoint
    ));
    assert!(!match_mpv_device_guid(
        "wasapi/{ffffffff-1234-4abc-9def-0123456789ab}",
        endpoint
    ));
    assert!(!match_mpv_device_guid("auto", endpoint));
    assert!(!match_mpv_device_guid(
        "openal/{0895ce88-1234-4abc-9def-0123456789ab}",
        endpoint
    ));
    assert!(!match_mpv_device_guid("wasapi/{0.0.0.00000000}", endpoint));
    assert!(!match_mpv_device_guid("", endpoint));

    // Integer clock-family sample rate selection.
    assert_eq!(
        select_nearest_integer_rate(384_000, &[44_100, 48_000, 96_000, 192_000]),
        Some(192_000)
    );
    assert_eq!(
        select_nearest_integer_rate(352_800, &[44_100, 88_200, 176_400]),
        Some(176_400)
    );
    assert_eq!(
        select_nearest_integer_rate(96_000, &[44_100, 48_000, 96_000, 192_000]),
        Some(96_000)
    );
    assert_eq!(
        select_nearest_integer_rate(44_100, &[88_200, 176_400]),
        Some(88_200)
    );
    assert_eq!(select_nearest_integer_rate(96_000, &[]), None);
    assert_eq!(select_nearest_integer_rate(0, &[44_100, 48_000]), None);
}

#[test]
fn test_v3_sacd_iso_toc_virtual_dsf_dop_and_export_roundtrip() {
    let dir = tempdir().expect("create tempdir");

    // Non-SACD `.iso` must return false and fail inspection cleanly.
    let fake_iso = dir.path().join("not_sacd.iso");
    fs::write(&fake_iso, vec![0x5Au8; 520 * SACD_SECTOR_BYTES]).expect("write non-SACD ISO");
    assert!(!is_sacd_iso_file(&fake_iso));
    assert!(inspect_sacd_iso(&fake_iso).is_err());

    // Build synthetic 2048B-sector Scarlett Book SACD `.iso` with 2 uncompressed DSD64 tracks.
    let area1_lsn: usize = 544;
    let t1_start_lsn: usize = 600;
    let t1_len_lsn: usize = 4; // 4 sectors = exact 1 DSF superblock (4096B L + 4096B R)
    let t2_start_lsn: usize = 604;
    let t2_len_lsn: usize = 5; // 5 sectors = 2 DSF superblocks (tests 0x96 DSD silence padding)
    let total_sectors: usize = 616;

    let mut image = vec![0u8; total_sectors * SACD_SECTOR_BYTES];

    // 1. SACDMTOC at LSN 510
    let mut mtoc = [0u8; SACD_SECTOR_BYTES];
    mtoc[0..8].copy_from_slice(b"SACDMTOC");
    mtoc[8] = 1;
    mtoc[9] = 20;
    let catalog = b"HRD-SACD-300";
    mtoc[24..24 + catalog.len()].copy_from_slice(catalog);
    mtoc[64..68].copy_from_slice(&(area1_lsn as u32).to_be_bytes());
    mtoc[82..84].copy_from_slice(&8u16.to_be_bytes());
    mtoc[118..120].copy_from_slice(&2026u16.to_be_bytes());
    mtoc[126] = 1;
    mtoc[136] = 0; // UTF-8
    write_sector(&mut image, SACD_MASTER_TOC_LSN, &mtoc);

    // 2. SACDText at LSN 511
    let mut mtext = [0u8; SACD_SECTOR_BYTES];
    mtext[0..8].copy_from_slice(b"SACDText");
    let album_title = b"Reference SACD Master";
    let album_artist = b"HiRes Ensemble";
    let title_off: usize = 48;
    let artist_off: usize = title_off + album_title.len() + 1;
    mtext[16..18].copy_from_slice(&(title_off as u16).to_be_bytes());
    mtext[title_off..title_off + album_title.len()].copy_from_slice(album_title);
    mtext[18..20].copy_from_slice(&(artist_off as u16).to_be_bytes());
    mtext[artist_off..artist_off + album_artist.len()].copy_from_slice(album_artist);
    write_sector(&mut image, SACD_MASTER_TOC_LSN + 1, &mtext);

    // 3. TWOCHTOC at LSN 544
    let mut twoch = [0u8; SACD_SECTOR_BYTES];
    twoch[0..8].copy_from_slice(b"TWOCHTOC");
    twoch[10..12].copy_from_slice(&6u16.to_be_bytes());
    twoch[16..20].copy_from_slice(&SACD_DSD64_RATE.to_be_bytes());
    twoch[20] = 2; // uncompressed DSD
    twoch[21] = 0;
    twoch[32] = 2; // 2ch stereo
    twoch[69] = 2; // 2 tracks
    twoch[90] = 0; // UTF-8
    twoch[128..130].copy_from_slice(&2u16.to_be_bytes()); // SACDTTXT at area1_lsn + 2
    write_sector(&mut image, area1_lsn, &twoch);

    // 4. SACDTRL1 at LSN 545
    let mut trl1 = [0u8; SACD_SECTOR_BYTES];
    trl1[0..8].copy_from_slice(b"SACDTRL1");
    trl1[8..12].copy_from_slice(&(t1_start_lsn as u32).to_be_bytes());
    trl1[12..16].copy_from_slice(&(t2_start_lsn as u32).to_be_bytes());
    let len_base = 8 + SACD_MAX_TRACKS * 4;
    trl1[len_base..len_base + 4].copy_from_slice(&(t1_len_lsn as u32).to_be_bytes());
    trl1[len_base + 4..len_base + 8].copy_from_slice(&(t2_len_lsn as u32).to_be_bytes());
    write_sector(&mut image, area1_lsn + 1, &trl1);

    // 5. SACDTTXT at LSN 546
    let mut ttxt = [0u8; SACD_SECTOR_BYTES];
    ttxt[0..8].copy_from_slice(b"SACDTTXT");
    let mut cur: usize = 16;
    let track_meta: [(&[u8], &[u8]); 2] = [
        (b"First DSD Movement", b"HiRes Ensemble"),
        (b"Second DSD Nocturne", b"Soloist Quartet"),
    ];
    for (idx, (title, artist)) in track_meta.iter().enumerate() {
        let ptr_off = 8 + idx * 2;
        ttxt[ptr_off..ptr_off + 2].copy_from_slice(&(cur as u16).to_be_bytes());
        ttxt[cur..cur + 4].copy_from_slice(&[0x00, 0x00, 0x00, 0x02]);
        cur += 4;
        ttxt[cur] = 0x01;
        ttxt[cur + 1] = 0x00;
        cur += 2;
        ttxt[cur..cur + title.len()].copy_from_slice(title);
        cur += title.len() + 1;
        ttxt[cur] = 0x02;
        ttxt[cur + 1] = 0x00;
        cur += 2;
        ttxt[cur..cur + artist.len()].copy_from_slice(artist);
        cur += artist.len() + 1;
        cur = (cur + 3) & !3;
    }
    write_sector(&mut image, area1_lsn + 2, &ttxt);

    // 6. Raw MSB-first stereo DSD64 sectors for Track 1 (4 sectors) and Track 2 (5 sectors).
    let mut t1_sectors = Vec::with_capacity(t1_len_lsn);
    for s in 0..t1_len_lsn {
        let mut sec = [0u8; SACD_SECTOR_BYTES];
        for i in 0..1024usize {
            sec[i * 2] = ((s * 29 + i + 0x11) & 0xFF) as u8;
            sec[i * 2 + 1] = ((s * 53 + i + 0xA5) & 0xFF) as u8;
        }
        write_sector(&mut image, t1_start_lsn + s, &sec);
        t1_sectors.push(sec);
    }

    let mut t2_sectors = Vec::with_capacity(t2_len_lsn);
    for s in 0..t2_len_lsn {
        let mut sec = [0u8; SACD_SECTOR_BYTES];
        for i in 0..1024usize {
            sec[i * 2] = ((s * 41 + i + 0x33) & 0xFF) as u8;
            sec[i * 2 + 1] = ((s * 67 + i + 0xC2) & 0xFF) as u8;
        }
        write_sector(&mut image, t2_start_lsn + s, &sec);
        t2_sectors.push(sec);
    }

    let iso_path = dir.path().join("reference_sacd.iso");
    fs::write(&iso_path, &image).expect("write synthetic SACD ISO");

    // Verify detection, TOC inspection, and URI round-trip.
    assert!(is_sacd_iso_file(&iso_path));
    let info = inspect_sacd_iso(&iso_path).expect("inspect synthetic SACD ISO");
    assert_eq!(info.album_title, "Reference SACD Master");
    assert_eq!(info.artist, "HiRes Ensemble");
    assert_eq!(info.catalog_number, "HRD-SACD-300");
    assert_eq!(info.year, Some(2026));
    assert_eq!(info.sample_rate, SACD_DSD64_RATE);
    assert!(!info.is_dst_compressed);
    assert_eq!(info.tracks.len(), 2);
    assert_eq!(info.tracks[0].track_no, 1);
    assert_eq!(info.tracks[0].title, "First DSD Movement");
    assert_eq!(info.tracks[0].artist, "HiRes Ensemble");
    assert_eq!(info.tracks[0].start_lsn, t1_start_lsn as u32);
    assert_eq!(info.tracks[0].length_lsn, t1_len_lsn as u32);
    assert_eq!(info.tracks[1].track_no, 2);
    assert_eq!(info.tracks[1].title, "Second DSD Nocturne");
    assert_eq!(info.tracks[1].artist, "Soloist Quartet");
    assert_eq!(info.tracks[1].start_lsn, t2_start_lsn as u32);
    assert_eq!(info.tracks[1].length_lsn, t2_len_lsn as u32);

    for track_no in [1u32, 2, 14] {
        let uri = format_sacd_track_uri(track_no);
        assert_eq!(parse_sacd_track_uri(Some(&uri)), Some(track_no));
    }
    assert_eq!(parse_sacd_track_uri(Some("sacd-iso://track/0")), None);
    assert_eq!(parse_sacd_track_uri(Some("album.cue")), None);

    // Verify SacdVirtualDsfReader emits valid "DSD "/"fmt "/"data" + 4096B LSB-first reversed blocks.
    let mut reader1 = SacdVirtualDsfReader::open(&iso_path, 1).expect("open Track 1 virtual DSF");
    assert_eq!(reader1.total_len(), 92 + 8192);
    let mut dsf1 = Vec::new();
    reader1.read_to_end(&mut dsf1).expect("read Track 1 DSF");
    assert_eq!(dsf1.len(), 92 + 8192);
    assert_eq!(&dsf1[0..4], b"DSD ");
    assert_eq!(u64::from_le_bytes(dsf1[4..12].try_into().unwrap()), 28);
    assert_eq!(
        u64::from_le_bytes(dsf1[12..20].try_into().unwrap()),
        92 + 8192
    );
    assert_eq!(u64::from_le_bytes(dsf1[20..28].try_into().unwrap()), 0);
    assert_eq!(&dsf1[28..32], b"fmt ");
    assert_eq!(u32::from_le_bytes(dsf1[52..56].try_into().unwrap()), 2);
    assert_eq!(
        u32::from_le_bytes(dsf1[56..60].try_into().unwrap()),
        SACD_DSD64_RATE
    );
    assert_eq!(u32::from_le_bytes(dsf1[60..64].try_into().unwrap()), 1);
    assert_eq!(u32::from_le_bytes(dsf1[72..76].try_into().unwrap()), 4096);
    assert_eq!(&dsf1[80..84], b"data");
    assert_eq!(
        u64::from_le_bytes(dsf1[84..92].try_into().unwrap()),
        12 + 8192
    );

    let t1_left = &dsf1[92..92 + 4096];
    let t1_right = &dsf1[92 + 4096..92 + 8192];
    for s in 0..t1_len_lsn {
        for i in 0..1024usize {
            assert_eq!(
                t1_left[s * 1024 + i],
                bit_reverse_byte(t1_sectors[s][i * 2])
            );
            assert_eq!(
                t1_right[s * 1024 + i],
                bit_reverse_byte(t1_sectors[s][i * 2 + 1])
            );
        }
    }

    // Verify random-access Seek on virtual DSF reader & tail 0x96 silence padding on Track 2.
    let mut reader2 = SacdVirtualDsfReader::open(&iso_path, 2).expect("open Track 2 virtual DSF");
    assert_eq!(reader2.total_len(), 92 + 16_384);
    assert_eq!(reader2.seek(SeekFrom::Start(92 + 8192)).unwrap(), 92 + 8192);
    let mut sb1 = vec![0u8; 8192];
    reader2.read_exact(&mut sb1).expect("read Track 2 superblock 1");
    for i in 0..1024usize {
        assert_eq!(sb1[i], bit_reverse_byte(t2_sectors[4][i * 2]));
        assert_eq!(sb1[4096 + i], bit_reverse_byte(t2_sectors[4][i * 2 + 1]));
    }
    assert!(sb1[1024..4096].iter().all(|&b| b == 0x96));
    assert!(sb1[4096 + 1024..8192].iter().all(|&b| b == 0x96));
    assert_eq!(reader2.seek(SeekFrom::End(-4)).unwrap(), 92 + 16_380);

    // Verify live loopback Bit-Exact DoP v1.1 (176.4 kHz 24-bit WAV) framing.
    let loopback = SacdLoopbackServer::new().expect("start SACD loopback server");
    let dop_url = loopback
        .register_track_dop_wav(&iso_path, 1)
        .expect("register DoP WAV stream");
    let (dop_hdrs, dop_body) = http_get_loopback(&dop_url);
    assert!(dop_hdrs.starts_with("HTTP/1.1 200 OK"));
    assert_eq!(dop_body.len(), 44 + t1_len_lsn * 512 * 6);
    assert_eq!(&dop_body[0..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(dop_body[24..28].try_into().unwrap()),
        176_400
    );
    assert_eq!(u16::from_le_bytes(dop_body[34..36].try_into().unwrap()), 24);
    let dop_pcm = &dop_body[44..];
    for frame_idx in [0usize, 1, 511, 512, 513] {
        let sec = &t1_sectors[frame_idx / 512];
        let off = (frame_idx % 512) * 4;
        let marker = if (frame_idx & 1) == 0 { 0x05u8 } else { 0xFAu8 };
        assert_eq!(
            &dop_pcm[frame_idx * 6..frame_idx * 6 + 6],
            &[sec[off + 2], sec[off], marker, sec[off + 3], sec[off + 1], marker]
        );
    }

    // Verify lossless 1-click DSF extraction with ID3v2.3 metadata pointers & untouched source ISO.
    let export_dir = dir.path().join("exported_dsf");
    let ctl = SacdExportControl::new();
    let export = extract_sacd_iso_to_dsf(&iso_path, Some(&export_dir), None, &ctl, |_| {})
        .expect("extract SACD ISO to DSF");
    assert!(!export.cancelled);
    assert_eq!(export.tracks_exported, 2);
    assert_eq!(export.files_written.len(), 2);

    let exp0_path = Path::new(&export.files_written[0]);
    let exp0 = fs::read(exp0_path).expect("read exported track 1 DSF");
    let exp0_total = u64::from_le_bytes(exp0[12..20].try_into().unwrap());
    let exp0_meta_ptr = u64::from_le_bytes(exp0[20..28].try_into().unwrap());
    assert_eq!(exp0_total, exp0.len() as u64);
    assert_eq!(exp0_meta_ptr, dsf1.len() as u64);
    assert_eq!(&exp0[28..dsf1.len()], &dsf1[28..]);
    assert_eq!(&exp0[exp0_meta_ptr as usize..exp0_meta_ptr as usize + 5], b"ID3\x03\x00");

    let parsed_hdr = parse_dsf_header(exp0_path).expect("parse exported DSF header");
    assert_eq!(parsed_hdr.format, "DSD64");
    assert_eq!(parsed_hdr.sample_rate, SACD_DSD64_RATE);
    assert_eq!(parsed_hdr.bit_depth, 1);
    assert_eq!(parsed_hdr.channels, 2);

    let tags0 = read_dsf_id3_tags(exp0_path, false).expect("read exported DSF ID3v2.3 tags");
    assert_eq!(tags0.title.as_deref(), Some("First DSD Movement"));
    assert_eq!(tags0.artist.as_deref(), Some("HiRes Ensemble"));
    assert_eq!(tags0.album.as_deref(), Some("Reference SACD Master"));
    assert_eq!(tags0.track_no, Some(1));

    let exp1_path = Path::new(&export.files_written[1]);
    let exp1 = fs::read(exp1_path).expect("read exported track 2 DSF");
    let exp1_meta_ptr = u64::from_le_bytes(exp1[20..28].try_into().unwrap());
    assert!(exp1_meta_ptr > 92 && (exp1_meta_ptr as usize) < exp1.len());
    assert_eq!(&exp1[exp1_meta_ptr as usize..exp1_meta_ptr as usize + 5], b"ID3\x03\x00");

    // Source `.iso` must remain 100% byte-for-byte unchanged.
    assert_eq!(fs::read(&iso_path).expect("re-read source ISO"), image);
}

#[test]
fn test_v3_channel_guard_zero_eq_bypass_and_51_folddown() {
    // Redline #0: 1ch mono and 2ch stereo MUST ALWAYS bypass with "auto-safe".
    for source_ch in [1u16, 2] {
        for guard_enabled in [false, true] {
            for wasapi_exclusive in [false, true] {
                for dac_max_ch in [0u16, 1, 2, 6, 8] {
                    let decision = evaluate_channel_guard(
                        guard_enabled,
                        wasapi_exclusive,
                        source_ch,
                        dac_max_ch,
                    );
                    assert_eq!(decision, ChannelGuardDecision::BypassStereo);
                    assert!(!decision.is_fold_down());
                    assert_eq!(
                        decision.mpv_audio_channels_value(),
                        MPV_AUDIO_CHANNELS_AUTO_SAFE
                    );
                    assert_eq!(decision.summary_note(), None);
                }
            }
        }
    }

    // 5.1 (6ch) on a 2ch DAC in WASAPI Exclusive mode with guard enabled engages passive BS.775 fold-down.
    let fold = evaluate_channel_guard(true, true, 6, 2);
    assert!(fold.is_fold_down());
    assert_eq!(fold.mpv_audio_channels_value(), MPV_AUDIO_CHANNELS_STEREO);
    match &fold {
        ChannelGuardDecision::ExclusiveStereoFoldDown {
            source_channels,
            target_channels,
            mpv_channels_prop,
            summary_note,
        } => {
            assert_eq!(*source_channels, 6);
            assert_eq!(*target_channels, 2);
            assert_eq!(*mpv_channels_prop, "stereo");
            assert!(summary_note.contains("ITU-R BS.775"));
        }
        ChannelGuardDecision::BypassStereo => {
            panic!("expected ExclusiveStereoFoldDown for 6ch on 2ch exclusive DAC");
        }
    }

    // Multichannel-capable DAC (6ch), shared mode, or disabled guard must all bypass cleanly.
    assert_eq!(
        evaluate_channel_guard(true, true, 6, 6),
        ChannelGuardDecision::BypassStereo
    );
    assert_eq!(
        evaluate_channel_guard(true, false, 6, 2),
        ChannelGuardDecision::BypassStereo
    );
    assert_eq!(
        evaluate_channel_guard(false, true, 6, 2),
        ChannelGuardDecision::BypassStereo
    );
    assert_eq!(format_channel_layout_label(2), "2.0");
    assert_eq!(format_channel_layout_label(6), "5.1");
}

#[test]
fn test_v3_ab_compare_locked_seek_and_blind_masking() {
    let mgr = AbCompareManager::new();

    let track_a = make_ab_track(
        "slot-a",
        "Reference Master",
        r"E:\Masters\2024 Studio 24-96\01.flac",
        "FLAC",
        96_000,
        24,
        180.0,
    );
    let track_b = make_ab_track(
        "slot-b",
        "Reference Master",
        r"E:\Masters\1987 Red Book CD\01.wav",
        "WAV",
        44_100,
        16,
        100.0,
    );

    let st_a = mgr.set_slot("A", track_a, true).expect("set Slot A");
    assert!(!st_a.active);
    assert_eq!(st_a.slot_a.as_ref().unwrap().spec_badge, "FLAC 24bit/96kHz");

    let st_ab = mgr.set_slot("B", track_b, true).expect("set Slot B");
    assert!(st_ab.active);
    assert_eq!(st_ab.current_slot, "A");
    assert_eq!(st_ab.slot_b.as_ref().unwrap().spec_badge, "WAV 16bit/44.1kHz");

    // Toggle A -> B locks timestamp at exact 42.5s.
    let plan_mid = mgr.plan_switch(None, 42.5).expect("plan switch A->B");
    assert_eq!(plan_mid.target_slot, "B");
    assert_eq!(plan_mid.target_track.id, "slot-b");
    assert!((plan_mid.seek_position_secs - 42.5).abs() < 1e-6);

    // Switching near/past EOF clamps safely within target duration - 0.15s.
    let plan_eof_a = mgr.plan_switch(None, 185.0).expect("plan switch B->A near EOF");
    assert_eq!(plan_eof_a.target_slot, "A");
    assert!((plan_eof_a.seek_position_secs - 179.85).abs() < 1e-6);

    let plan_eof_b = mgr
        .plan_switch(Some("B"), 99.95)
        .expect("plan switch A->B near EOF");
    assert_eq!(plan_eof_b.target_slot, "B");
    assert!((plan_eof_b.seek_position_secs - 99.85).abs() < 1e-6);

    // Pin Slot A active, enable blind mode with deterministic swap (A -> Y, B -> X).
    let _ = mgr.plan_switch(Some("A"), 25.0).expect("select Slot A");
    let blind = mgr.set_blind_mode(true, false);
    assert!(blind.blind_mode);
    assert!(!blind.blind_revealed);

    mgr.set_blind_swapped_for_test(true);
    let masked = mgr.state();
    assert_eq!(masked.current_slot, "A");
    assert_eq!(masked.display_channel, "Y");

    let plan_x = mgr.plan_switch(Some("X"), 50.0).expect("switch to blind X");
    assert_eq!(plan_x.target_slot, "B");
    assert_eq!(plan_x.state.display_channel, "X");

    let plan_y = mgr.plan_switch(Some("Y"), 60.0).expect("switch to blind Y");
    assert_eq!(plan_y.target_slot, "A");
    assert_eq!(plan_y.state.display_channel, "Y");

    // Reveal unmasks display_channel back to true slot "A" while retaining blind mapping.
    let revealed = mgr.set_blind_mode(true, true);
    assert!(revealed.blind_mode);
    assert!(revealed.blind_revealed);
    assert!(revealed.blind_swapped);
    assert_eq!(revealed.display_channel, "A");
}

#[test]
fn test_v3_spectrum_audit_wav_upsample_vs_native_hires_and_purity_integration() {
    let dir = tempdir().expect("create tempdir");

    // 1. Suspected upsampled 96 kHz / 24-bit WAV (ONLY 6 kHz + 14 kHz audible tones, brickwall < 22 kHz).
    let fake_hires_path = dir.path().join("suspected_upsample_96k.wav");
    let fake_mono = synth_tones(96_000, 8192, &[(6_000.0, 0.30), (14_000.0, 0.22)]);
    write_wav_24bit_stereo_from_mono(&fake_hires_path, 96_000, &fake_mono);

    let rep_fake = inspect_track_purity(&fake_hires_path).expect("inspect fake 96k WAV");
    assert!(rep_fake.integrity_ok);
    assert_eq!(rep_fake.sample_rate, 96_000);
    assert_eq!(rep_fake.effective_bit_depth, 24);
    let spec_fake = rep_fake
        .spectrum
        .expect("inspect_track_purity must embed spectrum for valid WAV");
    assert_eq!(spec_fake.bins_dbfs.len(), SPECTRUM_BIN_COUNT);
    assert_eq!(spec_fake.verdict, "suspectedUpsample");
    assert!(spec_fake.cutoff_freq_hz.is_some_and(|hz| hz <= 22_600));

    // 2. Native Hi-Res 96 kHz / 24-bit WAV (8 kHz audible + 34 kHz ultrasonic harmonic).
    let native_hires_path = dir.path().join("native_hires_96k.wav");
    let native_mono = synth_tones(96_000, 8192, &[(8_000.0, 0.30), (34_000.0, 0.18)]);
    write_wav_24bit_stereo_from_mono(&native_hires_path, 96_000, &native_mono);

    let rep_native = inspect_track_purity(&native_hires_path).expect("inspect native 96k WAV");
    assert!(rep_native.integrity_ok);
    let spec_native = rep_native
        .spectrum
        .expect("inspect_track_purity must embed spectrum for native Hi-Res WAV");
    assert_eq!(spec_native.verdict, "nativeHiRes");
    assert!(spec_native.cutoff_freq_hz.is_some_and(|hz| hz >= 33_000));

    // 3. Red Book 44.1 kHz / 16-bit WAV (10 kHz + full-bandwidth 19.5 kHz content -> "redBook44k").
    let redbook_path = dir.path().join("redbook_44k.wav");
    let redbook_mono = synth_tones(44_100, 8192, &[(10_000.0, 0.30), (19_500.0, 0.18)]);
    write_wav_16bit_stereo_from_mono(&redbook_path, 44_100, &redbook_mono);

    let rep_cd = inspect_track_purity(&redbook_path).expect("inspect 44.1k WAV");
    assert!(rep_cd.integrity_ok);
    assert_eq!(rep_cd.container_bit_depth, 16);
    assert_eq!(rep_cd.purity_verdict, "standardLossless");
    let spec_cd = rep_cd
        .spectrum
        .expect("inspect_track_purity must embed spectrum for Red Book WAV");
    assert_eq!(spec_cd.verdict, "redBook44k");
    assert!(spec_cd.ultrasonic_band_mean_dbfs.is_none());
}

#[test]
fn test_v3_cue_splitter_588_sample_alignment_and_zero_loss_split() {
    // Verify 588-sample CD-DA sector alignment primitives.
    assert_eq!(align_cue_frame_index(0.0, 44_100), (0, true));
    assert_eq!(align_cue_frame_index(1.0 / 75.0, 44_100), (588, true));
    assert_eq!(align_cue_frame_index(1.0, 44_100), (44_100, true));
    assert_eq!(align_cue_frame_index(2.0, 44_100), (88_200, true));

    let dir = tempdir().expect("create tempdir");
    let wav_path = dir.path().join("cd_image.wav");
    let cue_path = dir.path().join("cd_image.cue");

    // 3 seconds @ 44.1 kHz 16-bit stereo = 225 CD sectors = 132,300 frames (4 bytes/frame).
    let total_frames: usize = 225 * 588;
    assert_eq!(total_frames, 132_300);
    let mut pcm = Vec::with_capacity(total_frames * 4);
    for f in 0..total_frames {
        let l = (((f as i32 * 23) % 30_000) - 15_000) as i16;
        let r = (((f as i32 * 41) % 30_000) - 15_000) as i16;
        pcm.extend_from_slice(&l.to_le_bytes());
        pcm.extend_from_slice(&r.to_le_bytes());
    }
    write_pcm_wav_stereo(&wav_path, 44_100, 16, &pcm);
    let orig_wav_bytes = fs::read(&wav_path).expect("snapshot source WAV");

    let cue_text = concat!(
        "PERFORMER \"Red Book Quartet\"\n",
        "TITLE \"Three Second Reference\"\n",
        "FILE \"cd_image.wav\" WAVE\n",
        "  TRACK 01 AUDIO\n",
        "    TITLE \"First Second\"\n",
        "    INDEX 01 00:00:00\n",
        "  TRACK 02 AUDIO\n",
        "    TITLE \"Second Second\"\n",
        "    INDEX 01 00:01:00\n",
        "  TRACK 03 AUDIO\n",
        "    TITLE \"Third Second\"\n",
        "    INDEX 01 00:02:00\n",
    );
    fs::write(&cue_path, cue_text).expect("write companion CUE");

    let preview = preview_cue_split(&cue_path).expect("preview_cue_split");
    assert_eq!(preview.source_format, "WAV");
    assert_eq!(preview.sample_rate, 44_100);
    assert_eq!(preview.bit_depth, 16);
    assert_eq!(preview.channels, 2);
    assert_eq!(preview.tracks.len(), 3);
    assert!(preview.tracks.iter().all(|t| t.sector_aligned));
    assert_eq!(preview.tracks[0].end_secs, preview.tracks[1].start_secs);
    assert_eq!(preview.tracks[1].end_secs, preview.tracks[2].start_secs);

    let out_dir = dir.path().join("split_tracks");
    let ctl = CueSplitControl::new();
    let res = execute_cue_split(&cue_path, Some(&out_dir), &ctl, |_| {})
        .expect("execute_cue_split");
    assert!(!res.cancelled);
    assert_eq!(res.tracks_split, 3);
    assert_eq!(res.files_written.len(), 3);

    let mut combined_pcm = Vec::with_capacity(pcm.len());
    let mut total_out_frames: usize = 0;
    for path_str in &res.files_written {
        let track_data = extract_wav_data_chunk(Path::new(path_str));
        assert_eq!(track_data.len() % 4, 0);
        let frames = track_data.len() / 4;
        assert_eq!(frames, 44_100);
        assert_eq!(frames % 588, 0);
        total_out_frames += frames;
        combined_pcm.extend_from_slice(&track_data);
    }

    // Zero gap, zero overlap, 100% bit-exact PCM parity across all 132,300 frames.
    assert_eq!(total_out_frames, 132_300);
    assert_eq!(combined_pcm, pcm);

    // Source `.wav` and `.cue` must remain completely untouched, with zero leftover `.part` files.
    assert_eq!(fs::read(&wav_path).expect("re-read source WAV"), orig_wav_bytes);
    assert_eq!(fs::read_to_string(&cue_path).expect("re-read source CUE"), cue_text);
    let has_part = fs::read_dir(&out_dir)
        .expect("read split output dir")
        .filter_map(|e| e.ok())
        .any(|e| e.file_name().to_string_lossy().ends_with(".part"));
    assert!(!has_part);
}

#[test]
fn test_v3_catalog_batch_upgrade_matcher_taskbar_and_updater_version() {
    // 1. Online-vs-local lossless tier matcher.
    let local_albums = vec![
        make_local_album(
            "loc-cd",
            "Kind of Blue [16-44.1]",
            "Miles Davis",
            "FLAC",
            44_100,
            16,
        ),
        make_local_album(
            "loc-2496",
            "Aja (24-96 Remaster)",
            "Steely Dan",
            "FLAC",
            96_000,
            24,
        ),
    ];

    assert_eq!(normalize_album_match_key("Kind of Blue (SACD)"), "kind of blue");
    assert_eq!(score_format_spec("DSD64", 0, 0), 800);
    assert_eq!(score_format_spec("FLAC 24/96", 0, 0), 680);
    assert_eq!(score_format_spec("FLAC", 44_100, 16), 400);

    let dsd_upgrade =
        compare_online_vs_local_spec("Kind of Blue (SACD)", "Miles Davis", "DSD64", &local_albums);
    assert_eq!(dsd_upgrade.kind, LocalSpecMatchKind::UpgradeAvailable);
    assert_eq!(dsd_upgrade.matched_album_id.as_deref(), Some("loc-cd"));
    assert_eq!(dsd_upgrade.online_spec_score, 800);
    assert_eq!(dsd_upgrade.local_spec_score, 400);

    let hires_upgrade = compare_online_vs_local_spec(
        "Kind of Blue [24-96]",
        "Miles Davis",
        "FLAC 24/96",
        &local_albums,
    );
    assert_eq!(hires_upgrade.kind, LocalSpecMatchKind::UpgradeAvailable);
    assert_eq!(hires_upgrade.matched_album_id.as_deref(), Some("loc-cd"));
    assert_eq!(hires_upgrade.online_spec_score, 680);

    let already_owned =
        compare_online_vs_local_spec("Aja (Hi-Res)", "Steely Dan", "FLAC 24/96", &local_albums);
    assert_eq!(already_owned.kind, LocalSpecMatchKind::AlreadyOwned);
    assert_eq!(already_owned.matched_album_id.as_deref(), Some("loc-2496"));
    assert_eq!(already_owned.online_spec_score, 680);
    assert_eq!(already_owned.local_spec_score, 680);

    let not_owned =
        compare_online_vs_local_spec("Time Out", "Dave Brubeck", "DSD64", &local_albums);
    assert_eq!(not_owned.kind, LocalSpecMatchKind::NotOwned);
    assert!(not_owned.matched_album_id.is_none());

    // 2. Windows 11 Taskbar Thumbnail Toolbar button IDs & progress permille math.
    assert_eq!(
        map_thumb_button_id(THUMB_BTN_PREV_ID as u16),
        Some(TaskbarMediaAction::Prev)
    );
    assert_eq!(
        map_thumb_button_id(THUMB_BTN_PLAY_PAUSE_ID as u16),
        Some(TaskbarMediaAction::PlayPause)
    );
    assert_eq!(
        map_thumb_button_id(THUMB_BTN_NEXT_ID as u16),
        Some(TaskbarMediaAction::Next)
    );
    assert_eq!(map_thumb_button_id(0), None);
    assert_eq!(map_thumb_button_id(9999), None);

    assert_eq!(compute_taskbar_progress_permille(0.0, 200.0), (0, 1000));
    assert_eq!(compute_taskbar_progress_permille(50.0, 200.0), (250, 1000));
    assert_eq!(compute_taskbar_progress_permille(200.0, 200.0), (1000, 1000));
    assert_eq!(compute_taskbar_progress_permille(275.0, 200.0), (1000, 1000));
    assert_eq!(compute_taskbar_progress_permille(-5.0, 200.0), (0, 1000));
    assert_eq!(compute_taskbar_progress_permille(10.0, 0.0), (0, 1000));
    assert_eq!(compute_taskbar_progress_permille(f64::NAN, 120.0), (0, 1000));

    // 3. Updater version bump verification for v11.0 release.
    assert_eq!(CURRENT_APP_VERSION, "11.0.0");
    assert_eq!(format_display_version(CURRENT_APP_VERSION), "11.0");
    assert_eq!(parse_semver_tuple(CURRENT_APP_VERSION), (11, 0, 0));
}
