//! One process at a time per account: the GUI and the terminal app each
//! lock an account's directory before starting its backend. Two processes
//! on one account would run one linked device twice, with two writers on
//! its databases and its sessions' state racing between them.

use std::collections::HashMap;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, Result};

/// The file in an account's directory that's locked.
pub(crate) const LOCK_FILE: &str = "in-use.lock";

/// The locks this process holds, kept until it exits (the system lets go
/// of them then, however it exits). Locking a directory again in the same
/// process, as restarting an account's backend does, finds its lock here.
static HELD: Mutex<Option<HashMap<PathBuf, File>>> = Mutex::new(None);

/// Why an account's directory couldn't be had.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("another Vernam (the app or the terminal app) is using {0}")]
    InUse(PathBuf),
    #[error(transparent)]
    Io(#[from] anyhow::Error),
}

/// Locks `dir` for this process, until it exits.
pub fn lock_dir(dir: &Path) -> Result<(), LockError> {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let held = held.get_or_insert_with(HashMap::new);
    if held.contains_key(dir) {
        return Ok(());
    }
    let path = dir.join(LOCK_FILE);
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(LockError::InUse(dir.to_owned())),
        Err(TryLockError::Error(error)) => return Err(anyhow::Error::from(error).context(format!("locking {}", path.display())).into()),
    }
    held.insert(dir.to_owned(), file);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_is_one_processs_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        lock_dir(dir.path()).unwrap();
        // Again in this process: it has it already.
        lock_dir(dir.path()).unwrap();
        // Another open file description, as another process has, can't.
        let other = File::options().write(true).open(dir.path().join(LOCK_FILE)).unwrap();
        assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));
    }
}
