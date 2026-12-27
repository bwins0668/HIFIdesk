//! Local Album & Track Play History and Recency Statistics (`album_play_stats`,
//! `track_play_stats_legacy`, and `track_play_history` SQLite tables).
//!
//! Note: Active Schema v3 per-track playback statistics & capped `2,000`-row history live in
//! [`crate::db::Database`] (`track_play_stats` / `play_history_log`). This module preserves the
//! shared `album_play_stats` schema and isolated legacy session helpers cleanly with zero drift.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::AppResult;
pub use crate::models::AlbumPlayStat;

/// Per-track aggregated local playback statistics (`track_play_stats_legacy`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackPlayStat {
    pub track_id: String,
    pub album_id: String,
    pub play_count: u32,
    pub completed_count: u32,
    pub total_listen_secs: f64,
    pub last_started_at: i64,
    pub last_completed_at: i64,
    pub last_played_at: i64,
}

/// Individual local playback session record (`track_play_history`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackPlayHistoryEntry {
    pub id: i64,
    pub track_id: String,
    pub album_id: String,
    pub started_at: i64,
    pub completed_at: Option<i64>,
    pub listened_secs: f64,
    pub completed: bool,
}

/// High-level aggregated summary across local track and album play history.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayStatsSummary {
    pub total_track_plays: u64,
    pub total_completed_plays: u64,
    pub unique_tracks_played: u64,
    pub unique_albums_played: u64,
    pub total_listen_secs: f64,
}

#[inline]
fn is_recordable_local_id(raw: &str) -> Option<&str> {
    let normalized = raw.trim();
    if normalized.is_empty() || normalized.starts_with("dap::") {
        None
    } else {
        Some(normalized)
    }
}

#[inline]
fn sanitize_secs(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

#[inline]
fn clamp_u32(value: i64) -> u32 {
    value.clamp(0, i64::from(u32::MAX)) as u32
}

#[inline]
fn clamp_u64(value: i64) -> u64 {
    if value <= 0 {
        0
    } else {
        value as u64
    }
}

fn map_track_play_stat_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TrackPlayStat> {
    Ok(TrackPlayStat {
        track_id: row.get(0)?,
        album_id: row.get(1)?,
        play_count: clamp_u32(row.get(2)?),
        completed_count: clamp_u32(row.get(3)?),
        total_listen_secs: sanitize_secs(row.get(4)?),
        last_started_at: row.get(5)?,
        last_completed_at: row.get(6)?,
        last_played_at: row.get(7)?,
    })
}

/// Ensure the `album_play_stats`, `track_play_stats_legacy`, and `track_play_history` tables
/// and their recency/aggregation indexes exist.
pub fn ensure_play_stats_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS album_play_stats (
            album_id TEXT PRIMARY KEY,
            play_count INTEGER NOT NULL DEFAULT 0,
            last_played_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_album_play_stats_last_played
            ON album_play_stats(last_played_at DESC);
        "#,
    )?;
    ensure_track_play_history_schema(conn)?;
    Ok(())
}

/// Ensure the track-level `track_play_stats_legacy` and `track_play_history` tables and indexes exist.
pub fn ensure_track_play_history_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS track_play_stats_legacy (
            track_id TEXT PRIMARY KEY,
            album_id TEXT NOT NULL DEFAULT '',
            play_count INTEGER NOT NULL DEFAULT 0,
            completed_count INTEGER NOT NULL DEFAULT 0,
            total_listen_secs REAL NOT NULL DEFAULT 0.0,
            last_started_at INTEGER NOT NULL DEFAULT 0,
            last_completed_at INTEGER NOT NULL DEFAULT 0,
            last_played_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_track_play_stats_legacy_last_played
            ON track_play_stats_legacy(last_played_at DESC);
        CREATE INDEX IF NOT EXISTS idx_track_play_stats_legacy_play_count
            ON track_play_stats_legacy(play_count DESC, last_played_at DESC);
        CREATE INDEX IF NOT EXISTS idx_track_play_stats_legacy_album_id
            ON track_play_stats_legacy(album_id);

        CREATE TABLE IF NOT EXISTS track_play_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            track_id TEXT NOT NULL,
            album_id TEXT NOT NULL DEFAULT '',
            started_at INTEGER NOT NULL,
            completed_at INTEGER,
            listened_secs REAL NOT NULL DEFAULT 0.0,
            completed INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_track_play_history_started
            ON track_play_history(started_at DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_track_play_history_track
            ON track_play_history(track_id, started_at DESC);
        "#,
    )?;
    Ok(())
}

