//! File rotation utilities for LocalFileWriter

use chrono::Local;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use edgion_resources::output::RotationStrategy;

/// Generate the archive (rotated) file path for time-based strategies.
/// Used when rotating: the active file (base path) is renamed to this path.
/// e.g., "logs/access.log" with Daily => "logs/access.2025-12-05.log"
/// For Size strategy, use `get_size_rotated_path` instead.
pub fn get_rotated_path(base_path: &Path, strategy: &RotationStrategy) -> PathBuf {
    match strategy {
        RotationStrategy::Never | RotationStrategy::Size(_) => base_path.to_path_buf(),
        RotationStrategy::Daily => {
            let date_suffix = Local::now().format("%Y-%m-%d");
            append_suffix(base_path, &date_suffix.to_string())
        }
        RotationStrategy::Hourly => {
            let datetime_suffix = Local::now().format("%Y-%m-%d-%H");
            append_suffix(base_path, &datetime_suffix.to_string())
        }
    }
}

/// Generate rotated file path for Size strategy with index
/// e.g., "logs/access.log" with index 1 => "logs/access.1.log"
pub fn get_size_rotated_path(base_path: &Path, index: u32) -> PathBuf {
    if index == 0 {
        base_path.to_path_buf()
    } else {
        append_suffix(base_path, &index.to_string())
    }
}

fn archive_parts(path: &Path) -> (&str, &str) {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("log");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("log");
    (stem, ext)
}

fn archive_suffix<'a>(name: &'a str, stem: &str, ext: &str) -> Option<&'a str> {
    name.strip_prefix(stem)?
        .strip_prefix('.')?
        .strip_suffix(ext)?
        .strip_suffix('.')
}

fn size_index(suffix: &str) -> Option<u32> {
    if suffix.starts_with(['0', '+']) {
        return None;
    }
    suffix.parse().ok()
}

fn is_time_suffix(suffix: &str) -> bool {
    // Chrono accepts unpadded fields. Require the exact spelling emitted by the writer.
    let date = match suffix.len() {
        10 => suffix,
        13 => {
            let Some((date, hour)) = suffix.rsplit_once('-') else {
                return false;
            };
            if hour.len() != 2 || !hour.bytes().all(|b| b.is_ascii_digit()) || hour > "23" {
                return false;
            }
            date
        }
        _ => return false,
    };
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok_and(|parsed| parsed.to_string() == date)
}

/// Scan all occupied names, including non-files that would block archive creation.
pub fn find_next_size_index(base_path: &Path) -> Option<u32> {
    let parent = base_path.parent()?;
    let (stem, ext) = archive_parts(base_path);
    let indices = || {
        fs::read_dir(parent).map(|entries| {
            entries.flatten().filter_map(|entry| {
                let name = entry.file_name();
                size_index(archive_suffix(name.to_str()?, stem, ext)?)
            })
        })
    };
    // A write-only directory can still accept a no-replace attempt at index 1.
    let max = indices().ok().and_then(Iterator::max).unwrap_or(0);
    if let Some(next) = max.checked_add(1) {
        return Some(next);
    }

    // Only pay for sorting when the highest representable name is occupied.
    let mut occupied: Vec<_> = indices().ok()?.collect();
    occupied.sort_unstable();
    let mut next = 1;
    for index in occupied {
        if index > next {
            break;
        }
        if index == next {
            next = index.checked_add(1)?;
        }
    }
    Some(next)
}

/// Append suffix before file extension
/// e.g., "logs/access.log" + "2025-12-05" => "logs/access.2025-12-05.log"
fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let (stem, ext) = archive_parts(path);
    let new_name = format!("{}.{}.{}", stem, suffix, ext);
    path.with_file_name(new_name)
}

/// Get current rotation key for comparison (date or hour)
/// For Size strategy, returns empty string (rotation is based on file size, not time)
pub fn get_rotation_key(strategy: &RotationStrategy) -> String {
    match strategy {
        RotationStrategy::Never | RotationStrategy::Size(_) => String::new(),
        RotationStrategy::Daily => Local::now().format("%Y-%m-%d").to_string(),
        RotationStrategy::Hourly => Local::now().format("%Y-%m-%d-%H").to_string(),
    }
}

/// Open file for writing, creating parent directories if needed
pub fn open_log_file(path: &Path) -> Result<File, std::io::Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

/// Cleanup old rotated files, keeping only max_files most recent ones
///
/// Count only regular files with a generated size, daily or hourly suffix.
pub fn cleanup_old_files(base_path: &Path, archive_path: &Path, max_files: usize) {
    if max_files == 0 {
        return; // 0 means unlimited
    }

    let Some(parent) = base_path.parent() else {
        return;
    };

    let (stem, ext) = archive_parts(base_path);
    let Ok(entries) = fs::read_dir(parent) else { return };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(suffix) = name.to_str().and_then(|name| archive_suffix(name, stem, ext)) else {
            continue;
        };
        let index = size_index(suffix);
        if index.is_none() && !is_time_suffix(suffix) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else { continue };
        if metadata.is_file() {
            if let Ok(modified) = metadata.modified() {
                let path = entry.path();
                files.push((modified, path == archive_path, index, path));
            }
        }
    }

    // Prefer the just-created archive on ties, even after index reuse.
    // Remaining ties use numeric indices, then fixed-width calendar names.
    files.sort_unstable_by(|a, b| b.cmp(a));

    // Remove files exceeding max_files
    for (_, _, _, path) in files.into_iter().skip(max_files) {
        if let Err(e) = fs::remove_file(&path) {
            tracing::warn!(error = %e, path = %path.display(), "Failed to cleanup old log file");
        } else {
            tracing::info!(path = %path.display(), "Cleaned up old log file");
        }
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/link_sys/providers/local_file/rotation_test.rs"]
mod tests;
