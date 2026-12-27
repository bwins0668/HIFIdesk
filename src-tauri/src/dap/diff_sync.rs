use std::collections::HashMap;
use std::hash::Hash;

use serde::{Deserialize, Serialize};

use crate::models::{
    DapAlbum, DapLibrarySnapshot, DapStorageInfo, DapStorageKind, DapTransport, LocalAlbum,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDiffAlbumItem {
    pub local_album_id: String,
    pub title: String,
    pub artist: String,
    pub format_badge: String,
    pub track_count: u32,
    pub estimated_bytes: u64,
    pub status: String, // "missingOnDap" | "synced" | "partialOnDap"
    pub dap_track_count: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDiffSummary {
    pub device_id: String,
    pub device_name: String,
    pub storage_id: String,
    pub storage_name: String,
    pub storage_free_bytes: u64,
    pub missing_albums_count: u32,
    pub synced_albums_count: u32,
    pub partial_albums_count: u32,
    pub missing_total_bytes: u64,
    pub items: Vec<DapDiffAlbumItem>,
}

/// Compare the local Hi-Res album library against the currently connected DAP library snapshot
/// and classify every local album as `"missingOnDap"`, `"partialOnDap"`, or `"synced"`.
pub fn compute_local_to_dap_diff(
    local_albums: &[LocalAlbum],
    album_bytes_map: &HashMap<String, u64>,
    snapshot: &DapLibrarySnapshot,
    preferred_storage_id: Option<&str>,
) -> DapDiffSummary {
    let (device_id, device_name) = snapshot
        .device
        .as_ref()
        .map(|d| (d.device_id.clone(), d.name.clone()))
        .unwrap_or_default();

    let target_storage = resolve_target_storage(snapshot, preferred_storage_id);
    let (storage_id, storage_name, storage_free_bytes) = target_storage
        .map(|s| (s.storage_id.clone(), s.name.clone(), s.free_bytes))
        .unwrap_or_default();

    let dap_index = build_dap_album_index(&snapshot.albums);

    let mut missing_albums_count: u32 = 0;
    let mut synced_albums_count: u32 = 0;
    let mut partial_albums_count: u32 = 0;
    let mut missing_total_bytes: u64 = 0;
    let mut items = Vec::with_capacity(local_albums.len());

    for local in local_albums {
        let estimated_bytes = album_bytes_map.get(&local.id).copied().unwrap_or(0);
        let matched_dap_tracks = match_local_album_on_dap(local, &dap_index);

        let (status, dap_track_count) = match matched_dap_tracks {
            Some(dap_count) if dap_count >= local.track_count => {
                synced_albums_count += 1;
                ("synced", dap_count)
            }
            Some(dap_count) => {
                partial_albums_count += 1;
                ("partialOnDap", dap_count)
            }
            None => {
                missing_albums_count += 1;
                missing_total_bytes = missing_total_bytes.saturating_add(estimated_bytes);
                ("missingOnDap", 0)
            }
        };

        items.push(DapDiffAlbumItem {
            local_album_id: local.id.clone(),
            title: local.title.clone(),
            artist: local.artist.clone(),
            format_badge: local.format_badge.clone(),
            track_count: local.track_count,
            estimated_bytes,
            status: status.to_string(),
            dap_track_count,
        });
    }

    items.sort_by(|a, b| {
        status_sort_rank(&a.status)
            .cmp(&status_sort_rank(&b.status))
            .then_with(|| a.artist.to_lowercase().cmp(&b.artist.to_lowercase()))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.local_album_id.cmp(&b.local_album_id))
    });

    DapDiffSummary {
        device_id,
        device_name,
        storage_id,
        storage_name,
        storage_free_bytes,
        missing_albums_count,
        synced_albums_count,
        partial_albums_count,
        missing_total_bytes,
        items,
    }
}

/// Extract `(artist, title)` from DAP track file stems such as
/// `"_Taylor Swift-Dancing With Our Hands Tied"` (real FiiO M21 DSD/FLAC filename pattern),
/// `"01. Miles Davis - So What"`, or `"周杰伦-晴天"`.
///
/// Always rejects macOS AppleDouble stems (`"._*"`), pure track numbers, and disc prefixes
/// such as `D01`, `CD1`, or `Disc 1`.
pub fn parse_leading_underscore_artist_title(file_stem: &str) -> Option<(String, String)> {
    if file_stem.starts_with("._") || file_stem.trim_start().starts_with("._") {
        return None;
    }

    let trimmed = file_stem.trim();
    if trimmed.is_empty() {
        return None;
    }

    let without_leading = trimmed.trim_start_matches('_').trim();
    if without_leading.is_empty() {
        return None;
    }

    let candidate = strip_optional_leading_track_number(without_leading)
        .trim_start_matches('_')
        .trim();
    if candidate.is_empty() {
        return None;
    }

    // 1. Prefer spaced " - " separator first so hyphenated artist names (e.g. "A-Ha - Take On Me")
    //    stay intact.
    if let Some((left, right)) = candidate.split_once(" - ") {
        let artist = left.trim();
        let title = right.trim();
        if is_valid_artist_segment(artist) && !title.is_empty() {
            return Some((artist.to_string(), title.to_string()));
        }
    }

    // 2. Fall back to single '-' separator when the left segment is an unambiguous artist name.
    if let Some((left, right)) = candidate.split_once('-') {
        let artist = left.trim();
        let title = right.trim();
        if is_valid_artist_segment(artist) && !title.is_empty() {
            return Some((artist.to_string(), title.to_string()));
        }
    }

    None
}

fn resolve_target_storage<'a>(
    snapshot: &'a DapLibrarySnapshot,
    preferred_storage_id: Option<&str>,
) -> Option<&'a DapStorageInfo> {
    let device = snapshot.device.as_ref()?;
    if device.storages.is_empty() {
        return None;
    }

    if device.transport == DapTransport::LanWifi {
        if let Some(primary) = device
            .storages
            .iter()
            .find(|s| s.storage_id == "lan_primary" && !s.read_only)
        {
            return Some(primary);
        }
        if let Some(writable) = device.storages.iter().find(|s| !s.read_only) {
            return Some(writable);
        }
        return device.storages.first();
    }

    if let Some(pref_id) = preferred_storage_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = device
            .storages
            .iter()
            .find(|s| s.storage_id == pref_id && !s.read_only)
        {
            return Some(found);
        }
    }

    if let Some(sd) = device
        .storages
        .iter()
        .filter(|s| !s.read_only && s.kind == DapStorageKind::SdCard)
        .max_by_key(|s| (s.total_bytes, s.free_bytes))
    {
        return Some(sd);
    }

    if let Some(writable) = device.storages.iter().find(|s| !s.read_only) {
        return Some(writable);
    }

    if let Some(pref_id) = preferred_storage_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = device.storages.iter().find(|s| s.storage_id == pref_id) {
            return Some(found);
        }
    }

    device.storages.first()
}

