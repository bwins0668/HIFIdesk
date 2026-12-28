use std::fmt::Write as _;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, warn};

use crate::error::{AppError, AppResult};
use crate::optical::win_ioctl::{CdTextMetadata, RawCdToc, RawTocTrack};

const RED_BOOK_PREGAP_FRAMES: u32 = 150;
const CDDA_FRAMES_PER_SECOND: u32 = 75;
const MUSICBRAINZ_TIMEOUT_SECS: u64 = 8;
const MAX_OPTICAL_METADATA_HTTP_BYTES: usize = 4 * 1024 * 1024;
const OPTICAL_METADATA_HTTP_CHUNK_TIMEOUT: Duration = Duration::from_secs(12);
const MUSICBRAINZ_USER_AGENT: &str = "HiResDesk/5.0 (https://github.com/bwins0668/HIFIdesk)";
const MB_BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedDiscTrackMeta {
    pub track_no: u8,
    pub title: String,
    pub artist: String,
    pub isrc: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedDiscMetadata {
    pub disc_id: String,
    pub freedb_id: String,
    pub release_mbid: Option<String>,
    pub release_group_mbid: Option<String>,
    pub album_title: String,
    pub artist: String,
    #[serde(default)]
    pub artist_aliases: Vec<String>,
    pub year: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub barcode: Option<String>,
    pub metadata_source: String,
    pub tracks: Vec<ResolvedDiscTrackMeta>,
}

/// Pure-Rust FIPS 180-4 SHA-1 message digest (zero `unsafe`, zero heap allocations).
pub fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];

    let chunks = data.chunks_exact(64);
    let rem = chunks.remainder();
    for block in chunks {
        sha1_compress_block(&mut state, block);
    }

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;

    if rem.len() < 56 {
        tail[56..64].copy_from_slice(&bit_len.to_be_bytes());
        sha1_compress_block(&mut state, &tail[..64]);
    } else {
        tail[120..128].copy_from_slice(&bit_len.to_be_bytes());
        sha1_compress_block(&mut state, &tail[..64]);
        sha1_compress_block(&mut state, &tail[64..128]);
    }

    let mut out = [0u8; 20];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha1_compress_block(state: &mut [u32; 5], block: &[u8]) {
    let mut w = [0u32; 80];
    for t in 0..16 {
        let base = t * 4;
        w[t] = u32::from_be_bytes([block[base], block[base + 1], block[base + 2], block[base + 3]]);
    }
    for t in 16..80 {
        w[t] = (w[t - 3] ^ w[t - 8] ^ w[t - 14] ^ w[t - 16]).rotate_left(1);
    }

    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (t, &wt) in w.iter().enumerate() {
        let (f, k) = match t {
            0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
            20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let temp = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(wt);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = temp;
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
}

/// Encode a 20-byte SHA-1 digest into the 28-character MusicBrainz DiscID Base64 representation
/// (RFC 4648 Base64 with `+` -> `.`, `/` -> `_`, `=` -> `-`).
pub fn musicbrainz_base64_encode(bytes: &[u8; 20]) -> String {
    let mut out = [0u8; 28];
    let mut src = 0usize;
    let mut dst = 0usize;

    while src + 3 <= 20 {
        let b0 = bytes[src];
        let b1 = bytes[src + 1];
        let b2 = bytes[src + 2];
        out[dst] = MB_BASE64_ALPHABET[(b0 >> 2) as usize];
        out[dst + 1] = MB_BASE64_ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize];
        out[dst + 2] = MB_BASE64_ALPHABET[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize];
        out[dst + 3] = MB_BASE64_ALPHABET[(b2 & 0x3F) as usize];
        src += 3;
        dst += 4;
    }

    // Remaining 2 bytes (bytes[18], bytes[19]) + 1 padding character '-'
    let b0 = bytes[18];
    let b1 = bytes[19];
    out[24] = MB_BASE64_ALPHABET[(b0 >> 2) as usize];
    out[25] = MB_BASE64_ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize];
    out[26] = MB_BASE64_ALPHABET[((b1 & 0x0F) << 2) as usize];
    out[27] = b'-';

    String::from_utf8(out.to_vec()).unwrap_or_default()
}

/// Compute the official 28-character MusicBrainz DiscID from a raw CD TOC
/// (handling both pure Red Book Audio CDs and Multisession / Enhanced CDs).
pub fn compute_musicbrainz_disc_id(toc: &RawCdToc) -> AppResult<String> {
    let audio_tracks = sorted_audio_tracks(toc);
    if audio_tracks.is_empty() {
        return Err(AppError::InvalidInput(
            "光盘 TOC 中未包含任何音频音轨 (CD-DA)".to_string(),
        ));
    }

    let first_audio_track = audio_tracks[0].track_no;
    let last_audio_track = audio_tracks[audio_tracks.len() - 1].track_no;
    if first_audio_track == 0 || last_audio_track > 99 || first_audio_track > last_audio_track {
        return Err(AppError::InvalidInput(format!(
            "光盘音频音轨编号范围无效 ({first_audio_track}..={last_audio_track})"
        )));
    }

    let leadout_lba = resolve_audio_leadout_lba(toc, &audio_tracks).ok_or_else(|| {
        AppError::InvalidInput("光盘 TOC 音频导出区 (Lead-Out) 扇区偏移无效".to_string())
    })?;

    let mut offsets = [0u32; 100];
    offsets[0] = leadout_lba.saturating_add(RED_BOOK_PREGAP_FRAMES);
    for track in &audio_tracks {
        offsets[track.track_no as usize] = track.start_lba.saturating_add(RED_BOOK_PREGAP_FRAMES);
    }

    let mut hex_input = String::with_capacity(804);
    let _ = write!(&mut hex_input, "{:02X}{:02X}", first_audio_track, last_audio_track);
    for offset in &offsets {
        let _ = write!(&mut hex_input, "{:08X}", offset);
    }

    let digest = sha1_digest(hex_input.as_bytes());
    Ok(musicbrainz_base64_encode(&digest))
}

