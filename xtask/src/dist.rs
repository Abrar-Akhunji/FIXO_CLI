//! Create an unsigned host preview from a local release build. Stable
//! distribution remains independently gated. Only an explicit file list ships.
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::PathBuf};
fn binary() -> String {
    format!("fixo-rs{}", env::consts::EXE_SUFFIX)
}
const DOCS: &[&str] = &[
    "README.md",
    "parity.json",
    "tool-contracts.json",
    "provider-contracts.json",
];
fn files() -> Vec<String> {
    let mut names = vec![
        binary(),
        "LICENSE".into(),
        "NOTICE".into(),
        "dependencies.txt".into(),
    ];
    names.extend(DOCS.iter().map(|s| s.to_string()));
    names
}
fn destination() -> PathBuf {
    Path::new("target/preview").join(format!("{}-{}", env::consts::OS, env::consts::ARCH))
}
fn hash_file(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
fn checksums(root: &Path) -> Result<String> {
    let mut text = String::new();
    for name in files() {
        let path = root.join(&name);
        ensure!(
            path.symlink_metadata()?.is_file(),
            "invalid bundle member {name}"
        );
        text.push_str(&format!("{}  {name}\n", hash_file(&path)?));
    }
    Ok(text)
}
pub fn build() -> Result<()> {
    let root = destination();
    fs::create_dir_all(&root)?;
    ensure!(
        root.canonicalize()?
            .starts_with(env::current_dir()?.canonicalize()?.join("target")),
        "unexpected bundle root"
    );
    let source = Path::new("target/release").join(binary());
    ensure!(
        source.symlink_metadata()?.is_file(),
        "build the host release binary first"
    );
    for path in files().into_iter().chain(["SHA256SUMS".into()]) {
        let file = root.join(path);
        ensure!(!file.is_symlink(), "unexpected bundle link");
    }
    fs::copy(source, root.join(binary()))?;
    for name in ["LICENSE", "NOTICE"] {
        fs::copy(name, root.join(name))?;
    }
    for name in DOCS {
        fs::copy(Path::new("docs/migration").join(name), root.join(name))?;
    }
    let result = Command::new("cargo")
        .args([
            "tree",
            "--locked",
            "--offline",
            "-p",
            "fixo",
            "--edges",
            "normal,build",
            "--prefix",
            "none",
            "--no-dedupe",
            "--format",
            "{p} {l}",
        ])
        .output()?;
    ensure!(
        result.status.success(),
        "could not generate dependency inventory"
    );
    let tree = String::from_utf8(result.stdout)?;
    let packages = tree
        .lines()
        .filter(|p| !p.starts_with("fixo ") && !p.starts_with("fixo-") && !p.trim().is_empty())
        .collect::<BTreeSet<_>>();
    ensure!(!packages.is_empty(), "empty dependency inventory");
    fs::write(
        root.join("dependencies.txt"),
        packages
            .into_iter()
            .map(|s| format!("{s}\n"))
            .collect::<String>(),
    )?;
    fs::write(root.join("SHA256SUMS"), checksums(&root)?)?;
    verify()
}
fn verify_contents(root: &Path) -> Result<()> {
    ensure!(
        root.symlink_metadata()?.is_dir(),
        "invalid preview directory"
    );
    let mut expected = files();
    expected.push("SHA256SUMS".into());
    let entries = fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>()?;
    ensure!(
        entries.len() == expected.len()
            && entries
                .iter()
                .all(|e| expected.iter().any(|s| e.file_name() == s.as_str())
                    && e.file_type().is_ok_and(|t| t.is_file())),
        "unexpected bundle contents"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            root.join(binary()).metadata()?.permissions().mode() & 0o100 != 0,
            "missing executable bit"
        );
    }
    let manifest = fs::read_to_string(root.join("SHA256SUMS"))?;
    ensure!(manifest == checksums(root)?, "checksum mismatch");
    Ok(())
}

pub fn verify() -> Result<()> {
    let root = destination();
    verify_contents(&root)?;
    println!("Verified unsigned host preview at {}", root.display());
    Ok(())
}

fn tar() -> Command {
    let mut cmd = Command::new("tar");
    cmd.env_remove("TAR_OPTIONS")
        .env_remove("GZIP")
        .env("COPYFILE_DISABLE", "1");
    cmd
}

