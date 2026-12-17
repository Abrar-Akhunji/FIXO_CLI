//! Create an unsigned host preview from a local release build. Stable
//! distribution remains independently gated. Only an explicit file list ships.
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::PathBuf};
fn binary() -> String {
    format!("fixo-rs{}", env::consts::EXE_SUFFIX)
}
fn files() -> Vec<String> {
    vec![
        binary(),
        "README.md".into(),
        "LICENSE".into(),
        "NOTICE".into(),
        "dependencies.txt".into(),
    ]
}
fn destination() -> PathBuf {
    Path::new("target/preview").join(format!("{}-{}", env::consts::OS, env::consts::ARCH))
}
fn checksums(root: &Path) -> Result<String> {
    let mut text = String::new();
    for name in files() {
        let path = root.join(&name);
        ensure!(
            path.symlink_metadata()?.is_file(),
            "invalid bundle member {name}"
        );
        text.push_str(&format!("{:x}  {name}\n", Sha256::digest(fs::read(path)?)));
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
    fs::copy("docs/migration/README.md", root.join("README.md"))?;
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
pub fn verify() -> Result<()> {
    let root = destination();
    let mut expected = files();
    expected.push("SHA256SUMS".into());
    let entries = fs::read_dir(&root)?.collect::<std::io::Result<Vec<_>>>()?;
    ensure!(
        entries.len() == expected.len()
            && entries
                .iter()
                .all(|e| expected.iter().any(|s| e.file_name() == s.as_str())),
        "unexpected bundle contents"
    );
    let manifest = fs::read_to_string(root.join("SHA256SUMS"))?;
    ensure!(manifest == checksums(&root)?, "checksum mismatch");
    println!("Verified unsigned host preview at {}", root.display());
    Ok(())
}