/// Compute the standard 8-character lowercase hex FreeDB / GnuDB DiscID:
/// `((checksum % 0xFF) << 24) | (total_secs << 8) | audio_track_count`.
pub fn compute_freedb_disc_id(toc: &RawCdToc) -> String {
    let audio_tracks = sorted_audio_tracks(toc);
    if audio_tracks.is_empty() {
        return "00000000".to_string();
    }

    let Some(leadout_lba) = resolve_audio_leadout_lba(toc, &audio_tracks) else {
        return "00000000".to_string();
    };

    let mut checksum: u32 = 0;
    for track in &audio_tracks {
        let track_abs_secs =
            track.start_lba.saturating_add(RED_BOOK_PREGAP_FRAMES) / CDDA_FRAMES_PER_SECOND;
        checksum = checksum.wrapping_add(cddb_decimal_digit_sum(track_abs_secs));
    }

    let first_abs_secs =
        audio_tracks[0].start_lba.saturating_add(RED_BOOK_PREGAP_FRAMES) / CDDA_FRAMES_PER_SECOND;
    let leadout_abs_secs =
        leadout_lba.saturating_add(RED_BOOK_PREGAP_FRAMES) / CDDA_FRAMES_PER_SECOND;
    let total_secs = leadout_abs_secs.saturating_sub(first_abs_secs);
    let audio_track_count = (audio_tracks.len() as u32) & 0xFF;

    let disc_id = ((checksum % 0xFF) << 24) | ((total_secs & 0xFFFF) << 8) | audio_track_count;
    format!("{:08x}", disc_id)
}

/// Build the space-joined MusicBrainz `?toc=` query parameter
/// (`"{first_audio} {last_audio} {leadout_frame} {t1_frame} {t2_frame} ..."`)
/// with `+150` Red Book frame offset for fuzzy TOC fallback queries.
pub fn build_musicbrainz_toc_param(toc: &RawCdToc) -> Option<String> {
    let audio_tracks = sorted_audio_tracks(toc);
    if audio_tracks.is_empty() {
        return None;
    }

    let first_audio = audio_tracks[0].track_no;
    let last_audio = audio_tracks[audio_tracks.len() - 1].track_no;
    if first_audio == 0 || last_audio > 99 || last_audio < first_audio {
        return None;
    }

    let expected_count = (last_audio - first_audio + 1) as usize;
    if audio_tracks.len() != expected_count {
        return None;
    }

    let leadout_lba = resolve_audio_leadout_lba(toc, &audio_tracks)?;
    let leadout_frame = leadout_lba.saturating_add(RED_BOOK_PREGAP_FRAMES);

    let mut parts = Vec::with_capacity(3 + audio_tracks.len());
    parts.push(first_audio.to_string());
    parts.push(last_audio.to_string());
    parts.push(leadout_frame.to_string());
    for track in &audio_tracks {
        parts.push(
            track
                .start_lba
                .saturating_add(RED_BOOK_PREGAP_FRAMES)
                .to_string(),
        );
    }
    Some(parts.join(" "))
}

/// Build immediate offline disc metadata by merging raw TOC tracks with optional Red Book CD-TEXT.
pub fn merge_toc_and_cdtext(
    toc: &RawCdToc,
    cdtext: Option<&CdTextMetadata>,
) -> ResolvedDiscMetadata {
    let disc_id = compute_musicbrainz_disc_id(toc).unwrap_or_default();
    let freedb_id = compute_freedb_disc_id(toc);
    let audio_tracks = sorted_audio_tracks(toc);

    let cdtext_album_title = cdtext.and_then(|c| clean_non_empty(c.album_title.as_deref()));
    let cdtext_has_track_titles = cdtext
        .map(|c| {
            c.track_titles
                .values()
                .any(|title| clean_non_empty(Some(title.as_str())).is_some())
        })
        .unwrap_or(false);

    let metadata_source = if cdtext_album_title.is_some() || cdtext_has_track_titles {
        "cdtext".to_string()
    } else {
        "toc".to_string()
    };

    let album_title = cdtext_album_title.unwrap_or_else(|| "Audio CD".to_string());
    let album_artist = resolve_cdtext_album_artist(cdtext, &audio_tracks)
        .unwrap_or_else(|| "Unknown Artist".to_string());
    let barcode = cdtext.and_then(|c| clean_non_empty(c.upc_ean.as_deref()));

    let tracks = audio_tracks
        .iter()
        .map(|raw_track| {
            let track_no = raw_track.track_no;
            let title = cdtext
                .and_then(|c| c.track_titles.get(&track_no))
                .and_then(|s| clean_non_empty(Some(s.as_str())))
                .unwrap_or_else(|| format!("Track {:02}", track_no));
            let artist = cdtext
                .and_then(|c| c.track_artists.get(&track_no))
                .and_then(|s| clean_non_empty(Some(s.as_str())))
                .unwrap_or_else(|| album_artist.clone());
            let isrc = cdtext
                .and_then(|c| c.track_isrcs.get(&track_no))
                .and_then(|s| clean_non_empty(Some(s.as_str())));

            ResolvedDiscTrackMeta {
                track_no,
                title,
                artist,
                isrc,
            }
        })
        .collect();

    ResolvedDiscMetadata {
        disc_id,
        freedb_id,
        release_mbid: None,
        release_group_mbid: None,
        album_title,
        artist: album_artist,
        artist_aliases: Vec::new(),
        year: None,
        label: None,
        catalog_no: None,
        barcode,
        metadata_source,
        tracks,
    }
}

/// Resolve full release & track metadata from MusicBrainz WS/2 using a resilient two-step
/// `discid` -> `release/{mbid}` pipeline (avoiding MusicBrainz HTTP 503 timeouts caused by heavy
/// multi-release `recordings` joins on 30+ track compilations), with automatic `503`/`429`
/// backoff retries, CDStub parsing, `?toc=` fuzzy fallback, GnuDB CDDB fallback, and CD-TEXT merge.
pub async fn fetch_musicbrainz_disc_metadata(
    client: &reqwest::Client,
    toc: &RawCdToc,
    cdtext: Option<&CdTextMetadata>,
) -> Option<ResolvedDiscMetadata> {
    fetch_musicbrainz_disc_metadata_with_hint(client, toc, cdtext, None).await
}