/// Atomically record a playback event for a local album.
pub fn record_album_play(conn: &Connection, album_id: &str, played_at: i64) -> AppResult<()> {
    let Some(normalized) = is_recordable_local_id(album_id) else {
        return Ok(());
    };

    conn.execute(
        r#"
        INSERT INTO album_play_stats (album_id, play_count, last_played_at)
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
/// then highest play count.
pub fn list_album_play_stats(conn: &Connection) -> AppResult<Vec<AlbumPlayStat>> {
    let mut stmt = conn.prepare(
        "SELECT album_id, play_count, last_played_at
         FROM album_play_stats
         ORDER BY last_played_at DESC, play_count DESC, album_id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let raw_play_count: i64 = row.get(1)?;
        Ok(AlbumPlayStat {
            album_id: row.get(0)?,
            play_count: clamp_u32(raw_play_count),
            last_played_at: row.get(2)?,
        })
    })?;

    let mut stats = Vec::new();
    for row in rows {
        stats.push(row?);
    }
    Ok(stats)
}

/// Delete the play-statistics row for a local album.
pub fn delete_album_play_stat(conn: &Connection, album_id: &str) -> AppResult<()> {
    let normalized = album_id.trim();
    if normalized.is_empty() {
        return Ok(());
    }

    conn.execute(
        "DELETE FROM album_play_stats WHERE album_id = ?1",
        params![normalized],
    )?;
    Ok(())
}

/// Record the start of a local track playback session.
///
/// Inserts a new row into `track_play_history`, increments `track_play_stats_legacy.play_count`,
/// updates `last_started_at` and `last_played_at`, and returns the inserted history row id.
/// Skips empty or `dap::` cloud/transient IDs and returns `Ok(None)`.
pub fn record_track_play_start(
    conn: &Connection,
    track_id: &str,
    album_id: &str,
    started_at: i64,
) -> AppResult<Option<i64>> {
    let Some(norm_track_id) = is_recordable_local_id(track_id) else {
        return Ok(None);
    };
    let norm_album_id = is_recordable_local_id(album_id).unwrap_or("");

    conn.execute(
        r#"
        INSERT INTO track_play_stats_legacy (
            track_id, album_id, play_count, completed_count,
            total_listen_secs, last_started_at, last_completed_at, last_played_at
        )
        VALUES (?1, ?2, 1, 0, 0.0, ?3, 0, ?3)
        ON CONFLICT(track_id) DO UPDATE SET
            album_id = CASE
                WHEN excluded.album_id != '' THEN excluded.album_id
                ELSE track_play_stats_legacy.album_id
            END,
            play_count = play_count + 1,
            last_started_at = MAX(last_started_at, excluded.last_started_at),
            last_played_at = MAX(last_played_at, excluded.last_played_at)
        "#,
        params![norm_track_id, norm_album_id, started_at],
    )?;

    conn.execute(
        r#"
        INSERT INTO track_play_history (track_id, album_id, started_at, completed_at, listened_secs, completed)
        VALUES (?1, ?2, ?3, NULL, 0.0, 0)
        "#,
        params![norm_track_id, norm_album_id, started_at],
    )?;

    Ok(Some(conn.last_insert_rowid()))
}

/// Update cumulative listened seconds for an active `track_play_history` session row.
///
/// Uses a high-water delta (`MAX(prev, listened_secs) - prev`) so repeated checkpoint calls
/// never double-count elapsed time inside `track_play_stats_legacy.total_listen_secs`.
pub fn record_track_play_progress(
    conn: &Connection,
    history_id: i64,
    listened_secs: f64,
) -> AppResult<()> {
    let clamped_secs = sanitize_secs(listened_secs);
    if clamped_secs <= 0.0 {
        return Ok(());
    }

    let existing: Option<(String, f64)> = conn
        .query_row(
            "SELECT track_id, listened_secs FROM track_play_history WHERE id = ?1",
            params![history_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let Some((track_id, prev_secs)) = existing else {
        return Ok(());
    };

    let prev_clamped = sanitize_secs(prev_secs);
    let new_secs = clamped_secs.max(prev_clamped);
    let delta = (new_secs - prev_clamped).max(0.0);
    if delta <= 0.0 {
        return Ok(());
    }

    conn.execute(
        "UPDATE track_play_history SET listened_secs = ?1 WHERE id = ?2",
        params![new_secs, history_id],
    )?;

    conn.execute(
        "UPDATE track_play_stats_legacy SET total_listen_secs = total_listen_secs + ?1 WHERE track_id = ?2",
        params![delta, track_id],
    )?;

    Ok(())
}

/// Record completion of a local track playback session.
///
/// - When `history_id` matches an existing `track_play_history` row, marks it completed
///   idempotently (repeated calls on the same row will NOT double-increment `completed_count`),
///   applies only the positive delta of `listened_secs`, and updates `last_completed_at` /
///   `last_played_at`.
/// - When `history_id` is `None` (or the row was pruned), inserts a completed history entry and
///   increments `play_count` + `completed_count` on `track_play_stats_legacy`.
pub fn record_track_play_complete(
    conn: &Connection,
    history_id: Option<i64>,
    track_id: &str,
    album_id: &str,
    completed_at: i64,
    listened_secs: f64,
) -> AppResult<()> {
    let Some(norm_track_id) = is_recordable_local_id(track_id) else {
        return Ok(());
    };
    let norm_album_id = is_recordable_local_id(album_id).unwrap_or("");
    let clamped_secs = sanitize_secs(listened_secs);

    if let Some(hid) = history_id {
        let existing: Option<(String, String, f64, i64)> = conn
            .query_row(
                "SELECT track_id, album_id, listened_secs, completed FROM track_play_history WHERE id = ?1",
                params![hid],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        if let Some((row_track_id, row_album_id, prev_secs, was_completed)) = existing {
            let effective_track_id = if row_track_id.is_empty() {
                norm_track_id.to_string()
            } else {
                row_track_id
            };
            let effective_album_id = if !norm_album_id.is_empty() {
                norm_album_id.to_string()
            } else {
                row_album_id
            };
            let prev_clamped = sanitize_secs(prev_secs);
            let new_secs = clamped_secs.max(prev_clamped);
            let delta = (new_secs - prev_clamped).max(0.0);
            let completed_inc: i64 = if was_completed == 0 { 1 } else { 0 };

            conn.execute(
                r#"
                UPDATE track_play_history
                SET completed = 1,
                    completed_at = COALESCE(completed_at, ?1),
                    listened_secs = ?2
                WHERE id = ?3
                "#,
                params![completed_at, new_secs, hid],
            )?;

            conn.execute(
                r#"
                INSERT INTO track_play_stats_legacy (
                    track_id, album_id, play_count, completed_count,
                    total_listen_secs, last_started_at, last_completed_at, last_played_at
                )
                VALUES (?1, ?2, 1, ?3, ?4, ?5, ?5, ?5)
                ON CONFLICT(track_id) DO UPDATE SET
                    album_id = CASE
                        WHEN excluded.album_id != '' THEN excluded.album_id
                        ELSE track_play_stats_legacy.album_id
                    END,
                    completed_count = completed_count + excluded.completed_count,
                    total_listen_secs = total_listen_secs + excluded.total_listen_secs,
                    last_completed_at = MAX(last_completed_at, excluded.last_completed_at),
                    last_played_at = MAX(last_played_at, excluded.last_played_at)
                "#,
                params![
                    effective_track_id,
                    effective_album_id,
                    completed_inc,
                    delta,
                    completed_at
                ],
            )?;
            return Ok(());
        }
    }

    conn.execute(
        r#"
        INSERT INTO track_play_history (track_id, album_id, started_at, completed_at, listened_secs, completed)
        VALUES (?1, ?2, ?3, ?3, ?4, 1)
        "#,
        params![norm_track_id, norm_album_id, completed_at, clamped_secs],
    )?;

    conn.execute(
        r#"
        INSERT INTO track_play_stats_legacy (
            track_id, album_id, play_count, completed_count,
            total_listen_secs, last_started_at, last_completed_at, last_played_at
        )
        VALUES (?1, ?2, 1, 1, ?3, ?4, ?4, ?4)
        ON CONFLICT(track_id) DO UPDATE SET
            album_id = CASE
                WHEN excluded.album_id != '' THEN excluded.album_id
                ELSE track_play_stats_legacy.album_id
            END,
            play_count = play_count + 1,
            completed_count = completed_count + 1,
            total_listen_secs = total_listen_secs + excluded.total_listen_secs,
            last_completed_at = MAX(last_completed_at, excluded.last_completed_at),
            last_played_at = MAX(last_played_at, excluded.last_played_at)
        "#,
        params![norm_track_id, norm_album_id, clamped_secs, completed_at],
    )?;

    Ok(())
}

/// Fetch aggregated play statistics for a single local track.
pub fn get_track_play_stat(conn: &Connection, track_id: &str) -> AppResult<Option<TrackPlayStat>> {
    let Some(normalized) = is_recordable_local_id(track_id) else {
        return Ok(None);
    };

    let stat = conn
        .query_row(
            r#"
            SELECT track_id, album_id, play_count, completed_count,
                   total_listen_secs, last_started_at, last_completed_at, last_played_at
            FROM track_play_stats_legacy
            WHERE track_id = ?1
            "#,
            params![normalized],
            map_track_play_stat_row,
        )
        .optional()?;
    Ok(stat)
}

/// List recorded local track play statistics ordered by most recently played, then highest play count.
pub fn list_track_play_stats_legacy(
    conn: &Connection,
    limit: Option<u32>,
) -> AppResult<Vec<TrackPlayStat>> {
    let mut stats = Vec::new();
    match limit {
        Some(n) => {
            let mut stmt = conn.prepare(
                r#"
                SELECT track_id, album_id, play_count, completed_count,
                       total_listen_secs, last_started_at, last_completed_at, last_played_at
                FROM track_play_stats_legacy
                ORDER BY last_played_at DESC, play_count DESC, track_id ASC
                LIMIT ?1
                "#,
            )?;
            let rows = stmt.query_map(params![i64::from(n)], map_track_play_stat_row)?;
            for row in rows {
                stats.push(row?);
            }
        }
        None => {
            let mut stmt = conn.prepare(
                r#"
                SELECT track_id, album_id, play_count, completed_count,
                       total_listen_secs, last_started_at, last_completed_at, last_played_at
                FROM track_play_stats_legacy
                ORDER BY last_played_at DESC, play_count DESC, track_id ASC
                "#,
            )?;
            let rows = stmt.query_map([], map_track_play_stat_row)?;
            for row in rows {
                stats.push(row?);
            }
        }
    }
    Ok(stats)
}

/// List top-played local tracks ordered by highest play count, completed count, and recency.
pub fn list_top_played_tracks(conn: &Connection, limit: u32) -> AppResult<Vec<TrackPlayStat>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        r#"
        SELECT track_id, album_id, play_count, completed_count,
               total_listen_secs, last_started_at, last_completed_at, last_played_at
        FROM track_play_stats_legacy
        ORDER BY play_count DESC, completed_count DESC, last_played_at DESC, track_id ASC
        LIMIT ?1
        "#,
    )?;
    let rows = stmt.query_map(params![i64::from(limit)], map_track_play_stat_row)?;
    let mut stats = Vec::new();
    for row in rows {
        stats.push(row?);
    }
    Ok(stats)
}

/// List the most recent local track playback sessions ordered newest first.
pub fn list_recent_track_history(
    conn: &Connection,
    limit: u32,
) -> AppResult<Vec<TrackPlayHistoryEntry>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        r#"
        SELECT id, track_id, album_id, started_at, completed_at, listened_secs, completed
        FROM track_play_history
        ORDER BY started_at DESC, id DESC
        LIMIT ?1
        "#,
    )?;
    let rows = stmt.query_map(params![i64::from(limit)], |row| {
        let completed_int: i64 = row.get(6)?;
        Ok(TrackPlayHistoryEntry {
            id: row.get(0)?,
            track_id: row.get(1)?,
            album_id: row.get(2)?,
            started_at: row.get(3)?,
            completed_at: row.get(4)?,
            listened_secs: sanitize_secs(row.get(5)?),
            completed: completed_int != 0,
        })
    })?;

    let mut entries = Vec::new();
    for row in rows {
        entries.push(row?);
    }
    Ok(entries)
}

