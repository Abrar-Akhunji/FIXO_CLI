//! Portable per-user installation. Never invoke a shell, change PATH or
//! replace an existing installation. The caller verifies the archive first.
use anyhow::{Context, Result, ensure};
use std::{env, fs, io, path::Path};

pub fn install(directory: &Path) -> Result<String> {
    ensure!(
        directory.is_absolute(),
        "self-install requires an absolute directory"
    );
    fs::create_dir_all(directory).context("create installation directory")?;
    ensure!(
        directory.symlink_metadata()?.is_dir(),
        "install into a real directory"
    );
    let dir = directory.canonicalize()?;
    let name = format!("fixo-rs{}", env::consts::EXE_SUFFIX);
    let dest = dir.join(&name);
    ensure!(
        !dest.try_exists()?,
        "destination already exists, choose a new directory"
    );
    let mut exe = fs::File::open(env::current_exe()?)?;
    let size = exe.metadata()?.len();
    let mut pending = tempfile::NamedTempFile::new_in(&dir)?;
    ensure!(
        io::copy(&mut exe, pending.as_file_mut())? == size && size > 0,
        "incomplete executable copy"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        pending
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    pending.as_file().sync_all()?;
    pending
        .persist_noclobber(&dest)
        .context("install without overwriting files")?;
    Ok(directory.join(name).display().to_string())
}