fn status_sort_rank(status: &str) -> u8 {
    match status {
        "missingOnDap" => 0,
        "partialOnDap" => 1,
        _ => 2,
    }
}

struct DapAlbumIndex {
    by_folder: HashMap<String, u32>,
    by_artist_title: HashMap<(String, String), u32>,
    by_title_unknown_artist: HashMap<String, u32>,
}

fn insert_max<K: Eq + Hash>(map: &mut HashMap<K, u32>, key: K, count: u32) {
    map.entry(key)
        .and_modify(|existing| {
            if count > *existing {
                *existing = count;
            }
        })
        .or_insert(count);
}

fn build_dap_album_index(albums: &[DapAlbum]) -> DapAlbumIndex {
    let mut index = DapAlbumIndex {
        by_folder: HashMap::with_capacity(albums.len() * 2),
        by_artist_title: HashMap::with_capacity(albums.len()),
        by_title_unknown_artist: HashMap::new(),
    };

    for dap in albums {
        let raw_folder = if !dap.folder_name.trim().is_empty() {
            dap.folder_name.as_str()
        } else {
            extract_folder_basename(&dap.relative_path)
        };
        let norm_folder = normalize_album_text(raw_folder);
        if !norm_folder.is_empty() {
            insert_max(&mut index.by_folder, norm_folder.clone(), dap.track_count);
        }

        let rel_base = normalize_album_text(extract_folder_basename(&dap.relative_path));
        if !rel_base.is_empty() && rel_base != norm_folder {
            insert_max(&mut index.by_folder, rel_base, dap.track_count);
        }

        let folder_split = split_normalized_artist_title(&norm_folder);
        if let Some((fa, ft)) = folder_split {
            insert_max(
                &mut index.by_artist_title,
                (fa.to_string(), ft.to_string()),
                dap.track_count,
            );
        }

        let norm_artist = normalize_album_text(&dap.artist);
        let norm_title = normalize_album_text(&dap.title);

        if !norm_title.is_empty() {
            if !is_unknown_artist_label(&norm_artist) {
                insert_max(
                    &mut index.by_artist_title,
                    (norm_artist.clone(), norm_title.clone()),
                    dap.track_count,
                );
                insert_max(
                    &mut index.by_folder,
                    format!("{norm_artist} - {norm_title}"),
                    dap.track_count,
                );
            } else if folder_split.is_none() && !is_generic_album_title(&norm_title) {
                insert_max(
                    &mut index.by_title_unknown_artist,
                    norm_title,
                    dap.track_count,
                );
            }
        }
    }

    index
}

