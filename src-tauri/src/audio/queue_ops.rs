use std::cmp::Ordering;
use std::collections::HashSet;

use crate::models::LocalTrack;

/// Result of inserting tracks into the playback queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueInsertOutcome {
    /// The queue was previously empty and now has playable tracks starting at the given index.
    ShouldStartAt(usize),
    /// The existing queue was mutated in place without interrupting the currently active track.
    UpdatedInPlace { inserted_count: usize },
}

/// Result of removing a track at a specific index from the playback queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueRemoveOutcome {
    /// `remove_idx` was out of bounds for the current queue.
    OutOfBounds,
    /// A non-active track was removed; `queue_index` was adjusted to keep pointing at the active track.
    RemovedOther,
    /// The currently active track was removed; playback should transition to the returned clamped index.
    RemovedActivePlayIndex(usize),
    /// Removing the track emptied the queue completely; `queue_index` was reset to `0`.
    QueueEmptied,
}

/// Result of removing a batch of indices from the playback queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueBatchRemoveOutcome {
    /// No valid in-bounds indices were removed.
    Noop,
    /// Non-active track(s) were removed; `*queue_index` was updated to stay on the active track.
    UpdatedKeepActive { removed_count: usize },
    /// The active track was removed while tracks remain; `*queue_index` was clamped to `next_index`.
    RemovedActivePlayIndex {
        removed_count: usize,
        next_index: usize,
    },
    /// All tracks in the queue were removed; `*queue_index` was reset to `0`.
    QueueEmptied { removed_count: usize },
}

fn dedupe_tracks_by_id(incoming: Vec<LocalTrack>) -> Vec<LocalTrack> {
    let mut seen = HashSet::with_capacity(incoming.len());
    let mut deduped = Vec::with_capacity(incoming.len());
    for track in incoming {
        if seen.insert(track.id.clone()) {
            deduped.push(track);
        }
    }
    deduped
}

/// Insert `incoming` tracks immediately after the currently active track (`*queue_index + 1`).
///
/// - Empty `incoming` is a safe no-op returning `UpdatedInPlace { inserted_count: 0 }`.
/// - `incoming` is deduplicated by `id`, preserving the first occurrence.
/// - If `queue` is empty, `incoming` becomes the queue, `*queue_index` is set to `0`, and
///   `ShouldStartAt(0)` is returned.
/// - Otherwise, `*queue_index` is clamped to `queue.len() - 1`, the currently active track at
///   `*queue_index` is kept untouched (and skipped if its `id` also appears in `incoming`),
///   any non-active duplicates elsewhere in `queue` are removed while keeping `*queue_index`
///   pinned to the active track, and the remaining incoming tracks are inserted directly at
///   `*queue_index + 1` in order.
pub fn insert_play_next(
    queue: &mut Vec<LocalTrack>,
    queue_index: &mut usize,
    incoming: Vec<LocalTrack>,
) -> QueueInsertOutcome {
    let deduped = dedupe_tracks_by_id(incoming);
    if deduped.is_empty() {
        if queue.is_empty() {
            *queue_index = 0;
        } else {
            *queue_index = (*queue_index).min(queue.len() - 1);
        }
        return QueueInsertOutcome::UpdatedInPlace { inserted_count: 0 };
    }

    if queue.is_empty() {
        queue.extend(deduped);
        *queue_index = 0;
        return QueueInsertOutcome::ShouldStartAt(0);
    }

    let clamped_active = (*queue_index).min(queue.len() - 1);
    *queue_index = clamped_active;
    let active_id = queue[clamped_active].id.clone();

    let to_insert: Vec<LocalTrack> = deduped
        .into_iter()
        .filter(|track| track.id != active_id)
        .collect();

    if to_insert.is_empty() {
        return QueueInsertOutcome::UpdatedInPlace { inserted_count: 0 };
    }

    let inserted_count = to_insert.len();
    let incoming_ids: HashSet<String> = to_insert.iter().map(|track| track.id.clone()).collect();
    let mut to_insert_opt = Some(to_insert);

    let mut new_active = 0usize;
    let mut rebuilt = Vec::with_capacity(queue.len().saturating_add(inserted_count));
    for (idx, track) in queue.drain(..).enumerate() {
        if idx == clamped_active {
            new_active = rebuilt.len();
            rebuilt.push(track);
            if let Some(items) = to_insert_opt.take() {
                rebuilt.extend(items);
            }
        } else if !incoming_ids.contains(&track.id) {
            rebuilt.push(track);
        }
    }

    *queue = rebuilt;
    *queue_index = new_active;

    QueueInsertOutcome::UpdatedInPlace { inserted_count }
}

/// Append `incoming` tracks to the tail of the playback queue without duplicating existing entries.
///
/// - `incoming` is deduplicated by `id`, preserving the first occurrence.
/// - Empty `incoming` returns `UpdatedInPlace { inserted_count: 0 }`.
/// - If `queue` is empty, `incoming` becomes the queue, `*queue_index` is set to `0`, and
///   `ShouldStartAt(0)` is returned.
/// - Otherwise, only tracks whose `id` is not already present in `queue` are appended at the tail
///   while keeping `*queue_index` unchanged (clamped into bounds if stale).
pub fn append_to_queue(
    queue: &mut Vec<LocalTrack>,
    queue_index: &mut usize,
    incoming: Vec<LocalTrack>,
) -> QueueInsertOutcome {
    let deduped = dedupe_tracks_by_id(incoming);
    if deduped.is_empty() {
        if queue.is_empty() {
            *queue_index = 0;
        } else {
            *queue_index = (*queue_index).min(queue.len() - 1);
        }
        return QueueInsertOutcome::UpdatedInPlace { inserted_count: 0 };
    }

    if queue.is_empty() {
        queue.extend(deduped);
        *queue_index = 0;
        return QueueInsertOutcome::ShouldStartAt(0);
    }

    *queue_index = (*queue_index).min(queue.len() - 1);

    let existing_ids: HashSet<String> = queue.iter().map(|track| track.id.clone()).collect();
    let mut inserted_count = 0usize;
    for track in deduped {
        if !existing_ids.contains(&track.id) {
            queue.push(track);
            inserted_count += 1;
        }
    }

    QueueInsertOutcome::UpdatedInPlace { inserted_count }
}

