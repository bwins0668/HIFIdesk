use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::error::AppResult;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AlbumPlayStat {
    pub album_id: String,
    pub play_count: u32,
    pub last_played_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrackPlayStat {
    pub track_id: String,
    pub album_id: String,
    pub play_count: u32,
    pub last_played_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LibraryPlayHistorySnapshot {
    pub album_stats: Vec<AlbumPlayStat>,
    pub track_stats: Vec<TrackPlayStat>,
}

/// Ensure the `local_album_play_stats` and `local_track_play_stats` tables and their indexes exist.
pub fn ensure_play_stats_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS local_album_play_stats (
            album_id TEXT PRIMARY KEY,
            play_count INTEGER NOT NULL DEFAULT 0,
            last_played_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_local_album_play_stats_last_played
            ON local_album_play_stats(last_played_at DESC);

        CREATE TABLE IF NOT EXISTS local_track_play_stats (
            track_id TEXT PRIMARY KEY,
            album_id TEXT NOT NULL,
            play_count INTEGER NOT NULL DEFAULT 0,
            last_played_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_local_track_play_stats_last_played
            ON local_track_play_stats(last_played_at DESC);
        CREATE INDEX IF NOT EXISTS idx_local_track_play_stats_count
            ON local_track_play_stats(play_count DESC, last_played_at DESC);
        "#,
    )?;
    Ok(())
}

/// Atomically record a playback event for a local album.
///
/// Blank IDs and portable-player (`dap::`) synthetic IDs are ignored as no-ops
/// so local album play history stays strictly scoped to the local library.
pub fn record_album_play(conn: &Connection, album_id: &str, played_at: i64) -> AppResult<()> {
    let normalized = album_id.trim();
    if normalized.is_empty() || normalized.starts_with("dap::") {
        return Ok(());
    }

    conn.execute(
        r#"
        INSERT INTO local_album_play_stats (album_id, play_count, last_played_at)
        VALUES (?1, 1, ?2)
        ON CONFLICT(album_id) DO UPDATE SET
            play_count = play_count + 1,
            last_played_at = MAX(last_played_at, excluded.last_played_at)
        "#,
        params![normalized, played_at],
    )?;
    Ok(())
}

/// List all recorded local album play statistics ordered by most recently played,
/// then highest play count (filtering blank and `dap::` synthetic IDs).
pub fn list_album_play_stats(conn: &Connection) -> AppResult<Vec<AlbumPlayStat>> {
    let mut stmt = conn.prepare(
        "SELECT album_id, play_count, last_played_at
         FROM local_album_play_stats
         WHERE TRIM(album_id) != '' AND album_id NOT LIKE 'dap::%'
         ORDER BY last_played_at DESC, play_count DESC, album_id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let raw_play_count: i64 = row.get(1)?;
        Ok(AlbumPlayStat {
            album_id: row.get(0)?,
            play_count: raw_play_count.clamp(0, i64::from(u32::MAX)) as u32,
            last_played_at: row.get(2)?,
        })
    })?;

    let mut stats = Vec::new();
    for row in rows {
        stats.push(row?);
    }
    Ok(stats)
}

/// Delete the play-statistics row for a local album (e.g. when the album is removed).
pub fn delete_album_play_stat(conn: &Connection, album_id: &str) -> AppResult<()> {
    let normalized = album_id.trim();
    if normalized.is_empty() {
        return Ok(());
    }

    conn.execute(
        "DELETE FROM local_album_play_stats WHERE album_id = ?1",
        params![normalized],
    )?;
    Ok(())
}

/// Atomically record a playback event for a local track.
///
/// Blank IDs and portable-player (`dap::`) synthetic IDs are ignored as no-ops
/// so local track play history stays strictly scoped to the local library.
pub fn record_track_play(
    conn: &Connection,
    track_id: &str,
    album_id: &str,
    played_at: i64,
) -> AppResult<()> {
    let norm_track = track_id.trim();
    let norm_album = album_id.trim();
    if norm_track.is_empty()
        || norm_track.starts_with("dap::")
        || norm_album.starts_with("dap::")
    {
        return Ok(());
    }

    conn.execute(
        r#"
        INSERT INTO local_track_play_stats (track_id, album_id, play_count, last_played_at)
        VALUES (?1, ?2, 1, ?3)
        ON CONFLICT(track_id) DO UPDATE SET
            album_id = CASE
                WHEN excluded.album_id != '' THEN excluded.album_id
                ELSE local_track_play_stats.album_id
            END,
            play_count = play_count + 1,
            last_played_at = MAX(last_played_at, excluded.last_played_at)
        "#,
        params![norm_track, norm_album, played_at],
    )?;
    Ok(())
}

/// List all recorded local track play statistics ordered by most recently played,
/// then highest play count (filtering blank and `dap::` synthetic IDs).
pub fn list_track_play_stats(conn: &Connection) -> AppResult<Vec<TrackPlayStat>> {
    let mut stmt = conn.prepare(
        "SELECT track_id, album_id, play_count, last_played_at
         FROM local_track_play_stats
         WHERE TRIM(track_id) != ''
           AND track_id NOT LIKE 'dap::%'
           AND album_id NOT LIKE 'dap::%'
         ORDER BY last_played_at DESC, play_count DESC, track_id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let raw_play_count: i64 = row.get(2)?;
        Ok(TrackPlayStat {
            track_id: row.get(0)?,
            album_id: row.get(1)?,
            play_count: raw_play_count.clamp(0, i64::from(u32::MAX)) as u32,
            last_played_at: row.get(3)?,
        })
    })?;

    let mut stats = Vec::new();
    for row in rows {
        stats.push(row?);
    }
    Ok(stats)
}

