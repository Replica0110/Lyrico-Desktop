use super::processor::{BatchProcessor, ProcessContext, ProcessError, ProcessOutcome};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::Ordering;

pub(super) struct DeleteFilesProcessor;

/// 删除结果：只有本次调用确实删掉文件才算 `Deleted`。
#[derive(Debug, PartialEq, Eq)]
enum DeleteEffect {
    Deleted,
    AlreadyMissing,
}

/// 把 `remove_file` 的结果分成「删掉了」和「本来就不在」两类，其余错误仍算删除失败。
fn classify_removal(remove: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<DeleteEffect> {
    match remove() {
        Ok(()) => Ok(DeleteEffect::Deleted),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(DeleteEffect::AlreadyMissing),
        Err(error) => Err(error),
    }
}

impl BatchProcessor for DeleteFilesProcessor {
    fn process(
        &self,
        context: ProcessContext<'_>,
        on_progress: &mut dyn FnMut(f64),
    ) -> Result<ProcessOutcome, ProcessError> {
        if context.cancelled.load(Ordering::Relaxed) {
            return Err(ProcessError::Cancelled("Batch item cancelled".to_string()));
        }
        let path = Path::new(&context.item.song_path);
        let effect = crate::file_mutation::with_file_lock(path, || {
            let effect = classify_removal(|| std::fs::remove_file(path))
                .map_err(|error| format!("Could not delete the file: {error}"))?;
            on_progress(0.5);
            if let Err(error) = tauri::async_runtime::block_on(
                context
                    .database
                    .remove_library_track(&context.item.song_path),
            ) {
                return Err(match effect {
                    DeleteEffect::Deleted => format!(
                        "File deleted but library update failed; rescan the folder: {error}"
                    ),
                    DeleteEffect::AlreadyMissing => format!(
                        "File was already missing but the library update failed; rescan the folder: {error}"
                    ),
                });
            }
            Ok(effect)
        })
        .map_err(ProcessError::Failed)?;
        if effect == DeleteEffect::AlreadyMissing {
            return Err(ProcessError::Skipped(
                "File was already missing; the library entry was removed".to_string(),
            ));
        }
        on_progress(1.0);
        Ok(ProcessOutcome {
            result_json: None,
            updated_track: None,
            previous_track_path: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Error;

    #[test]
    fn removal_is_classified_into_three_outcomes() {
        assert_eq!(
            classify_removal(|| Ok(())).unwrap(),
            DeleteEffect::Deleted
        );
        assert_eq!(
            classify_removal(|| Err(Error::from(ErrorKind::NotFound))).unwrap(),
            DeleteEffect::AlreadyMissing
        );
        let denied =
            classify_removal(|| Err(Error::from(ErrorKind::PermissionDenied))).unwrap_err();
        assert_eq!(denied.kind(), ErrorKind::PermissionDenied);
    }

    #[test]
    fn second_delete_of_the_same_file_is_not_reported_as_deleted() {
        let path = std::env::temp_dir().join(format!(
            "lyrico-delete-classify-{}.tmp",
            std::process::id()
        ));
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(
            classify_removal(|| std::fs::remove_file(&path)).unwrap(),
            DeleteEffect::Deleted
        );
        assert_eq!(
            classify_removal(|| std::fs::remove_file(&path)).unwrap(),
            DeleteEffect::AlreadyMissing
        );
    }
}