/// Remove the track at `remove_idx` and maintain exact `queue_index` invariance.
pub fn remove_at_index(
    queue: &mut Vec<LocalTrack>,
    queue_index: &mut usize,
    remove_idx: usize,
) -> QueueRemoveOutcome {
    if remove_idx >= queue.len() {
        return QueueRemoveOutcome::OutOfBounds;
    }

    let current_idx = (*queue_index).min(queue.len() - 1);
    queue.remove(remove_idx);

    if queue.is_empty() {
        *queue_index = 0;
        return QueueRemoveOutcome::QueueEmptied;
    }

    match remove_idx.cmp(&current_idx) {
        Ordering::Less => {
            *queue_index = current_idx - 1;
            QueueRemoveOutcome::RemovedOther
        }
        Ordering::Equal => {
            *queue_index = remove_idx.min(queue.len() - 1);
            QueueRemoveOutcome::RemovedActivePlayIndex(*queue_index)
        }
        Ordering::Greater => {
            *queue_index = current_idx;
            QueueRemoveOutcome::RemovedOther
        }
    }
}

/// Move a track from `from_idx` to `to_idx` while keeping `*queue_index` pointed at the exact
/// same active track in all four relative-position cases.
///
/// Returns `false` without mutating `queue` if either index is out of bounds or `from_idx == to_idx`.
pub fn move_queue_item(
    queue: &mut Vec<LocalTrack>,
    queue_index: &mut usize,
    from_idx: usize,
    to_idx: usize,
) -> bool {
    if from_idx >= queue.len() || to_idx >= queue.len() || from_idx == to_idx {
        return false;
    }

    let cur = (*queue_index).min(queue.len() - 1);
    let item = queue.remove(from_idx);
    queue.insert(to_idx, item);

    *queue_index = if from_idx == cur {
        to_idx
    } else if from_idx < cur && to_idx >= cur {
        cur - 1
    } else if from_idx > cur && to_idx <= cur {
        cur + 1
    } else {
        cur
    };

    true
}

/// Remove a batch of slot `indices` in O(N) single-pass time while preserving `queue_index`
/// invariance.
pub fn remove_indices_batch(
    queue: &mut Vec<LocalTrack>,
    queue_index: &mut usize,
    indices: &[usize],
) -> QueueBatchRemoveOutcome {
    let len = queue.len();
    if len == 0 {
        *queue_index = 0;
        return QueueBatchRemoveOutcome::Noop;
    }

    let clamped_active = (*queue_index).min(len - 1);
    let to_remove: HashSet<usize> = indices.iter().copied().filter(|&idx| idx < len).collect();

    if to_remove.is_empty() {
        *queue_index = clamped_active;
        return QueueBatchRemoveOutcome::Noop;
    }

    let removed_count = to_remove.len();
    if removed_count == len {
        queue.clear();
        *queue_index = 0;
        return QueueBatchRemoveOutcome::QueueEmptied { removed_count };
    }

    let active_removed = to_remove.contains(&clamped_active);
    let mut scan_idx = 0usize;
    let mut removed_before_active = 0usize;
    queue.retain(|_| {
        let cur = scan_idx;
        scan_idx += 1;
        if to_remove.contains(&cur) {
            if cur < clamped_active {
                removed_before_active += 1;
            }
            false
        } else {
            true
        }
    });

    if queue.is_empty() {
        *queue_index = 0;
        return QueueBatchRemoveOutcome::QueueEmptied { removed_count };
    }

    let surviving_before_active = clamped_active - removed_before_active;
    if active_removed {
        let next_index = surviving_before_active.min(queue.len() - 1);
        *queue_index = next_index;
        QueueBatchRemoveOutcome::RemovedActivePlayIndex {
            removed_count,
            next_index,
        }
    } else {
        *queue_index = surviving_before_active;
        QueueBatchRemoveOutcome::UpdatedKeepActive { removed_count }
    }
}

/// Promote selected valid queue `indices` (excluding the active slot) in ascending queue order to
/// play immediately after the currently active track (`new_active + 1`).
///
/// Updates `*queue_index = new_active` and returns the number of moved tracks (`0` if noop).
pub fn promote_indices_play_next(
    queue: &mut Vec<LocalTrack>,
    queue_index: &mut usize,
    indices: &[usize],
) -> usize {
    let len = queue.len();
    if len == 0 {
        *queue_index = 0;
        return 0;
    }

    let clamped_active = (*queue_index).min(len - 1);
    let selected: HashSet<usize> = indices
        .iter()
        .copied()
        .filter(|&idx| idx < len && idx != clamped_active)
        .collect();

    if selected.is_empty() {
        *queue_index = clamped_active;
        return 0;
    }

    let moved_count = selected.len();
    let mut before_active = Vec::with_capacity(clamped_active);
    let mut active_track: Option<LocalTrack> = None;
    let mut promoted = Vec::with_capacity(moved_count);
    let mut after_active = Vec::with_capacity(len - 1 - clamped_active);

    for (idx, track) in queue.drain(..).enumerate() {
        if idx == clamped_active {
            active_track = Some(track);
        } else if selected.contains(&idx) {
            promoted.push(track);
        } else if idx < clamped_active {
            before_active.push(track);
        } else {
            after_active.push(track);
        }
    }

    let new_active = before_active.len();
    queue.extend(before_active);
    if let Some(active) = active_track {
        queue.push(active);
    }
    queue.extend(promoted);
    queue.extend(after_active);

    *queue_index = new_active;
    moved_count
}

