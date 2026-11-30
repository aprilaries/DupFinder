import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import {
  CheckCircle2,
  Files,
  FolderPlus,
  Loader2,
  Play,
  ShieldCheck,
  Sparkles,
  Trash2,
  X,
} from "lucide-react";
import type {
  DeletionPlan,
  KeepStrategy,
  ProgressEvent,
  ScanConfig,
  ScanResult,
  TimeField,
  TrashReport,
} from "./types";

function formatBytes(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let val = bytes;
  let idx = 0;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return idx === 0 ? `${bytes} B` : `${val.toFixed(2)} ${units[idx]}`;
}

function formatNs(ns: number | null): string {
  if (ns === null) return "N/A";
  const ms = Math.floor(ns / 1_000_000);
  return new Date(ms).toLocaleString();
}

const MIN_SIZE_OPTIONS = [
  { label: "Any non-empty (1 B)", value: 1 },
  { label: "1 KB+", value: 1024 },
  { label: "100 KB+", value: 100 * 1024 },
  { label: "1 MB+", value: 1024 * 1024 },
  { label: "10 MB+", value: 10 * 1024 * 1024 },
];

export default function App() {
  const [roots, setRoots] = useState<string[]>([]);
  const [recursive, setRecursive] = useState(true);
  const [minSize, setMinSize] = useState(1);
  const [includeHidden, setIncludeHidden] = useState(false);
  const [verifyByteForByte, setVerifyByteForByte] = useState(false);

  const [strategy, setStrategy] = useState<KeepStrategy>("oldest");
  const [timeField, setTimeField] = useState<TimeField>("modified");

  const [scanning, setScanning] = useState(false);
  const [progress, setProgress] = useState<ProgressEvent | null>(null);
  const [scanResult, setScanResult] = useState<ScanResult | null>(null);
  const [trashSelection, setTrashSelection] = useState<Set<string>>(new Set());
  const [isDragging, setIsDragging] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [trashReport, setTrashReport] = useState<TrashReport | null>(null);
  const [trashing, setTrashing] = useState(false);

  const confirmDialogRef = useRef<HTMLDialogElement>(null);

  // Listen to backend scan progress events
  useEffect(() => {
    const unlistenPromise = listen<ProgressEvent>("scan-progress", (event) => {
      setProgress(event.payload);
    });
    return () => {
      unlistenPromise.then((fn) => fn());
    };
  }, []);

  // Support window drag-and-drop for folders
  useEffect(() => {
    const unlistenPromise = getCurrentWebview().onDragDropEvent((event) => {
      if (event.payload.type === "over") {
        setIsDragging(true);
      } else if (event.payload.type === "drop") {
        setIsDragging(false);
        const dropped = event.payload.paths;
        if (dropped.length > 0) {
          setRoots((prev) => Array.from(new Set([...prev, ...dropped])));
          setErrorMsg(null);
        }
      } else {
        setIsDragging(false);
      }
    });
    return () => {
      unlistenPromise.then((fn) => fn());
    };
  }, []);

  // Recompute default KEEP / TRASH selection whenever groups, strategy, or timeField changes
  const applyDeletionPlan = useCallback(
    async (
      groups: ScanResult["groups"],
      nextStrategy: KeepStrategy,
      nextTimeField: TimeField
    ) => {
      if (groups.length === 0) {
        setTrashSelection(new Set());
        return;
      }
      const plans = await invoke<DeletionPlan[]>("compute_deletion_plan", {
        groups,
        strategy: nextStrategy,
        timeField: nextTimeField,
      });
      const toDelete = new Set<string>();
      for (const plan of plans) {
        for (const f of plan.delete) {
          toDelete.add(f.path);
        }
      }
      setTrashSelection(toDelete);
    },
    []
  );

  useEffect(() => {
    if (scanResult && scanResult.groups.length > 0) {
      void applyDeletionPlan(scanResult.groups, strategy, timeField);
    }
  }, [scanResult, strategy, timeField, applyDeletionPlan]);

  const handleAddFolder = async () => {
    const selected = await open({
      directory: true,
      multiple: true,
      title: "Select folders to scan for duplicates",
    });
    if (!selected) return;
    const paths = Array.isArray(selected) ? selected : [selected];
    setRoots((prev) => Array.from(new Set([...prev, ...paths])));
    setErrorMsg(null);
  };

  const handleRemoveRoot = (path: string) => {
    setRoots((prev) => prev.filter((p) => p !== path));
  };

  const handleScan = async () => {
    if (roots.length === 0 || scanning) return;
    setErrorMsg(null);
    setTrashReport(null);
    setProgress(null);
    setScanning(true);

    const config: ScanConfig = {
      roots,
      recursive,
      min_size: minSize,
      max_size: null,
      include_hidden: includeHidden,
      verify_byte_for_byte: verifyByteForByte,
      threads: null,
    };

    try {
      const res = await invoke<ScanResult>("scan_duplicates", { config });
      setScanResult(res);
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setScanning(false);
      setProgress(null);
    }
  };

  const handleCancelScan = async () => {
    await invoke("cancel_scan");
  };

  const toggleFileTrash = (path: string) => {
    setTrashSelection((prev) => {
      const next = new Set(prev);
      if (next.has(path)) {
        next.delete(path);
      } else {
        next.add(path);
      }
      return next;
    });
  };

  const selectedBytes = useMemo(() => {
    if (!scanResult) return 0;
    let total = 0;
    for (const group of scanResult.groups) {
      for (const file of group.files) {
        if (trashSelection.has(file.path)) {
          total += file.size;
        }
      }
    }
    return total;
  }, [scanResult, trashSelection]);

  const executeTrash = async () => {
    if (trashSelection.size === 0 || trashing) return;
    setTrashing(true);
    setErrorMsg(null);
    try {
      const paths = Array.from(trashSelection);
      const report = await invoke<TrashReport>("trash_selected_files", { paths });
      setTrashReport(report);

      // Remove successfully trashed files from current view
      const trashedSet = new Set(report.trashed);
      setScanResult((prev) => {
        if (!prev) return null;
        const remainingGroups = prev.groups
          .map((g) => ({
            ...g,
            files: g.files.filter((f) => !trashedSet.has(f.path)),
          }))
          .filter((g) => g.files.length > 1);
        return { ...prev, groups: remainingGroups };
      });
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setTrashing(false);
    }
  };

  const handleDialogClose = () => {
    const dialog = confirmDialogRef.current;
    if (!dialog) return;
    const action = dialog.returnValue;
    dialog.returnValue = "";
    if (action === "confirm") {
      void executeTrash();
    }
  };

  const progressText = useMemo(() => {
    if (!progress) return "Starting scan...";
    switch (progress.stage) {
      case "traversing":
        return `Traversing folders... ${progress.files_seen.toLocaleString()} files found`;
      case "partial_hashing":
        return `Partial BLAKE3 hashing... ${progress.completed}/${progress.total}`;
      case "full_hashing":
        return `Full BLAKE3 hashing... ${progress.completed}/${progress.total}`;
      case "verifying":
        return `Verifying byte-for-byte... ${progress.completed}/${progress.total}`;
    }
  }, [progress]);

  return (
    <div className="min-h-screen flex flex-col bg-zinc-950 text-zinc-100">
      {/* Header */}
      <header className="border-b border-zinc-800/80 bg-zinc-900/60 backdrop-blur-md px-6 py-4 flex items-center justify-between gap-4">
        <div className="flex items-center gap-3">
          <div className="h-9 w-9 rounded-xl bg-indigo-500/15 border border-indigo-500/30 flex items-center justify-center text-indigo-400">
            <Sparkles className="w-5 h-5" />
          </div>
          <div>
            <h1 className="text-lg font-semibold tracking-tight leading-none">
              DupFinder
            </h1>
            <p className="text-xs text-zinc-400 mt-1">
              Ultra-fast BLAKE3 content deduplication • Trash-only safety
            </p>
          </div>
        </div>

        <div className="flex items-center gap-2.5">
          <button
            type="button"
            onClick={() => void handleAddFolder()}
            disabled={scanning}
            className="inline-flex items-center gap-2 px-3.5 py-2 rounded-lg text-sm font-medium bg-zinc-800 hover:bg-zinc-700 disabled:opacity-50 transition-colors cursor-pointer"
          >
            <FolderPlus className="w-4 h-4 text-indigo-400" />
            Add Folder
          </button>

          {scanning ? (
            <button
              type="button"
              onClick={() => void handleCancelScan()}
              className="inline-flex items-center gap-2 px-4 py-2 rounded-lg text-sm font-medium bg-rose-600 hover:bg-rose-500 text-white transition-colors cursor-pointer"
            >
              <X className="w-4 h-4" />
              Cancel
            </button>
          ) : (
            <button
              type="button"
              onClick={() => void handleScan()}
              disabled={roots.length === 0}
              className="inline-flex items-center gap-2 px-4 py-2 rounded-lg text-sm font-medium bg-indigo-600 hover:bg-indigo-500 disabled:opacity-40 disabled:cursor-not-allowed text-white transition-colors cursor-pointer"
            >
              <Play className="w-4 h-4 fill-current" />
              Scan Now
            </button>
          )}
        </div>
      </header>

      {/* Main Content */}
      <main className="flex-1 p-6 max-w-6xl w-full mx-auto flex flex-col gap-5">
        {/* Folder Drop Zone & Selected Folders */}
        <section
          className={`rounded-xl border transition-colors p-4 ${
            isDragging
              ? "border-indigo-400 bg-indigo-500/10"
              : "border-zinc-800 bg-zinc-900/50"
          }`}
        >
          <div className="flex flex-wrap items-center justify-between gap-2 mb-3">
            <span className="text-xs font-medium uppercase tracking-wider text-zinc-400">
              Target Folders ({roots.length})
            </span>
            <span className="text-xs text-zinc-500">
              Drag & drop folders anywhere in this window
            </span>
          </div>

          {roots.length === 0 ? (
            <div className="py-6 text-center text-sm text-zinc-400 border border-dashed border-zinc-800 rounded-lg">
              Click <strong className="text-zinc-200">Add Folder</strong> or drop folders here to begin.
            </div>
          ) : (
            <div className="flex flex-wrap gap-2">
              {roots.map((path) => (
                <span
                  key={path}
                  className="inline-flex items-center gap-2 px-3 py-1.5 rounded-lg bg-zinc-800/90 border border-zinc-700/70 text-xs text-zinc-200"
                >
                  <span className="truncate max-w-md" title={path}>
                    {path}
                  </span>
                  <button
                    type="button"
                    aria-label={`Remove ${path}`}
                    onClick={() => handleRemoveRoot(path)}
                    disabled={scanning}
                    className="text-zinc-400 hover:text-zinc-100 disabled:opacity-40 cursor-pointer"
                  >
                    <X className="w-3.5 h-3.5" />
                  </button>
                </span>
              ))}
            </div>
          )}

          {/* Scan Options */}
          <div className="mt-4 pt-3.5 border-t border-zinc-800/80 flex flex-wrap items-center gap-x-6 gap-y-2.5 text-sm">
            <label className="inline-flex items-center gap-2 text-zinc-300 cursor-pointer select-none">
              <input
                type="checkbox"
                checked={recursive}
                onChange={(e) => setRecursive(e.target.checked)}
                disabled={scanning}
                className="accent-indigo-500 rounded"
              />
              Include subfolders
            </label>

            <label className="inline-flex items-center gap-2 text-zinc-300 cursor-pointer select-none">
              <input
                type="checkbox"
                checked={verifyByteForByte}
                onChange={(e) => setVerifyByteForByte(e.target.checked)}
                disabled={scanning}
                className="accent-indigo-500 rounded"
              />
              Byte-for-byte verify
            </label>

            <label className="inline-flex items-center gap-2 text-zinc-300 cursor-pointer select-none">
              <input
                type="checkbox"
                checked={includeHidden}
                onChange={(e) => setIncludeHidden(e.target.checked)}
                disabled={scanning}
                className="accent-indigo-500 rounded"
              />
              Include hidden files
            </label>

            <label className="inline-flex items-center gap-2 text-zinc-300">
              <span className="text-zinc-400">Min size:</span>
              <select
                value={minSize}
                onChange={(e) => setMinSize(Number(e.target.value))}
                disabled={scanning}
                className="bg-zinc-800 border border-zinc-700 rounded-md px-2.5 py-1 text-xs text-zinc-100"
              >
                {MIN_SIZE_OPTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </label>
          </div>
        </section>

        {/* Live Progress */}
        {scanning && (
          <section className="rounded-xl border border-indigo-500/30 bg-indigo-500/10 px-4 py-3 flex items-center gap-3">
            <Loader2 className="w-5 h-5 text-indigo-400 animate-spin shrink-0" />
            <span className="text-sm text-indigo-100 font-medium">
              {progressText}
            </span>
          </section>
        )}

        {/* Error Banner */}
        {errorMsg && (
          <section className="rounded-xl border border-rose-500/40 bg-rose-500/10 px-4 py-3 text-sm text-rose-200">
            {errorMsg}
          </section>
        )}

        {/* Trash Completion Banner */}
        {trashReport && (
          <section className="rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-4 py-3 flex items-center gap-3 text-sm text-emerald-200">
            <CheckCircle2 className="w-5 h-5 text-emerald-400 shrink-0" />
            <span>
              Moved <strong>{trashReport.trashed.length}</strong> file(s) to the
              OS Trash
              {trashReport.failed.length > 0
                ? ` (${trashReport.failed.length} failed)`
                : "."}
            </span>
          </section>
        )}

        {/* Scan Results */}
        {scanResult && !scanning && (
          <>
            {/* Stats + Retention Policy Toolbar */}
            <section className="rounded-xl border border-zinc-800 bg-zinc-900/60 p-4 flex flex-wrap items-center justify-between gap-4">
              <div className="flex flex-wrap items-center gap-5 text-sm">
                <div>
                  <div className="text-xs text-zinc-400">Scanned</div>
                  <div className="font-semibold text-zinc-100">
                    {scanResult.stats.files_scanned.toLocaleString()} files (
                    {formatBytes(scanResult.stats.total_bytes_scanned)})
                  </div>
                </div>
                <div>
                  <div className="text-xs text-zinc-400">Duplicate Groups</div>
                  <div className="font-semibold text-zinc-100">
                    {scanResult.groups.length.toLocaleString()}
                  </div>
                </div>
                <div>
                  <div className="text-xs text-zinc-400">Scan Time</div>
                  <div className="font-semibold text-zinc-100">
                    {scanResult.stats.elapsed_ms} ms
                  </div>
                </div>
              </div>

              {scanResult.groups.length > 0 && (
                <div className="flex flex-wrap items-center gap-3">
                  <label className="inline-flex items-center gap-2 text-xs text-zinc-300">
                    <span className="text-zinc-400">Keep:</span>
                    <select
                      value={strategy}
                      onChange={(e) =>
                        setStrategy(e.target.value as KeepStrategy)
                      }
                      className="bg-zinc-800 border border-zinc-700 rounded-lg px-2.5 py-1.5 text-xs text-zinc-100"
                    >
                      <option value="oldest">Oldest (trash newer)</option>
                      <option value="newest">Newest (trash older)</option>
                      <option value="shortest_path">Shortest path</option>
                      <option value="alphabetical">Alphabetical first</option>
                    </select>
                  </label>

                  {(strategy === "oldest" || strategy === "newest") && (
                    <label className="inline-flex items-center gap-2 text-xs text-zinc-300">
                      <span className="text-zinc-400">By:</span>
                      <select
                        value={timeField}
                        onChange={(e) =>
                          setTimeField(e.target.value as TimeField)
                        }
                        className="bg-zinc-800 border border-zinc-700 rounded-lg px-2.5 py-1.5 text-xs text-zinc-100"
                      >
                        <option value="modified">Modified time</option>
                        <option value="created">Creation time</option>
                      </select>
                    </label>
                  )}

                  <button
                    type="button"
                    disabled={trashSelection.size === 0 || trashing}
                    onClick={() => confirmDialogRef.current?.showModal()}
                    className="inline-flex items-center gap-2 px-3.5 py-1.5 rounded-lg text-xs font-semibold bg-rose-600 hover:bg-rose-500 disabled:opacity-40 disabled:cursor-not-allowed text-white transition-colors cursor-pointer"
                  >
                    <Trash2 className="w-3.5 h-3.5" />
                    Move {trashSelection.size} to Trash (
                    {formatBytes(selectedBytes)})
                  </button>
                </div>
              )}
            </section>

            {/* Groups List */}
            {scanResult.groups.length === 0 ? (
              <div className="rounded-xl border border-zinc-800 bg-zinc-900/40 p-10 text-center text-sm text-zinc-400 flex flex-col items-center gap-2">
                <ShieldCheck className="w-8 h-8 text-emerald-400" />
                <p className="text-zinc-200 font-medium">
                  No duplicate files remaining
                </p>
                <p>All files in the scanned folders have unique content.</p>
              </div>
            ) : (
              <div className="flex flex-col gap-3">
                {scanResult.groups.map((group) => (
                  <div
                    key={group.hash}
                    className="rounded-xl border border-zinc-800 bg-zinc-900/40 overflow-hidden"
                  >
                    <div className="px-4 py-2.5 bg-zinc-900/80 border-b border-zinc-800/80 flex items-center justify-between text-xs text-zinc-400">
                      <span className="inline-flex items-center gap-2 font-medium text-zinc-200">
                        <Files className="w-3.5 h-3.5 text-indigo-400" />
                        {formatBytes(group.size)} each • {group.files.length}{" "}
                        copies
                      </span>
                      <span className="font-mono text-[11px] text-zinc-500">
                        BLAKE3 {group.hash.slice(0, 14)}…
                      </span>
                    </div>

                    <div className="divide-y divide-zinc-800/60">
                      {group.files.map((file) => {
                        const isTrashed = trashSelection.has(file.path);
                        return (
                          <button
                            key={file.path}
                            type="button"
                            onClick={() => toggleFileTrash(file.path)}
                            className="w-full text-left px-4 py-2.5 flex items-center justify-between gap-4 hover:bg-zinc-800/40 transition-colors cursor-pointer"
                          >
                            <div className="min-w-0 flex-1">
                              <div className="text-sm text-zinc-100 truncate">
                                {file.path}
                              </div>
                              <div className="text-[11px] text-zinc-500 mt-0.5 flex flex-wrap gap-x-4">
                                <span>
                                  Modified: {formatNs(file.modified_ns)}
                                </span>
                                <span>
                                  Created: {formatNs(file.created_ns)}
                                </span>
                              </div>
                            </div>

                            <span
                              className={`shrink-0 px-2.5 py-1 rounded-md text-[11px] font-semibold tracking-wide ${
                                isTrashed
                                  ? "bg-rose-500/15 text-rose-300 border border-rose-500/30"
                                  : "bg-emerald-500/15 text-emerald-300 border border-emerald-500/30"
                              }`}
                            >
                              {isTrashed ? "TRASH" : "KEEP"}
                            </span>
                          </button>
                        );
                      })}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </>
        )}
      </main>

      {/* Native Modal Confirmation Dialog (Trash-only) */}
      <dialog
        ref={confirmDialogRef}
        aria-labelledby="confirm-trash-title"
        onClose={handleDialogClose}
        className="m-auto rounded-2xl border border-zinc-700 bg-zinc-900 text-zinc-100 p-6 max-w-md w-[calc(100%-2rem)] shadow-2xl"
      >
        <h2 id="confirm-trash-title" className="text-base font-semibold">
          Move {trashSelection.size} duplicate file(s) to Trash?
        </h2>
        <p className="text-sm text-zinc-400 mt-2">
          This will reclaim{" "}
          <strong className="text-zinc-200">{formatBytes(selectedBytes)}</strong>{" "}
          by moving the selected files to your OS Trash / Recycle Bin. Files are
          never permanently deleted.
        </p>

        <form method="dialog" className="mt-5 flex justify-end gap-2.5">
          <button
            value="cancel"
            autoFocus
            className="px-4 py-2 rounded-lg text-sm font-medium bg-zinc-800 hover:bg-zinc-700 text-zinc-200 cursor-pointer"
          >
            Cancel
          </button>
          <button
            value="confirm"
            className="px-4 py-2 rounded-lg text-sm font-medium bg-rose-600 hover:bg-rose-500 text-white cursor-pointer"
          >
            Move to Trash
          </button>
        </form>
      </dialog>
    </div>
  );
}
