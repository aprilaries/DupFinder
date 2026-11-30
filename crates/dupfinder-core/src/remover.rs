use std::cmp::Ordering;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{DuplicateGroup, FileEntry, KeepStrategy, TimeField};

/// Planned action for a single duplicate group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletionPlan {
    pub hash: String,
    pub size: u64,
    pub keep: FileEntry,
    pub delete: Vec<FileEntry>,
}

/// Result of moving duplicate files to the OS Trash / Recycle Bin.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrashReport {
    pub trashed: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
}

/// Pick the timestamp for sorting according to `TimeField`, falling back to `modified_ns`
/// if `created_ns` is unavailable on the current filesystem.
fn effective_timestamp(entry: &FileEntry, time_field: TimeField) -> Option<i128> {
    match time_field {
        TimeField::Modified => entry.modified_ns,
        TimeField::Created => entry.created_ns.or(entry.modified_ns),
    }
}

fn compare_entries(
    a: &FileEntry,
    b: &FileEntry,
    strategy: KeepStrategy,
    time_field: TimeField,
) -> Ordering {
    match strategy {
        KeepStrategy::Oldest => {
            match (
                effective_timestamp(a, time_field),
                effective_timestamp(b, time_field),
            ) {
                (Some(ta), Some(tb)) => ta.cmp(&tb).then_with(|| a.path.cmp(&b.path)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => a.path.cmp(&b.path),
            }
        }
        KeepStrategy::Newest => {
            match (
                effective_timestamp(a, time_field),
                effective_timestamp(b, time_field),
            ) {
                (Some(ta), Some(tb)) => tb.cmp(&ta).then_with(|| a.path.cmp(&b.path)),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => a.path.cmp(&b.path),
            }
        }
        KeepStrategy::ShortestPath => {
            let la = a.path.as_os_str().len();
            let lb = b.path.as_os_str().len();
            la.cmp(&lb).then_with(|| a.path.cmp(&b.path))
        }
        KeepStrategy::Alphabetical => a.path.cmp(&b.path),
    }
}

/// Generate a deletion plan for each duplicate group, selecting 1 file to keep
/// and marking the remaining copies to be moved to the OS Trash.
pub fn plan_deletions(
    groups: &[DuplicateGroup],
    strategy: KeepStrategy,
    time_field: TimeField,
) -> Vec<DeletionPlan> {
    groups
        .iter()
        .filter(|g| g.files.len() > 1)
        .map(|group| {
            let mut sorted = group.files.clone();
            sorted.sort_by(|a, b| compare_entries(a, b, strategy, time_field));
            let keep = sorted.remove(0);
            DeletionPlan {
                hash: group.hash.clone(),
                size: group.size,
                keep,
                delete: sorted,
            }
        })
        .collect()
}

/// Move the given files to the OS Trash / Recycle Bin.
/// Never permanently deletes files.
pub fn trash_files(paths: &[PathBuf]) -> TrashReport {
    let mut report = TrashReport::default();
    if paths.is_empty() {
        return report;
    }

    // Try batch trash first for speed; if that fails, fall back per-file so partial
    // successes are accurately reported.
    if trash::delete_all(paths).is_ok() {
        report.trashed.extend(paths.iter().cloned());
        return report;
    }

    for path in paths {
        match trash::delete(path) {
            Ok(()) => report.trashed.push(path.clone()),
            Err(err) => report.failed.push((path.clone(), err.to_string())),
        }
    }

    report
}
