use crate::audio::{
    is_audio_path, read_cover_artwork, read_cover_thumbnail, read_image_data_url, read_image_preview,
    read_track, save_tags, write_image_data_url, ArtworkMode,
};
use crate::batch::{generate_rename_previews, CharacterMappingRule, RenamePreview};
use crate::config as app_config;
use crate::config::{DesktopSettings, PluginBackup};
use crate::database::IndexedTrack;
use crate::models::{
    ArtistSplitConfig, AudioTrack, BatchTask, BatchTaskItem, CleanupMissingTracksResult, CustomTag,
    LibraryFolder, LyricLineMatch, ReplayGainAnalysis, ReplayGainProgress, ScanProgress,
    StorageInfo, TagUpdate, TrackCover,
};
use crate::path_access;
use crate::paths::resolve_data_paths;
use crate::plugins::installer as plugin_installer;
use crate::plugins::manifest::{PluginInstallPreview, PluginInstallResult, SourcePlugin};
use crate::plugins::runtime as plugin_runtime;
use crate::replay_gain::analyze_track;

use crate::AppState;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};
use walkdir::WalkDir;

const SCAN_PROGRESS_EVENT: &str = "library-scan-progress";
const REPLAY_GAIN_PROGRESS_EVENT: &str = "replay-gain-progress";
static NEXT_SCAN_ID: AtomicU64 = AtomicU64::new(1);