/// Remove duplicate `track.id` entries across `queue` while guaranteeing that the currently active
/// slot (`clamped_active`) is preserved—even if an earlier slot `< clamped_active` shared the same
/// `track.id`—and update `*queue_index` to point to that surviving active slot.
///
/// Returns the number of removed duplicate tracks.
pub fn deduplicate_queue_preserving_active(
    queue: &mut Vec<LocalTrack>,
    queue_index: &mut usize,
) -> usize {
    let len = queue.len();
    if len == 0 {
        *queue_index = 0;
        return 0;
    }

    let clamped_active = (*queue_index).min(len - 1);
    let mut seen: HashSet<String> = HashSet::with_capacity(len);
    seen.insert(queue[clamped_active].id.clone());

    let mut kept = Vec::with_capacity(len);
    let mut new_active = 0usize;
    let mut removed_count = 0usize;

    for (idx, track) in queue.drain(..).enumerate() {
        if idx == clamped_active {
            new_active = kept.len();
            kept.push(track);
        } else if !seen.contains(&track.id) {
            seen.insert(track.id.clone());
            kept.push(track);
        } else {
            removed_count += 1;
        }
    }

    *queue = kept;
    *queue_index = new_active;
    removed_count
}

/// Clear all tracks strictly before the currently active slot (`0..active`) and reset
/// `*queue_index` to `0`.
///
/// Returns the number of played tracks cleared (`0` if the queue is empty or active is at `0`).
pub fn clear_played_before_active(
    queue: &mut Vec<LocalTrack>,
    queue_index: &mut usize,
) -> usize {
    if queue.is_empty() {
        *queue_index = 0;
        return 0;
    }

    let active = (*queue_index).min(queue.len() - 1);
    if active == 0 {
        *queue_index = 0;
        return 0;
    }

    drop(queue.drain(0..active));
    *queue_index = 0;
    active
}

/// Classify a track into its DAC crystal clock domain and effective sample rate for continuous
/// zero-reclock playback grouping:
/// - `(0, sample_rate)`: 44.1 kHz crystal family (`22.5792 MHz`: 44.1 / 88.2 / 176.4 / 352.8 kHz)
/// - `(1, sample_rate)`: 48 kHz crystal family (`24.576 MHz`: 48 / 96 / 192 / 384 kHz)
/// - `(2, effective_dsd_rate)`: 1-bit DSD domain (`DSD64` / `DSD128` / `DSD256` / `DSD512`)
/// - `(3, sample_rate)`: other or unprobed (`0 Hz`) tracks
pub fn classify_track_clock_domain(track: &LocalTrack) -> (u8, u32) {
    let format_upper = track.format.trim().to_ascii_uppercase();
    let is_dsd = track.bit_depth == 1
        || track.sample_rate >= 2_800_000
        || format_upper.contains("DSD")
        || format_upper.contains("SACD")
        || format_upper.contains("DSF")
        || format_upper.contains("DFF");
    if is_dsd {
        return (2, track.sample_rate.max(2_822_400));
    }
    if track.sample_rate > 0 && track.sample_rate % 44_100 == 0 {
        return (0, track.sample_rate);
    }
    if track.sample_rate > 0 && track.sample_rate % 48_000 == 0 {
        return (1, track.sample_rate);
    }
    (3, track.sample_rate)
}

/// Count how many DAC clock / sample-rate transitions occur across the active track and all
/// upcoming tracks (`queue[clamped_active..]`), skipping unprobed `(3, 0)` placeholders.
pub fn count_upcoming_clock_switches(queue: &[LocalTrack], active_index: usize) -> usize {
    if queue.len() <= 1 {
        return 0;
    }
    let clamped_active = active_index.min(queue.len() - 1);
    let mut switches = 0usize;
    let mut prev: Option<(bool, u32)> = None;
    for track in &queue[clamped_active..] {
        let (domain, rate) = classify_track_clock_domain(track);
        if domain == 3 && rate == 0 {
            continue;
        }
        let key = (domain == 2, rate);
        if let Some(prev_key) = prev {
            if prev_key != key {
                switches += 1;
            }
        }
        prev = Some(key);
    }
    switches
}

