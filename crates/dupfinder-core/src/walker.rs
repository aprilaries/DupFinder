use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use jwalk::{Parallelism, WalkDir};

use crate::{DupFinderError, FileEntry, ProgressEvent, ScanConfig};

/// Convert a `SystemTime` to signed nanoseconds since the Unix epoch.
fn system_time_to_ns(time: std::time::SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

/// Extract file timestamps (`modified_ns`, `created_ns`) from metadata.
fn extract_timestamps(meta: &std::fs::Metadata) -> (Option<i128>, Option<i128>) {
    let modified_ns = meta.modified().ok().map(system_time_to_ns);
    let created_ns = meta.created().ok().map(system_time_to_ns);
    (modified_ns, created_ns)
}

/// Check if a directory entry name is hidden (starts with `.`).
fn is_hidden_name(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|s| s.starts_with('.'))
}

pub(crate) struct WalkOutput {
    pub files_scanned: usize,
    pub total_bytes_scanned: u64,
    pub size_groups: Vec<(u64, Vec<FileEntry>)>,
}

/// Traverse all configured root paths in parallel and group files by exact byte size.
/// Files with a unique size are immediately discarded.
pub(crate) fn walk_and_group_by_size(
    config: &ScanConfig,
    cancel: Option<&AtomicBool>,
    on_progress: Option<&(dyn Fn(ProgressEvent) + Sync + Send)>,
) -> Result<WalkOutput, DupFinderError> {
    if config.roots.is_empty() {
        return Err(DupFinderError::InvalidConfig(
            "At least one root directory must be provided".to_string(),
        ));
    }

    for root in &config.roots {
        if !root.exists() {
            return Err(DupFinderError::RootNotFound(root.clone()));
        }
    }

    let mut by_size: HashMap<u64, Vec<FileEntry>> = HashMap::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    #[cfg(unix)]
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();

    let mut files_scanned: usize = 0;
    let mut total_bytes_scanned: u64 = 0;

    for root in &config.roots {
        let parallelism = match config.threads {
            Some(n) if n > 0 => Parallelism::RayonNewPool(n),
            _ => Parallelism::RayonDefaultPool {
                busy_timeout: std::time::Duration::from_secs(1),
            },
        };
        let max_depth = if config.recursive { usize::MAX } else { 1 };
        let include_hidden = config.include_hidden;

        let walker = WalkDir::new(root)
            .follow_links(false)
            .skip_hidden(false)
            .max_depth(max_depth)
            .parallelism(parallelism)
            .process_read_dir(move |depth, _path, _read_dir_state, children| {
                if !include_hidden && depth.is_some() {
                    children.retain(|dir_entry_result| {
                        dir_entry_result
                            .as_ref()
                            .map(|entry| !is_hidden_name(&entry.file_name))
                            .unwrap_or(true)
                    });
                }
            });

        for entry_res in walker {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(DupFinderError::Cancelled);
            }

            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => continue,
            };

            if !entry.file_type().is_file() {
                continue;
            }

            let path = entry.path();
            if !seen_paths.insert(path.clone()) {
                continue;
            }

            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };

            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() > 1 && !seen_inodes.insert((meta.dev(), meta.ino())) {
                    // Hardlink to an already-seen inode; skip to avoid double-counting.
                    continue;
                }
            }

            let size = meta.len();
            if size < config.min_size {
                continue;
            }
            if let Some(max_size) = config.max_size {
                if size > max_size {
                    continue;
                }
            }

            files_scanned += 1;
            total_bytes_scanned = total_bytes_scanned.saturating_add(size);

            if files_scanned % 2000 == 0 {
                if let Some(cb) = on_progress {
                    cb(ProgressEvent::Traversing {
                        files_seen: files_scanned,
                    });
                }
            }

            let (modified_ns, created_ns) = extract_timestamps(&meta);
            by_size.entry(size).or_default().push(FileEntry {
                path,
                size,
                modified_ns,
                created_ns,
            });
        }
    }

    if let Some(cb) = on_progress {
        cb(ProgressEvent::Traversing {
            files_seen: files_scanned,
        });
    }

    let size_groups = by_size
        .into_iter()
        .filter(|(_, entries)| entries.len() > 1)
        .collect();

    Ok(WalkOutput {
        files_scanned,
        total_bytes_scanned,
        size_groups,
    })
}