pub async fn fetch_musicbrainz_disc_metadata_with_hint(
    client: &reqwest::Client,
    toc: &RawCdToc,
    cdtext: Option<&CdTextMetadata>,
    known_release_mbid: Option<&str>,
) -> Option<ResolvedDiscMetadata> {
    let disc_id = compute_musicbrainz_disc_id(toc).ok()?;

    // Step 0: Fast direct release hydration when `release_mbid` is already known from cache
    // (180ms single-release GET, bypassing 404 exact-DiscID and heavy multi-release fuzzy `?toc=` joins!).
    if let Some(mbid) = known_release_mbid.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(hydrated) =
            hydrate_musicbrainz_release_by_mbid(client, mbid, &disc_id, toc, cdtext).await
        {
            if !resolved_tracks_need_hydration(&hydrated.tracks, cdtext) {
                return Some(hydrated);
            }
        }
    }

    let encoded_disc_id = urlencoding::encode(&disc_id);

    // Step 1: Lightweight exact DiscID lookup (`artist-credits+labels+release-groups` without
    // heavy multi-release `recordings` join, which avoids MusicBrainz HTTP 503 on large compilations).
    let exact_light_url = format!(
        "https://musicbrainz.org/ws/2/discid/{encoded_disc_id}?inc=artist-credits+labels+release-groups&fmt=json"
    );

    if let Some(json) = get_musicbrainz_json_with_retry(client, &exact_light_url).await {
        if let Some(resolved) =
            resolve_and_hydrate_musicbrainz_payload(client, &json, &disc_id, toc, cdtext, false)
                .await
        {
            return Some(resolved);
        }
        if let Some(cdstub) = parse_musicbrainz_cdstub(&json, &disc_id, toc, cdtext) {
            return Some(cdstub);
        }
    }

    // Step 2: Fuzzy TOC lookup fallback (`discid/-?toc=...`) enforcing exact audio track count.
    // Falls back to zero-join bare `?toc=...&fmt=json` if multi-release `inc=` triggers MusicBrainz 503.
    if let Some(toc_param) = build_musicbrainz_toc_param(toc) {
        let encoded_toc = urlencoding::encode(&toc_param);
        let fuzzy_light_url = format!(
            "https://musicbrainz.org/ws/2/discid/-?toc={encoded_toc}&inc=artist-credits+labels+release-groups&fmt=json"
        );
        let fuzzy_json = match get_musicbrainz_json_with_retry_attempts(client, &fuzzy_light_url, 1).await {
            Some(j) => Some(j),
            None => {
                let bare_fuzzy_url =
                    format!("https://musicbrainz.org/ws/2/discid/-?toc={encoded_toc}&fmt=json");
                get_musicbrainz_json_with_retry(client, &bare_fuzzy_url).await
            }
        };
        if let Some(json) = fuzzy_json {
            if let Some(resolved) =
                resolve_and_hydrate_musicbrainz_payload(client, &json, &disc_id, toc, cdtext, true)
                    .await
            {
                return Some(resolved);
            }
        }
    }

    // Step 3: Zero-key GnuDB / FreeDB HTTP CDDB fallback for discs absent from MusicBrainz.
    if let Some(gnudb) = fetch_gnudb_disc_metadata(client, toc, cdtext).await {
        return Some(gnudb);
    }

    None
}

async fn hydrate_musicbrainz_release_by_mbid(
    client: &reqwest::Client,
    release_mbid: &str,
    disc_id: &str,
    toc: &RawCdToc,
    cdtext: Option<&CdTextMetadata>,
) -> Option<ResolvedDiscMetadata> {
    let encoded_mbid = urlencoding::encode(release_mbid.trim());
    let release_url = format!(
        "https://musicbrainz.org/ws/2/release/{encoded_mbid}?inc=artist-credits+recordings+labels+release-groups+isrcs+discids&fmt=json"
    );
    let release_obj = get_musicbrainz_json_with_retry(client, &release_url).await?;
    let wrapped = serde_json::json!({ "releases": [release_obj] });
    select_best_musicbrainz_release(&wrapped, disc_id, toc, cdtext, false)
}

async fn get_musicbrainz_json_with_retry(client: &reqwest::Client, url: &str) -> Option<Value> {
    get_musicbrainz_json_with_retry_attempts(client, url, 3).await
}

async fn get_musicbrainz_json_with_retry_attempts(
    client: &reqwest::Client,
    url: &str,
    max_attempts: usize,
) -> Option<Value> {
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(1100 * (attempt as u64))).await;
        }
        crate::artwork::wait_musicbrainz_rate_slot().await;
        let resp_res = client
            .get(url)
            .timeout(Duration::from_secs(MUSICBRAINZ_TIMEOUT_SECS + 2))
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::USER_AGENT, MUSICBRAINZ_USER_AGENT)
            .send()
            .await;

        match resp_res {
            Ok(resp) if resp.status().is_success() => {
                match crate::artwork::read_bounded_json::<Value>(
                    resp,
                    MAX_OPTICAL_METADATA_HTTP_BYTES,
                    OPTICAL_METADATA_HTTP_CHUNK_TIMEOUT,
                )
                .await
                {
                    Ok(json) => return Some(json),
                    Err(err) => {
                        warn!("Failed to decode MusicBrainz JSON from {}: {}", url, err);
                        return None;
                    }
                }
            }
            Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                debug!("MusicBrainz returned 404 for {}", url);
                return None;
            }
            Ok(resp)
                if resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
                    || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                    || resp.status().is_server_error() =>
            {
                debug!(
                    "MusicBrainz transient HTTP {} on attempt {}/{} for {}",
                    resp.status(),
                    attempt + 1,
                    attempts,
                    url
                );
                continue;
            }
            Ok(resp) => {
                warn!("MusicBrainz lookup failed with HTTP {} for {}", resp.status(), url);
                return None;
            }
            Err(err) => {
                debug!(
                    "MusicBrainz network error on attempt {}/{} for {}: {}",
                    attempt + 1,
                    attempts,
                    url,
                    err
                );
                continue;
            }
        }
    }
    None
}

async fn resolve_and_hydrate_musicbrainz_payload(
    client: &reqwest::Client,
    json: &Value,
    disc_id: &str,
    toc: &RawCdToc,
    cdtext: Option<&CdTextMetadata>,
    require_matching_audio_track_count: bool,
) -> Option<ResolvedDiscMetadata> {
    let initial = select_best_musicbrainz_release(
        json,
        disc_id,
        toc,
        cdtext,
        require_matching_audio_track_count,
    )?;

    // If the payload already carried real per-track titles (not all generic `Track NN`), return immediately.
    if !resolved_tracks_need_hydration(&initial.tracks, cdtext) {
        return Some(initial);
    }

    // Hydrate full per-track titles, artists, and ISRCs from the single selected release MBID.
    let Some(ref release_mbid) = initial.release_mbid else {
        return Some(initial);
    };

    let encoded_mbid = urlencoding::encode(release_mbid);
    let release_url = format!(
        "https://musicbrainz.org/ws/2/release/{encoded_mbid}?inc=artist-credits+recordings+labels+release-groups+isrcs+discids&fmt=json"
    );

    if let Some(release_obj) = get_musicbrainz_json_with_retry(client, &release_url).await {
        let wrapped = serde_json::json!({ "releases": [release_obj] });
        if let Some(hydrated) = select_best_musicbrainz_release(
            &wrapped,
            disc_id,
            toc,
            cdtext,
            require_matching_audio_track_count,
        ) {
            return Some(hydrated);
        }
    }

    Some(initial)
}

fn resolved_tracks_need_hydration(
    tracks: &[ResolvedDiscTrackMeta],
    cdtext: Option<&CdTextMetadata>,
) -> bool {
    if tracks.is_empty() {
        return true;
    }
    let cdtext_has_titles = cdtext
        .map(|c| {
            c.track_titles
                .values()
                .any(|s| clean_non_empty(Some(s.as_str())).is_some())
        })
        .unwrap_or(false);
    if cdtext_has_titles {
        return false;
    }
    tracks
        .iter()
        .all(|t| is_placeholder_track_title(&t.title, t.track_no as u32))
}

