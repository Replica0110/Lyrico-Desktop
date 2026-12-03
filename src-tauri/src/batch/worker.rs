use super::manager::{build_pool, ActiveBatchTask};
use super::processor::{processor_for, ProcessContext, ProcessError};
use crate::config;
use crate::database::Database;
use crate::models::{BatchTask, BatchTaskItem, LibraryTrackUpdate};
use rayon::prelude::*;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

pub(super) async fn run_task(
    app: AppHandle,
    database: Database,
    task_id: String,
    active: Arc<ActiveBatchTask>,
) {
    let result = run_task_inner(
        app.clone(),
        database.clone(),
        task_id.clone(),
        active.clone(),
    )
    .await;
    if let Err(error) = result {
        let _ = database
            .cancel_pending_batch_items(&task_id, "Batch task stopped after runner error")
            .await;
        if let Ok(task) = database
            .finish_batch_task(&task_id, "failed", Some(error.clone()))
            .await
        {
            let _ = app.emit("batch-task-updated", task);
        }
        crate::logging::event(
            log::Level::Error,
            "batch",
            "task.failed",
            serde_json::json!({"taskId":task_id,"error":error}),
        );
    }
}

async fn run_task_inner(
    app: AppHandle,
    database: Database,
    task_id: String,
    active: Arc<ActiveBatchTask>,
) -> Result<(), String> {
    let task = database.load_batch_task(&task_id).await?;
    let items = database.load_batch_task_items(&task_id).await?;
    let concurrency = parse_concurrency(task.config_json.as_deref());
    let operation = crate::logging::Operation::new(
        "batch",
        "run",
        serde_json::json!({"taskId":task.task_id,"taskType":task.task_type,"total":items.len(),"concurrency":concurrency}),
        log::Level::Debug,
    );
    let artist_separator = config::load_artist_split_config(&app)?.artist_separator;
    let pool = build_pool(concurrency)?;
    let processor: Arc<dyn super::processor::BatchProcessor> =
        Arc::from(processor_for(&task.task_type)?);
    let app_for_worker = app.clone();
    let database_for_worker = database.clone();
    let task_for_worker = task.clone();
    let active_for_worker = active.clone();

    tauri::async_runtime::spawn_blocking(move || {
        pool.install(|| {
            items.par_iter().for_each(|item| {
                process_item(
                    app_for_worker.clone(),
                    database_for_worker.clone(),
                    task_for_worker.clone(),
                    item.clone(),
                    artist_separator.clone(),
                    active_for_worker.clone(),
                    processor.clone(),
                );
            });
        });
    })
    .await
    .map_err(|error| error.to_string())?;

    let abort_reason = active.abort_reason();
    // An automatic abort is a failure, not something the user asked for.
    let terminal = if abort_reason.is_some() {
        "failed"
    } else if active.is_cancelled() {
        "cancelled"
    } else {
        "succeeded"
    };
    if active.is_cancelled() {
        let reason = abort_reason
            .clone()
            .unwrap_or_else(|| "Batch task cancelled".to_string());
        database
            .cancel_pending_batch_items(&task_id, &reason)
            .await?;
    }
    let error_message = match (&abort_reason, terminal) {
        (Some(reason), _) => Some(reason.clone()),
        (None, "cancelled") => Some("Batch task cancelled".to_string()),
        _ => None,
    };
    let task = database
        .finish_batch_task(&task_id, terminal, error_message)
        .await?;
    crate::logging::event(
        if task.failure_count > 0 {
            log::Level::Warn
        } else {
            log::Level::Info
        },
        "batch",
        "task.finished",
        serde_json::json!({"taskId":task.task_id,"taskType":task.task_type,"status":task.status,"total":task.total,"succeeded":task.success_count,"failed":task.failure_count,"skipped":task.skipped_count}),
    );
    let _ = app.emit("batch-task-updated", task);
    operation.finish(&Ok::<(), String>(()));
    Ok(())
}