/// Delete the play-statistics row for a single local track.
pub fn delete_track_play_stat(conn: &Connection, track_id: &str) -> AppResult<()> {
    let normalized = track_id.trim();
    if normalized.is_empty() {
        return Ok(());
    }

    conn.execute(
        "DELETE FROM local_track_play_stats WHERE track_id = ?1",
        params![normalized],
    )?;
    Ok(())
}

/// Delete all track play-statistics rows belonging to a removed local album.
pub fn delete_track_play_stats_by_album(conn: &Connection, album_id: &str) -> AppResult<()> {
    let normalized = album_id.trim();
    if normalized.is_empty() {
        return Ok(());
    }

    conn.execute(
        "DELETE FROM local_track_play_stats WHERE album_id = ?1",
        params![normalized],
    )?;
    Ok(())
}

/// Load a combined snapshot of local album and track play statistics
/// (filtering blank and `dap::` synthetic IDs cleanly).
pub fn get_play_history_snapshot(conn: &Connection) -> AppResult<LibraryPlayHistorySnapshot> {
    let album_stats = list_album_play_stats(conn)?;
    let track_stats = list_track_play_stats(conn)?;
    Ok(LibraryPlayHistorySnapshot {
        album_stats,
        track_stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_test_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory sqlite");
        ensure_play_stats_schema(&conn).expect("init play stats schema");
        conn
    }

    #[test]
    fn ensure_schema_is_idempotent_and_creates_table_and_index() {
        let conn = open_test_conn();
        ensure_play_stats_schema(&conn).expect("second schema init must succeed");

        let table_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'local_album_play_stats'",
                [],
                |row| row.get(0),
            )
            .expect("query table metadata");
        assert_eq!(table_exists, 1);

        let index_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_local_album_play_stats_last_played'",
                [],
                |row| row.get(0),
            )
            .expect("query index metadata");
        assert_eq!(index_exists, 1);

        let stats = list_album_play_stats(&conn).expect("list empty stats");
        assert!(stats.is_empty());
    }

    #[test]
    fn record_play_upserts_increments_and_preserves_max_timestamp() {
        let conn = open_test_conn();

        record_album_play(&conn, "album-a", 1_700_000_100).expect("first play");
        record_album_play(&conn, "  album-a  ", 1_700_000_200).expect("second play");
        record_album_play(&conn, "album-a", 1_700_000_050).expect("out-of-order third play");

        let stats = list_album_play_stats(&conn).expect("list stats");
        assert_eq!(
            stats,
            vec![AlbumPlayStat {
                album_id: "album-a".to_string(),
                play_count: 3,
                last_played_at: 1_700_000_200,
            }]
        );
    }

    #[test]
    fn record_play_ignores_empty_and_dap_ids() {
        let conn = open_test_conn();

        record_album_play(&conn, "", 100).expect("empty id");
        record_album_play(&conn, "   \t\n ", 101).expect("blank id");
        record_album_play(&conn, "dap::device1::album1", 102).expect("dap id");
        record_album_play(&conn, "  dap::device2::album2  ", 103).expect("padded dap id");

        let stats = list_album_play_stats(&conn).expect("list stats");
        assert!(stats.is_empty());
    }

    #[test]
    fn list_orders_by_last_played_desc_then_play_count_desc() {
        let conn = open_test_conn();

        record_album_play(&conn, "alb-old-popular", 80).expect("old 1");
        record_album_play(&conn, "alb-old-popular", 90).expect("old 2");
        record_album_play(&conn, "alb-old-popular", 100).expect("old 3");

        record_album_play(&conn, "alb-tie-low", 200).expect("tie low");

        record_album_play(&conn, "alb-tie-high", 150).expect("tie high 1");
        record_album_play(&conn, "alb-tie-high", 200).expect("tie high 2");

        record_album_play(&conn, "alb-newest", 300).expect("newest");

        let stats = list_album_play_stats(&conn).expect("list stats");
        assert_eq!(
            stats,
            vec![
                AlbumPlayStat {
                    album_id: "alb-newest".to_string(),
                    play_count: 1,
                    last_played_at: 300,
                },
                AlbumPlayStat {
                    album_id: "alb-tie-high".to_string(),
                    play_count: 2,
                    last_played_at: 200,
                },
                AlbumPlayStat {
                    album_id: "alb-tie-low".to_string(),
                    play_count: 1,
                    last_played_at: 200,
                },
                AlbumPlayStat {
                    album_id: "alb-old-popular".to_string(),
                    play_count: 3,
                    last_played_at: 100,
                },
            ]
        );
    }

    #[test]
    fn delete_album_play_stat_removes_row_and_ignores_missing_or_blank() {
        let conn = open_test_conn();

        record_album_play(&conn, "alb-1", 100).expect("record alb-1");
        record_album_play(&conn, "alb-2", 200).expect("record alb-2");

        delete_album_play_stat(&conn, "  alb-1  ").expect("delete alb-1");
        delete_album_play_stat(&conn, "missing-album").expect("delete missing");
        delete_album_play_stat(&conn, "   ").expect("delete blank");

        let stats = list_album_play_stats(&conn).expect("list stats");
        assert_eq!(
            stats,
            vec![AlbumPlayStat {
                album_id: "alb-2".to_string(),
                play_count: 1,
                last_played_at: 200,
            }]
        );
    }

    #[test]
    fn album_play_stat_serializes_with_camel_case_fields() {
        let stat = AlbumPlayStat {
            album_id: "alb-42".to_string(),
            play_count: 7,
            last_played_at: 1_700_000_999,
        };
        let json = serde_json::to_value(&stat).expect("serialize stat");
        assert_eq!(
            json,
            serde_json::json!({
                "albumId": "alb-42",
                "playCount": 7,
                "lastPlayedAt": 1_700_000_999_i64
            })
        );

        let decoded: AlbumPlayStat = serde_json::from_value(json).expect("deserialize stat");
        assert_eq!(decoded, stat);
    }

    #[test]
    fn ensure_schema_creates_track_play_stats_table_and_indexes() {
        let conn = open_test_conn();
        ensure_play_stats_schema(&conn).expect("idempotent track schema init");

        let table_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'local_track_play_stats'",
                [],
                |row| row.get(0),
            )
            .expect("query track table");
        assert_eq!(table_exists, 1);

        for idx in [
            "idx_local_track_play_stats_last_played",
            "idx_local_track_play_stats_count",
        ] {
            let exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'index' AND name = ?1",
                    params![idx],
                    |row| row.get(0),
                )
                .expect("query track index");
            assert_eq!(exists, 1, "missing index {idx}");
        }
    }

    #[test]
    fn record_track_play_increments_preserves_max_timestamp_and_excludes_dap_ids() {
        let conn = open_test_conn();

        record_track_play(&conn, "trk-1", "alb-1", 1_700_000_100).expect("first play");
        record_track_play(&conn, "  trk-1 ", "alb-1", 1_700_000_250).expect("second play");
        record_track_play(&conn, "trk-1", "", 1_700_000_080).expect("out-of-order third play");

        // Ignored blank & dap:: IDs
        record_track_play(&conn, "", "alb-1", 1_700_000_300).expect("empty track");
        record_track_play(&conn, "   ", "alb-1", 1_700_000_301).expect("blank track");
        record_track_play(&conn, "dap::dev1::trk1", "alb-1", 1_700_000_302).expect("dap track");
        record_track_play(&conn, "trk-dap-alb", "dap::dev1::alb1", 1_700_000_303)
            .expect("dap album");

        let stats = list_track_play_stats(&conn).expect("list track stats");
        assert_eq!(
            stats,
            vec![TrackPlayStat {
                track_id: "trk-1".to_string(),
                album_id: "alb-1".to_string(),
                play_count: 3,
                last_played_at: 1_700_000_250,
            }]
        );

        delete_track_play_stat(&conn, "  trk-1 ").expect("delete trk-1");
        delete_track_play_stat(&conn, "   ").expect("delete blank");
        assert!(list_track_play_stats(&conn).expect("empty after delete").is_empty());
    }

    #[test]
    fn play_history_snapshot_orders_combined_stats_and_filters_dirty_rows() {
        let conn = open_test_conn();

        record_album_play(&conn, "alb-old", 100).expect("alb-old 1");
        record_album_play(&conn, "alb-old", 100).expect("alb-old 2");
        record_album_play(&conn, "alb-new", 300).expect("alb-new");

        record_track_play(&conn, "trk-old-top", "alb-old", 120).expect("trk-old 1");
        record_track_play(&conn, "trk-old-top", "alb-old", 130).expect("trk-old 2");
        record_track_play(&conn, "trk-tie-a", "alb-new", 250).expect("trk-tie-a");
        record_track_play(&conn, "trk-tie-b", "alb-new", 200).expect("trk-tie-b 1");
        record_track_play(&conn, "trk-tie-b", "alb-new", 250).expect("trk-tie-b 2");
        record_track_play(&conn, "trk-newest", "alb-new", 400).expect("trk-newest");

        // Inject raw dirty rows directly to verify read-side filtering too
        conn.execute(
            "INSERT INTO local_album_play_stats (album_id, play_count, last_played_at)
             VALUES ('', 9, 999), ('dap::dirty::alb', 8, 998)",
            [],
        )
        .expect("insert dirty album rows");
        conn.execute(
            "INSERT INTO local_track_play_stats (track_id, album_id, play_count, last_played_at)
             VALUES ('', 'alb-new', 9, 999), ('dap::dirty::trk', 'alb-new', 8, 998), ('trk-x', 'dap::dirty::alb', 7, 997)",
            [],
        )
        .expect("insert dirty track rows");

        let snap = get_play_history_snapshot(&conn).expect("get snapshot");
        assert_eq!(
            snap.album_stats
                .iter()
                .map(|a| (a.album_id.as_str(), a.play_count, a.last_played_at))
                .collect::<Vec<_>>(),
            vec![("alb-new", 1, 300), ("alb-old", 2, 100)]
        );
        assert_eq!(
            snap.track_stats
                .iter()
                .map(|t| (t.track_id.as_str(), t.play_count, t.last_played_at))
                .collect::<Vec<_>>(),
            vec![
                ("trk-newest", 1, 400),
                ("trk-tie-b", 2, 250),
                ("trk-tie-a", 1, 250),
                ("trk-old-top", 2, 130),
            ]
        );

        let json = serde_json::to_value(&snap).expect("serialize snapshot");
        assert_eq!(json["trackStats"][0]["trackId"], "trk-newest");
        assert_eq!(json["trackStats"][0]["albumId"], "alb-new");
        assert_eq!(json["albumStats"][0]["albumId"], "alb-new");
    }
}