/// Exercise the installed binary from an empty project, with no toolchain,
/// provider settings or Node executable on PATH. A second process must be
/// able to read the local database created by the first.
fn check_offline_commands(exe: &Path) -> Result<()> {
    let fixture = tempfile::tempdir()?;
    let project = fixture.path().join("project");
    let home = fixture.path().join("profile");
    fs::create_dir(&project)?;
    fs::create_dir(&home)?;
    let note = "fixo-native-archive-check";
    for (action, expected) in [("/remember", "Note saved locally"), ("/memory", note)] {
        let mut cmd = Command::new(exe);
        cmd.current_dir(&project)
            .env_clear()
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("FIXO_HOME", home.join(".fixo"))
            .env("PATH", &project)
            .env("TEMP", fixture.path())
            .env("TMP", fixture.path())
            .env("TMPDIR", fixture.path());
        if let Some(system) = env::var_os("SystemRoot") {
            cmd.env("SystemRoot", system);
        }
        let output = cmd.args(["--json", action, note]).output()?;
        ensure!(
            output.status.success(),
            "extracted preview failed offline command {action}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let row: Value = serde_json::from_slice(&output.stdout)?;
        ensure!(
            row["schema"] == 1 && row["type"] == "info" && row["data"] == expected,
            "unexpected offline result for {action}"
        );
    }
    Ok(())
}

/// Only unpack archives produced here, never a user-supplied archive.
pub fn archive() -> Result<()> {
    use std::io::Write;
    let root = destination();
    verify_contents(&root)?;
    let source = Path::new("target/release").join(binary());
    ensure!(
        source.symlink_metadata()?.is_file()
            && hash_file(&source)? == hash_file(&root.join(binary()))?,
        "repackage the current release binary before archiving"
    );
    let output = Path::new("target/artifacts");
    fs::create_dir_all(output)?;
    ensure!(
        output.symlink_metadata()?.is_dir()
            && output
                .canonicalize()?
                .starts_with(env::current_dir()?.canonicalize()?.join("target")),
        "unexpected artifact path"
    );
    let folder = root.file_name().context("missing host directory")?;
    let name = format!(
        "fixo-rs-{}-{}.tar.gz",
        env!("CARGO_PKG_VERSION"),
        folder.to_string_lossy()
    );
    let mut archive = tempfile::NamedTempFile::new_in(output)?;
    let status = tar()
        .current_dir(root.parent().context("preview path")?)
        .args(["-czf", "-"])
        .arg(folder)
        .stdout(archive.as_file().try_clone()?)
        .status()
        .context("start tar")?;
    ensure!(status.success(), "tar failed");
    archive.flush()?;
    let unpacked = tempfile::tempdir_in(output)?;
    let status = tar()
        .arg("-xzf")
        .arg(archive.path())
        .arg("-C")
        .arg(unpacked.path())
        .status()?;
    ensure!(status.success(), "unpacking new preview failed");
    let extracted = unpacked.path().join(folder);
    verify_contents(&extracted)?;
    ensure!(
        fs::read(root.join("SHA256SUMS"))? == fs::read(extracted.join("SHA256SUMS"))?,
        "archive contents differ from preview"
    );
    let exe = extracted.join(binary());
    ensure!(
        hash_file(&exe)? == hash_file(&source)?,
        "release binary mismatch"
    );
    let exe = exe.canonicalize()?;
    let version = Command::new(&exe)
        .current_dir(&extracted)
        .arg("--version")
        .output()?;
    ensure!(
        version.status.success()
            && String::from_utf8(version.stdout)?.trim()
                == concat!("fixo-rs ", env!("CARGO_PKG_VERSION")),
        "extracted preview failed version check"
    );
    let bin_dir = unpacked.path().canonicalize()?.join("installed CLI");
    let install = || {
        Command::new(&exe)
            .arg("self-install")
            .arg(&bin_dir)
            .current_dir(&extracted)
            .output()
    };
    let first = install()?;
    ensure!(
        first.status.success(),
        "installation failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let installed = bin_dir.join(binary());
    ensure!(
        hash_file(&installed)? == hash_file(&source)?,
        "installed binary differs"
    );
    check_offline_commands(&installed)?;
    fs::write(&installed, b"keep existing version")?;
    ensure!(
        !install()?.status.success() && fs::read(&installed)? == b"keep existing version",
        "installer overwrote an existing file"
    );
    let mut manifest = tempfile::NamedTempFile::new_in(output)?;
    writeln!(manifest, "{}  {name}", hash_file(archive.path())?)?;
    manifest.flush()?;
    archive.persist(output.join(&name))?;
    manifest.persist(output.join(format!("{name}.sha256")))?;
    println!("Verified archive at {}", output.join(name).display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_verification_rejects_missing_extra_modified_and_linked_files() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        for name in files() {
            fs::write(root.join(name), "fixture")?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.join(binary()), fs::Permissions::from_mode(0o700))?;
        }
        let manifest = root.join("SHA256SUMS");
        fs::write(&manifest, checksums(root)?)?;
        verify_contents(root)?;
        fs::write(root.join("extra"), "unexpected")?;
        assert!(verify_contents(root).is_err());
        fs::remove_file(root.join("extra"))?;
        fs::write(root.join("NOTICE"), "changed")?;
        assert!(verify_contents(root).is_err());
        fs::remove_file(root.join("NOTICE"))?;
        assert!(verify_contents(root).is_err());
        fs::write(root.join("NOTICE"), "fixture")?;
        verify_contents(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            fs::set_permissions(root.join(binary()), fs::Permissions::from_mode(0o600))?;
            assert!(verify_contents(root).is_err());
            fs::set_permissions(root.join(binary()), fs::Permissions::from_mode(0o700))?;
            let outside = tempfile::tempdir()?;
            let target = outside.path().join("manifest");
            fs::rename(&manifest, &target)?;
            symlink(target, manifest)?;
            assert!(verify_contents(root).is_err());
        }
        Ok(())
    }
}