pub fn is_placeholder_track_title(title: &str, track_no: u32) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == format!("track {:02}", track_no)
        || lower == format!("track {}", track_no)
        || lower == format!("track{:02}", track_no)
        || lower == format!("音轨 {:02}", track_no)
        || lower == format!("音轨 {}", track_no)
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("track") {
        let digits = rest.trim();
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn parse_musicbrainz_cdstub(
    json: &Value,
    disc_id: &str,
    toc: &RawCdToc,
    cdtext: Option<&CdTextMetadata>,
) -> Option<ResolvedDiscMetadata> {
    if json.get("releases").and_then(Value::as_array).is_some() {
        return None;
    }
    let stub_tracks = json.get("tracks").and_then(Value::as_array)?;
    let audio_tracks = sorted_audio_tracks(toc);
    if audio_tracks.is_empty() || stub_tracks.len() != audio_tracks.len() {
        return None;
    }

    let album_title = clean_json_str(json.get("title"))
        .or_else(|| cdtext.and_then(|c| clean_non_empty(c.album_title.as_deref())))?;
    let album_artist = sanitize_special_artist(clean_json_str(json.get("artist")))
        .or_else(|| resolve_cdtext_album_artist(cdtext, &audio_tracks))
        .unwrap_or_else(|| "Various Artists".to_string());
    let barcode = clean_json_str(json.get("barcode"))
        .or_else(|| cdtext.and_then(|c| clean_non_empty(c.upc_ean.as_deref())));

    let mut tracks = Vec::with_capacity(audio_tracks.len());
    for (idx, raw_track) in audio_tracks.iter().enumerate() {
        let track_no = raw_track.track_no;
        let st = stub_tracks.get(idx);
        let title = st
            .and_then(|t| clean_json_str(t.get("title")))
            .or_else(|| {
                cdtext
                    .and_then(|c| c.track_titles.get(&track_no))
                    .and_then(|s| clean_non_empty(Some(s.as_str())))
            })
            .unwrap_or_else(|| format!("Track {:02}", track_no));
        let artist = st
            .and_then(|t| sanitize_special_artist(clean_json_str(t.get("artist"))))
            .or_else(|| {
                cdtext
                    .and_then(|c| c.track_artists.get(&track_no))
                    .and_then(|s| clean_non_empty(Some(s.as_str())))
            })
            .unwrap_or_else(|| album_artist.clone());
        let isrc = cdtext
            .and_then(|c| c.track_isrcs.get(&track_no))
            .and_then(|s| clean_non_empty(Some(s.as_str())));

        tracks.push(ResolvedDiscTrackMeta {
            track_no,
            title,
            artist,
            isrc,
        });
    }

    Some(ResolvedDiscMetadata {
        disc_id: disc_id.to_string(),
        freedb_id: compute_freedb_disc_id(toc),
        release_mbid: None,
        release_group_mbid: None,
        album_title,
        artist: album_artist,
        artist_aliases: Vec::new(),
        year: None,
        label: None,
        catalog_no: None,
        barcode,
        metadata_source: "musicbrainz".to_string(),
        tracks,
    })
}

async fn fetch_gnudb_disc_metadata(
    client: &reqwest::Client,
    toc: &RawCdToc,
    cdtext: Option<&CdTextMetadata>,
) -> Option<ResolvedDiscMetadata> {
    let audio_tracks = sorted_audio_tracks(toc);
    if audio_tracks.is_empty() {
        return None;
    }
    let disc_id = compute_musicbrainz_disc_id(toc).unwrap_or_default();
    let freedb_id = compute_freedb_disc_id(toc);
    let leadout_lba = resolve_audio_leadout_lba(toc, &audio_tracks)?;
    let total_secs =
        leadout_lba.saturating_add(RED_BOOK_PREGAP_FRAMES) / CDDA_FRAMES_PER_SECOND;

    let offsets_joined = audio_tracks
        .iter()
        .map(|t| t.start_lba.saturating_add(RED_BOOK_PREGAP_FRAMES).to_string())
        .collect::<Vec<_>>()
        .join("+");

    let query_url = format!(
        "http://gnudb.gnudb.org/~cddb/cddb.cgi?cmd=cddb+query+{freedb_id}+{}+{offsets_joined}+{total_secs}&hello=user+hiresdesk+HiResDesk+5.0&proto=6",
        audio_tracks.len()
    );

    let query_resp = client
        .get(&query_url)
        .timeout(Duration::from_secs(6))
        .header(reqwest::header::USER_AGENT, MUSICBRAINZ_USER_AGENT)
        .send()
        .await
        .ok()?;
    let query_body = crate::artwork::read_bounded_text(
        query_resp,
        MAX_OPTICAL_METADATA_HTTP_BYTES,
        Duration::from_secs(8),
    )
    .await
    .ok()?;

    let mut lines = query_body.lines().map(str::trim).filter(|l| !l.is_empty());
    let first_line = lines.next()?;
    let (cat, matched_id) = if let Some(rest) = first_line.strip_prefix("200 ") {
        let mut parts = rest.split_whitespace();
        (parts.next()?.to_string(), parts.next()?.to_string())
    } else if first_line.starts_with("210 ") || first_line.starts_with("211 ") {
        let entry = lines.find(|l| *l != ".")?;
        let mut parts = entry.split_whitespace();
        (parts.next()?.to_string(), parts.next()?.to_string())
    } else {
        return None;
    };

    let read_url = format!(
        "http://gnudb.gnudb.org/~cddb/cddb.cgi?cmd=cddb+read+{cat}+{matched_id}&hello=user+hiresdesk+HiResDesk+5.0&proto=6"
    );
    let read_resp = client
        .get(&read_url)
        .timeout(Duration::from_secs(6))
        .header(reqwest::header::USER_AGENT, MUSICBRAINZ_USER_AGENT)
        .send()
        .await
        .ok()?;
    let read_body = crate::artwork::read_bounded_text(
        read_resp,
        MAX_OPTICAL_METADATA_HTTP_BYTES,
        Duration::from_secs(8),
    )
    .await
    .ok()?;

    parse_cddb_xmcd_record(&read_body, &disc_id, &freedb_id, toc, cdtext)
}

pub fn parse_cddb_xmcd_record(
    xmcd: &str,
    disc_id: &str,
    freedb_id: &str,
    toc: &RawCdToc,
    cdtext: Option<&CdTextMetadata>,
) -> Option<ResolvedDiscMetadata> {
    let audio_tracks = sorted_audio_tracks(toc);
    if audio_tracks.is_empty() {
        return None;
    }

    let mut dtitle = String::new();
    let mut dyear: Option<String> = None;
    let mut ttitles: std::collections::HashMap<usize, String> = std::collections::HashMap::new();

    for raw_line in xmcd.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with('#') || line == "." || line.starts_with("210 ") {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key_trim = key.trim();
        if key_trim == "DTITLE" {
            dtitle.push_str(val);
        } else if key_trim == "DYEAR" {
            let y = val.trim();
            if y.len() >= 4 && y.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
                dyear = Some(y[..4].to_string());
            }
        } else if let Some(idx_str) = key_trim.strip_prefix("TTITLE") {
            if let Ok(idx) = idx_str.parse::<usize>() {
                ttitles.entry(idx).or_default().push_str(val);
            }
        }
    }

    let dtitle_clean = clean_non_empty(Some(&dtitle))?;
    let (raw_artist, raw_album) = if let Some((a, b)) = dtitle_clean.split_once(" / ") {
        (a.trim().to_string(), b.trim().to_string())
    } else {
        ("Various Artists".to_string(), dtitle_clean)
    };

    let album_title = clean_non_empty(Some(&raw_album))?;
    let is_various = raw_artist.eq_ignore_ascii_case("various")
        || raw_artist.eq_ignore_ascii_case("various artists")
        || raw_artist == "群星";
    let album_artist = if is_various {
        "Various Artists".to_string()
    } else {
        clean_non_empty(Some(&raw_artist)).unwrap_or_else(|| "Unknown Artist".to_string())
    };

    let mut tracks = Vec::with_capacity(audio_tracks.len());
    for (idx, raw_track) in audio_tracks.iter().enumerate() {
        let track_no = raw_track.track_no;
        let raw_tt = ttitles
            .get(&idx)
            .and_then(|s| clean_non_empty(Some(s.as_str())));

        let (parsed_artist, parsed_title) = match raw_tt {
            Some(ref full) if is_various => {
                if let Some((ta, tt)) = full.split_once(" / ") {
                    (
                        clean_non_empty(Some(ta)),
                        clean_non_empty(Some(tt)).unwrap_or_else(|| full.clone()),
                    )
                } else {
                    (None, full.clone())
                }
            }
            Some(full) => (None, full),
            None => (None, format!("Track {:02}", track_no)),
        };

        let title = if is_placeholder_track_title(&parsed_title, track_no as u32) {
            cdtext
                .and_then(|c| c.track_titles.get(&track_no))
                .and_then(|s| clean_non_empty(Some(s.as_str())))
                .unwrap_or(parsed_title)
        } else {
            parsed_title
        };

        let artist = parsed_artist
            .or_else(|| {
                cdtext
                    .and_then(|c| c.track_artists.get(&track_no))
                    .and_then(|s| clean_non_empty(Some(s.as_str())))
            })
            .unwrap_or_else(|| album_artist.clone());

        let isrc = cdtext
            .and_then(|c| c.track_isrcs.get(&track_no))
            .and_then(|s| clean_non_empty(Some(s.as_str())));

        tracks.push(ResolvedDiscTrackMeta {
            track_no,
            title,
            artist,
            isrc,
        });
    }

    Some(ResolvedDiscMetadata {
        disc_id: disc_id.to_string(),
        freedb_id: freedb_id.to_string(),
        release_mbid: None,
        release_group_mbid: None,
        album_title,
        artist: album_artist,
        artist_aliases: Vec::new(),
        year: dyear,
        label: None,
        catalog_no: None,
        barcode: cdtext.and_then(|c| clean_non_empty(c.upc_ean.as_deref())),
        metadata_source: "gnudb".to_string(),
        tracks,
    })
}

