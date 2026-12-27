use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};

use crate::audio::scanner::{probe_audio_file, AudioFileMeta};

/// Summary returned after pruning missing folders and tracks from the local SQLite library.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryPruneResult {
    pub removed_albums: u32,
    pub removed_tracks: u32,
}

/// Probe a batch of uncached audio files in parallel using scoped OS threads.
///
/// Worker count is clamped to `1..=6` (and capped to `paths.len()`) so I/O stays
/// saturated without thrashing mechanical drives or starving audio playback.
/// Aborts cleanly before starting additional files whenever `cancel_flag` becomes `true`.
pub fn parallel_probe_uncached_files(
    paths: &[PathBuf],
    cancel_flag: &AtomicBool,
    worker_count: usize,
) -> HashMap<PathBuf, AudioFileMeta> {
    if paths.is_empty() || cancel_flag.load(Ordering::Relaxed) {
        return HashMap::new();
    }

    let threads = worker_count.clamp(1, 6).min(paths.len());
    let next_index = AtomicUsize::new(0);

    let per_worker_results: Vec<Vec<(PathBuf, AudioFileMeta)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let next_index_ref = &next_index;
            handles.push(scope.spawn(move || {
                let mut local = Vec::new();
                loop {
                    if cancel_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next_index_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= paths.len() {
                        break;
                    }
                    let path = &paths[idx];
                    let meta = probe_audio_file(path, false);
                    local.push((path.clone(), meta));
                }
                local
            }));
        }

        let mut collected = Vec::with_capacity(threads);
        for handle in handles {
            if let Ok(chunk) = handle.join() {
                collected.push(chunk);
            }
        }
        collected
    });

    let total_probed: usize = per_worker_results.iter().map(Vec::len).sum();
    let mut results = HashMap::with_capacity(total_probed);
    for chunk in per_worker_results {
        for (path, meta) in chunk {
            results.insert(path, meta);
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn write_minimal_flac(path: &Path) {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"fLaC");
        buf.push(0x80);
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let packed: u64 =
            ((96_000u64 & 0xF_FFFF) << 44) | (1u64 << 41) | ((23u64 & 0x1F) << 36) | 96_000;
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]);
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn library_prune_result_serializes_camel_case() {
        let res = LibraryPruneResult {
            removed_albums: 2,
            removed_tracks: 15,
        };
        let json = serde_json::to_string(&res).unwrap();
        assert!(json.contains("\"removedAlbums\":2"));
        assert!(json.contains("\"removedTracks\":15"));
    }

    #[test]
    fn parallel_probe_probes_all_files_and_respects_cancel() {
        let tmp = TempDir::new().unwrap();
        let mut paths = Vec::new();
        for idx in 1..=10u32 {
            let p = tmp.path().join(format!("{idx:02} - Track {idx}.flac"));
            write_minimal_flac(&p);
            paths.push(p);
        }

        let cancel = AtomicBool::new(false);
        let empty = parallel_probe_uncached_files(&[], &cancel, 4);
        assert!(empty.is_empty());

        let probed = parallel_probe_uncached_files(&paths, &cancel, 12);
        assert_eq!(probed.len(), paths.len());
        for p in &paths {
            let meta = probed.get(p).expect("every track should be probed");
            assert_eq!(meta.format, "FLAC");
            assert_eq!(meta.sample_rate, 96_000);
            assert_eq!(meta.bit_depth, 24);
            assert!(meta.embedded_cover.is_none());
        }

        let single = parallel_probe_uncached_files(&paths[..2], &cancel, 0);
        assert_eq!(single.len(), 2);

        cancel.store(true, Ordering::Relaxed);
        let aborted = parallel_probe_uncached_files(&paths, &cancel, 4);
        assert!(aborted.is_empty());
    }

    #[test]
    fn parallel_probe_handles_rf64_and_odd_chunk_wav_cleanly() {
        let tmp = TempDir::new().unwrap();
        let rf64_path = tmp.path().join("parallel_rf64.wav");
        let frames_64: u64 = 960_000_000; // 10,000s at 96kHz (> 5.7 GB virtual RF64)
        let data_bytes_64: u64 = frames_64 * 6;
        let mut rf64 = Vec::new();
        rf64.extend_from_slice(b"RF64");
        rf64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        rf64.extend_from_slice(b"WAVE");
        rf64.extend_from_slice(b"ds64");
        rf64.extend_from_slice(&28u32.to_le_bytes());
        rf64.extend_from_slice(&(data_bytes_64 + 80).to_le_bytes());
        rf64.extend_from_slice(&data_bytes_64.to_le_bytes());
        rf64.extend_from_slice(&frames_64.to_le_bytes());
        rf64.extend_from_slice(&0u32.to_le_bytes());
        rf64.extend_from_slice(b"JUNK");
        rf64.extend_from_slice(&3u32.to_le_bytes());
        rf64.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0x00]); // 3-byte odd chunk + 1 pad byte
        rf64.extend_from_slice(b"fmt ");
        rf64.extend_from_slice(&16u32.to_le_bytes());
        rf64.extend_from_slice(&1u16.to_le_bytes());
        rf64.extend_from_slice(&2u16.to_le_bytes());
        rf64.extend_from_slice(&96_000u32.to_le_bytes());
        rf64.extend_from_slice(&(96_000u32 * 6).to_le_bytes());
        rf64.extend_from_slice(&6u16.to_le_bytes());
        rf64.extend_from_slice(&24u16.to_le_bytes());
        rf64.extend_from_slice(b"data");
        rf64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        rf64.extend_from_slice(&[0u8; 12]);
        fs::write(&rf64_path, &rf64).unwrap();

        let cancel = AtomicBool::new(false);
        let res = parallel_probe_uncached_files(std::slice::from_ref(&rf64_path), &cancel, 2);
        let meta = res.get(&rf64_path).expect("probed RF64");
        assert_eq!(meta.format, "WAV");
        assert_eq!(meta.sample_rate, 96_000);
        assert_eq!(meta.bit_depth, 24);
        assert!((meta.duration_secs - 10_000.0).abs() < 1e-3);
    }
}
