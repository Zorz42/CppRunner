use crate::{Error, Result};
use std::path::Path;
use tempfile::TempDir;

pub const SCRATCH_PREFIX: &str = ".scratch-";

/// An empty folder in the build folder, removed when dropped. One left behind by a crash is removed
/// with the unused programs.
pub fn scratch_folder(build_folder: &Path) -> Result<TempDir> {
    tempfile::Builder::new()
        .prefix(SCRATCH_PREFIX)
        .tempdir_in(build_folder)
        .map_err(Error::io(build_folder))
}