fn sanitize_special_artist(artist: Option<String>) -> Option<String> {
    let a = artist?;
    let lower = a.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "[no artist]" || lower == "[unknown]" || lower == "unknown" {
        None
    } else {
        Some(a)
    }
}

fn sorted_audio_tracks(toc: &RawCdToc) -> Vec<&RawTocTrack> {
    let mut tracks: Vec<&RawTocTrack> = toc
        .tracks
        .iter()
        .filter(|t| t.is_audio && (1..=99).contains(&t.track_no))
        .collect();
    tracks.sort_by_key(|t| t.track_no);
    tracks.dedup_by_key(|t| t.track_no);
    tracks
}

fn resolve_audio_leadout_lba(toc: &RawCdToc, audio_tracks: &[&RawTocTrack]) -> Option<u32> {
    let last_track = *audio_tracks.last()?;
    let mut leadout_lba = if toc.audio_leadout_lba > 0 {
        toc.audio_leadout_lba
    } else if toc.leadout_lba > 0 {
        toc.leadout_lba
    } else {
        last_track.start_lba.saturating_add(last_track.sector_count)
    };

    if leadout_lba <= last_track.start_lba && last_track.sector_count > 0 {
        leadout_lba = last_track.start_lba.saturating_add(last_track.sector_count);
    }
    if leadout_lba <= last_track.start_lba {
        None
    } else {
        Some(leadout_lba)
    }
}

fn cddb_decimal_digit_sum(mut n: u32) -> u32 {
    let mut sum = 0u32;
    while n > 0 {
        sum += n % 10;
        n /= 10;
    }
    sum
}

fn clean_non_empty(raw: Option<&str>) -> Option<String> {
    let s = raw?;
    let cleaned: String = s
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            other => other,
        })
        .filter(|c| !c.is_control())
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn clean_json_str(val: Option<&Value>) -> Option<String> {
    clean_non_empty(val.and_then(Value::as_str))
}

fn resolve_cdtext_album_artist(
    cdtext: Option<&CdTextMetadata>,
    audio_tracks: &[&RawTocTrack],
) -> Option<String> {
    let c = cdtext?;
    if let Some(album_artist) = clean_non_empty(c.album_artist.as_deref()) {
        return Some(album_artist);
    }

    let mut distinct_track_artists: Vec<String> = Vec::new();
    for track in audio_tracks {
        if let Some(artist) = c
            .track_artists
            .get(&track.track_no)
            .and_then(|s| clean_non_empty(Some(s.as_str())))
        {
            if !distinct_track_artists
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&artist))
            {
                distinct_track_artists.push(artist);
            }
        }
    }

    match distinct_track_artists.len() {
        0 => None,
        1 => distinct_track_artists.into_iter().next(),
        _ => Some("Various Artists".to_string()),
    }
}

fn join_artist_credit(val: Option<&Value>) -> Option<String> {
    let credits = val.and_then(Value::as_array)?;
    if credits.is_empty() {
        return None;
    }

    let mut out = String::new();
    let total = credits.len();
    for (idx, item) in credits.iter().enumerate() {
        if let Some(s) = item.as_str() {
            out.push_str(s);
            continue;
        }

        let name = clean_json_str(item.get("name")).or_else(|| {
            item.get("artist")
                .and_then(|artist| clean_json_str(artist.get("name")))
        });
        let Some(name_str) = name else {
            continue;
        };
        out.push_str(&name_str);

        if let Some(joinphrase) = item.get("joinphrase").and_then(Value::as_str) {
            let cleaned_jp: String = joinphrase.chars().filter(|c| !c.is_control()).collect();
            out.push_str(&cleaned_jp);
        } else if idx + 1 < total {
            out.push_str(", ");
        }
    }

    clean_non_empty(Some(&out))
}