fn record_max(best: &mut Option<u32>, count: u32) {
    *best = Some(best.map_or(count, |prev| prev.max(count)));
}

fn match_local_album_on_dap(local: &LocalAlbum, index: &DapAlbumIndex) -> Option<u32> {
    let mut best: Option<u32> = None;

    let local_folder = normalize_album_text(extract_folder_basename(&local.folder_path));
    if !local_folder.is_empty() {
        if let Some(&cnt) = index.by_folder.get(&local_folder) {
            record_max(&mut best, cnt);
        }
        if let Some((fa, ft)) = split_normalized_artist_title(&local_folder) {
            if let Some(&cnt) = index
                .by_artist_title
                .get(&(fa.to_string(), ft.to_string()))
            {
                record_max(&mut best, cnt);
            }
        }
    }

    let local_artist = normalize_album_text(&local.artist);
    let local_title = normalize_album_text(&local.title);
    if !local_title.is_empty() && !is_unknown_artist_label(&local_artist) {
        if let Some(&cnt) = index
            .by_artist_title
            .get(&(local_artist.clone(), local_title.clone()))
        {
            record_max(&mut best, cnt);
        }
        let combined = format!("{local_artist} - {local_title}");
        if let Some(&cnt) = index.by_folder.get(&combined) {
            record_max(&mut best, cnt);
        }
    }

    if best.is_none() && !local_title.is_empty() && !is_generic_album_title(&local_title) {
        if let Some(&cnt) = index.by_title_unknown_artist.get(&local_title) {
            record_max(&mut best, cnt);
        }
    }

    best
}

fn extract_folder_basename(path: &str) -> &str {
    path.trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
}

fn split_normalized_artist_title(norm_text: &str) -> Option<(&str, &str)> {
    let (left, right) = norm_text.split_once(" - ")?;
    let artist = left.trim();
    let title = right.trim();
    if artist.is_empty() || title.is_empty() || is_unknown_artist_label(artist) {
        return None;
    }
    Some((artist, title))
}

fn is_unknown_artist_label(norm_artist: &str) -> bool {
    matches!(
        norm_artist,
        "" | "unknown" | "unknown artist" | "未知艺术家" | "未知歌手" | "未知艺人"
    )
}

fn is_generic_album_title(norm_title: &str) -> bool {
    matches!(
        norm_title,
        "" | "unknown album" | "未知专辑" | "music" | "audio" | "albums" | "dsd" | "hires"
    )
}

fn is_disc_marker_inner(inner_lower: &str) -> bool {
    let compact: String = inner_lower
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '.' && *c != '_' && *c != '-')
        .collect();
    if compact.is_empty() {
        return false;
    }
    for prefix in ["disc", "disk", "cd", "vol", "volume", "part", "d"] {
        if let Some(rest) = compact.strip_prefix(prefix) {
            if !rest.is_empty() && rest.len() <= 3 && rest.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn looks_like_format_paren(inner_lower: &str) -> bool {
    const FORMAT_KEYWORDS: &[&str] = &[
        "bit", "khz", "dsd", "flac", "wav", "alac", "aiff", "ape", "mp3", "aac", "ogg", "opus",
        "sacd", "hi-res", "hires", "mqa", "pcm", "lossless", "24-", "16-", "32-", "24_", "16_",
        "32_", "24/", "16/", "32/", "44.1", "48k", "88.2", "96k", "176.4", "192k", "352.8", "384k",
    ];
    FORMAT_KEYWORDS.iter().any(|kw| inner_lower.contains(kw))
}

fn strip_format_brackets(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        let close_target = match ch {
            '[' => Some(']'),
            '【' => Some('】'),
            '(' => Some(')'),
            '（' => Some('）'),
            _ => None,
        };

        if let Some(close_ch) = close_target {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == close_ch) {
                let end_idx = i + 1 + rel_end;
                let inner: String = chars[i + 1..end_idx].iter().collect();
                let inner_lower = inner.trim().to_lowercase();
                let is_square = matches!(ch, '[' | '【');
                let should_strip = if is_square {
                    !is_disc_marker_inner(&inner_lower)
                } else {
                    looks_like_format_paren(&inner_lower)
                };

                if should_strip {
                    out.push(' ');
                    i = end_idx + 1;
                    continue;
                }
            }
        }

        out.push(ch);
        i += 1;
    }

    out
}