fn process_item(
    app: AppHandle,
    database: Database,
    task: BatchTask,
    item: BatchTaskItem,
    artist_separator: String,
    active: Arc<ActiveBatchTask>,
    processor: Arc<dyn super::processor::BatchProcessor>,
) {
    let cancellation = active.item_cancellation(&item.item_id);
    if active.is_cancelled() {
        cancellation.store(true, Ordering::Relaxed);
    }
    if cancellation.load(Ordering::Relaxed) {
        update_item(
            &app,
            &database,
            &task,
            &item,
            "cancelled",
            0.0,
            None,
            Some("Batch item cancelled".to_string()),
        );
        return;
    }
    update_item(&app, &database, &task, &item, "running", 0.0, None, None);

    // Native tag/codec calls cannot be interrupted from the outside. Run each item on
    // its own thread so a blocked file is reported as failed while the pool moves on.
    let abandoned = Arc::new(AtomicBool::new(false));
    let live_workers = active.live_workers();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel::<()>();
    let worker_app = app.clone();
    let worker_database = database.clone();
    let worker_task = task.clone();
    let worker_item = item.clone();
    let worker_cancellation = cancellation.clone();
    let worker_abandoned = abandoned.clone();
    let worker_counter = live_workers.clone();
    worker_counter.fetch_add(1, Ordering::Relaxed);
    let spawn_result = std::thread::Builder::new()
        .name(format!("lyrico-batch-{}", item.item_id))
        .spawn(move || {
            // Releases the slot on unwind too, so a panicking item cannot fake a stuck worker.
            let _slot = LiveWorkerSlot(worker_counter);
            run_item(
                &worker_app,
                &worker_database,
                &worker_task,
                &worker_item,
                &artist_separator,
                worker_cancellation.as_ref(),
                worker_abandoned.as_ref(),
                processor.as_ref(),
            );
            // A timed-out thread is only released when the native call finally returns.
            let _ = finished_tx.send(());
        });

    if let Err(error) = spawn_result {
        live_workers.fetch_sub(1, Ordering::Relaxed);
        update_item(
            &app,
            &database,
            &task,
            &item,
            "failed",
            0.0,
            None,
            Some(format!("Could not start the item worker: {error}")),
        );
        return;
    }

    match finished_rx.recv_timeout(ITEM_PROCESS_TIMEOUT) {
        Ok(()) => {}
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // Tell the late worker to drop its result so it cannot overwrite this status.
            abandoned.store(true, Ordering::Relaxed);
            cancellation.store(true, Ordering::Relaxed);
            let live = live_workers.load(Ordering::Relaxed);
            crate::logging::event(
                log::Level::Warn,
                "batch",
                "item.timeout",
                serde_json::json!({"taskId":task.task_id,"itemId":item.item_id,"songPath":item.song_path,"timeoutSeconds":ITEM_PROCESS_TIMEOUT.as_secs(),"liveWorkers":live}),
            );
            update_item(
                &app,
                &database,
                &task,
                &item,
                "failed",
                1.0,
                None,
                // The thread keeps running, so the file may already have been changed.
                Some(format!(
                    "No result after {} seconds; the result is unknown and the file may already have been changed",
                    ITEM_PROCESS_TIMEOUT.as_secs()
                )),
            );
            // Every stuck thread keeps its native handle and stack until the call returns.
            // Past this point the batch stops instead of piling up more of them.
            if live >= MAX_LIVE_WORKERS && !active.is_cancelled() {
                crate::logging::event(
                    log::Level::Error,
                    "batch",
                    "task.aborted_stuck_workers",
                    serde_json::json!({"taskId":task.task_id,"liveWorkers":live,"limit":MAX_LIVE_WORKERS}),
                );
                active.abort(format!(
                    "Stopped because {live} files were still unfinished after a timeout; files that had not started were left untouched"
                ));
            }
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            update_item(
                &app,
                &database,
                &task,
                &item,
                "failed",
                1.0,
                None,
                Some("The item worker stopped unexpectedly".to_string()),
            );
        }
    }
}

fn run_item(
    app: &AppHandle,
    database: &Database,
    task: &BatchTask,
    item: &BatchTaskItem,
    artist_separator: &str,
    cancellation: &AtomicBool,
    abandoned: &AtomicBool,
    processor: &dyn super::processor::BatchProcessor,
) {
    let app_for_progress = app.clone();
    let database_for_progress = database.clone();
    let task_id = task.task_id.clone();
    let item_id = item.item_id.clone();
    let mut on_progress = move |progress: f64| {
        if abandoned.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(snapshot) = tauri::async_runtime::block_on(
            database_for_progress
                .update_batch_task_item_result(&task_id, &item_id, "running", progress, None, None),
        ) {
            let _ = app_for_progress.emit("batch-task-updated", snapshot);
        }
    };
    let result = processor.process(
        ProcessContext {
            app,
            database,
            task,
            item,
            artist_separator,
            cancelled: cancellation,
        },
        &mut on_progress,
    );
    if abandoned.load(Ordering::Relaxed) {
        return;
    }
    match result {
        Ok(outcome) => {
            let database_result = outcome.updated_track.as_ref().map(|track| {
                if let Some(previous_path) = outcome.previous_track_path.as_deref() {
                    tauri::async_runtime::block_on(
                        database.update_renamed_track_summary(previous_path, track),
                    )
                } else {
                    tauri::async_runtime::block_on(database.update_track_summary(track))
                }
            });
            if let Some(Err(reason)) = database_result {
                let failure = match (
                    outcome.previous_track_path.as_deref(),
                    outcome.updated_track.as_ref(),
                ) {
                    (Some(previous_path), Some(track)) => {
                        match std::fs::rename(&track.path, previous_path) {
                            Ok(()) => format!(
                                "Library index update failed and the file rename was rolled back: {reason}"
                            ),
                            Err(rollback_error) => format!(
                                "File was renamed but the library index update failed: {reason}; rollback also failed: {rollback_error}"
                            ),
                        }
                    }
                    _ => format!("File updated but library index update failed: {reason}"),
                };
                update_item(
                    app,
                    database,
                    task,
                    item,
                    "failed",
                    1.0,
                    None,
                    Some(failure),
                );
                return;
            }
            // Publish only committed library data, without embedded cover bytes.
            // The terminal task event remains a fallback for missed item events.
            if let Some(track) = outcome.updated_track.as_ref() {
                match tauri::async_runtime::block_on(database.load_tracks_by_paths(&[track.path.clone()])) {
                    Ok(tracks) => {
                        if let Some(track) = tracks.into_iter().next() {
                            let _ = app.emit("library-track-updated", LibraryTrackUpdate {
                                previous_path: item.song_path.clone(),
                                track: Some(track),
                            });
                        }
                    }
                    Err(error) => log::warn!("Batch library update could not be published: {error}"),
                }
            } else if task.task_type == "deleteFiles" {
                emit_library_track_removed(app, item);
            }
            update_item(
                app,
                database,
                task,
                item,
                "succeeded",
                1.0,
                outcome.result_json,
                None,
            );
        }
        Err(ProcessError::Skipped(reason)) => {
            // 删除任务跳过时，文件本来就不在，但库记录已经清掉，界面要跟着移除
            if task.task_type == "deleteFiles" {
                emit_library_track_removed(app, item);
            }
            update_item(app, database, task, item, "skipped", 1.0, None, Some(reason));
        }
        Err(ProcessError::Cancelled(reason)) => {
            emit_replay_terminal(app, task, item, "cancelled", Some(reason.clone()));
            update_item(
                app,
                database,
                task,
                item,
                "cancelled",
                0.0,
                None,
                Some(reason),
            );
        }
        Err(ProcessError::Failed(reason)) => {
            emit_replay_terminal(app, task, item, "failed", Some(reason.clone()));
            update_item(app, database, task, item, "failed", 1.0, None, Some(reason));
        }
    }
}