fn extract_artist_aliases(val: Option<&Value>, primary_artist: &str) -> Vec<String> {
    let Some(credits) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut aliases: Vec<String> = Vec::new();
    let mut push_unique = |cand: String| {
        let trimmed = cand.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case(primary_artist.trim())
            || trimmed.eq_ignore_ascii_case("various artists")
            || trimmed.eq_ignore_ascii_case("unknown artist")
        {
            return;
        }
        if !aliases
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            aliases.push(trimmed.to_string());
        }
    };

    if credits.len() == 1 {
        if let Some(artist_obj) = credits[0].get("artist") {
            if let Some(canon_name) = clean_json_str(artist_obj.get("name")) {
                push_unique(canon_name);
            }
            if let Some(sort_name) = clean_json_str(artist_obj.get("sort-name")) {
                if let Some((last, first)) = sort_name.split_once(',') {
                    let f = first.trim();
                    let l = last.trim();
                    if !f.is_empty() && !l.is_empty() && !f.contains(',') {
                        push_unique(format!("{f} {l}"));
                        push_unique(format!("{l} {f}"));
                    }
                } else {
                    push_unique(sort_name);
                }
            }
        }
    }
    aliases
}

fn extract_four_digit_year(release: &Value) -> Option<String> {
    let parse_year = |raw: Option<&Value>| -> Option<String> {
        let text = raw.and_then(Value::as_str)?.trim();
        if text.len() >= 4 && text.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
            Some(text[..4].to_string())
        } else {
            None
        }
    };

    if let Some(y) = parse_year(release.get("date")) {
        return Some(y);
    }
    if let Some(events) = release.get("release-events").and_then(Value::as_array) {
        for ev in events {
            if let Some(y) = parse_year(ev.get("date")) {
                return Some(y);
            }
        }
    }
    release
        .get("release-group")
        .and_then(|rg| parse_year(rg.get("first-release-date")))
}

fn extract_first_label_and_catalog(release: &Value) -> (Option<String>, Option<String>) {
    let Some(label_infos) = release.get("label-info").and_then(Value::as_array) else {
        return (None, None);
    };

    let mut label_name: Option<String> = None;
    let mut catalog_no: Option<String> = None;

    for info in label_infos {
        if label_name.is_none() {
            label_name = info
                .get("label")
                .and_then(|l| clean_json_str(l.get("name")));
        }
        if catalog_no.is_none() {
            catalog_no = clean_json_str(info.get("catalog-number"));
        }
        if label_name.is_some() && catalog_no.is_some() {
            break;
        }
    }

    (label_name, catalog_no)
}

fn extract_track_isrc(mb_track: &Value) -> Option<String> {
    let first_from_arr = |arr_val: Option<&Value>| -> Option<String> {
        arr_val
            .and_then(Value::as_array)?
            .iter()
            .find_map(|v| clean_json_str(Some(v)))
    };

    first_from_arr(mb_track.get("isrcs"))
        .or_else(|| mb_track.get("recording").and_then(|r| first_from_arr(r.get("isrcs"))))
}

fn medium_audio_track_count(medium: &Value) -> Option<usize> {
    if let Some(tracks) = medium.get("tracks").and_then(Value::as_array) {
        return Some(tracks.len());
    }
    let declared = medium.get("track-count").and_then(Value::as_u64)? as usize;
    let data_tracks = medium
        .get("data-tracks")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    Some(declared.saturating_sub(data_tracks))
}

