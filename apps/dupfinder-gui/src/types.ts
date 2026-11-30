export type TimeField = "modified" | "created";
export type KeepStrategy = "oldest" | "newest" | "shortest_path" | "alphabetical";

export interface ScanConfig {
  roots: string[];
  recursive: boolean;
  min_size: number;
  max_size: number | null;
  include_hidden: boolean;
  verify_byte_for_byte: boolean;
  threads: number | null;
}

export interface FileEntry {
  path: string;
  size: number;
  modified_ns: number | null;
  created_ns: number | null;
}

export interface DuplicateGroup {
  hash: string;
  size: number;
  files: FileEntry[];
}

export interface ScanStats {
  files_scanned: number;
  total_bytes_scanned: number;
  size_candidates: number;
  partial_hash_candidates: number;
  duplicate_groups: number;
  duplicate_files: number;
  wasted_bytes: number;
  elapsed_ms: number;
}

export interface ScanResult {
  groups: DuplicateGroup[];
  stats: ScanStats;
}

export interface DeletionPlan {
  hash: string;
  size: number;
  keep: FileEntry;
  delete: FileEntry[];
}

export interface TrashReport {
  trashed: string[];
  failed: [string, string][];
}

export type ProgressEvent =
  | { stage: "traversing"; files_seen: number }
  | { stage: "partial_hashing"; completed: number; total: number }
  | { stage: "full_hashing"; completed: number; total: number }
  | { stage: "verifying"; completed: number; total: number };