/// Stably group all upcoming tracks strictly after `active_index` (`queue[clamped_active + 1..]`)
/// by `(clock_domain, sample_rate)`, leaving `queue[..=clamped_active]` untouched and preserving
/// relative album/track order within identical `(domain, sample_rate)` buckets.
///
/// Returns `(switches_before, switches_after, moved_slots)`.
pub fn group_upcoming_by_clock_domain(
    queue: &mut [LocalTrack],
    active_index: usize,
) -> (usize, usize, usize) {
    if queue.len() <= 1 {
        return (0, 0, 0);
    }
    let clamped_active = active_index.min(queue.len() - 1);
    if clamped_active + 1 >= queue.len() {
        return (0, 0, 0);
    }

    let switches_before = count_upcoming_clock_switches(queue, clamped_active);
    let before_ids: Vec<String> = queue[clamped_active + 1..]
        .iter()
        .map(|track| track.id.clone())
        .collect();

    queue[clamped_active + 1..].sort_by_key(classify_track_clock_domain);

    let switches_after = count_upcoming_clock_switches(queue, clamped_active);
    let moved_slots = queue[clamped_active + 1..]
        .iter()
        .zip(before_ids.iter())
        .filter(|(track, prev_id)| track.id != **prev_id)
        .count();

    (switches_before, switches_after, moved_slots)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_track(id: &str) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: "album-1".to_string(),
            disc_no: 1,
            track_no: 1,
            title: format!("Track {id}"),
            artist: "Test Artist".to_string(),
            file_path: format!("C:\\Music\\{id}.flac"),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 240.0,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 3200,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        }
    }

    fn make_queue(ids: &[&str]) -> Vec<LocalTrack> {
        ids.iter().copied().map(make_track).collect()
    }

    fn queue_ids(queue: &[LocalTrack]) -> Vec<&str> {
        queue.iter().map(|track| track.id.as_str()).collect()
    }

    #[test]
    fn insert_play_next_empty_incoming_is_noop() {
        let mut empty_queue: Vec<LocalTrack> = Vec::new();
        let mut idx = 4;
        let outcome = insert_play_next(&mut empty_queue, &mut idx, Vec::new());
        assert_eq!(
            outcome,
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 0 }
        );
        assert!(empty_queue.is_empty());
        assert_eq!(idx, 0);

        let mut queue = make_queue(&["a", "b", "c"]);
        let mut idx = 1;
        let outcome = insert_play_next(&mut queue, &mut idx, Vec::new());
        assert_eq!(
            outcome,
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 0 }
        );
        assert_eq!(queue_ids(&queue), vec!["a", "b", "c"]);
        assert_eq!(idx, 1);
    }

    #[test]
    fn insert_play_next_into_empty_queue_dedupes_and_starts_at_zero() {
        let mut queue: Vec<LocalTrack> = Vec::new();
        let mut idx = 9;
        let outcome = insert_play_next(
            &mut queue,
            &mut idx,
            make_queue(&["a", "b", "a", "c", "b"]),
        );
        assert_eq!(outcome, QueueInsertOutcome::ShouldStartAt(0));
        assert_eq!(queue_ids(&queue), vec!["a", "b", "c"]);
        assert_eq!(idx, 0);
    }

    #[test]
    fn insert_play_next_inserts_directly_after_active_and_at_tail() {
        let mut queue = make_queue(&["a", "b", "c"]);
        let mut idx = 1;
        let outcome = insert_play_next(&mut queue, &mut idx, make_queue(&["x", "y"]));
        assert_eq!(
            outcome,
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 2 }
        );
        assert_eq!(queue_ids(&queue), vec!["a", "b", "x", "y", "c"]);
        assert_eq!(idx, 1);
        assert_eq!(queue[idx].id, "b");

        let mut tail_queue = make_queue(&["a", "b"]);
        let mut tail_idx = 1;
        let tail_outcome = insert_play_next(&mut tail_queue, &mut tail_idx, make_queue(&["x"]));
        assert_eq!(
            tail_outcome,
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 1 }
        );
        assert_eq!(queue_ids(&tail_queue), vec!["a", "b", "x"]);
        assert_eq!(tail_idx, 1);
        assert_eq!(tail_queue[tail_idx].id, "b");
    }

    #[test]
    fn insert_play_next_skips_active_and_relocates_non_active_duplicates() {
        let mut queue = make_queue(&["a", "b", "c"]);
        let mut idx = 1;
        let active_only = insert_play_next(&mut queue, &mut idx, make_queue(&["b", "b"]));
        assert_eq!(
            active_only,
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 0 }
        );
        assert_eq!(queue_ids(&queue), vec!["a", "b", "c"]);
        assert_eq!(idx, 1);

        let mut queue = make_queue(&["a", "b", "c", "d", "e"]);
        let mut idx = 2;
        let outcome = insert_play_next(
            &mut queue,
            &mut idx,
            make_queue(&["c", "a", "x", "e", "a"]),
        );
        assert_eq!(
            outcome,
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 3 }
        );
        assert_eq!(queue_ids(&queue), vec!["b", "c", "a", "x", "e", "d"]);
        assert_eq!(idx, 1);
        assert_eq!(queue[idx].id, "c");
    }

    #[test]
    fn insert_play_next_clamps_out_of_bounds_index_and_preserves_active_payload() {
        let mut queue = make_queue(&["a", "b", "c"]);
        queue[2].title = "Original Active C".to_string();

        let mut replacement_c = make_track("c");
        replacement_c.title = "Incoming C".to_string();
        let mut replacement_a = make_track("a");
        replacement_a.title = "Updated A".to_string();

        let mut idx = 99;
        let outcome = insert_play_next(&mut queue, &mut idx, vec![replacement_c, replacement_a]);
        assert_eq!(
            outcome,
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 1 }
        );
        assert_eq!(queue_ids(&queue), vec!["b", "c", "a"]);
        assert_eq!(idx, 1);
        assert_eq!(queue[idx].title, "Original Active C");
        assert_eq!(queue[idx + 1].title, "Updated A");
    }

    #[test]
    fn append_to_queue_handles_empty_and_deduplication() {
        let mut empty_queue: Vec<LocalTrack> = Vec::new();
        let mut idx = 5;
        assert_eq!(
            append_to_queue(&mut empty_queue, &mut idx, Vec::new()),
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 0 }
        );
        assert!(empty_queue.is_empty());
        assert_eq!(idx, 0);

        let mut queue: Vec<LocalTrack> = Vec::new();
        let mut idx = 3;
        assert_eq!(
            append_to_queue(&mut queue, &mut idx, make_queue(&["a", "b", "a"])),
            QueueInsertOutcome::ShouldStartAt(0)
        );
        assert_eq!(queue_ids(&queue), vec!["a", "b"]);
        assert_eq!(idx, 0);

        idx = 1;
        assert_eq!(
            append_to_queue(
                &mut queue,
                &mut idx,
                make_queue(&["b", "c", "a", "d", "c"]),
            ),
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 2 }
        );
        assert_eq!(queue_ids(&queue), vec!["a", "b", "c", "d"]);
        assert_eq!(idx, 1);

        assert_eq!(
            append_to_queue(&mut queue, &mut idx, make_queue(&["a", "d"])),
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 0 }
        );
        assert_eq!(queue_ids(&queue), vec!["a", "b", "c", "d"]);
        assert_eq!(idx, 1);

        let mut stale_idx = 50;
        assert_eq!(
            append_to_queue(&mut queue, &mut stale_idx, make_queue(&["e"])),
            QueueInsertOutcome::UpdatedInPlace { inserted_count: 1 }
        );
        assert_eq!(queue_ids(&queue), vec!["a", "b", "c", "d", "e"]);
        assert_eq!(stale_idx, 3);
    }

    #[test]
    fn remove_at_index_handles_all_outcomes() {
        let mut empty: Vec<LocalTrack> = Vec::new();
        let mut idx = 0;
        assert_eq!(
            remove_at_index(&mut empty, &mut idx, 0),
            QueueRemoveOutcome::OutOfBounds
        );

        let mut single = make_queue(&["only"]);
        let mut idx = 0;
        assert_eq!(
            remove_at_index(&mut single, &mut idx, 1),
            QueueRemoveOutcome::OutOfBounds
        );
        assert_eq!(
            remove_at_index(&mut single, &mut idx, 0),
            QueueRemoveOutcome::QueueEmptied
        );
        assert!(single.is_empty());
        assert_eq!(idx, 0);

        // Remove before active: index decrements, active track preserved.
        let mut queue = make_queue(&["a", "b", "c", "d"]);
        let mut idx = 2;
        assert_eq!(
            remove_at_index(&mut queue, &mut idx, 0),
            QueueRemoveOutcome::RemovedOther
        );
        assert_eq!(queue_ids(&queue), vec!["b", "c", "d"]);
        assert_eq!(idx, 1);
        assert_eq!(queue[idx].id, "c");

        // Remove after active: index unchanged, active track preserved.
        assert_eq!(
            remove_at_index(&mut queue, &mut idx, 2),
            QueueRemoveOutcome::RemovedOther
        );
        assert_eq!(queue_ids(&queue), vec!["b", "c"]);
        assert_eq!(idx, 1);
        assert_eq!(queue[idx].id, "c");

        // Remove active at tail: clamped to new last index.
        assert_eq!(
            remove_at_index(&mut queue, &mut idx, 1),
            QueueRemoveOutcome::RemovedActivePlayIndex(0)
        );
        assert_eq!(queue_ids(&queue), vec!["b"]);
        assert_eq!(idx, 0);

        // Remove active in middle: stays at same index pointing to next track.
        let mut mid = make_queue(&["a", "b", "c"]);
        let mut mid_idx = 1;
        assert_eq!(
            remove_at_index(&mut mid, &mut mid_idx, 1),
            QueueRemoveOutcome::RemovedActivePlayIndex(1)
        );
        assert_eq!(queue_ids(&mid), vec!["a", "c"]);
        assert_eq!(mid_idx, 1);
        assert_eq!(mid[mid_idx].id, "c");
    }

    #[test]
    fn remove_at_index_exhaustive_invariant() {
        let all_ids = ["t0", "t1", "t2", "t3", "t4"];
        for len in 1..=all_ids.len() {
            for cur in 0..len {
                for remove_idx in 0..=len {
                    let mut queue = make_queue(&all_ids[..len]);
                    let mut idx = cur;
                    let active_id = queue[cur].id.clone();

                    let outcome = remove_at_index(&mut queue, &mut idx, remove_idx);
                    if remove_idx >= len {
                        assert_eq!(outcome, QueueRemoveOutcome::OutOfBounds);
                        assert_eq!(queue.len(), len);
                        assert_eq!(idx, cur);
                    } else if len == 1 {
                        assert_eq!(outcome, QueueRemoveOutcome::QueueEmptied);
                        assert!(queue.is_empty());
                        assert_eq!(idx, 0);
                    } else {
                        assert_eq!(queue.len(), len - 1);
                        assert!(idx < queue.len());
                        match remove_idx.cmp(&cur) {
                            Ordering::Less => {
                                assert_eq!(outcome, QueueRemoveOutcome::RemovedOther);
                                assert_eq!(idx, cur - 1);
                                assert_eq!(queue[idx].id, active_id);
                            }
                            Ordering::Equal => {
                                let expected = remove_idx.min(queue.len() - 1);
                                assert_eq!(
                                    outcome,
                                    QueueRemoveOutcome::RemovedActivePlayIndex(expected)
                                );
                                assert_eq!(idx, expected);
                            }
                            Ordering::Greater => {
                                assert_eq!(outcome, QueueRemoveOutcome::RemovedOther);
                                assert_eq!(idx, cur);
                                assert_eq!(queue[idx].id, active_id);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn move_queue_item_rejects_invalid_and_noop_moves() {
        let mut empty: Vec<LocalTrack> = Vec::new();
        let mut idx = 0;
        assert!(!move_queue_item(&mut empty, &mut idx, 0, 0));

        let mut queue = make_queue(&["a", "b", "c"]);
        let mut idx = 1;
        assert!(!move_queue_item(&mut queue, &mut idx, 1, 1));
        assert!(!move_queue_item(&mut queue, &mut idx, 3, 0));
        assert!(!move_queue_item(&mut queue, &mut idx, 0, 3));
        assert_eq!(queue_ids(&queue), vec!["a", "b", "c"]);
        assert_eq!(idx, 1);
    }

    #[test]
    fn move_queue_item_covers_all_four_cases() {
        // Case 1: from == cur
        let mut queue = make_queue(&["a", "b", "c", "d"]);
        let mut idx = 1;
        assert!(move_queue_item(&mut queue, &mut idx, 1, 3));
        assert_eq!(queue_ids(&queue), vec!["a", "c", "d", "b"]);
        assert_eq!(idx, 3);
        assert_eq!(queue[idx].id, "b");

        // Case 2: from < cur && to >= cur
        let mut queue = make_queue(&["a", "b", "c", "d"]);
        let mut idx = 2;
        assert!(move_queue_item(&mut queue, &mut idx, 0, 2));
        assert_eq!(queue_ids(&queue), vec!["b", "c", "a", "d"]);
        assert_eq!(idx, 1);
        assert_eq!(queue[idx].id, "c");

        // Case 3: from > cur && to <= cur
        let mut queue = make_queue(&["a", "b", "c", "d"]);
        let mut idx = 1;
        assert!(move_queue_item(&mut queue, &mut idx, 3, 1));
        assert_eq!(queue_ids(&queue), vec!["a", "d", "b", "c"]);
        assert_eq!(idx, 2);
        assert_eq!(queue[idx].id, "b");

        // Case 4a: unaffected (both before cur)
        let mut queue = make_queue(&["a", "b", "c", "d"]);
        let mut idx = 3;
        assert!(move_queue_item(&mut queue, &mut idx, 0, 2));
        assert_eq!(queue_ids(&queue), vec!["b", "c", "a", "d"]);
        assert_eq!(idx, 3);
        assert_eq!(queue[idx].id, "d");

        // Case 4b: unaffected (both after cur)
        let mut queue = make_queue(&["a", "b", "c", "d"]);
        let mut idx = 0;
        assert!(move_queue_item(&mut queue, &mut idx, 3, 1));
        assert_eq!(queue_ids(&queue), vec!["a", "d", "b", "c"]);
        assert_eq!(idx, 0);
        assert_eq!(queue[idx].id, "a");
    }

    #[test]
    fn move_queue_item_exhaustive_invariant() {
        let all_ids = ["t0", "t1", "t2", "t3", "t4", "t5"];
        for len in 1..=all_ids.len() {
            for cur in 0..len {
                for from_idx in 0..len {
                    for to_idx in 0..len {
                        let mut queue = make_queue(&all_ids[..len]);
                        let mut idx = cur;
                        let active_id = queue[cur].id.clone();
                        let moved_id = queue[from_idx].id.clone();

                        let changed = move_queue_item(&mut queue, &mut idx, from_idx, to_idx);
                        assert_eq!(changed, from_idx != to_idx);
                        assert_eq!(queue.len(), len);
                        assert!(idx < queue.len());
                        assert_eq!(queue[idx].id, active_id);
                        if changed {
                            assert_eq!(queue[to_idx].id, moved_id);
                        }

                        let unique_ids: HashSet<&str> =
                            queue.iter().map(|track| track.id.as_str()).collect();
                        assert_eq!(unique_ids.len(), len);
                    }
                }
            }
        }
    }

    #[test]
    fn remove_indices_batch_handles_noop_and_emptied() {
        let mut empty: Vec<LocalTrack> = Vec::new();
        let mut idx = 4;
        assert_eq!(
            remove_indices_batch(&mut empty, &mut idx, &[0, 2]),
            QueueBatchRemoveOutcome::Noop
        );
        assert!(empty.is_empty());
        assert_eq!(idx, 0);

        let mut queue = make_queue(&["a", "b", "c"]);
        let mut stale_idx = 99;
        assert_eq!(
            remove_indices_batch(&mut queue, &mut stale_idx, &[]),
            QueueBatchRemoveOutcome::Noop
        );
        assert_eq!(stale_idx, 2);
        assert_eq!(
            remove_indices_batch(&mut queue, &mut stale_idx, &[3, 50]),
            QueueBatchRemoveOutcome::Noop
        );
        assert_eq!(queue_ids(&queue), vec!["a", "b", "c"]);
        assert_eq!(stale_idx, 2);

        assert_eq!(
            remove_indices_batch(&mut queue, &mut stale_idx, &[2, 0, 1, 2, 99]),
            QueueBatchRemoveOutcome::QueueEmptied { removed_count: 3 }
        );
        assert!(queue.is_empty());
        assert_eq!(stale_idx, 0);
    }

    #[test]
    fn remove_indices_batch_preserves_active_and_transitions_when_active_removed() {
        let mut queue = make_queue(&["a", "b", "c", "d", "e"]);
        let mut idx = 3;
        assert_eq!(
            remove_indices_batch(&mut queue, &mut idx, &[4, 0, 2, 0, 99]),
            QueueBatchRemoveOutcome::UpdatedKeepActive { removed_count: 3 }
        );
        assert_eq!(queue_ids(&queue), vec!["b", "d"]);
        assert_eq!(idx, 1);
        assert_eq!(queue[idx].id, "d");

        let mut mid = make_queue(&["a", "b", "c", "d", "e"]);
        let mut mid_idx = 2;
        assert_eq!(
            remove_indices_batch(&mut mid, &mut mid_idx, &[0, 2, 3]),
            QueueBatchRemoveOutcome::RemovedActivePlayIndex {
                removed_count: 3,
                next_index: 1,
            }
        );
        assert_eq!(queue_ids(&mid), vec!["b", "e"]);
        assert_eq!(mid_idx, 1);
        assert_eq!(mid[mid_idx].id, "e");

        let mut tail = make_queue(&["a", "b", "c", "d"]);
        let mut tail_idx = 2;
        assert_eq!(
            remove_indices_batch(&mut tail, &mut tail_idx, &[2, 3]),
            QueueBatchRemoveOutcome::RemovedActivePlayIndex {
                removed_count: 2,
                next_index: 1,
            }
        );
        assert_eq!(queue_ids(&tail), vec!["a", "b"]);
        assert_eq!(tail_idx, 1);
        assert_eq!(tail[tail_idx].id, "b");
    }

    #[test]
    fn remove_indices_batch_exhaustive_subset_invariant() {
        let all_ids = ["t0", "t1", "t2", "t3", "t4"];
        for len in 1..=all_ids.len() {
            for cur in 0..len {
                for mask in 0..(1usize << len) {
                    let mut queue = make_queue(&all_ids[..len]);
                    let mut idx = cur;
                    let active_id = queue[cur].id.clone();

                    let mut indices: Vec<usize> =
                        (0..len).filter(|&bit| (mask & (1usize << bit)) != 0).collect();
                    if mask > 0 {
                        indices.push(len + 3);
                    }

                    let outcome = remove_indices_batch(&mut queue, &mut idx, &indices);
                    let k = mask.count_ones() as usize;
                    if k == 0 {
                        assert_eq!(outcome, QueueBatchRemoveOutcome::Noop);
                        assert_eq!(queue.len(), len);
                        assert_eq!(idx, cur);
                    } else if k == len {
                        assert_eq!(
                            outcome,
                            QueueBatchRemoveOutcome::QueueEmptied { removed_count: len }
                        );
                        assert!(queue.is_empty());
                        assert_eq!(idx, 0);
                    } else {
                        assert_eq!(queue.len(), len - k);
                        assert!(idx < queue.len());
                        let active_removed = (mask & (1usize << cur)) != 0;
                        if !active_removed {
                            assert_eq!(
                                outcome,
                                QueueBatchRemoveOutcome::UpdatedKeepActive { removed_count: k }
                            );
                            assert_eq!(queue[idx].id, active_id);
                        } else {
                            let before_mask = (1usize << cur) - 1;
                            let removed_before = (mask & before_mask).count_ones() as usize;
                            let expected_next = (cur - removed_before).min(queue.len() - 1);
                            assert_eq!(
                                outcome,
                                QueueBatchRemoveOutcome::RemovedActivePlayIndex {
                                    removed_count: k,
                                    next_index: expected_next,
                                }
                            );
                            assert_eq!(idx, expected_next);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn promote_indices_play_next_handles_noop_and_ascending_reinsertion() {
        let mut empty: Vec<LocalTrack> = Vec::new();
        let mut idx = 6;
        assert_eq!(promote_indices_play_next(&mut empty, &mut idx, &[0, 1]), 0);
        assert!(empty.is_empty());
        assert_eq!(idx, 0);

        let mut queue = make_queue(&["a", "b", "c"]);
        let mut stale_idx = 50;
        assert_eq!(promote_indices_play_next(&mut queue, &mut stale_idx, &[]), 0);
        assert_eq!(stale_idx, 2);
        assert_eq!(
            promote_indices_play_next(&mut queue, &mut stale_idx, &[2, 2, 9, 99]),
            0
        );
        assert_eq!(queue_ids(&queue), vec!["a", "b", "c"]);
        assert_eq!(stale_idx, 2);

        let mut six = make_queue(&["t0", "t1", "t2", "t3", "t4", "t5"]);
        let mut six_idx = 2;
        let moved = promote_indices_play_next(&mut six, &mut six_idx, &[5, 0, 2, 0, 42, 4]);
        assert_eq!(moved, 3);
        assert_eq!(queue_ids(&six), vec!["t1", "t2", "t0", "t4", "t5", "t3"]);
        assert_eq!(six_idx, 1);
        assert_eq!(six[six_idx].id, "t2");

        let mut tail = make_queue(&["a", "b", "c"]);
        let mut tail_idx = 2;
        assert_eq!(promote_indices_play_next(&mut tail, &mut tail_idx, &[1, 0]), 2);
        assert_eq!(queue_ids(&tail), vec!["c", "a", "b"]);
        assert_eq!(tail_idx, 0);
        assert_eq!(tail[tail_idx].id, "c");
    }

    #[test]
    fn promote_indices_play_next_exhaustive_subset_invariant() {
        let all_ids = ["t0", "t1", "t2", "t3", "t4"];
        for len in 1..=all_ids.len() {
            for cur in 0..len {
                for mask in 0..(1usize << len) {
                    let mut queue = make_queue(&all_ids[..len]);
                    let mut idx = cur;
                    let active_id = queue[cur].id.clone();

                    let indices: Vec<usize> = (0..len)
                        .rev()
                        .filter(|&bit| (mask & (1usize << bit)) != 0)
                        .collect();
                    let expected_promoted: Vec<&str> = (0..len)
                        .filter(|&bit| bit != cur && (mask & (1usize << bit)) != 0)
                        .map(|bit| all_ids[bit])
                        .collect();

                    let moved = promote_indices_play_next(&mut queue, &mut idx, &indices);
                    assert_eq!(moved, expected_promoted.len());
                    assert_eq!(queue.len(), len);
                    assert!(idx < len);
                    assert_eq!(queue[idx].id, active_id);
                    if moved > 0 {
                        let ids = queue_ids(&queue);
                        assert_eq!(
                            &ids[idx + 1..idx + 1 + moved],
                            expected_promoted.as_slice()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn deduplicate_queue_preserving_active_keeps_active_over_earlier_and_later_duplicates() {
        let mut empty: Vec<LocalTrack> = Vec::new();
        let mut idx = 7;
        assert_eq!(deduplicate_queue_preserving_active(&mut empty, &mut idx), 0);
        assert!(empty.is_empty());
        assert_eq!(idx, 0);

        let mut unique = make_queue(&["a", "b", "c"]);
        let mut stale_idx = 40;
        assert_eq!(
            deduplicate_queue_preserving_active(&mut unique, &mut stale_idx),
            0
        );
        assert_eq!(queue_ids(&unique), vec!["a", "b", "c"]);
        assert_eq!(stale_idx, 2);

        let mut queue = make_queue(&["a", "b", "a", "c", "b", "a", "c"]);
        queue[0].title = "Earlier A".to_string();
        queue[1].title = "First B".to_string();
        queue[2].title = "Active A".to_string();
        queue[3].title = "First C".to_string();
        queue[4].title = "Later B".to_string();
        queue[5].title = "Later A".to_string();
        queue[6].title = "Later C".to_string();

        let mut active_idx = 2;
        let removed = deduplicate_queue_preserving_active(&mut queue, &mut active_idx);
        assert_eq!(removed, 4);
        assert_eq!(queue_ids(&queue), vec!["b", "a", "c"]);
        assert_eq!(active_idx, 1);
        assert_eq!(queue[0].title, "First B");
        assert_eq!(queue[active_idx].title, "Active A");
        assert_eq!(queue[2].title, "First C");

        let mut all_same = make_queue(&["x", "x", "x"]);
        all_same[2].title = "Tail Active X".to_string();
        let mut same_idx = 99;
        assert_eq!(
            deduplicate_queue_preserving_active(&mut all_same, &mut same_idx),
            2
        );
        assert_eq!(queue_ids(&all_same), vec!["x"]);
        assert_eq!(same_idx, 0);
        assert_eq!(all_same[0].title, "Tail Active X");
    }

    #[test]
    fn clear_played_before_active_handles_empty_zero_and_prefix_drain() {
        let mut empty: Vec<LocalTrack> = Vec::new();
        let mut idx = 9;
        assert_eq!(clear_played_before_active(&mut empty, &mut idx), 0);
        assert!(empty.is_empty());
        assert_eq!(idx, 0);

        let mut at_start = make_queue(&["a", "b", "c"]);
        let mut start_idx = 0;
        assert_eq!(clear_played_before_active(&mut at_start, &mut start_idx), 0);
        assert_eq!(queue_ids(&at_start), vec!["a", "b", "c"]);
        assert_eq!(start_idx, 0);

        let mut single = make_queue(&["only"]);
        let mut single_stale = 99;
        assert_eq!(
            clear_played_before_active(&mut single, &mut single_stale),
            0
        );
        assert_eq!(queue_ids(&single), vec!["only"]);
        assert_eq!(single_stale, 0);

        let mut queue = make_queue(&["a", "b", "c", "d"]);
        let mut mid_idx = 2;
        assert_eq!(clear_played_before_active(&mut queue, &mut mid_idx), 2);
        assert_eq!(queue_ids(&queue), vec!["c", "d"]);
        assert_eq!(mid_idx, 0);
        assert_eq!(queue[mid_idx].id, "c");

        let mut tail = make_queue(&["a", "b", "c"]);
        let mut tail_stale = 50;
        assert_eq!(clear_played_before_active(&mut tail, &mut tail_stale), 2);
        assert_eq!(queue_ids(&tail), vec!["c"]);
        assert_eq!(tail_stale, 0);
    }

    fn make_rated_track(id: &str, format: &str, sample_rate: u32, bit_depth: u16) -> LocalTrack {
        let mut t = make_track(id);
        t.format = format.to_string();
        t.sample_rate = sample_rate;
        t.bit_depth = bit_depth;
        t
    }

    #[test]
    fn v13_clock_domain_queue_grouping_minimizes_switches_and_preserves_active_and_order() {
        // Domain classification coverage
        assert_eq!(
            classify_track_clock_domain(&make_rated_track("c1", "FLAC", 44_100, 16)),
            (0, 44_100)
        );
        assert_eq!(
            classify_track_clock_domain(&make_rated_track("c2", "WAV", 176_400, 24)),
            (0, 176_400)
        );
        assert_eq!(
            classify_track_clock_domain(&make_rated_track("c3", "FLAC", 96_000, 24)),
            (1, 96_000)
        );
        assert_eq!(
            classify_track_clock_domain(&make_rated_track("c4", "DSF", 2_822_400, 1)),
            (2, 2_822_400)
        );
        assert_eq!(
            classify_track_clock_domain(&make_rated_track("c5", "SACD DSD64", 0, 1)),
            (2, 2_822_400)
        );
        assert_eq!(
            classify_track_clock_domain(&make_rated_track("c6", "FLAC", 0, 0)),
            (3, 0)
        );

        // Edge cases: empty, single, active at tail
        let mut empty: Vec<LocalTrack> = Vec::new();
        assert_eq!(group_upcoming_by_clock_domain(&mut empty, 0), (0, 0, 0));
        assert_eq!(count_upcoming_clock_switches(&empty, 0), 0);

        let mut tail_only = vec![
            make_rated_track("p0", "FLAC", 44_100, 16),
            make_rated_track("p1", "FLAC", 96_000, 24),
        ];
        assert_eq!(group_upcoming_by_clock_domain(&mut tail_only, 1), (0, 0, 0));

        // Mixed upcoming queue: played[0], active[1], interleaved 96k/44.1k/DSD/48k/88.2k/unprobed
        let mut queue = vec![
            make_rated_track("played-96", "FLAC", 96_000, 24),
            make_rated_track("active-192", "FLAC", 192_000, 24),
            make_rated_track("u-96-a", "FLAC", 96_000, 24),
            make_rated_track("u-44-a", "FLAC", 44_100, 16),
            make_rated_track("u-dsd128", "DFF", 5_644_800, 1),
            make_rated_track("u-48-a", "WAV", 48_000, 24),
            make_rated_track("u-44-b", "FLAC", 44_100, 16),
            make_rated_track("u-dsd64", "DSF", 2_822_400, 1),
            make_rated_track("u-unprobed", "FLAC", 0, 0),
            make_rated_track("u-88", "FLAC", 88_200, 24),
            make_rated_track("u-96-b", "FLAC", 96_000, 24),
        ];

        // Upcoming switches from active[1] before grouping:
        // 192 -> 96 -> 44.1 -> DSD128 -> 48 -> 44.1 -> DSD64 -> (skip 0Hz) -> 88.2 -> 96 = 8 switches
        assert_eq!(count_upcoming_clock_switches(&queue, 1), 8);

        let (before, after, moved) = group_upcoming_by_clock_domain(&mut queue, 1);
        assert_eq!(before, 8);
        assert!(after < before);
        assert_eq!(after, 6); // 192 -> 44.1 -> 88.2 -> 48 -> 96 -> DSD64 -> DSD128 (6 transitions)
        assert!(moved > 0);

        // Played prefix and active track are 100% untouched; relative order inside same (domain, rate) is preserved!
        assert_eq!(
            queue_ids(&queue),
            vec![
                "played-96",
                "active-192",
                "u-44-a",
                "u-44-b",
                "u-88",
                "u-48-a",
                "u-96-a",
                "u-96-b",
                "u-dsd64",
                "u-dsd128",
                "u-unprobed",
            ]
        );

        // Idempotent on second call (0 slots moved)
        let (before2, after2, moved2) = group_upcoming_by_clock_domain(&mut queue, 1);
        assert_eq!(before2, 6);
        assert_eq!(after2, 6);
        assert_eq!(moved2, 0);
    }
}