fn medium_has_disc_id(medium: &Value, disc_id: &str) -> bool {
    medium
        .get("discs")
        .and_then(Value::as_array)
        .map(|discs| {
            discs.iter().any(|d| {
                d.get("id")
                    .and_then(Value::as_str)
                    .map(|id| id == disc_id)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

fn select_best_musicbrainz_release(
    json: &Value,
    disc_id: &str,
    toc: &RawCdToc,
    cdtext: Option<&CdTextMetadata>,
    require_matching_audio_track_count: bool,
) -> Option<ResolvedDiscMetadata> {
    let audio_tracks = sorted_audio_tracks(toc);
    if audio_tracks.is_empty() {
        return None;
    }
    let expected_audio_count = audio_tracks.len();

    let releases = json.get("releases").and_then(Value::as_array)?;
    if releases.is_empty() {
        return None;
    }

    let mut best_pair: Option<(i32, &Value, &Value)> = None;

    for release in releases {
        let Some(media) = release.get("media").and_then(Value::as_array) else {
            continue;
        };

        let status_score = match release
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "official" => 100,
            "promotion" => 20,
            "bootleg" | "pseudo-release" => -50,
            _ => 0,
        };

        let (label_opt, catalog_opt) = extract_first_label_and_catalog(release);
        let label_score =
            if label_opt.is_some() { 20 } else { 0 } + if catalog_opt.is_some() { 10 } else { 0 };
        let date_score = if extract_four_digit_year(release).is_some() {
            25
        } else {
            0
        };
        let barcode_score = if clean_json_str(release.get("barcode")).is_some() {
            10
        } else {
            0
        };
        let rg_score = if release
            .get("release-group")
            .and_then(|rg| clean_json_str(rg.get("id")))
            .is_some()
        {
            5
        } else {
            0
        };

        for medium in media {
            let exact_disc_match = medium_has_disc_id(medium, disc_id);
            let med_audio_count = medium_audio_track_count(medium);
            let count_matches = med_audio_count == Some(expected_audio_count);

            if require_matching_audio_track_count && !count_matches {
                continue;
            }
            if !exact_disc_match && !count_matches {
                continue;
            }

            let format_score = medium
                .get("format")
                .and_then(Value::as_str)
                .map(|fmt| {
                    if fmt.to_ascii_uppercase().contains("CD") {
                        15
                    } else {
                        0
                    }
                })
                .unwrap_or(0);

            let total_score = (if exact_disc_match { 1000 } else { 0 })
                + (if count_matches { 200 } else { 0 })
                + status_score
                + label_score
                + date_score
                + barcode_score
                + rg_score
                + format_score;

            match best_pair {
                Some((best_score, _, _)) if total_score <= best_score => {}
                _ => {
                    best_pair = Some((total_score, release, medium));
                }
            }
        }
    }

    let (_, release, medium) = best_pair?;
    let freedb_id = compute_freedb_disc_id(toc);

    let release_mbid = clean_json_str(release.get("id"));
    let release_group_mbid = release
        .get("release-group")
        .and_then(|rg| clean_json_str(rg.get("id")));

    let album_title = clean_json_str(release.get("title"))
        .or_else(|| cdtext.and_then(|c| clean_non_empty(c.album_title.as_deref())))
        .unwrap_or_else(|| "Audio CD".to_string());

    let album_artist = sanitize_special_artist(join_artist_credit(release.get("artist-credit")))
        .or_else(|| resolve_cdtext_album_artist(cdtext, &audio_tracks))
        .unwrap_or_else(|| "Unknown Artist".to_string());
    let artist_aliases = extract_artist_aliases(release.get("artist-credit"), &album_artist);

    let year = extract_four_digit_year(release);
    let (label, catalog_no) = extract_first_label_and_catalog(release);
    let barcode = clean_json_str(release.get("barcode"))
        .or_else(|| cdtext.and_then(|c| clean_non_empty(c.upc_ean.as_deref())));

    let medium_tracks = medium.get("tracks").and_then(Value::as_array);
    let mut resolved_tracks = Vec::with_capacity(audio_tracks.len());

    for (idx, raw_track) in audio_tracks.iter().enumerate() {
        let track_no = raw_track.track_no;
        let mb_track = medium_tracks.and_then(|arr| {
            arr.iter()
                .find(|t| t.get("position").and_then(Value::as_u64) == Some(track_no as u64))
                .or_else(|| arr.get(idx))
        });

        let mb_title = mb_track.and_then(|t| {
            clean_json_str(t.get("title"))
                .or_else(|| t.get("recording").and_then(|r| clean_json_str(r.get("title"))))
        });
        let mb_artist = mb_track.and_then(|t| {
            sanitize_special_artist(join_artist_credit(t.get("artist-credit"))).or_else(|| {
                t.get("recording")
                    .and_then(|r| sanitize_special_artist(join_artist_credit(r.get("artist-credit"))))
            })
        });
        let mb_isrc = mb_track.and_then(extract_track_isrc);

        let title = mb_title
            .or_else(|| {
                cdtext
                    .and_then(|c| c.track_titles.get(&track_no))
                    .and_then(|s| clean_non_empty(Some(s.as_str())))
            })
            .unwrap_or_else(|| format!("Track {:02}", track_no));

        let artist = mb_artist
            .or_else(|| {
                cdtext
                    .and_then(|c| c.track_artists.get(&track_no))
                    .and_then(|s| clean_non_empty(Some(s.as_str())))
            })
            .unwrap_or_else(|| album_artist.clone());

        let isrc = mb_isrc.or_else(|| {
            cdtext
                .and_then(|c| c.track_isrcs.get(&track_no))
                .and_then(|s| clean_non_empty(Some(s.as_str())))
        });

        resolved_tracks.push(ResolvedDiscTrackMeta {
            track_no,
            title,
            artist,
            isrc,
        });
    }

    Some(ResolvedDiscMetadata {
        disc_id: disc_id.to_string(),
        freedb_id,
        release_mbid,
        release_group_mbid,
        album_title,
        artist: album_artist,
        artist_aliases,
        year,
        label,
        catalog_no,
        barcode,
        metadata_source: "musicbrainz".to_string(),
        tracks: resolved_tracks,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;

    fn sample_audio_toc() -> RawCdToc {
        RawCdToc {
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
        }
    }

    #[test]
    fn test_fips_180_4_sha1_vectors() {
        assert_eq!(
            sha1_digest(b""),
            [
                0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55, 0xbf, 0xef, 0x95, 0x60,
                0x18, 0x90, 0xaf, 0xd8, 0x07, 0x09,
            ]
        );
        assert_eq!(
            sha1_digest(b"abc"),
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
                0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d,
            ]
        );
        // 56-byte two-block padding boundary vector from FIPS 180-4
        assert_eq!(
            sha1_digest(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            [
                0x84, 0x98, 0x3e, 0x44, 0x1c, 0x3b, 0xd2, 0x6e, 0xba, 0xae, 0x4a, 0xa1, 0xf9, 0x51,
                0x29, 0xe5, 0xe5, 0x46, 0x70, 0xf1,
            ]
        );
    }

    #[test]
    fn test_musicbrainz_base64_alphabet_mapping() {
        let empty_sha1 = sha1_digest(b"");
        let encoded = musicbrainz_base64_encode(&empty_sha1);
        assert_eq!(encoded.len(), 28);
        assert_eq!(encoded, "2jmj7l5rSw0yVb_vlWAYkK_YBwk-");

        let plus_and_slash = [
            0xFB, 0xEF, 0xBE, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let custom = musicbrainz_base64_encode(&plus_and_slash);
        assert_eq!(&custom[..8], "....____");
        assert!(custom.ends_with('-'));
    }

    #[test]
    fn test_enhanced_cd_disc_id_ignores_trailing_data_session() {
        let pure_audio = sample_audio_toc();
        let enhanced_cd = RawCdToc {
            first_track: 1,
            last_track: 3,
            leadout_lba: 65_000,
            audio_leadout_lba: 30_000,
            tracks: vec![
                pure_audio.tracks[0].clone(),
                pure_audio.tracks[1].clone(),
                RawTocTrack {
                    track_no: 3,
                    start_lba: 41_400,
                    sector_count: 23_600,
                    is_audio: false,
                    has_preemphasis: false,
                    channels: 0,
                },
            ],
            has_audio_tracks: true,
            has_data_tracks: true,
        };

        let id_pure = compute_musicbrainz_disc_id(&pure_audio).unwrap();
        let id_enhanced = compute_musicbrainz_disc_id(&enhanced_cd).unwrap();
        assert_eq!(id_pure.len(), 28);
        assert_eq!(id_pure, id_enhanced);

        assert_eq!(
            build_musicbrainz_toc_param(&enhanced_cd).as_deref(),
            Some("1 2 30150 150 15150")
        );
        assert_eq!(
            compute_freedb_disc_id(&pure_audio),
            compute_freedb_disc_id(&enhanced_cd)
        );
    }

    #[test]
    fn test_freedb_disc_id_calculation() {
        let single_track = RawCdToc {
            first_track: 1,
            last_track: 1,
            leadout_lba: 13_500, // 180s audio + 2s pregap -> 182s leadout
            audio_leadout_lba: 13_500,
            tracks: vec![RawTocTrack {
                track_no: 1,
                start_lba: 0, // 2s absolute offset -> digit sum 2
                sector_count: 13_500,
                is_audio: true,
                has_preemphasis: false,
                channels: 2,
            }],
            has_audio_tracks: true,
            has_data_tracks: false,
        };
        assert_eq!(compute_freedb_disc_id(&single_track), "0200b401");
    }

    #[test]
    fn test_merge_toc_and_cdtext_fallbacks() {
        let toc = sample_audio_toc();
        let toc_only = merge_toc_and_cdtext(&toc, None);
        assert_eq!(toc_only.metadata_source, "toc");
        assert_eq!(toc_only.album_title, "Audio CD");
        assert_eq!(toc_only.tracks.len(), 2);
        assert_eq!(toc_only.tracks[0].title, "Track 01");
        assert_eq!(toc_only.tracks[1].title, "Track 02");

        let mut track_titles = HashMap::new();
        track_titles.insert(1, "So What".to_string());
        let mut track_isrcs = HashMap::new();
        track_isrcs.insert(1, "USSM15900113".to_string());
        let cdtext = CdTextMetadata {
            album_title: Some("Kind of Blue".to_string()),
            album_artist: Some("Miles Davis".to_string()),
            upc_ean: Some("886970475426".to_string()),
            track_titles,
            track_artists: HashMap::new(),
            track_isrcs,
        };

        let merged = merge_toc_and_cdtext(&toc, Some(&cdtext));
        assert_eq!(merged.metadata_source, "cdtext");
        assert_eq!(merged.album_title, "Kind of Blue");
        assert_eq!(merged.artist, "Miles Davis");
        assert_eq!(merged.barcode.as_deref(), Some("886970475426"));
        assert_eq!(merged.tracks[0].title, "So What");
        assert_eq!(merged.tracks[0].artist, "Miles Davis");
        assert_eq!(merged.tracks[0].isrc.as_deref(), Some("USSM15900113"));
        assert_eq!(merged.tracks[1].title, "Track 02");
    }

    #[test]
    fn test_musicbrainz_release_selection_and_cdtext_fallback() {
        let toc = sample_audio_toc();
        let disc_id = compute_musicbrainz_disc_id(&toc).unwrap();

        let mut track_isrcs = HashMap::new();
        track_isrcs.insert(2, "USCOL5900002".to_string());
        let cdtext = CdTextMetadata {
            album_title: None,
            album_artist: None,
            upc_ean: Some("074646493526".to_string()),
            track_titles: HashMap::new(),
            track_artists: HashMap::new(),
            track_isrcs,
        };

        let payload = json!({
            "id": disc_id,
            "releases": [
                {
                    "id": "bootleg-release",
                    "title": "Kind of Blue (Bootleg)",
                    "status": "Bootleg",
                    "media": [
                        {
                            "format": "CD",
                            "track-count": 2,
                            "discs": [{ "id": disc_id }],
                            "tracks": [
                                { "position": 1, "title": "So What" },
                                { "position": 2, "title": "Freddie Freeloader" }
                            ]
                        }
                    ]
                },
                {
                    "id": "official-release-mbid",
                    "title": "Kind of Blue",
                    "status": "Official",
                    "date": "1997-03-04",
                    "barcode": "",
                    "artist-credit": [
                        { "name": "Miles Davis", "joinphrase": " Sextet" }
                    ],
                    "release-group": { "id": "rg-mbid-1959" },
                    "label-info": [
                        {
                            "catalog-number": "CK 64935",
                            "label": { "name": "Columbia" }
                        }
                    ],
                    "media": [
                        {
                            "position": 1,
                            "format": "CD",
                            "track-count": 3,
                            "discs": [{ "id": "other-disc-1" }],
                            "tracks": [
                                { "position": 1, "title": "Wrong Disc Track 1" },
                                { "position": 2, "title": "Wrong Disc Track 2" },
                                { "position": 3, "title": "Wrong Disc Track 3" }
                            ]
                        },
                        {
                            "position": 2,
                            "format": "CD",
                            "track-count": 2,
                            "discs": [{ "id": disc_id }],
                            "tracks": [
                                {
                                    "position": 1,
                                    "title": "So What",
                                    "recording": {
                                        "title": "So What",
                                        "isrcs": ["USSM15900113"]
                                    }
                                },
                                {
                                    "position": 2,
                                    "title": "Freddie Freeloader",
                                    "artist-credit": [
                                        { "name": "Miles Davis", "joinphrase": " feat. " },
                                        { "name": "Wynton Kelly", "joinphrase": "" }
                                    ]
                                }
                            ]
                        }
                    ]
                }
            ]
        });

        let resolved =
            select_best_musicbrainz_release(&payload, &disc_id, &toc, Some(&cdtext), false)
                .expect("should resolve official release medium 2");

        assert_eq!(resolved.metadata_source, "musicbrainz");
        assert_eq!(resolved.release_mbid.as_deref(), Some("official-release-mbid"));
        assert_eq!(resolved.release_group_mbid.as_deref(), Some("rg-mbid-1959"));
        assert_eq!(resolved.album_title, "Kind of Blue");
        assert_eq!(resolved.artist, "Miles Davis Sextet");
        assert_eq!(resolved.year.as_deref(), Some("1997"));
        assert_eq!(resolved.label.as_deref(), Some("Columbia"));
        assert_eq!(resolved.catalog_no.as_deref(), Some("CK 64935"));
        // Blank barcode on MusicBrainz falls back to CD-TEXT UPC/EAN
        assert_eq!(resolved.barcode.as_deref(), Some("074646493526"));
        assert_eq!(resolved.tracks.len(), 2);
        assert_eq!(resolved.tracks[0].title, "So What");
        assert_eq!(resolved.tracks[0].artist, "Miles Davis Sextet");
        assert_eq!(resolved.tracks[0].isrc.as_deref(), Some("USSM15900113"));
        assert_eq!(resolved.tracks[1].title, "Freddie Freeloader");
        assert_eq!(resolved.tracks[1].artist, "Miles Davis feat. Wynton Kelly");
        // Missing ISRC on track 2 in MusicBrainz falls back to CD-TEXT ISRC
        assert_eq!(resolved.tracks[1].isrc.as_deref(), Some("USCOL5900002"));
    }

    #[test]
    fn test_extract_artist_aliases_inverts_musicbrainz_romanized_sort_name() {
        let credits = json!([
            {
                "name": "山口百恵",
                "joinphrase": "",
                "artist": {
                    "id": "85c1ff8e-b819-416d-9b73-5be468f7211a",
                    "name": "山口百恵",
                    "sort-name": "Yamaguchi, Momoe"
                }
            }
        ]);
        let aliases = extract_artist_aliases(Some(&credits), "山口百恵");
        assert!(aliases.iter().any(|a| a == "Momoe Yamaguchi"));
        assert!(aliases.iter().any(|a| a == "Yamaguchi Momoe"));

        let va_credits = json!([
            {
                "name": "Various Artists",
                "artist": {
                    "name": "Various Artists",
                    "sort-name": "Various Artists"
                }
            }
        ]);
        assert!(extract_artist_aliases(Some(&va_credits), "Various Artists").is_empty());
    }
}
