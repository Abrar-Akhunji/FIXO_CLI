//! A cooperative, process-scoped lock for one canonical checkout and FIXO profile.
//! The OS releases it if the holder exits. Never unlink a live lock file.
use super::workspace;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

#[derive(Clone, Copy)]
pub enum Access {
    Shared,
    Exclusive,
}
#[must_use = "hold the guard until the workspace operation completes"]
pub struct WorkspaceLock {
    file: fs::File,
}
impl Drop for WorkspaceLock {
    fn drop(&mut self) {
        // Closing a descriptor alone can leave a Unix lock alive while an
        // unrelated child is between fork and exec. Release it at the end of
        // this guard's lifetime. File close remains the fallback on error.
        let _ = self.file.unlock();
    }
}
impl WorkspaceLock {
    pub fn acquire(home: &Path, root: &Path, access: Access) -> Result<Self> {
        Self::try_acquire(home, root, access)?
            .context("workspace busy, another FIXO operation holds the lock")
    }
    /// Only contention yields None. Invalid lock files and OS errors are final.
    pub fn try_acquire(home: &Path, root: &Path, access: Access) -> Result<Option<Self>> {
        let id = Sha256::digest(workspace(root)?.as_bytes());
        let dir = home.join("v2");
        ensure!(!dir.is_symlink(), "v2 directory must not be a symlink");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("workspace-{id:x}.lock"));
        ensure!(
            !path.is_symlink() && (!path.try_exists()? || path.is_file()),
            "invalid workspace lock"
        );
        let mut options = fs::OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).context("opening workspace lock")?;
        let result = match access {
            Access::Shared => file.try_lock_shared(),
            Access::Exclusive => file.try_lock(),
        };
        match result {
            Ok(()) => Ok(Some(Self { file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(err)) => Err(err).context("locking workspace"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn dropping_guard_releases_lock_while_a_duplicate_handle_is_open() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("state");
        for mode in [Access::Shared, Access::Exclusive] {
            let guard = WorkspaceLock::acquire(&home, root.path(), mode)?;
            // Model the descriptor copied between fork and exec by a concurrent spawn.
            let duplicate = guard.file.try_clone()?;
            assert!(WorkspaceLock::try_acquire(&home, root.path(), Access::Exclusive)?.is_none());
            drop(guard);
            let _next = WorkspaceLock::acquire(&home, root.path(), Access::Exclusive)?;
            drop(duplicate);
        }
        Ok(())
    }
    #[test]
    fn shared_readers_exclude_writers_and_different_roots_remain_independent() -> Result<()> {
        let t = tempfile::tempdir()?;
        let home = t.path().join("state");
        let a = t.path().join("a");
        let b = t.path().join("b");
        fs::create_dir(&a)?;
        fs::create_dir(&b)?;
        let first = WorkspaceLock::acquire(&home, &a, Access::Shared)?;
        let second = WorkspaceLock::acquire(&home, &a.join("."), Access::Shared)?;
        let _other = WorkspaceLock::acquire(&home, &b, Access::Exclusive)?;
        assert!(WorkspaceLock::acquire(&home, &a, Access::Exclusive).is_err());
        drop(first);
        assert!(WorkspaceLock::acquire(&home, &a, Access::Exclusive).is_err());
        drop(second);
        let writer = WorkspaceLock::acquire(&home, &a, Access::Exclusive)?;
        for access in [Access::Shared, Access::Exclusive] {
            assert!(WorkspaceLock::acquire(&home, &a, access).is_err())
        }
        drop(writer);
        let _next = WorkspaceLock::acquire(&home, &a, Access::Shared)?;
        Ok(())
    }
}
