use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

use encoding_rs::{GB18030, UTF_16BE, UTF_16LE};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::LocalTrack;

/// Maximum number of track IDs persisted in `playback_session.json` so the session file stays small.
pub const MAX_SAVED_QUEUE_TRACKS: usize = 2000;

const SESSION_FILE_NAME: &str = "playback_session.json";
const MAX_SESSION_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_M3U_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedPlaybackSession {
    pub queue_track_ids: Vec<String>,
    pub queue_index: usize,
    pub position_secs: f64,
    pub loop_mode: String,
    pub saved_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct M3uImportResult {
    pub playlist_id: String,
    pub playlist_name: String,
    pub matched_tracks: u32,
    pub total_entries: u32,
}

/// Persist playback queue and position atomically to `data_dir/playback_session.json`,
/// capping `queue_track_ids` to 2000 entries while keeping the active track in bounds.
pub fn save_playback_session_in(data_dir: &Path, session: &SavedPlaybackSession) -> AppResult<()> {
    let normalized = normalize_session(session);
    let payload = serde_json::to_vec(&normalized)?;
    let dest_path = data_dir.join(SESSION_FILE_NAME);
    write_bytes_atomic(&dest_path, &payload)
}

/// Persist playback queue and position into the default application data directory.
pub fn save_playback_session(session: &SavedPlaybackSession) -> AppResult<()> {
    save_playback_session_in(&Database::default_data_dir(), session)
}

/// Load a previously saved playback session from `data_dir/playback_session.json`.
/// Returns `None` if the file does not exist or cannot be parsed cleanly.
pub fn load_playback_session_from(data_dir: &Path) -> Option<SavedPlaybackSession> {
    let path = data_dir.join(SESSION_FILE_NAME);
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SESSION_FILE_BYTES {
        return None;
    }

    let raw = fs::read(&path).ok()?;
    let slice = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
    let parsed: SavedPlaybackSession = serde_json::from_slice(slice).ok()?;
    Some(normalize_session(&parsed))
}

/// Load a previously saved playback session from the default application data directory.
pub fn load_playback_session() -> Option<SavedPlaybackSession> {
    load_playback_session_from(&Database::default_data_dir())
}

/// Export local tracks to an Extended M3U8 UTF-8 playlist file atomically and return
/// the number of track entries written.
pub fn export_tracks_to_m3u8(
    playlist_name: &str,
    tracks: &[LocalTrack],
    dest_path: &Path,
) -> AppResult<u32> {
    if dest_path.as_os_str().is_empty() {
        return Err(AppError::InvalidInput(
            "M3U8 export path cannot be empty".to_string(),
        ));
    }

    let mut out = String::with_capacity(tracks.len().saturating_mul(128).saturating_add(64));
    out.push_str("#EXTM3U\n");

    let clean_name = sanitize_single_line(playlist_name);
    if !clean_name.is_empty() {
        let _ = writeln!(out, "#PLAYLIST:{clean_name}");
    }

    let mut written: u32 = 0;
    for track in tracks {
        let clean_path = sanitize_single_line(&track.file_path);
        if clean_path.is_empty() {
            continue;
        }

        let dur_secs: i64 = if track.duration_secs.is_finite() && track.duration_secs >= 0.0 {
            track.duration_secs.round() as i64
        } else {
            -1
        };

        let artist = sanitize_single_line(&track.artist);
        let title = sanitize_single_line(&track.title);
        let display = match (artist.is_empty(), title.is_empty()) {
            (false, false) => format!("{artist} - {title}"),
            (true, false) => title,
            (false, true) => artist,
            (true, true) => Path::new(&clean_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(sanitize_single_line)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown Track".to_string()),
        };

        let _ = writeln!(out, "#EXTINF:{dur_secs},{display}");
        out.push_str(&clean_path);
        out.push('\n');

        written = written.saturating_add(1);
    }

    write_bytes_atomic(dest_path, out.as_bytes())?;
    Ok(written)
}

/// Parse an `.m3u` / `.m3u8` playlist file into `(playlist_name, resolved_paths)`.
///
/// Decodes UTF-8 (with BOM stripping), UTF-16 BOM, or GB18030 fallback via `encoding_rs`,
/// extracts `#PLAYLIST:` (falling back to the file stem), ignores empty lines and `#` comments,
/// and resolves relative paths against `m3u_path.parent()`.
pub fn parse_m3u_file(m3u_path: &Path) -> AppResult<(String, Vec<PathBuf>)> {
    let meta = fs::metadata(m3u_path).map_err(|e| {
        AppError::Io(format!(
            "Failed to read M3U file '{}': {}",
            m3u_path.display(),
            e
        ))
    })?;
    if !meta.is_file() {
        return Err(AppError::InvalidInput(format!(
            "M3U path is not a file: '{}'",
            m3u_path.display()
        )));
    }
    if meta.len() > MAX_M3U_FILE_BYTES {
        return Err(AppError::InvalidInput(format!(
            "M3U file '{}' exceeds maximum supported size ({} bytes)",
            m3u_path.display(),
            MAX_M3U_FILE_BYTES
        )));
    }

    let raw_bytes = fs::read(m3u_path).map_err(|e| {
        AppError::Io(format!(
            "Failed to read M3U file '{}': {}",
            m3u_path.display(),
            e
        ))
    })?;
    let decoded = decode_m3u_bytes(&raw_bytes);
    let content = decoded.trim_start_matches('\u{FEFF}');

    let base_dir = m3u_path.parent().filter(|p| !p.as_os_str().is_empty());
    let mut playlist_name: Option<String> = None;
    let mut entries: Vec<PathBuf> = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(line, "#PLAYLIST:") {
            let candidate = rest.trim();
            if !candidate.is_empty() && playlist_name.is_none() {
                playlist_name = Some(candidate.to_string());
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        entries.push(parse_entry_path(line, base_dir));
    }

    let resolved_name = playlist_name.unwrap_or_else(|| {
        m3u_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Imported Playlist")
            .to_string()
    });

    Ok((resolved_name, entries))
}

fn normalize_session(session: &SavedPlaybackSession) -> SavedPlaybackSession {
    let total = session.queue_track_ids.len();
    let (queue_track_ids, queue_index) = if total == 0 {
        (Vec::new(), 0)
    } else if total <= MAX_SAVED_QUEUE_TRACKS {
        let clamped_idx = session.queue_index.min(total - 1);
        (session.queue_track_ids.clone(), clamped_idx)
    } else if session.queue_index < MAX_SAVED_QUEUE_TRACKS {
        (
            session.queue_track_ids[..MAX_SAVED_QUEUE_TRACKS].to_vec(),
            session.queue_index,
        )
    } else if session.queue_index < total {
        let end = (session.queue_index + 1).min(total);
        let start = end.saturating_sub(MAX_SAVED_QUEUE_TRACKS);
        (
            session.queue_track_ids[start..end].to_vec(),
            session.queue_index - start,
        )
    } else {
        (
            session.queue_track_ids[..MAX_SAVED_QUEUE_TRACKS].to_vec(),
            MAX_SAVED_QUEUE_TRACKS - 1,
        )
    };

    let position_secs = if session.position_secs.is_finite() && session.position_secs >= 0.0 {
        session.position_secs
    } else {
        0.0
    };

    SavedPlaybackSession {
        queue_track_ids,
        queue_index,
        position_secs,
        loop_mode: session.loop_mode.clone(),
        saved_at: session.saved_at,
    }
}

fn write_bytes_atomic(dest_path: &Path, bytes: &[u8]) -> AppResult<()> {
    if dest_path.as_os_str().is_empty() {
        return Err(AppError::InvalidInput(
            "Destination path cannot be empty".to_string(),
        ));
    }

    let parent = dest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    fs::create_dir_all(parent).map_err(|e| {
        AppError::Io(format!(
            "Failed to create parent directory '{}': {}",
            parent.display(),
            e
        ))
    })?;

    let file_name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("file");
    let tmp_path = parent.join(format!(".{}.{}.tmp", file_name, Uuid::new_v4().simple()));

    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AppError::Io(format!(
            "Failed to write temporary file '{}': {}",
            tmp_path.display(),
            err
        )));
    }

    if let Err(first_err) = fs::rename(&tmp_path, dest_path) {
        if dest_path.exists() {
            let _ = fs::remove_file(dest_path);
            if let Err(second_err) = fs::rename(&tmp_path, dest_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(AppError::Io(format!(
                    "Failed to replace '{}': {}",
                    dest_path.display(),
                    second_err
                )));
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(format!(
                "Failed to move temporary file to '{}': {}",
                dest_path.display(),
                first_err
            )));
        }
    }

    Ok(())
}

fn sanitize_single_line(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ").trim().to_string()
}

fn decode_m3u_bytes(bytes: &[u8]) -> String {
    if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(stripped).into_owned();
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (decoded, _, _) = UTF_16LE.decode(stripped);
        return decoded.into_owned();
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (decoded, _, _) = UTF_16BE.decode(stripped);
        return decoded.into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }

    let (decoded, _, _) = GB18030.decode(bytes);
    decoded.into_owned()
}