fn collapse_and_lower(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;

    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            let mapped = match ch {
                '–' | '—' | '－' | '―' => '-',
                _ => ch,
            };
            for lc in mapped.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }

    out.trim().to_string()
}

fn normalize_album_text(raw: &str) -> String {
    let stripped = strip_format_brackets(raw);
    let norm = collapse_and_lower(&stripped);
    if !norm.is_empty() {
        norm
    } else {
        collapse_and_lower(raw)
    }
}

fn is_disc_or_track_prefix_label(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let compact: String = trimmed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '.' && *c != '_' && *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    for prefix in ["disc", "disk", "cd", "track", "tr", "d"] {
        if let Some(rest) = compact.strip_prefix(prefix) {
            if !rest.is_empty() && rest.len() <= 3 && rest.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn is_valid_artist_segment(left: &str) -> bool {
    let trimmed = left.trim();
    if trimmed.chars().count() < 2 {
        return false;
    }
    if !trimmed.chars().any(|c| c.is_alphabetic()) {
        return false;
    }
    if is_disc_or_track_prefix_label(trimmed) {
        return false;
    }
    true
}

fn strip_optional_leading_track_number(s: &str) -> &str {
    let bytes = s.as_bytes();

    // 1. Optional disc-track prefix such as "1-02 Artist - Title" when remainder still has '-'
    if let Some(dash_pos) = bytes.iter().position(|&b| b == b'-') {
        if (1..=2).contains(&dash_pos) && bytes[..dash_pos].iter().all(|b| b.is_ascii_digit()) {
            let after_dash = &bytes[dash_pos + 1..];
            let track_digits = after_dash.iter().take_while(|b| b.is_ascii_digit()).count();
            if (1..=3).contains(&track_digits) {
                let after_num = &s[dash_pos + 1 + track_digits..];
                if after_num.starts_with([' ', '.', '_']) {
                    let rest = after_num.trim_start_matches([' ', '.', '_']);
                    let rest = rest
                        .strip_prefix('-')
                        .map(|r| r.trim_start_matches([' ', '_']))
                        .unwrap_or(rest);
                    if rest.contains('-') {
                        return rest;
                    }
                }
            }
        }
    }

    // 2. Standard track number prefix such as "01. Artist - Title", "01 Artist-Title",
    //    or "01 - Artist - Title" (only when remainder still carries an artist-title separator).
    let digits_len = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if (1..=3).contains(&digits_len) {
        let after = &s[digits_len..];
        if after.starts_with(['.', ' ', '_', '-']) {
            let rest = after.trim_start_matches(['.', ' ', '_']);
            if let Some(after_dash) = rest.strip_prefix('-') {
                let rest2 = after_dash.trim_start_matches([' ', '_']);
                if rest2.contains('-') {
                    return rest2;
                }
                return s;
            }
            if rest.contains('-') {
                return rest;
            }
        }
    }

    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::DapDeviceInfo;

    fn sample_local_album(
        id: &str,
        artist: &str,
        title: &str,
        folder_path: &str,
        track_count: u32,
    ) -> LocalAlbum {
        LocalAlbum {
            id: id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: folder_path.to_string(),
            track_count,
            total_duration_secs: 2400.0,
            is_favorite: false,
            added_at: 0,
            ..Default::default()
        }
    }

    fn sample_dap_album(
        id: &str,
        artist: &str,
        title: &str,
        folder_name: &str,
        track_count: u32,
    ) -> DapAlbum {
        DapAlbum {
            id: id.to_string(),
            device_id: "wpd::fiio-m21".to_string(),
            storage_id: "s20001".to_string(),
            storage_name: "MicroSD Card".to_string(),
            storage_kind: DapStorageKind::SdCard,
            folder_object_id: format!("obj-{id}"),
            parent_object_id: "root".to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            folder_name: folder_name.to_string(),
            relative_path: format!("Music/{folder_name}"),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            bitrate_kbps: 2800,
            track_count,
            total_bytes: 500_000_000,
            total_duration_secs: 2400.0,
            cover_path: None,
            cover_thumb_path: None,
            cover_updated_at: 0,
        }
    }

    #[test]
    fn compute_diff_classifies_sorts_and_selects_storage() {
        let device = DapDeviceInfo {
            device_id: "wpd::fiio-m21".to_string(),
            name: "FiiO M21".to_string(),
            model: "M21".to_string(),
            manufacturer: "FiiO".to_string(),
            transport: DapTransport::WpdMtp,
            is_fiio_matched: true,
            connected: true,
            root_path_hint: None,
            storages: vec![
                DapStorageInfo {
                    storage_id: "s10001".to_string(),
                    name: "Internal".to_string(),
                    kind: DapStorageKind::Internal,
                    file_system: "Generic".to_string(),
                    total_bytes: 64_000_000_000,
                    free_bytes: 20_000_000_000,
                    used_bytes: 44_000_000_000,
                    read_only: false,
                },
                DapStorageInfo {
                    storage_id: "s20001".to_string(),
                    name: "MicroSD".to_string(),
                    kind: DapStorageKind::SdCard,
                    file_system: "exFAT".to_string(),
                    total_bytes: 512_000_000_000,
                    free_bytes: 310_000_000_000,
                    used_bytes: 202_000_000_000,
                    read_only: false,
                },
            ],
        };

        let snapshot = DapLibrarySnapshot {
            device: Some(device),
            albums: vec![
                sample_dap_album(
                    "dap-1",
                    "Miles Davis",
                    "Kind of Blue",
                    "Miles Davis - Kind of Blue",
                    5,
                ),
                sample_dap_album("dap-2", "陈奕迅", "H3M", "陈奕迅 - H3M [FLAC]", 4),
            ],
            ..Default::default()
        };

        let local_albums = vec![
            sample_local_album(
                "loc-synced",
                "Miles Davis",
                "Kind of Blue",
                r"D:\Music\Miles Davis - Kind of Blue [24bit-96kHz]",
                5,
            ),
            sample_local_album(
                "loc-partial",
                "陈奕迅",
                "H3M",
                r"D:\Music\陈奕迅 - H3M [DSD64]",
                10,
            ),
            sample_local_album(
                "loc-missing",
                "Taylor Swift",
                "Reputation",
                r"D:\Music\Taylor Swift - Reputation [24bit-48kHz]",
                15,
            ),
        ];

        let mut bytes_map = HashMap::new();
        bytes_map.insert("loc-synced".to_string(), 600_000_000);
        bytes_map.insert("loc-partial".to_string(), 900_000_000);
        bytes_map.insert("loc-missing".to_string(), 1_200_000_000);

        let summary = compute_local_to_dap_diff(&local_albums, &bytes_map, &snapshot, None);
        assert_eq!(summary.device_id, "wpd::fiio-m21");
        assert_eq!(summary.device_name, "FiiO M21");
        assert_eq!(summary.storage_id, "s20001");
        assert_eq!(summary.storage_name, "MicroSD");
        assert_eq!(summary.storage_free_bytes, 310_000_000_000);
        assert_eq!(summary.missing_albums_count, 1);
        assert_eq!(summary.partial_albums_count, 1);
        assert_eq!(summary.synced_albums_count, 1);
        assert_eq!(summary.missing_total_bytes, 1_200_000_000);

        assert_eq!(summary.items.len(), 3);
        assert_eq!(summary.items[0].local_album_id, "loc-missing");
        assert_eq!(summary.items[0].status, "missingOnDap");
        assert_eq!(summary.items[0].dap_track_count, 0);

        assert_eq!(summary.items[1].local_album_id, "loc-partial");
        assert_eq!(summary.items[1].status, "partialOnDap");
        assert_eq!(summary.items[1].dap_track_count, 4);

        assert_eq!(summary.items[2].local_album_id, "loc-synced");
        assert_eq!(summary.items[2].status, "synced");
        assert_eq!(summary.items[2].dap_track_count, 5);

        let internal_summary =
            compute_local_to_dap_diff(&local_albums, &bytes_map, &snapshot, Some("s10001"));
        assert_eq!(internal_summary.storage_id, "s10001");
        assert_eq!(internal_summary.storage_free_bytes, 20_000_000_000);
    }

    #[test]
    fn parse_leading_underscore_artist_title_handles_real_dap_patterns() {
        assert_eq!(
            parse_leading_underscore_artist_title("_Taylor Swift-Dancing With Our Hands Tied"),
            Some((
                "Taylor Swift".to_string(),
                "Dancing With Our Hands Tied".to_string()
            ))
        );
        assert_eq!(
            parse_leading_underscore_artist_title("._Taylor Swift-Dancing With Our Hands Tied"),
            None
        );
        assert_eq!(
            parse_leading_underscore_artist_title("__周杰伦-晴天"),
            Some(("周杰伦".to_string(), "晴天".to_string()))
        );
        assert_eq!(
            parse_leading_underscore_artist_title("01. Miles Davis - So What"),
            Some(("Miles Davis".to_string(), "So What".to_string()))
        );
        assert_eq!(
            parse_leading_underscore_artist_title("01 Taylor Swift-Style"),
            Some(("Taylor Swift".to_string(), "Style".to_string()))
        );
        assert_eq!(
            parse_leading_underscore_artist_title("A-Ha - Take On Me"),
            Some(("A-Ha".to_string(), "Take On Me".to_string()))
        );
        assert_eq!(parse_leading_underscore_artist_title("01 - So What"), None);
        assert_eq!(
            parse_leading_underscore_artist_title("1-03 Autumn Leaves"),
            None
        );
        assert_eq!(
            parse_leading_underscore_artist_title("D01 - Track One"),
            None
        );
        assert_eq!(
            parse_leading_underscore_artist_title("CD1-Track One"),
            None
        );
        assert_eq!(
            parse_leading_underscore_artist_title("Disc 1 - Track One"),
            None
        );
        assert_eq!(
            parse_leading_underscore_artist_title("Just A Plain Title"),
            None
        );
    }

    #[test]
    fn compute_diff_supports_lan_wifi_and_falls_back_to_lan_primary() {
        let lan_device = DapDeviceInfo {
            device_id: "lan::fiio-m21".to_string(),
            name: "FiiO M21 Wireless".to_string(),
            model: "Wi-Fi 无线播放器".to_string(),
            manufacturer: "LAN Wi-Fi".to_string(),
            transport: DapTransport::LanWifi,
            is_fiio_matched: true,
            connected: true,
            root_path_hint: Some("192.168.1.50:28920".to_string()),
            storages: vec![DapStorageInfo {
                storage_id: "lan_primary".to_string(),
                name: "无线存储 (Music)".to_string(),
                kind: DapStorageKind::SdCard,
                file_system: "Wi-Fi HTTP".to_string(),
                total_bytes: 512_000_000_000,
                free_bytes: 210_000_000_000,
                used_bytes: 302_000_000_000,
                read_only: false,
            }],
        };

        let mut synced_alb = sample_dap_album(
            "lan-alb-1",
            "Miles Davis",
            "Kind of Blue",
            "Miles Davis - Kind of Blue",
            5,
        );
        synced_alb.device_id = "lan::fiio-m21".to_string();
        synced_alb.storage_id = "lan_primary".to_string();

        let snapshot = DapLibrarySnapshot {
            device: Some(lan_device),
            albums: vec![synced_alb],
            ..Default::default()
        };

        let local_albums = vec![
            sample_local_album(
                "loc-1",
                "Miles Davis",
                "Kind of Blue",
                r"D:\Music\Miles Davis - Kind of Blue [24-96]",
                5,
            ),
            sample_local_album(
                "loc-2",
                "陈奕迅",
                "H3M",
                r"D:\Music\陈奕迅 - H3M [DSD64]",
                10,
            ),
        ];
        let mut bytes_map = HashMap::new();
        bytes_map.insert("loc-1".to_string(), 500_000_000);
        bytes_map.insert("loc-2".to_string(), 800_000_000);

        // Even if a stale USB storage ID is preferred in settings, LanWifi cleanly selects lan_primary.
        let summary =
            compute_local_to_dap_diff(&local_albums, &bytes_map, &snapshot, Some("s20001"));
        assert_eq!(summary.device_id, "lan::fiio-m21");
        assert_eq!(summary.storage_id, "lan_primary");
        assert_eq!(summary.storage_free_bytes, 210_000_000_000);
        assert_eq!(summary.missing_albums_count, 1);
        assert_eq!(summary.synced_albums_count, 1);
        assert_eq!(summary.missing_total_bytes, 800_000_000);
    }
}
