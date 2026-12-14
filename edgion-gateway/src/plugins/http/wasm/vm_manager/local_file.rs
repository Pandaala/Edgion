//! Only operator-staged regular files beneath work_dir/wasm are addressable.
use super::{module_too_large_error, MAX_MODULE_BYTES};

#[cfg(unix)]
fn open_module(base: &std::path::Path, relative: &str) -> std::io::Result<std::fs::File> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::io::{Error, ErrorKind};
    use std::path::{Component, Path};

    let bad_path = || Error::new(ErrorKind::InvalidInput, "invalid Wasm file path");
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let directory = flags | OFlags::DIRECTORY;
    let mut dir = open(base.join("wasm"), directory, Mode::empty())?;
    let mut parts = Path::new(relative).components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(bad_path());
        };
        if parts.peek().is_none() {
            let file = std::fs::File::from(openat(&dir, name, flags, Mode::empty())?);
            if !file.metadata()?.is_file() {
                return Err(bad_path());
            }
            return Ok(file);
        }
        dir = openat(&dir, name, directory, Mode::empty())?;
    }
    Err(bad_path())
}

#[cfg(not(unix))]
fn open_module(_: &std::path::Path, _: &str) -> std::io::Result<std::fs::File> {
    Err(std::io::ErrorKind::Unsupported.into())
}

pub(super) async fn read_file_bounded(path: &str) -> Result<Vec<u8>, String> {
    let path = path.to_owned();
    let file = tokio::task::spawn_blocking(move || open_module(edgion_resources::work_dir().base(), &path))
        .await
        .map_err(|_| "Wasm file worker failed")?
        .map_err(|_| "Wasm file unavailable")?;
    read_module(tokio::fs::File::from_std(file)).await
}

#[derive(Debug)]
enum BoundedFileReadError {
    Io(std::io::Error),
    TooLarge,
}

async fn read_module(file: tokio::fs::File) -> Result<Vec<u8>, String> {
    // This metadata check cheaply rejects large and sparse files. It is only
    // an optimization: the bounded read below uses the already-open file and
    // remains authoritative if the file grows after this check.
    let metadata = file.metadata().await.map_err(|_| "Wasm file metadata unavailable")?;
    if metadata.len() > MAX_MODULE_BYTES as u64 {
        return Err(module_too_large_error());
    }
    let initial_capacity = usize::try_from(metadata.len())
        .unwrap_or(MAX_MODULE_BYTES)
        .min(MAX_MODULE_BYTES);
    match read_open_file_bounded(file, initial_capacity, MAX_MODULE_BYTES).await {
        Ok(bytes) => Ok(bytes),
        Err(BoundedFileReadError::TooLarge) => Err(module_too_large_error()),
        Err(BoundedFileReadError::Io(error)) => Err(format!("Wasm file read failed ({:?})", error.kind())),
    }
}

async fn read_open_file_bounded<R>(
    reader: R,
    initial_capacity: usize,
    max_bytes: usize,
) -> Result<Vec<u8>, BoundedFileReadError>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt as _;

    let mut bytes = Vec::with_capacity(initial_capacity.min(max_bytes));
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX).saturating_add(1);
    reader
        .take(limit)
        .read_to_end(&mut bytes)
        .await
        .map_err(BoundedFileReadError::Io)?;
    if bytes.len() > max_bytes {
        return Err(BoundedFileReadError::TooLarge);
    }
    Ok(bytes)
}

#[cfg(test)]
#[path = "../../../../../tests/unit/plugins/http/wasm/vm_manager/local_file_test.rs"]
mod tests;