/// Compute aggregate playback totals across `track_play_stats_legacy`.
pub fn aggregate_play_stats_summary(conn: &Connection) -> AppResult<PlayStatsSummary> {
    let summary = conn.query_row(
        r#"
        SELECT
            COALESCE(SUM(play_count), 0),
            COALESCE(SUM(completed_count), 0),
            COUNT(*),
            COUNT(DISTINCT NULLIF(album_id, '')),
            COALESCE(SUM(total_listen_secs), 0.0)
        FROM track_play_stats_legacy
        "#,
        [],
        |row| {
            Ok(PlayStatsSummary {
                total_track_plays: clamp_u64(row.get(0)?),
                total_completed_plays: clamp_u64(row.get(1)?),
                unique_tracks_played: clamp_u64(row.get(2)?),
                unique_albums_played: clamp_u64(row.get(3)?),
                total_listen_secs: sanitize_secs(row.get(4)?),
            })
        },
    )?;
    Ok(summary)
}

/// Aggregate per-album play counts and recency timestamps derived from `track_play_stats_legacy`.
pub fn aggregate_album_play_counts_from_tracks(conn: &Connection) -> AppResult<Vec<AlbumPlayStat>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT album_id, SUM(play_count) AS total_plays, MAX(last_played_at) AS latest_played
        FROM track_play_stats_legacy
        WHERE album_id != ''
        GROUP BY album_id
        ORDER BY latest_played DESC, total_plays DESC, album_id ASC
        "#,
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(AlbumPlayStat {
            album_id: row.get(0)?,
            play_count: clamp_u32(row.get(1)?),
            last_played_at: row.get(2)?,
        })
    })?;

    let mut stats = Vec::new();
    for row in rows {
        stats.push(row?);
    }
    Ok(stats)
}

