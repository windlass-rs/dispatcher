//! The user's own small JSON files (approved roots, trusted fingerprints):
//! atomic writes and the OS lock that serializes their read-modify-writes
//! across processes.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Writes `text` to `path` (creating its directory), then renames it into
/// place, so a reader never sees half a file. The temporary name is this
/// writer's own: two writers sharing one would rename each other's file
/// away (ENOENT).
pub(crate) fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{n}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Holds `<path>.lock` (an OS file lock) for one read-modify-write of the
/// file, so concurrent writers (the daemon, several CLI processes) don't
/// lose each other's entries. Released when the returned file is dropped.
pub(crate) fn lock(path: &Path) -> io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("json.lock"))?;
    file.lock()?;
    Ok(file)
}
