pub mod hasher;
pub mod remover;
pub mod walker;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use remover::{plan_deletions, trash_files, DeletionPlan, TrashReport};

#[derive(Debug, Error)]
pub enum DupFinderError {
    #[error("Invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("Root path does not exist: {0}")]
    RootNotFound(PathBuf),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Scan cancelled")]
    Cancelled,
}

/// Which filesystem timestamp to use when keeping/deleting oldest or newest duplicates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TimeField {
    #[default]
    Modified,
    Created,
}

/// Policy for choosing which copy to keep in each duplicate group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum KeepStrategy {
    #[default]
    Oldest,
    Newest,
    ShortestPath,
    Alphabetical,
}

/// Configuration for a duplicate scan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanConfig {
    pub roots: Vec<PathBuf>,
    pub recursive: bool,
    pub min_size: u64,
    pub max_size: Option<u64>,
    pub include_hidden: bool,
    pub verify_byte_for_byte: bool,
    pub threads: Option<usize>,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            recursive: true,
            min_size: 1,
            max_size: None,
            include_hidden: false,
            verify_byte_for_byte: false,
            threads: None,
        }
    }
}

/// Metadata for a single file in a duplicate group.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: PathBuf,
    pub size: u64,
    pub modified_ns: Option<i128>,
    pub created_ns: Option<i128>,
}

/// A set of files with identical content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateGroup {
    pub hash: String,
    pub size: u64,
    pub files: Vec<FileEntry>,
}

/// Summary statistics for a completed scan.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanStats {
    pub files_scanned: usize,
    pub total_bytes_scanned: u64,
    pub size_candidates: usize,
    pub partial_hash_candidates: usize,
    pub duplicate_groups: usize,
    pub duplicate_files: usize,
    pub wasted_bytes: u64,
    pub elapsed_ms: u128,
}

/// Complete output of a duplicate scan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanResult {
    pub groups: Vec<DuplicateGroup>,
    pub stats: ScanStats,
}

/// Progress updates emitted during a scan (for CLI progress bars or GUI status).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum ProgressEvent {
    Traversing { files_seen: usize },
    PartialHashing { completed: usize, total: usize },
    FullHashing { completed: usize, total: usize },
    Verifying { completed: usize, total: usize },
}

