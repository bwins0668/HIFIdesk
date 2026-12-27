//! Pure-Rust Playback Queue Operations maintaining exact `queue_index` invariance.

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

/// Move a track from `from_idx` to `to_idx` while keeping `*queue_index` pinned to the active track.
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