#[tauri::command]
pub(crate) async fn load_source_plugins(
    app: AppHandle,
    state: State<'_, AppState>,
    locale: Option<String>,
) -> Result<Vec<SourcePlugin>, String> {
    let operation = crate::logging::Operation::new(
        "plugins",
        "load_source_plugins",
        serde_json::json!({}),
        log::Level::Debug,
    );
    let result = async {
        let paths = resolve_data_paths(&app)?;
        plugin_installer::load_plugins(&state.database, &paths.plugins, locale.as_deref()).await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn install_source_plugin_archive(
    app: AppHandle,
    state: State<'_, AppState>,
    archive_path: String,
    allow_downgrade: bool,
    selected_roots: Option<Vec<String>>,
    locale: Option<String>,
) -> Result<PluginInstallResult, String> {
    let operation = crate::logging::Operation::new(
        "plugins",
        "install_source_plugin_archive",
        serde_json::json!({"path":archive_path,"allowDowngrade":allow_downgrade}),
        log::Level::Info,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&archive_path)).await?;
        let paths = resolve_data_paths(&app)?;
        plugin_installer::install_archive(
            &state.database,
            &paths.plugins,
            Path::new(&archive_path),
            allow_downgrade,
            selected_roots,
            locale.as_deref(),
        )
        .await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn preview_source_plugin_archive(
    app: AppHandle,
    state: State<'_, AppState>,
    archive_path: String,
) -> Result<PluginInstallPreview, String> {
    let operation = crate::logging::Operation::new(
        "plugins",
        "preview_source_plugin_archive",
        serde_json::json!({"path":archive_path}),
        log::Level::Debug,
    );
    let result = async {
        let paths = resolve_data_paths(&app)?;
        plugin_installer::preview_archive(&state.database, &paths.plugins, Path::new(&archive_path))
            .await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn set_plugin_source_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    plugin_id: String,
    source_kind: String,
    enabled: bool,
    locale: Option<String>,
) -> Result<Vec<SourcePlugin>, String> {
    let operation = crate::logging::Operation::new(
        "plugins",
        "set_plugin_source_enabled",
        serde_json::json!({"pluginId":plugin_id,"sourceKind":source_kind,"enabled":enabled}),
        log::Level::Info,
    );
    let result = async {
        let paths = resolve_data_paths(&app)?;
        plugin_installer::set_source_enabled(
            &state.database,
            &paths.plugins,
            &plugin_id,
            &source_kind,
            enabled,
            locale.as_deref(),
        )
        .await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn reorder_plugin_sources(
    app: AppHandle,
    state: State<'_, AppState>,
    source_kind: String,
    plugin_ids: Vec<String>,
    locale: Option<String>,
) -> Result<Vec<SourcePlugin>, String> {
    let operation = crate::logging::Operation::new(
        "plugins",
        "reorder_plugin_sources",
        serde_json::json!({"sourceKind":source_kind,"count":plugin_ids.len()}),
        log::Level::Info,
    );
    let result = async {
        let paths = resolve_data_paths(&app)?;
        plugin_installer::reorder_sources(
            &state.database,
            &paths.plugins,
            &source_kind,
            plugin_ids,
            locale.as_deref(),
        )
        .await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn set_source_plugin_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    plugin_id: String,
    enabled: bool,
    locale: Option<String>,
) -> Result<Vec<SourcePlugin>, String> {
    let operation = crate::logging::Operation::new(
        "plugins",
        "set_source_plugin_enabled",
        serde_json::json!({"pluginId":plugin_id,"enabled":enabled}),
        log::Level::Info,
    );
    let result = async {
        let paths = resolve_data_paths(&app)?;
        plugin_installer::set_enabled(
            &state.database,
            &paths.plugins,
            &plugin_id,
            enabled,
            locale.as_deref(),
        )
        .await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn set_source_plugin_order(
    app: AppHandle,
    state: State<'_, AppState>,
    plugin_ids: Vec<String>,
    locale: Option<String>,
) -> Result<Vec<SourcePlugin>, String> {
    let operation = crate::logging::Operation::new(
        "plugins",
        "set_source_plugin_order",
        serde_json::json!({"count":plugin_ids.len()}),
        log::Level::Info,
    );
    let result = async {
        state.database.set_plugin_order(&plugin_ids).await?;
        let paths = resolve_data_paths(&app)?;
        plugin_installer::load_plugins(&state.database, &paths.plugins, locale.as_deref()).await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn save_source_plugin_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    plugin_id: String,
    config: serde_json::Value,
    locale: Option<String>,
) -> Result<Vec<SourcePlugin>, String> {
    let operation = crate::logging::Operation::new(
        "plugins",
        "save_source_plugin_settings",
        serde_json::json!({"pluginId":plugin_id}),
        log::Level::Info,
    );
    let result = async {
        let paths = resolve_data_paths(&app)?;
        plugin_installer::save_settings(
            &state.database,
            &paths.plugins,
            &plugin_id,
            config,
            locale.as_deref(),
        )
        .await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn uninstall_source_plugin(
    app: AppHandle,
    state: State<'_, AppState>,
    plugin_id: String,
    locale: Option<String>,
) -> Result<Vec<SourcePlugin>, String> {
    let operation = crate::logging::Operation::new(
        "plugins",
        "uninstall_source_plugin",
        serde_json::json!({"pluginId":plugin_id}),
        log::Level::Info,
    );
    let result = async {
        let paths = resolve_data_paths(&app)?;
        plugin_installer::uninstall(
            &state.database,
            &paths.plugins,
            &plugin_id,
            locale.as_deref(),
        )
        .await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn invoke_source_plugin(
    app: AppHandle,
    state: State<'_, AppState>,
    plugin_id: String,
    function_name: String,
    request: serde_json::Value,
    locale: Option<String>,
) -> Result<serde_json::Value, String> {
    let paths = resolve_data_paths(&app)?;
    let plugin = plugin_installer::load_plugins(&state.database, &paths.plugins, locale.as_deref())
        .await?
        .into_iter()
        .find(|plugin| plugin.manifest.id == plugin_id)
        .ok_or_else(|| "Plugin was not found".to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        plugin_runtime::invoke(&plugin, &function_name, request, locale.as_deref())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn fetch_remote_image(
    url: String,
    max_size: Option<u32>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || crate::remote_image::fetch(&url, max_size))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn create_batch_task(
    app: AppHandle,
    state: State<'_, AppState>,
    task_type: String,
    song_paths: Vec<String>,
    mut config_json: Option<String>,
) -> Result<BatchTask, String> {
    let operation = crate::logging::Operation::new(
        "batch",
        "create_batch_task",
        serde_json::json!({"taskType":task_type,"total":song_paths.len()}),
        log::Level::Info,
    );
    let result = async {
        if task_type == "replayGain" {
            let mut config: serde_json::Value = match config_json.as_deref() {
                Some(raw) => serde_json::from_str(raw)
                    .map_err(|error| format!("Invalid task config: {error}"))?,
                None => serde_json::json!({}),
            };
            let object = config
                .as_object_mut()
                .ok_or("Task config must be an object")?;
            let settings = app_config::load_desktop_settings(&app)?;
            object.insert(
                "peakMode".into(),
                serde_json::json!(settings.replay_gain_peak_mode),
            );
            object.insert(
                "targetLoudness".into(),
                serde_json::json!(settings.replay_gain_target_loudness),
            );
            config_json = Some(config.to_string());
        }
        path_access::ensure_all_allowed(&app, &state, &song_paths).await?;
        if let Some(destination) = batch_export_destination(&config_json) {
            path_access::ensure_allowed(&app, &state, Path::new(&destination)).await?;
        }
        state
            .database
            .create_batch_task(&task_type, &song_paths, config_json)
            .await
    }
    .await;
    operation.finish(&result);
    result
}

fn batch_export_destination(config_json: &Option<String>) -> Option<String> {
    let raw = config_json.as_ref()?;
    let config: serde_json::Value = serde_json::from_str(raw).ok()?;
    let destination = config.get("destinationDirectory")?.as_str()?;
    let destination = destination.trim();
    if destination.is_empty() {
        None
    } else {
        Some(destination.to_string())
    }
}

#[tauri::command]
pub(crate) async fn load_batch_tasks(state: State<'_, AppState>) -> Result<Vec<BatchTask>, String> {
    let operation = crate::logging::Operation::new(
        "batch",
        "load_batch_tasks",
        serde_json::json!({}),
        log::Level::Debug,
    );
    let result = async { state.database.load_batch_tasks().await }.await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn delete_batch_tasks(
    state: State<'_, AppState>,
    task_ids: Vec<String>,
) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "batch",
        "delete_batch_tasks",
        serde_json::json!({"count":task_ids.len()}),
        log::Level::Info,
    );
    let result = async { state.database.delete_batch_tasks(&task_ids).await }.await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn load_batch_task_items(
    state: State<'_, AppState>,
    task_id: String,
) -> Result<Vec<BatchTaskItem>, String> {
    let operation = crate::logging::Operation::new(
        "batch",
        "load_batch_task_items",
        serde_json::json!({"taskId":task_id}),
        log::Level::Debug,
    );
    let result = async { state.database.load_batch_task_items(&task_id).await }.await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn preview_batch_rename(
    app: AppHandle,
    paths: Vec<String>,
    rename_format: String,
    character_mapping_rules: Vec<CharacterMappingRule>,
) -> Result<Vec<RenamePreview>, String> {
    let artist_separator = app_config::load_artist_split_config(&app)?.artist_separator;
    tauri::async_runtime::spawn_blocking(move || {
        generate_rename_previews(
            &paths,
            &rename_format,
            &character_mapping_rules,
            &artist_separator,
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn start_batch_task(
    app: AppHandle,
    state: State<'_, AppState>,
    task_id: String,
) -> Result<BatchTask, String> {
    let operation = crate::logging::Operation::new(
        "batch",
        "start_batch_task",
        serde_json::json!({"taskId":task_id}),
        log::Level::Info,
    );
    let result = async { state.batch_manager.start_task(app, task_id).await }.await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn cancel_batch_task(
    app: AppHandle,
    state: State<'_, AppState>,
    task_id: String,
) -> Result<BatchTask, String> {
    let operation = crate::logging::Operation::new(
        "batch",
        "cancel_batch_task",
        serde_json::json!({"taskId":task_id}),
        log::Level::Info,
    );
    let result = async { state.batch_manager.cancel_task(&app, &task_id).await }.await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn cancel_batch_task_item(
    state: State<'_, AppState>,
    task_id: String,
    item_id: String,
) -> Result<BatchTask, String> {
    let operation = crate::logging::Operation::new(
        "batch",
        "cancel_batch_task_item",
        serde_json::json!({"taskId":task_id,"itemId":item_id}),
        log::Level::Info,
    );
    let result = async { state.batch_manager.cancel_item(&task_id, &item_id).await }.await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn retry_failed_batch_items(
    app: AppHandle,
    state: State<'_, AppState>,
    task_id: String,
    item_ids: Option<Vec<String>>,
) -> Result<BatchTask, String> {
    let operation = crate::logging::Operation::new(
        "batch",
        "retry_failed_batch_items",
        serde_json::json!({"taskId":task_id}),
        log::Level::Info,
    );
    let result = async {
        let source_task = state.database.load_batch_task(&task_id).await?;
        let requested =
            item_ids.map(|ids| ids.into_iter().collect::<std::collections::HashSet<_>>());
        let paths = state
            .database
            .load_batch_task_items(&task_id)
            .await?
            .into_iter()
            .filter(|item| item.status == "failed")
            .filter(|item| {
                requested
                    .as_ref()
                    .is_none_or(|ids| ids.contains(&item.item_id))
            })
            .map(|item| item.song_path)
            .collect::<Vec<_>>();
        if paths.is_empty() {
            return Err("No failed batch items are available to retry".to_string());
        }
        let task = state
            .database
            .create_batch_task(&source_task.task_type, &paths, source_task.config_json)
            .await?;
        state.batch_manager.start_task(app, task.task_id).await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn analyze_replay_gain(
    app: AppHandle,
    state: State<'_, AppState>,
    job_id: String,
    path: String,
    target_loudness_lufs: f64,
    peak_mode: crate::replay_gain::PeakMode,
) -> Result<ReplayGainAnalysis, String> {
    let operation = crate::logging::Operation::new(
        "replaygain",
        "analyze_replay_gain",
        serde_json::json!({"jobId":job_id,"path":path,"targetLoudness":target_loudness_lufs,"peakMode":peak_mode}),
        log::Level::Info,
    );
    let result = async {
        if job_id.trim().is_empty() {
            return Err("ReplayGain job id is required".to_string());
        }
        path_access::ensure_allowed(&app, &state, Path::new(&path)).await?;
        let target_loudness = target_loudness_lufs;
        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut active = state
                .active_replay_gain
                .lock()
                .map_err(|_| "ReplayGain registry lock was poisoned".to_string())?;
            if active.contains_key(&job_id) {
                return Err("ReplayGain job id is already active".to_string());
            }
            active.insert(job_id.clone(), cancelled.clone());
        }

        emit_replay_gain_progress(&app, &job_id, &path, 0, "running", None);
        let worker_app = app.clone();
        let worker_job_id = job_id.clone();
        let worker_path = path.clone();
        let result = tauri::async_runtime::spawn_blocking(move || {
            analyze_track(
                worker_job_id.clone(),
                Path::new(&worker_path),
                target_loudness,
                peak_mode,
                &cancelled,
                |progress| {
                    emit_replay_gain_progress(
                        &worker_app,
                        &worker_job_id,
                        &worker_path,
                        (progress.clamp(0.0, 1.0) * 100.0).round() as u8,
                        "running",
                        None,
                    );
                },
            )
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|result| result);

        state
            .active_replay_gain
            .lock()
            .map_err(|_| "ReplayGain registry lock was poisoned".to_string())?
            .remove(&job_id);
        match &result {
            Ok(_) => emit_replay_gain_progress(&app, &job_id, &path, 100, "completed", None),
            Err(error) if error.contains("cancelled") => {
                emit_replay_gain_progress(&app, &job_id, &path, 0, "cancelled", Some(error.clone()))
            }
            Err(error) => {
                emit_replay_gain_progress(&app, &job_id, &path, 0, "failed", Some(error.clone()))
            }
        }
        result
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) fn cancel_replay_gain(
    state: State<'_, AppState>,
    job_id: String,
) -> Result<bool, String> {
    let operation = crate::logging::Operation::new(
        "replaygain",
        "cancel_replay_gain",
        serde_json::json!({"jobId":job_id}),
        log::Level::Info,
    );
    let result = (|| {
        let active = state
            .active_replay_gain
            .lock()
            .map_err(|_| "ReplayGain registry lock was poisoned".to_string())?;
        if let Some(cancelled) = active.get(&job_id) {
            cancelled.store(true, Ordering::Relaxed);
            Ok(true)
        } else {
            Ok(false)
        }
    })();
    operation.finish(&result);
    result
}

fn emit_replay_gain_progress(
    app: &AppHandle,
    job_id: &str,
    path: &str,
    percent: u8,
    status: &str,
    message: Option<String>,
) {
    let _ = app.emit(
        REPLAY_GAIN_PROGRESS_EVENT,
        ReplayGainProgress {
            job_id: job_id.to_string(),
            path: path.to_string(),
            percent,
            status: status.to_string(),
            message,
        },
    );
}

struct ScanResult {
    tracks: Vec<AudioTrack>,
    errors: usize,
}

#[tauri::command]
pub(crate) async fn scan_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    folder_path: String,
) -> Result<Vec<AudioTrack>, String> {
    let job_id = format!("scan-{}", NEXT_SCAN_ID.fetch_add(1, Ordering::Relaxed));
    let operation = crate::logging::Operation::new(
        "scan",
        "scan_folder",
        serde_json::json!({"folderPath":folder_path,"jobId":job_id}),
        log::Level::Info,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&folder_path)).await?;
        let root = PathBuf::from(&folder_path);
        if !root.is_dir() {
            return Err("Selected path is not a folder".to_string());
        }
        let artist_separator = app_config::load_artist_split_config(&app)?.artist_separator;
        let ignore_short_audio = app_config::load_desktop_settings(&app)?.ignore_short_audio;
        let scan_key = crate::database::folder_path_key(&folder_path);
        {
            let mut active_scans = state
                .active_scans
                .lock()
                .map_err(|_| "Scan registry lock was poisoned".to_string())?;
            if !active_scans.insert(scan_key.clone()) {
                return Err("This folder is already being scanned".to_string());
            }
        }
        let scan_signature = format!("audio-summary-taglib-v3|artist-separator={artist_separator}");
        let existing_index = match state
            .database
            .load_folder_index(&folder_path, &scan_signature)
            .await
        {
            Ok(index) => index,
            Err(error) => {
                if let Ok(mut active_scans) = state.active_scans.lock() {
                    active_scans.remove(&scan_key);
                }
                return Err(error);
            }
        };
        let result: Result<Vec<AudioTrack>, String> = async {
            emit_scan_progress(
                &app,
                &job_id,
                &folder_path,
                "enumerating",
                0,
                0,
                0,
                "running",
                None,
            );
            let scan_app = app.clone();
            let scan_job_id = job_id.clone();
            let scan_folder_path = folder_path.clone();
            let scan = tauri::async_runtime::spawn_blocking(move || {
                scan_tracks(
                    root,
                    &artist_separator,
                    &scan_app,
                    &scan_job_id,
                    &scan_folder_path,
                    &existing_index,
                    ignore_short_audio,
                )
            })
            .await
            .map_err(|error| error.to_string())?;
            emit_scan_progress(
                &app,
                &job_id,
                &folder_path,
                "committing",
                scan.tracks.len(),
                scan.tracks.len(),
                scan.errors,
                "running",
                None,
            );
            state
                .database
                .persist_folder_scan(&folder_path, &scan_signature, &scan.tracks)
                .await?;
            let mut tracks = scan
                .tracks
                .into_iter()
                .map(AudioTrack::into_summary)
                .collect::<Vec<_>>();
            let stored_paths = tracks
                .iter()
                .map(|track| track.path.clone())
                .collect::<Vec<_>>();
            let stored_times = state
                .database
                .load_track_times_by_paths(&stored_paths)
                .await?;
            for track in &mut tracks {
                if let Some((added_at, modified_at)) = stored_times.get(&track.path) {
                    track.added_at = *added_at;
                    track.modified_at = modified_at.or(track.modified_at);
                }
            }
            emit_scan_progress(
                &app,
                &job_id,
                &folder_path,
                "completed",
                tracks.len(),
                tracks.len(),
                scan.errors,
                "completed",
                None,
            );
            Ok(tracks)
        }
        .await;
        if let Err(error) = &result {
            emit_scan_progress(
                &app,
                &job_id,
                &folder_path,
                "failed",
                0,
                0,
                1,
                "failed",
                Some(error.clone()),
            );
        }
        if let Ok(mut active_scans) = state.active_scans.lock() {
            active_scans.remove(&scan_key);
        }
        result
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn read_audio_file(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<AudioTrack, String> {
    let operation = crate::logging::Operation::new(
        "audio",
        "read_audio_file",
        serde_json::json!({"path":path}),
        log::Level::Debug,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&path)).await?;
        let artist_separator = app_config::load_artist_split_config(&app)?.artist_separator;
        let mut track = tauri::async_runtime::spawn_blocking(move || {
            read_track(Path::new(&path), &artist_separator, ArtworkMode::Full)
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())??;
        let (_, added_at) = state.database.load_track_timestamps(&track.path).await?;
        track.added_at = added_at;
        Ok(track)
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn read_image_file(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    max_size: Option<u32>,
) -> Result<String, String> {
    let operation = crate::logging::Operation::new(
        "files",
        "read_image_file",
        serde_json::json!({"path":path}),
        log::Level::Debug,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&path)).await?;
        tauri::async_runtime::spawn_blocking(move || match max_size {
            Some(size) => read_image_preview(Path::new(&path), size),
            None => read_image_data_url(Path::new(&path)),
        })
            .await
            .map_err(|error| error.to_string())?
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn read_text_file(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<String, String> {
    let operation = crate::logging::Operation::new(
        "files",
        "read_text_file",
        serde_json::json!({"path":path}),
        log::Level::Debug,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&path)).await?;
        tauri::async_runtime::spawn_blocking(move || {
            let metadata = std::fs::metadata(&path).map_err(|error| error.to_string())?;
            if metadata.len() > 5 * 1024 * 1024 {
                return Err("Lyrics file must be smaller than 5 MB".to_string());
            }
            std::fs::read_to_string(path).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn write_text_file(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    contents: String,
) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "files",
        "write_text_file",
        serde_json::json!({"path":path,"bytes":contents.len()}),
        log::Level::Info,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&path)).await?;
        tauri::async_runtime::spawn_blocking(move || {
            if let Some(parent) = Path::new(&path).parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            std::fs::write(path, contents).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn write_image_file(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    data_url: String,
) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "files",
        "write_image_file",
        serde_json::json!({"path":path}),
        log::Level::Info,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&path)).await?;
        tauri::async_runtime::spawn_blocking(move || {
            write_image_data_url(Path::new(&path), &data_url)
        })
        .await
        .map_err(|error| error.to_string())?
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn save_audio_tags(
    app: AppHandle,
    state: State<'_, AppState>,
    update: TagUpdate,
) -> Result<AudioTrack, String> {
    let operation = crate::logging::Operation::new(
        "audio",
        "save_audio_tags",
        serde_json::json!({"path":update.path}),
        log::Level::Info,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&update.path)).await?;
        let artist_separator = app_config::load_artist_split_config(&app)?.artist_separator;
        let mut saved =
            tauri::async_runtime::spawn_blocking(move || save_tags(update, &artist_separator))
                .await
                .map_err(|error| error.to_string())??;
        state.database.update_track_summary(&saved).await?;
        let (_, added_at) = state.database.load_track_timestamps(&saved.path).await?;
        saved.added_at = added_at;
        Ok(saved)
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn load_library_folders(
    state: State<'_, AppState>,
) -> Result<Vec<LibraryFolder>, String> {
    let operation = crate::logging::Operation::new(
        "library",
        "load_library_folders",
        serde_json::json!({}),
        log::Level::Debug,
    );
    let result = async { state.database.load_folders().await }.await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn load_library_tracks(
    state: State<'_, AppState>,
) -> Result<Vec<AudioTrack>, String> {
    let operation = crate::logging::Operation::new(
        "library",
        "load_library_tracks",
        serde_json::json!({}),
        log::Level::Debug,
    );
    let result = async {
        let database = state.database.clone();
        tauri::async_runtime::spawn_blocking(move || database.load_tracks_blocking())
            .await
            .map_err(|error| error.to_string())?
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn load_library_tracks_by_paths(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<Vec<AudioTrack>, String> {
    let operation = crate::logging::Operation::new(
        "library",
        "load_library_tracks_by_paths",
        serde_json::json!({"count":paths.len()}),
        log::Level::Debug,
    );
    let result = async { state.database.load_tracks_by_paths(&paths).await }.await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn load_library_track(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<AudioTrack, String> {
    let operation = crate::logging::Operation::new(
        "library",
        "load_library_track",
        serde_json::json!({"path":path}),
        log::Level::Debug,
    );
    let result = async { read_audio_file(app, state, path).await }.await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn load_track_covers(
    state: State<'_, AppState>,
    paths: Vec<String>,
    artwork: bool,
) -> Result<Vec<TrackCover>, String> {
    let operation = crate::logging::Operation::new(
        "library",
        "load_track_covers",
        serde_json::json!({"count":paths.len()}),
        log::Level::Debug,
    );
    let result = async {
        let cached = state.database.load_cover_previews(&paths, artwork)?;
        let missing = paths
            .iter()
            .filter(|path| !cached.contains_key(*path))
            .cloned()
            .collect::<Vec<_>>();
        let fresh = tauri::async_runtime::spawn_blocking(move || {
            missing
                .into_iter()
                .filter_map(|path| {
                    let cover_data_url = if artwork {
                        read_cover_artwork(Path::new(&path))
                    } else {
                        read_cover_thumbnail(Path::new(&path))
                    };
                    cover_data_url.map(|cover_data_url| TrackCover {
                        path,
                        cover_data_url,
                    })
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| error.to_string())?;
        if !fresh.is_empty() {
            let thumbnails = fresh
                .iter()
                .map(|cover| (cover.path.clone(), cover.cover_data_url.clone()))
                .collect::<Vec<_>>();
            state.database.save_cover_previews(&thumbnails, artwork)?;
        }
        let mut result = paths
            .into_iter()
            .filter_map(|path| {
                cached.get(&path).cloned().map(|cover_data_url| TrackCover {
                    path,
                    cover_data_url,
                })
            })
            .collect::<Vec<_>>();
        result.extend(fresh);
        Ok(result)
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) fn load_artist_split_config(app: AppHandle) -> Result<ArtistSplitConfig, String> {
    let operation = crate::logging::Operation::new(
        "config",
        "load_artist_split_config",
        serde_json::json!({}),
        log::Level::Debug,
    );
    let result = (|| app_config::load_artist_split_config(&app))();
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) fn save_artist_split_config(
    app: AppHandle,
    config: ArtistSplitConfig,
) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "config",
        "save_artist_split_config",
        serde_json::json!({}),
        log::Level::Info,
    );
    let result = (|| app_config::save_artist_split_config(&app, config))();
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) fn load_desktop_settings(app: AppHandle) -> Result<DesktopSettings, String> {
    let operation = crate::logging::Operation::new(
        "config",
        "load_desktop_settings",
        serde_json::json!({}),
        log::Level::Debug,
    );
    let result = (|| app_config::load_desktop_settings(&app))();
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) fn save_desktop_settings(
    app: AppHandle,
    settings: DesktopSettings,
) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "config",
        "save_desktop_settings",
        serde_json::json!({}),
        log::Level::Info,
    );
    let result = (|| app_config::save_desktop_settings(&app, settings))();
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) fn set_tray_labels(app: AppHandle, show: String, quit: String) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "tray",
        "set_tray_labels",
        serde_json::json!({}),
        log::Level::Debug,
    );
    let result = (|| crate::tray::set_labels(&app, &show, &quit))();
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn export_config(
    app: AppHandle,
    state: State<'_, AppState>,
    destination: String,
) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "config",
        "export_config",
        serde_json::json!({"path":destination}),
        log::Level::Info,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&destination)).await?;
        let destination = PathBuf::from(&destination);
        if let Some(parent) = destination.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
        }
        let plugins = state
            .database
            .load_plugin_records()
            .await?
            .into_iter()
            .map(|record| PluginBackup {
                id: record.id,
                enabled: record.enabled,
                sort_order: record.sort_order,
                settings_json: record.settings_json,
            })
            .collect();
        app_config::export_config(&app, &destination, plugins)
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn load_custom_tags(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<Vec<CustomTag>, String> {
    let operation = crate::logging::Operation::new(
        "audio",
        "load_custom_tags",
        serde_json::json!({"path":path}),
        log::Level::Debug,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&path)).await?;
        tauri::async_runtime::spawn_blocking(move || {
            crate::audio::read_custom_tags(Path::new(&path))
        })
        .await
        .map_err(|error| error.to_string())?
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn load_library_custom_tag_keys(
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let database = state.database.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let tracks = database.load_tracks_blocking()?;
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        let mut unreadable = 0;
        for track in tracks {
            match crate::audio::read_custom_tags(Path::new(&track.path)) {
                Ok(tags) => {
                    let keys: std::collections::BTreeSet<_> = tags.iter()
                        .filter(|tag| tag.values.iter().any(|value| !value.trim().is_empty()))
                        .filter_map(|tag| app_config::normalize_custom_tag_key(&tag.key)).collect();
                    for key in keys { *counts.entry(key).or_default() += 1; }
                }
                Err(_) => unreadable += 1,
            }
        }
        let mut keys: Vec<_> = counts.into_iter().collect();
        keys.sort_by(|(ka, ca), (kb, cb)| cb.cmp(ca).then_with(|| ka.cmp(kb)));
        Ok::<_, String>(serde_json::json!({ "keys": keys.into_iter().map(|(key, _)| key).collect::<Vec<_>>(), "unreadable": unreadable }))
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn import_config(
    app: AppHandle,
    state: State<'_, AppState>,
    source: String,
) -> Result<DesktopSettings, String> {
    let operation = crate::logging::Operation::new(
        "config",
        "import_config",
        serde_json::json!({"path":source}),
        log::Level::Info,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&source)).await?;
        let (settings, plugins) = app_config::import_config(&app, Path::new(&source))?;
        let existing = state.database.load_plugin_records().await?;
        let existing_ids = existing
            .iter()
            .map(|record| record.id.clone())
            .collect::<HashSet<_>>();
        for plugin in &plugins {
            if existing_ids.contains(&plugin.id) {
                state
                    .database
                    .set_plugin_enabled(&plugin.id, plugin.enabled)
                    .await?;
                state
                    .database
                    .save_plugin_settings(&plugin.id, &plugin.settings_json)
                    .await?;
            }
        }
        let mut ordered_ids = plugins
            .iter()
            .filter(|plugin| existing_ids.contains(&plugin.id))
            .collect::<Vec<_>>();
        ordered_ids.sort_by_key(|plugin| plugin.sort_order);
        let mut order = ordered_ids
            .into_iter()
            .map(|plugin| plugin.id.clone())
            .collect::<Vec<_>>();
        let imported_ids = order.iter().cloned().collect::<HashSet<_>>();
        order.extend(
            existing
                .iter()
                .filter(|record| !imported_ids.contains(&record.id))
                .map(|record| record.id.clone()),
        );
        if !order.is_empty() {
            state.database.set_plugin_order(&order).await?;
        }
        Ok(settings)
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn search_lyrics_lines(
    state: State<'_, AppState>,
    query: String,
    limit: Option<u32>,
) -> Result<Vec<LyricLineMatch>, String> {
    let operation = crate::logging::Operation::new(
        "lyrics",
        "search_lyrics_lines",
        serde_json::json!({"queryLength":query.len()}),
        log::Level::Debug,
    );
    let result = async {
        state
            .database
            .search_lyrics_lines(&query, limit.unwrap_or(50))
            .await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) fn open_logs_directory(app: AppHandle) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "app",
        "open_logs_directory",
        serde_json::json!({}),
        log::Level::Debug,
    );
    let result = (|| {
        use tauri_plugin_opener::OpenerExt;
        let path = resolve_data_paths(&app)?.logs;
        std::fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        crate::logging::flush();
        app.opener()
            .open_path(path.to_string_lossy().as_ref(), None::<&str>)
            .map_err(|error| error.to_string())
    })();
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) fn report_frontend_error(kind: String, detail: String) -> Result<(), String> {
    let kind = match kind.as_str() {
        "render" | "unhandledrejection" | "error" => kind,
        _ => "error".into(),
    };
    crate::logging::event(
        log::Level::Error,
        "frontend",
        "exception",
        serde_json::json!({"kind":kind,"error":detail.chars().take(4096).collect::<String>()}),
    );
    Ok(())
}

#[tauri::command]
pub(crate) async fn upsert_library_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    folder: LibraryFolder,
) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "library",
        "upsert_library_folder",
        serde_json::json!({"folderPath":folder.path}),
        log::Level::Info,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&folder.path)).await?;
        state.database.upsert_folder(folder).await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn remove_library_folder(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<(), String> {
    let operation = crate::logging::Operation::new(
        "library",
        "remove_library_folder",
        serde_json::json!({"folderPath":path}),
        log::Level::Info,
    );
    let result = async {
        path_access::ensure_allowed(&app, &state, Path::new(&path)).await?;
        state.database.remove_folder(&path).await
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) async fn cleanup_missing_tracks(
    state: State<'_, AppState>,
) -> Result<CleanupMissingTracksResult, String> {
    let operation = crate::logging::Operation::new(
        "library",
        "cleanup_missing_tracks",
        serde_json::json!({}),
        log::Level::Info,
    );
    let result = async {
        let entries = state.database.list_library_track_entries().await?;
        // A folder whose root cannot be reached (unplugged drive, offline share, denied access)
        // is skipped as a whole: its tracks are not missing, they are just not visible right now.
        let mut folder_available = HashMap::<String, bool>::new();
        let mut skipped_folders = HashSet::<String>::new();
        let mut checked = 0usize;
        let mut unreadable = 0usize;
        let mut missing = Vec::new();
        for (folder, path) in entries {
            let available = *folder_available
                .entry(folder.clone())
                .or_insert_with(|| Path::new(&folder).is_dir());
            if !available {
                skipped_folders.insert(folder);
                continue;
            }
            checked += 1;
            // Only "the file does not exist" counts as missing. Access errors keep the entry:
            // a file we cannot read is not a file the user deleted.
            match std::fs::metadata(&path) {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing.push(path),
                Err(error) => {
                    unreadable += 1;
                    crate::logging::event(
                        log::Level::Warn,
                        "library",
                        "cleanup_missing_tracks.unreadable",
                        serde_json::json!({"path":path,"error":error.to_string()}),
                    );
                }
            }
        }
        let removed = state.database.remove_library_tracks(&missing).await?;
        crate::logging::event(
            log::Level::Info,
            "library",
            "cleanup_missing_tracks",
            serde_json::json!({
                "checked": checked,
                "removed": removed,
                "unreadable": unreadable,
                "skippedFolders": skipped_folders.len(),
            }),
        );
        Ok(CleanupMissingTracksResult {
            checked,
            removed,
            unreadable,
            skipped_folders: skipped_folders.len(),
            removed_paths: missing,
        })
    }
    .await;
    operation.finish(&result);
    result
}

#[tauri::command]
pub(crate) fn get_storage_info(app: AppHandle) -> Result<StorageInfo, String> {
    let paths = resolve_data_paths(&app)?;
    Ok(StorageInfo {
        data_path: paths.root.to_string_lossy().to_string(),
        database_path: paths.database.to_string_lossy().to_string(),
        config_path: paths.settings.to_string_lossy().to_string(),
        location: paths.location,
    })
}

fn scan_tracks(
    root: PathBuf,
    artist_separator: &str,
    app: &AppHandle,
    job_id: &str,
    folder_path: &str,
    existing_index: &HashMap<String, IndexedTrack>,
    ignore_short_audio: bool,
) -> ScanResult {
    let scan_started = std::time::Instant::now();
    let mut enumeration_errors = 0;
    let paths = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(|entry| match entry {
            Ok(entry) => Some(entry),
            Err(error) => {
                enumeration_errors += 1;
                crate::logging::event(
                    log::Level::Warn,
                    "scan",
                    "entry.unreadable",
                    serde_json::json!({"jobId":job_id,"error":error.to_string()}),
                );
                None
            }
        })
        .map(|entry| entry.into_path())
        .filter(|path| path.is_file() && is_audio_path(path))
        .collect::<Vec<_>>();
    let total = paths.len();
    emit_scan_progress(
        app,
        job_id,
        folder_path,
        "reading",
        0,
        total,
        enumeration_errors,
        "running",
        None,
    );
    let processed = AtomicUsize::new(0);
    let errors = AtomicUsize::new(enumeration_errors);
    let cached = AtomicUsize::new(0);
    let parsed = AtomicUsize::new(0);
    let skipped = AtomicUsize::new(0);
    let process_path = |path: &PathBuf| {
        let track = if let Some(track) = unchanged_track(path, existing_index) {
            cached.fetch_add(1, Ordering::Relaxed);
            Some(track)
        } else {
            match read_track(path, artist_separator, ArtworkMode::None) {
                Ok(track) => {
                    parsed.fetch_add(1, Ordering::Relaxed);
                    Some(track)
                }
                Err(error) => {
                    errors.fetch_add(1, Ordering::Relaxed);
                    crate::logging::event(
                        log::Level::Warn,
                        "scan",
                        "audio.unreadable",
                        serde_json::json!({"jobId":job_id,"path":path.to_string_lossy(),"error":error.to_string()}),
                    );
                    None
                }
            }
        };
        let track = track.filter(|track| {
            if should_skip_short_audio(track.duration_seconds, ignore_short_audio) {
                skipped.fetch_add(1,Ordering::Relaxed);
                crate::logging::event(log::Level::Debug,"scan","audio.skipped_short",serde_json::json!({"jobId":job_id,"path":path.to_string_lossy(),"durationSeconds":track.duration_seconds}));
                false
            } else { true }
        });
        let current = processed.fetch_add(1, Ordering::Relaxed) + 1;
        if current == total || current % 8 == 0 {
            emit_scan_progress(
                app,
                job_id,
                folder_path,
                "reading",
                current,
                total,
                errors.load(Ordering::Relaxed),
                "running",
                None,
            );
        }
        track
    };
    let thread_count = std::thread::available_parallelism()
        .map_or(2, usize::from)
        .clamp(1, 4);
    let mut tracks: Vec<AudioTrack> = match rayon::ThreadPoolBuilder::new()
        .num_threads(thread_count)
        .thread_name(|index| format!("Lyrico-Scanner-{index}"))
        .build()
    {
        Ok(pool) => pool.install(|| paths.par_iter().filter_map(process_path).collect()),
        Err(error) => {
            crate::logging::event(
                log::Level::Warn,
                "scan",
                "parallel.fallback",
                serde_json::json!({"jobId":job_id,"error":error.to_string()}),
            );
            paths.iter().filter_map(process_path).collect()
        }
    };
    crate::logging::event(
        if errors.load(Ordering::Relaxed) > 0 {
            log::Level::Warn
        } else {
            log::Level::Info
        },
        "scan",
        "scan.summary",
        serde_json::json!({"jobId":job_id,"total":total,"parsed":parsed.load(Ordering::Relaxed),"cached":cached.load(Ordering::Relaxed),"skippedShort":skipped.load(Ordering::Relaxed),"failed":errors.load(Ordering::Relaxed),"elapsedMs":scan_started.elapsed().as_millis()}),
    );
    tracks.sort_by(|left, right| {
        left.album
            .cmp(&right.album)
            .then(left.disc_number.cmp(&right.disc_number))
            .then(left.track_number.cmp(&right.track_number))
            .then(left.title.cmp(&right.title))
    });
    ScanResult {
        tracks,
        errors: errors.load(Ordering::Relaxed),
    }
}

fn unchanged_track(
    path: &Path,
    existing_index: &HashMap<String, IndexedTrack>,
) -> Option<AudioTrack> {
    let path_text = path.to_string_lossy();
    let indexed = existing_index.get(path_text.as_ref())?;
    let metadata = path.metadata().ok()?;
    let modified_at = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    (indexed.file_size == metadata.len() && indexed.modified_at == modified_at)
        .then(|| indexed.track.clone())
}

#[allow(clippy::too_many_arguments)]
fn emit_scan_progress(
    app: &AppHandle,
    job_id: &str,
    folder_path: &str,
    phase: &str,
    current: usize,
    total: usize,
    errors: usize,
    status: &str,
    message: Option<String>,
) {
    let _ = app.emit(
        SCAN_PROGRESS_EVENT,
        ScanProgress {
            job_id: job_id.to_string(),
            folder_path: folder_path.to_string(),
            phase: phase.to_string(),
            current,
            total,
            errors,
            status: status.to_string(),
            message,
        },
    );
}

fn should_skip_short_audio(duration_seconds: u64, enabled: bool) -> bool {
    enabled && duration_seconds <= 60
}
