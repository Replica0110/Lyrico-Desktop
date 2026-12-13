use super::processor::{BatchProcessor, ProcessContext, ProcessError, ProcessOutcome};
use super::rename::render_file_name;
use crate::audio::{read_embedded_cover, read_track, ArtworkMode};
use crate::lyrics::{self, LyricFormat, LyricsOptions};
use serde::Deserialize;
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportConfig {
    destination_directory: String,
    #[serde(default)]
    destination: ExportDestination,
    #[serde(default)]
    file_name_format: String,
    #[serde(default)]
    target_format: Option<LyricFormat>,
    #[serde(default = "default_concurrency")]
    concurrency: usize,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum ExportDestination {
    #[default]
    SelectedDirectory,
    AudioDirectory,
}

pub(super) struct ExportProcessor;

impl BatchProcessor for ExportProcessor {
    fn process(
        &self,
        context: ProcessContext<'_>,
        on_progress: &mut dyn FnMut(f64),
    ) -> Result<ProcessOutcome, ProcessError> {
        if context.cancelled.load(Ordering::Relaxed) {
            return Err(ProcessError::Cancelled("Batch item cancelled".to_string()));
        }
        let config = parse_config(context.task.config_json.as_deref())?;
        let source_path = Path::new(&context.item.song_path);
        let file_stem = audio_file_stem(source_path, &context.item.file_name)?;
        let (extension, contents, output_stem) = match context.task.task_type.as_str() {
            "exportLyrics" => {
                let track = read_track(source_path, context.artist_separator, ArtworkMode::None)
                    .map_err(|error| ProcessError::Failed(error.to_string()))?;
                if track.lyrics.trim().is_empty() {
                    return Err(ProcessError::Skipped("No lyrics".to_string()));
                }
                let output_stem = if config.file_name_format.is_empty() {
                    file_stem
                } else {
                    render_file_name(&config.file_name_format, &track)
                        .map(|name| sanitize_export_file_name(&name))
                        .filter(|name| !name.is_empty())
                        .unwrap_or(file_stem)
                };
                let (extension, text) = match config.target_format {
                    Some(target_format) => {
                        let processed = lyrics::process_text(
                            &track.lyrics,
                            &LyricsOptions {
                                target_format: Some(target_format),
                                ..LyricsOptions::default()
                            },
                        )
                        .map_err(ProcessError::Failed)?;
                        (format_extension(target_format), processed.text)
                    }
                    None => {
                        let extension = if lyrics::detect_format(&track.lyrics) == LyricFormat::Ttml
                        {
                            "ttml"
                        } else {
                            "lrc"
                        };
                        (extension, track.lyrics)
                    }
                };
                (extension, text.into_bytes(), output_stem)
            }
            "exportCover" => {
                let contents = read_embedded_cover(source_path)
                    .map_err(ProcessError::Failed)?
                    .ok_or_else(|| ProcessError::Skipped("No cover".to_string()))?;
                ("jpg", contents, file_stem)
            }
            other => {
                return Err(ProcessError::Failed(format!(
                    "Unsupported export task type: {other}"
                )))
            }
        };
        let destination = match config.destination {
            ExportDestination::SelectedDirectory => PathBuf::from(&config.destination_directory),
            ExportDestination::AudioDirectory => source_path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .ok_or_else(|| {
                    ProcessError::Failed("Audio folder is unavailable".to_string())
                })?
                .to_path_buf(),
        };

        on_progress(0.5);
        if context.cancelled.load(Ordering::Relaxed) {
            return Err(ProcessError::Cancelled("Batch item cancelled".to_string()));
        }
        let output_path = write_with_conflict_suffix(
            &destination,
            &output_stem,
            extension,
            &contents,
        )
        .map_err(ProcessError::Failed)?;
        if context.cancelled.load(Ordering::Relaxed) {
            let _ = fs::remove_file(&output_path);
            return Err(ProcessError::Cancelled("Batch item cancelled".to_string()));
        }
        let output_file_name = output_path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_string();
        Ok(ProcessOutcome {
            result_json: Some(
                json!({
                    "outputPath": output_path.to_string_lossy(),
                    "outputFileName": output_file_name,
                    "exportType": context.task.task_type,
                })
                .to_string(),
            ),
            updated_track: None,
            previous_track_path: None,
        })
    }
}

fn default_concurrency() -> usize {
    3
}

fn audio_file_stem(source_path: &Path, file_name: &str) -> Result<String, ProcessError> {
    source_path
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            Path::new(file_name)
                .file_stem()
                .and_then(|value| value.to_str())
                .filter(|value| !value.trim().is_empty())
        })
        .map(ToString::to_string)
        .ok_or_else(|| ProcessError::Failed("Audio file name is invalid".to_string()))
}

fn sanitize_export_file_name(file_name: &str) -> String {
    file_name
        .chars()
        .filter(|character| {
            !character.is_control()
                && !matches!(character, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn format_extension(format: LyricFormat) -> &'static str {
    match format {
        LyricFormat::Ttml => "ttml",
        _ => "lrc",
    }
}

fn parse_config(config_json: Option<&str>) -> Result<ExportConfig, ProcessError> {
    let raw = config_json.ok_or_else(|| ProcessError::Skipped("No config".to_string()))?;
    let mut config: ExportConfig = serde_json::from_str(raw)
        .map_err(|error| ProcessError::Failed(format!("Invalid export config: {error}")))?;
    config.concurrency = config.concurrency.clamp(1, 5);
    config.file_name_format = config.file_name_format.trim().to_string();
    if config.destination == ExportDestination::SelectedDirectory {
        let destination = Path::new(config.destination_directory.trim());
        if !destination.is_absolute() {
            return Err(ProcessError::Failed(
                "Export destination must be an absolute path".to_string(),
            ));
        }
        if !destination.is_dir() {
            return Err(ProcessError::Failed(
                "Export destination is unavailable".to_string(),
            ));
        }
        config.destination_directory = destination.to_string_lossy().to_string();
    }
    Ok(config)
}

fn write_with_conflict_suffix(
    destination: &Path,
    file_stem: &str,
    extension: &str,
    contents: &[u8],
) -> Result<PathBuf, String> {
    for counter in 0usize.. {
        let file_name = if counter == 0 {
            format!("{file_stem}.{extension}")
        } else {
            format!("{file_stem} ({counter}).{extension}")
        };
        let output_path = destination.join(file_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Failed to create export file: {error}")),
        };
        if let Err(error) = file.write_all(contents).and_then(|_| file.flush()) {
            drop(file);
            let _ = fs::remove_file(&output_path);
            return Err(format!("Failed to write export file: {error}"));
        }
        return Ok(output_path);
    }
    unreachable!()
}
