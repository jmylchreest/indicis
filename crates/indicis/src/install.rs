//! Atomic publication shared by the CLI and durable storage.
use std::{fs::File, io, path::Path};
use tempfile::NamedTempFile;

/// Install an already staged file without exposing partial data or replacing
/// an existing name. The caller owns the durability barriers.
pub fn new_file(file: NamedTempFile, path: impl AsRef<Path>) -> io::Result<File> {
    #[cfg(windows)]
    {
        // MoveFileExW without MOVEFILE_REPLACE_EXISTING on Windows.
        file.persist_noclobber(path).map_err(|e| e.error)
    }
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        move_new(file.path(), path.as_ref())?;
        let mut file = file;
        file.disable_cleanup(true);
        Ok(file.into_file())
    }
    #[cfg(not(any(
        windows,
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple"
    )))]
    {
        let _ = (file, path);
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
pub(crate) fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
pub(crate) fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut tmp = NamedTempFile::new_in(to.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    io::copy(&mut File::open(from)?, &mut tmp)?;
    tmp.as_file().sync_all()?;
    new_file(tmp, to)?;
    Ok(())
}