/// 删除类任务清掉库记录后，通知界面把这一行移除
fn emit_library_track_removed(app: &AppHandle, item: &BatchTaskItem) {
    let _ = app.emit(
        "library-track-updated",
        LibraryTrackUpdate {
            previous_path: item.song_path.clone(),
            track: None,
        },
    );
}

fn emit_replay_terminal(
    app: &AppHandle,
    task: &BatchTask,
    item: &BatchTaskItem,
    status: &str,
    message: Option<String>,
) {
    if task.task_type != "replayGain" {
        return;
    }
    let _ = app.emit(
        "replay-gain-progress",
        crate::models::ReplayGainProgress {
            job_id: format!("{}:{}", task.task_id, item.item_id),
            path: item.song_path.clone(),
            percent: 0,
            status: status.to_string(),
            message,
        },
    );
}

fn update_item(
    app: &AppHandle,
    database: &Database,
    task: &BatchTask,
    item: &BatchTaskItem,
    status: &str,
    progress: f64,
    result_json: Option<String>,
    error_message: Option<String>,
) {
    let result = tauri::async_runtime::block_on(database.update_batch_task_item_result(
        &task.task_id,
        &item.item_id,
        status,
        progress,
        result_json,
        error_message.clone(),
    ));
    match result {
        Ok(snapshot) => {
            let _ = app.emit("batch-task-updated", snapshot);
        }
        Err(error) => crate::logging::event(
            log::Level::Error,
            "database",
            "batch_item.persist_failed",
            serde_json::json!({"taskId":task.task_id,"itemId":item.item_id,"error":error}),
        ),
    }
    // Progress updates are events for the UI, not diagnostic log entries.
    // Successful per-file completion is DEBUG; failures retain enough context at WARN/ERROR.
    if status != "running" {
        crate::logging::event(
            if status == "failed" {
                log::Level::Error
            } else if status == "skipped" {
                log::Level::Warn
            } else {
                log::Level::Debug
            },
            "batch",
            "item.finished",
            serde_json::json!({"taskId":task.task_id,"taskType":task.task_type,"itemId":item.item_id,"songPath":item.song_path,"status":status,"error":error_message}),
        );
    }
}

const ITEM_PROCESS_TIMEOUT: Duration = Duration::from_secs(120);
// A timed-out item thread keeps its native handle until the call returns. The pool runs at
// most 5 items at a time, so this ceiling is reached only when several threads are stuck.
const MAX_LIVE_WORKERS: usize = 12;

/// One live item-thread slot, released on drop so an unwinding thread cannot leak it.
struct LiveWorkerSlot(Arc<AtomicUsize>);

impl Drop for LiveWorkerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn parse_concurrency(config_json: Option<&str>) -> usize {
    config_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|value| value.get("concurrency")?.as_u64())
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(3)
        .clamp(1, 5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_worker_slot_releases_on_panic() {
        let counter = Arc::new(AtomicUsize::new(0));
        counter.fetch_add(1, Ordering::Relaxed);
        let result = std::panic::catch_unwind({
            let counter = counter.clone();
            move || {
                let _slot = LiveWorkerSlot(counter);
                panic!("item worker panicked");
            }
        });
        assert!(result.is_err());
        assert_eq!(counter.load(Ordering::Relaxed), 0);
    }
}
