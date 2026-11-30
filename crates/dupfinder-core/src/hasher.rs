use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rayon::prelude::*;

use crate::{DupFinderError, DuplicateGroup, FileEntry, ProgressEvent};

const PARTIAL_CHUNK_SIZE: usize = 4096;
const FULL_BUFFER_SIZE: usize = 64 * 1024;

/// Compute a fast partial BLAKE3 hash by sampling head, middle, and tail chunks.
/// For small files (<= 12 KB), hashes the entire file.
fn compute_partial_hash(path: &Path, size: u64) -> std::io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();

    if size == 0 {
        return Ok(*hasher.finalize().as_bytes());
    }

    let mut buf = [0u8; PARTIAL_CHUNK_SIZE];
    if size <= (PARTIAL_CHUNK_SIZE as u64) * 3 {
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        return Ok(*hasher.finalize().as_bytes());
    }

    // Head
    file.read_exact(&mut buf)?;
    hasher.update(&buf);

    // Middle
    let mid_offset = (size / 2).saturating_sub((PARTIAL_CHUNK_SIZE as u64) / 2);
    file.seek(SeekFrom::Start(mid_offset))?;
    file.read_exact(&mut buf)?;
    hasher.update(&buf);

    // Tail
    let tail_offset = size - (PARTIAL_CHUNK_SIZE as u64);
    file.seek(SeekFrom::Start(tail_offset))?;
    file.read_exact(&mut buf)?;
    hasher.update(&buf);

    Ok(*hasher.finalize().as_bytes())
}

/// Compute the full BLAKE3 hash of a file using a 64 KB streaming buffer.
fn compute_full_hash(path: &Path, cancel: Option<&AtomicBool>) -> Result<[u8; 32], DupFinderError> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; FULL_BUFFER_SIZE];

    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(DupFinderError::Cancelled);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }

    Ok(*hasher.finalize().as_bytes())
}

/// Compare two files byte-for-byte.
fn files_equal_byte_for_byte(a: &Path, b: &Path) -> std::io::Result<bool> {
    let mut fa = File::open(a)?;
    let mut fb = File::open(b)?;
    let mut buf_a = vec![0u8; FULL_BUFFER_SIZE];
    let mut buf_b = vec![0u8; FULL_BUFFER_SIZE];

    loop {
        let na = fa.read(&mut buf_a)?;
        let nb = fb.read(&mut buf_b)?;
        if na != nb {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
        if buf_a[..na] != buf_b[..nb] {
            return Ok(false);
        }
    }
}

/// Run Stage 2 (partial hash), Stage 3 (full BLAKE3 hash), and optional Stage 4 (byte-for-byte).
pub(crate) fn find_duplicate_groups(
    size_groups: Vec<(u64, Vec<FileEntry>)>,
    verify_byte_for_byte: bool,
    cancel: Option<&AtomicBool>,
    on_progress: Option<&(dyn Fn(ProgressEvent) + Sync + Send)>,
) -> Result<(Vec<DuplicateGroup>, usize), DupFinderError> {
    // Flatten size-group candidates for parallel partial hashing.
    let partial_candidates: Vec<FileEntry> = size_groups
        .into_iter()
        .flat_map(|(_, entries)| entries)
        .collect();

    let total_partial = partial_candidates.len();
    let partial_done = AtomicUsize::new(0);

    let partial_results: Vec<(FileEntry, [u8; 32])> = partial_candidates
        .into_par_iter()
        .filter_map(|entry| {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return None;
            }
            let hash = compute_partial_hash(&entry.path, entry.size).ok()?;
            let done = partial_done.fetch_add(1, Ordering::Relaxed) + 1;
            if done % 200 == 0 || done == total_partial {
                if let Some(cb) = on_progress {
                    cb(ProgressEvent::PartialHashing {
                        completed: done,
                        total: total_partial,
                    });
                }
            }
            Some((entry, hash))
        })
        .collect();

    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(DupFinderError::Cancelled);
    }

    // Group by (size, partial_hash) and keep only groups with >1 file.
    let mut by_partial: HashMap<(u64, [u8; 32]), Vec<FileEntry>> = HashMap::new();
    for (entry, p_hash) in partial_results {
        by_partial
            .entry((entry.size, p_hash))
            .or_default()
            .push(entry);
    }

    let full_candidates: Vec<FileEntry> = by_partial
        .into_values()
        .filter(|group| group.len() > 1)
        .flatten()
        .collect();

    let partial_hash_candidates = full_candidates.len();
    let total_full = full_candidates.len();
    let full_done = AtomicUsize::new(0);

    let full_results: Vec<(FileEntry, [u8; 32])> = full_candidates
        .into_par_iter()
        .filter_map(|entry| {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return None;
            }
            let hash = compute_full_hash(&entry.path, cancel).ok()?;
            let done = full_done.fetch_add(1, Ordering::Relaxed) + 1;
            if done % 50 == 0 || done == total_full {
                if let Some(cb) = on_progress {
                    cb(ProgressEvent::FullHashing {
                        completed: done,
                        total: total_full,
                    });
                }
            }
            Some((entry, hash))
        })
        .collect();

    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(DupFinderError::Cancelled);
    }

    let mut by_full: HashMap<(u64, [u8; 32]), Vec<FileEntry>> = HashMap::new();
    for (entry, f_hash) in full_results {
        by_full.entry((entry.size, f_hash)).or_default().push(entry);
    }

    let mut groups: Vec<DuplicateGroup> = by_full
        .into_iter()
        .filter(|(_, entries)| entries.len() > 1)
        .map(|((size, hash), files)| DuplicateGroup {
            hash: blake3::Hash::from(hash).to_hex().to_string(),
            size,
            files,
        })
        .collect();

    if verify_byte_for_byte && !groups.is_empty() {
        let total_groups = groups.len();
        let mut verified_groups = Vec::with_capacity(total_groups);

        for (idx, group) in groups.into_iter().enumerate() {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(DupFinderError::Cancelled);
            }
            if let Some(cb) = on_progress {
                cb(ProgressEvent::Verifying {
                    completed: idx + 1,
                    total: total_groups,
                });
            }

            // Partition into exact byte-identical subgroups.
            let mut buckets: Vec<Vec<FileEntry>> = Vec::new();
            for entry in group.files {
                let mut placed = false;
                for bucket in &mut buckets {
                    if files_equal_byte_for_byte(&bucket[0].path, &entry.path).unwrap_or(false) {
                        bucket.push(entry.clone());
                        placed = true;
                        break;
                    }
                }
                if !placed {
                    buckets.push(vec![entry]);
                }
            }

            for bucket in buckets {
                if bucket.len() > 1 {
                    verified_groups.push(DuplicateGroup {
                        hash: group.hash.clone(),
                        size: group.size,
                        files: bucket,
                    });
                }
            }
        }
        groups = verified_groups;
    }

    // Sort groups by wasted space descending (largest savings first).
    groups.sort_by(|a, b| {
        let waste_a = a.size * (a.files.len() as u64 - 1);
        let waste_b = b.size * (b.files.len() as u64 - 1);
        waste_b.cmp(&waste_a).then_with(|| a.hash.cmp(&b.hash))
    });

    Ok((groups, partial_hash_candidates))
}