fn strip_prefix_ignore_ascii_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let prefix_bytes = prefix.as_bytes();
    let input_bytes = input.as_bytes();
    if input_bytes.len() >= prefix_bytes.len()
        && input_bytes[..prefix_bytes.len()].eq_ignore_ascii_case(prefix_bytes)
    {
        Some(&input[prefix_bytes.len()..])
    } else {
        None
    }
}

fn parse_entry_path(raw_entry: &str, base_dir: Option<&Path>) -> PathBuf {
    let entry_bytes = raw_entry.as_bytes();
    if entry_bytes.len() >= 7 && entry_bytes[..7].eq_ignore_ascii_case(b"file://") {
        if let Ok(url) = Url::parse(raw_entry) {
            if let Ok(file_path) = url.to_file_path() {
                return normalize_path_lexical(&file_path);
            }
        }
    }

    let candidate = Path::new(raw_entry);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else if let Some(dir) = base_dir {
        dir.join(candidate)
    } else {
        candidate.to_path_buf()
    };

    normalize_path_lexical(&joined)
}

fn normalize_path_lexical(path: &Path) -> PathBuf {
    let mut components: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(_) => {
                components.clear();
                components.push(comp);
            }
            Component::RootDir => {
                components.retain(|c| matches!(c, Component::Prefix(_)));
                components.push(comp);
            }
            Component::CurDir => {}
            Component::ParentDir => match components.last() {
                Some(Component::Normal(_)) => {
                    components.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                None | Some(Component::ParentDir) => {
                    components.push(comp);
                }
                Some(Component::CurDir) => {
                    components.pop();
                    components.push(comp);
                }
            },
            Component::Normal(_) => {
                components.push(comp);
            }
        }
    }

    if components.is_empty() && !path.as_os_str().is_empty() {
        return PathBuf::from(".");
    }

    let mut out = PathBuf::new();
    for comp in components {
        out.push(comp.as_os_str());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_track(id: &str, artist: &str, title: &str, file_path: &str, dur: f64) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: "alb-1".to_string(),
            disc_no: 1,
            track_no: 1,
            title: title.to_string(),
            artist: artist.to_string(),
            file_path: file_path.to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: dur,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 2800,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        }
    }

    #[test]
    fn test_playback_session_roundtrip_and_capping() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(load_playback_session_from(dir.path()).is_none());

        let session = SavedPlaybackSession {
            queue_track_ids: vec!["t1".to_string(), "t2".to_string(), "t3".to_string()],
            queue_index: 1,
            position_secs: 42.75,
            loop_mode: "list".to_string(),
            saved_at: 1_735_000_000,
        };
        save_playback_session_in(dir.path(), &session).expect("save session");

        let raw_json = fs::read_to_string(dir.path().join(SESSION_FILE_NAME)).expect("read json");
        assert!(raw_json.contains("\"queueTrackIds\""));
        assert!(raw_json.contains("\"queueIndex\":1"));

        let loaded = load_playback_session_from(dir.path()).expect("load session");
        assert_eq!(loaded.queue_track_ids, session.queue_track_ids);
        assert_eq!(loaded.queue_index, 1);
        assert!((loaded.position_secs - 42.75).abs() < 1e-9);
        assert_eq!(loaded.loop_mode, "list");
        assert_eq!(loaded.saved_at, 1_735_000_000);

        // Overwrite with > 2000 items where queue_index is past 2000; active track must be preserved.
        let large_ids: Vec<String> = (0..2500).map(|i| format!("track-{i}")).collect();
        let large_session = SavedPlaybackSession {
            queue_track_ids: large_ids,
            queue_index: 2345,
            position_secs: f64::NAN,
            loop_mode: "shuffle".to_string(),
            saved_at: 1_735_000_100,
        };
        save_playback_session_in(dir.path(), &large_session).expect("save large session");

        let loaded_large = load_playback_session_from(dir.path()).expect("load large session");
        assert_eq!(loaded_large.queue_track_ids.len(), MAX_SAVED_QUEUE_TRACKS);
        assert_eq!(
            loaded_large.queue_track_ids[loaded_large.queue_index],
            "track-2345"
        );
        assert_eq!(loaded_large.position_secs, 0.0);

        // Verify no stray .tmp files were left behind.
        let tmp_leftovers: Vec<_> = fs::read_dir(dir.path())
            .expect("read_dir")
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("tmp"))
            .collect();
        assert!(tmp_leftovers.is_empty());

        // Corrupt JSON gracefully returns None.
        fs::write(dir.path().join(SESSION_FILE_NAME), b"{not valid json").expect("write corrupt");
        assert!(load_playback_session_from(dir.path()).is_none());
    }

    #[test]
    fn test_export_and_parse_m3u8_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let track1_path = dir.path().join("Miles Davis - So What.flac");
        let track2_path = dir.path().join("坂本龍一 - Aqua.dsf");
        let tracks = vec![
            make_test_track(
                "1",
                "Miles Davis",
                "So What",
                &track1_path.to_string_lossy(),
                562.4,
            ),
            make_test_track(
                "2",
                "坂本龍一",
                "Aqua",
                &track2_path.to_string_lossy(),
                268.6,
            ),
            make_test_track("3", "Empty", "Skipped", "   ", 10.0),
        ];

        let dest = dir.path().join("exported.m3u8");
        let count = export_tracks_to_m3u8("深夜爵士", &tracks, &dest).expect("export m3u8");
        assert_eq!(count, 2);

        let text = fs::read_to_string(&dest).expect("read m3u8");
        assert!(text.starts_with("#EXTM3U\n"));
        assert!(text.contains("#PLAYLIST:深夜爵士\n"));
        assert!(text.contains("#EXTINF:562,Miles Davis - So What\n"));
        assert!(text.contains("#EXTINF:269,坂本龍一 - Aqua\n"));

        let (name, paths) = parse_m3u_file(&dest).expect("parse exported m3u8");
        assert_eq!(name, "深夜爵士");
        assert_eq!(paths, vec![track1_path, track2_path]);
    }

    #[test]
    fn test_parse_m3u_utf8_bom_relative_paths_and_default_stem_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let playlists_dir = dir.path().join("Playlists");
        fs::create_dir_all(&playlists_dir).expect("create playlists dir");
        let m3u_path = playlists_dir.join("Late Night Mix.m3u8");

        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(
            b"#EXTM3U\r\n\r\n# comment line\r\n#EXTINF:180,Artist - Song\r\n../Albums/01.flac\r\n./local/02.wav\r\n",
        );
        fs::write(&m3u_path, &bytes).expect("write bom m3u");

        let (name, paths) = parse_m3u_file(&m3u_path).expect("parse bom m3u");
        assert_eq!(name, "Late Night Mix");
        assert_eq!(
            paths,
            vec![
                dir.path().join("Albums").join("01.flac"),
                playlists_dir.join("local").join("02.wav"),
            ]
        );
    }

    #[test]
    fn test_parse_m3u_gb18030_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let m3u_path = dir.path().join("legacy.m3u");

        let content = "#EXTM3U\r\n#PLAYLIST:华语无损\r\n#EXTINF:240,陈奕迅 - 富士山下\r\n华语专辑/01 富士山下.flac\r\n";
        let (encoded, _, had_errors) = GB18030.encode(content);
        assert!(!had_errors);
        fs::write(&m3u_path, encoded.as_ref()).expect("write gb18030 m3u");

        let (name, paths) = parse_m3u_file(&m3u_path).expect("parse gb18030 m3u");
        assert_eq!(name, "华语无损");
        assert_eq!(
            paths,
            vec![dir.path().join("华语专辑").join("01 富士山下.flac")]
        );
    }
}
