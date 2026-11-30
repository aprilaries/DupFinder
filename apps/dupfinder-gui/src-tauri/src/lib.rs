use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use dupfinder_core::{
    find_duplicates, plan_deletions, trash_files, DeletionPlan, DuplicateGroup, KeepStrategy,
    ScanConfig, ScanResult, TimeField, TrashReport,
};
use tauri::{AppHandle, Emitter, State};

struct AppState {
    cancel_flag: Arc<AtomicBool>,
}

#[tauri::command]
async fn scan_duplicates(
    app: AppHandle,
    state: State<'_, AppState>,
    config: ScanConfig,
) -> Result<ScanResult, String> {
    state.cancel_flag.store(false, Ordering::Relaxed);
    let cancel = Arc::clone(&state.cancel_flag);

    tokio::task::spawn_blocking(move || {
        find_duplicates(
            &config,
            Some(cancel.as_ref()),
            Some(&|ev| {
                let _ = app.emit("scan-progress", ev);
            }),
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("Scan task failed: {e}"))?
}

#[tauri::command]
fn cancel_scan(state: State<'_, AppState>) {
    state.cancel_flag.store(true, Ordering::Relaxed);
}

#[tauri::command]
fn compute_deletion_plan(
    groups: Vec<DuplicateGroup>,
    strategy: KeepStrategy,
    time_field: TimeField,
) -> Vec<DeletionPlan> {
    plan_deletions(&groups, strategy, time_field)
}

#[tauri::command]
async fn trash_selected_files(paths: Vec<PathBuf>) -> Result<TrashReport, String> {
    tokio::task::spawn_blocking(move || trash_files(&paths))
        .await
        .map_err(|e| format!("Trash task failed: {e}"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            cancel_flag: Arc::new(AtomicBool::new(false)),
        })
        .invoke_handler(tauri::generate_handler![
            scan_duplicates,
            cancel_scan,
            compute_deletion_plan,
            trash_selected_files
        ])
        .run(tauri::generate_context!())
        .expect("error while running DupFinder");
}