/// Run the 4-stage duplicate detection pipeline.
pub fn find_duplicates(
    config: &ScanConfig,
    cancel: Option<&AtomicBool>,
    on_progress: Option<&(dyn Fn(ProgressEvent) + Sync + Send)>,
) -> Result<ScanResult, DupFinderError> {
    let start = Instant::now();

    let walk = walker::walk_and_group_by_size(config, cancel, on_progress)?;
    let size_candidates: usize = walk.size_groups.iter().map(|(_, v)| v.len()).sum();

    let (groups, partial_hash_candidates) = hasher::find_duplicate_groups(
        walk.size_groups,
        config.verify_byte_for_byte,
        cancel,
        on_progress,
    )?;

    let duplicate_groups = groups.len();
    let duplicate_files: usize = groups.iter().map(|g| g.files.len().saturating_sub(1)).sum();
    let wasted_bytes: u64 = groups
        .iter()
        .map(|g| g.size.saturating_mul(g.files.len().saturating_sub(1) as u64))
        .sum();

    let stats = ScanStats {
        files_scanned: walk.files_scanned,
        total_bytes_scanned: walk.total_bytes_scanned,
        size_candidates,
        partial_hash_candidates,
        duplicate_groups,
        duplicate_files,
        wasted_bytes,
        elapsed_ms: start.elapsed().as_millis(),
    };

    Ok(ScanResult { groups, stats })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, UNIX_EPOCH};
    use tempfile::TempDir;

    fn write_bytes(path: &PathBuf, data: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, data).unwrap();
    }

    #[test]
    fn finds_duplicates_across_subfolders_by_content_not_name() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();

        let a = root.join("alpha.bin");
        let b = root.join("sub/beta.dat");
        let c = root.join("sub/deep/gamma.txt");

        write_bytes(&a, b"identical-payload-123456");
        write_bytes(&b, b"identical-payload-123456");
        write_bytes(&c, b"different-payload-123456"); // same length, different content

        let cfg = ScanConfig {
            roots: vec![root],
            recursive: true,
            ..Default::default()
        };

        let res = find_duplicates(&cfg, None, None).unwrap();
        assert_eq!(res.groups.len(), 1);
        assert_eq!(res.groups[0].files.len(), 2);
        assert_eq!(res.stats.duplicate_files, 1);
        assert_eq!(res.stats.wasted_bytes, 24);
    }

    #[test]
    fn non_recursive_ignores_subfolders() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();

        write_bytes(&root.join("top.txt"), b"same-content");
        write_bytes(&root.join("nested/sub.txt"), b"same-content");

        let cfg = ScanConfig {
            roots: vec![root],
            recursive: false,
            ..Default::default()
        };

        let res = find_duplicates(&cfg, None, None).unwrap();
        assert_eq!(res.groups.len(), 0);
    }

    #[test]
    fn detects_middle_difference_beyond_partial_hash_chunks() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();

        // > 12 KB so partial hash only samples head (4KB), middle (4KB), tail (4KB).
        // Put difference at offset 5000 (between head and middle).
        let mut data1 = vec![0xAAu8; 32 * 1024];
        let mut data2 = vec![0xAAu8; 32 * 1024];
        data2[5000] = 0xBB;

        write_bytes(&root.join("f1.bin"), &data1);
        write_bytes(&root.join("f2.bin"), &data2);

        // Also add a true duplicate of data1
        data1[0] = 0xAA;
        write_bytes(&root.join("f1_copy.bin"), &data1);

        let cfg = ScanConfig {
            roots: vec![root],
            verify_byte_for_byte: true,
            ..Default::default()
        };

        let res = find_duplicates(&cfg, None, None).unwrap();
        assert_eq!(res.groups.len(), 1);
        assert_eq!(res.groups[0].files.len(), 2);
    }

    #[test]
    fn keep_oldest_and_newest_by_modified_time() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();

        let old_file = root.join("old.txt");
        let new_file = root.join("new.txt");

        write_bytes(&old_file, b"duplicate-content");
        write_bytes(&new_file, b"duplicate-content");

        fs::File::options()
            .write(true)
            .open(&old_file)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000))
            .unwrap();
        fs::File::options()
            .write(true)
            .open(&new_file)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();

        let cfg = ScanConfig {
            roots: vec![root],
            ..Default::default()
        };
        let res = find_duplicates(&cfg, None, None).unwrap();
        assert_eq!(res.groups.len(), 1);

        let keep_oldest_plan = plan_deletions(&res.groups, KeepStrategy::Oldest, TimeField::Modified);
        assert_eq!(keep_oldest_plan[0].keep.path, old_file);
        assert_eq!(keep_oldest_plan[0].delete[0].path, new_file);

        let keep_newest_plan = plan_deletions(&res.groups, KeepStrategy::Newest, TimeField::Modified);
        assert_eq!(keep_newest_plan[0].keep.path, new_file);
        assert_eq!(keep_newest_plan[0].delete[0].path, old_file);
    }

    #[test]
    fn shortest_path_and_alphabetical_and_created_time_work() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();

        let short = root.join("z.txt");
        let long_alpha = root.join("sub/a_very_long_name.txt");

        write_bytes(&short, b"same-bytes");
        write_bytes(&long_alpha, b"same-bytes");

        let cfg = ScanConfig {
            roots: vec![root],
            ..Default::default()
        };
        let res = find_duplicates(&cfg, None, None).unwrap();
        assert_eq!(res.groups.len(), 1);

        let shortest = plan_deletions(&res.groups, KeepStrategy::ShortestPath, TimeField::Created);
        assert_eq!(shortest[0].keep.path, short);
        assert_eq!(shortest[0].delete[0].path, long_alpha);

        let alpha = plan_deletions(&res.groups, KeepStrategy::Alphabetical, TimeField::Created);
        assert_eq!(alpha[0].keep.path, long_alpha);
        assert_eq!(alpha[0].delete[0].path, short);
    }
}
