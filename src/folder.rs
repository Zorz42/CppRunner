use crate::compiler::SCRATCH_PREFIX;
use crate::{Error, Result};
use log::{info, warn};
use std::collections::BTreeSet;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// The file in a build folder that its runner holds a lock on.
pub const LOCK_FILE: &str = "runner.lock";

/// The build folders runners in this process hold, as waiting for one of them could hang forever.
static IN_USE: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn in_use() -> std::sync::MutexGuard<'static, BTreeSet<PathBuf>> {
    IN_USE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A build folder that no other runner uses while this is held, so its files change only through
/// this runner.
pub struct FolderLock {
    folder: PathBuf,
    file: File,
}

impl FolderLock {
    /// Waits while a runner in another process holds `folder`, which has to be canonical; one in this
    /// process holding it is an error. Scratch files left by a runner that did not end are removed.
    pub fn acquire(folder: &Path) -> Result<Self> {
        if !in_use().insert(folder.to_path_buf()) {
            let busy = std::io::Error::new(std::io::ErrorKind::ResourceBusy, "another runner in this process uses this build folder");
            return Err(Error::io(folder)(busy));
        }
        let file = Self::lock(folder).inspect_err(|_err| {
            in_use().remove(folder);
        })?;
        remove_scratch(folder);
        Ok(Self { folder: folder.to_path_buf(), file })
    }

    fn lock(folder: &Path) -> Result<File> {
        let path = folder.join(LOCK_FILE);
        let file = File::options().create(true).truncate(false).write(true).open(&path).map_err(Error::io(&path))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                info!("Waiting for a runner in another process to release the build folder {}", folder.display());
                file.lock().map_err(Error::io(&path))?;
            }
            Err(TryLockError::Error(err)) => return Err(Error::io(&path)(err)),
        }
        Ok(file)
    }
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
        in_use().remove(&self.folder);
    }
}

fn remove_scratch(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
        if !path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(SCRATCH_PREFIX)) {
            continue;
        }
        let removed = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        if let Err(err) = removed {
            warn!("Could not remove {} from the build folder: {err}", path.display());
        }
    }
}