/// Delete aggregated stats and history entries for a single local track.
pub fn delete_track_play_stat(conn: &Connection, track_id: &str) -> AppResult<()> {
    let normalized = track_id.trim();
    if normalized.is_empty() {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM track_play_stats_legacy WHERE track_id = ?1",
        params![normalized],
    )?;
    conn.execute(
        "DELETE FROM track_play_history WHERE track_id = ?1",
        params![normalized],
    )?;
    Ok(())
}

/// Delete aggregated track stats and history entries associated with a local album.
pub fn delete_track_history_for_album(conn: &Connection, album_id: &str) -> AppResult<()> {
    let normalized = album_id.trim();
    if normalized.is_empty() {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM track_play_stats_legacy WHERE album_id = ?1",
        params![normalized],
    )?;
    conn.execute(
        "DELETE FROM track_play_history WHERE album_id = ?1",
        params![normalized],
    )?;
    Ok(())
}

/// Prune old rows from `track_play_history`, keeping the newest `max_keep` entries
/// (or clearing all session entries when `max_keep` is `None`).
///
/// Aggregated counts inside `track_play_stats_legacy` are preserved. Returns the number of deleted rows.
pub fn clear_track_play_history(conn: &Connection, max_keep: Option<usize>) -> AppResult<usize> {
    let deleted = match max_keep {
        None | Some(0) => conn.execute("DELETE FROM track_play_history", [])?,
        Some(keep) => {
            let keep_i64 = i64::try_from(keep).unwrap_or(i64::MAX);
            conn.execute(
                r#"
                DELETE FROM track_play_history
                WHERE id NOT IN (
                    SELECT id FROM track_play_history
                    ORDER BY started_at DESC, id DESC
                    LIMIT ?1
                )
                "#,
                params![keep_i64],
            )?
        }
    };
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        ensure_play_stats_schema(&conn).unwrap();
        // Verify idempotency
        ensure_play_stats_schema(&conn).unwrap();
        conn
    }

    #[test]
    fn skips_empty_and_cloud_dap_ids() {
        let conn = open_test_conn();
        record_album_play(&conn, "", 100).unwrap();
        record_album_play(&conn, "dap::cloud::1", 100).unwrap();
        assert_eq!(
            record_track_play_start(&conn, "", "alb-1", 100).unwrap(),
            None
        );
        assert_eq!(
            record_track_play_start(&conn, "dap::track::9", "alb-1", 100).unwrap(),
            None
        );
        record_track_play_complete(&conn, None, "dap::track::9", "alb-1", 200, 120.0).unwrap();

        assert!(list_album_play_stats(&conn).unwrap().is_empty());
        assert!(list_track_play_stats_legacy(&conn, None).unwrap().is_empty());
        assert!(list_recent_track_history(&conn, 10).unwrap().is_empty());
    }

    #[test]
    fn start_progress_and_complete_avoid_double_counting() {
        let conn = open_test_conn();
        let hid = record_track_play_start(&conn, "t-1", "alb-1", 1_000)
            .unwrap()
            .expect("expected history id");

        // Progress checkpoints must accumulate only positive deltas
        record_track_play_progress(&conn, hid, 45.0).unwrap();
        record_track_play_progress(&conn, hid, 30.0).unwrap(); // regressed checkpoint ignored
        record_track_play_progress(&conn, hid, 120.0).unwrap();

        // Completing twice on same history id must increment completed_count only once
        record_track_play_complete(&conn, Some(hid), "t-1", "alb-1", 1_240, 240.0).unwrap();
        record_track_play_complete(&conn, Some(hid), "t-1", "alb-1", 1_250, 240.0).unwrap();

        let stat = get_track_play_stat(&conn, "t-1").unwrap().unwrap();
        assert_eq!(stat.album_id, "alb-1");
        assert_eq!(stat.play_count, 1);
        assert_eq!(stat.completed_count, 1);
        assert!((stat.total_listen_secs - 240.0).abs() < 1e-6);
        assert_eq!(stat.last_started_at, 1_000);
        assert_eq!(stat.last_completed_at, 1_250);
        assert_eq!(stat.last_played_at, 1_250);

        let hist = list_recent_track_history(&conn, 10).unwrap();
        assert_eq!(hist.len(), 1);
        assert!(hist[0].completed);
        assert_eq!(hist[0].completed_at, Some(1_240));
        assert!((hist[0].listened_secs - 240.0).abs() < 1e-6);
    }

    #[test]
    fn aggregation_top_tracks_and_pruning() {
        let conn = open_test_conn();
        let h1 = record_track_play_start(&conn, "t-a", "alb-1", 100)
            .unwrap()
            .unwrap();
        record_track_play_complete(&conn, Some(h1), "t-a", "alb-1", 200, 100.0).unwrap();

        let h2 = record_track_play_start(&conn, "t-a", "alb-1", 300)
            .unwrap()
            .unwrap();
        record_track_play_complete(&conn, Some(h2), "t-a", "alb-1", 480, 180.0).unwrap();

        let _h3 = record_track_play_start(&conn, "t-b", "alb-2", 500)
            .unwrap()
            .unwrap();
        record_track_play_complete(&conn, None, "t-c", "alb-2", 600, 90.0).unwrap();

        let top = list_top_played_tracks(&conn, 2).unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].track_id, "t-a");
        assert_eq!(top[0].play_count, 2);

        let summary = aggregate_play_stats_summary(&conn).unwrap();
        assert_eq!(summary.total_track_plays, 4);
        assert_eq!(summary.total_completed_plays, 3);
        assert_eq!(summary.unique_tracks_played, 3);
        assert_eq!(summary.unique_albums_played, 2);
        assert!((summary.total_listen_secs - 370.0).abs() < 1e-6);

        let album_agg = aggregate_album_play_counts_from_tracks(&conn).unwrap();
        assert_eq!(album_agg.len(), 2);
        assert_eq!(album_agg[0].album_id, "alb-2");
        assert_eq!(album_agg[0].play_count, 2);
        assert_eq!(album_agg[0].last_played_at, 600);
        assert_eq!(album_agg[1].album_id, "alb-1");
        assert_eq!(album_agg[1].play_count, 2);
        assert_eq!(album_agg[1].last_played_at, 480);

        let deleted = clear_track_play_history(&conn, Some(2)).unwrap();
        assert_eq!(deleted, 2);
        let remaining = list_recent_track_history(&conn, 10).unwrap();
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].track_id, "t-c");
        assert_eq!(remaining[1].track_id, "t-b");

        // Aggregated stats preserved after history pruning
        assert!(get_track_play_stat(&conn, "t-a").unwrap().is_some());

        delete_track_history_for_album(&conn, "alb-2").unwrap();
        assert!(get_track_play_stat(&conn, "t-b").unwrap().is_none());
        assert!(get_track_play_stat(&conn, "t-c").unwrap().is_none());
        assert!(get_track_play_stat(&conn, "t-a").unwrap().is_some());
    }
}
