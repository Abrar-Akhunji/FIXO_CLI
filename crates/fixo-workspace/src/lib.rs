//! Restrict model access to regular workspace files. No user shell is involved.
use anyhow::{Context, Result, bail, ensure};
use fixo_core::PolicyError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn allowed(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|c| match c {
            Component::CurDir => true,
            Component::Normal(n) => {
                let s = n.to_string_lossy().to_lowercase();
                !s.starts_with('.')
                    && !s.contains([':', '\\', '\0'])
                    && !s.ends_with([' ', '.'])
                    && !matches!(
                        s.as_str(),
                        "node_modules"
                            | "target"
                            | "id_rsa"
                            | "id_ed25519"
                            | "credentials"
                            | "credentials.json"
                            | "providers.json"
                            | "secrets.json"
                            | "secrets.yaml"
                    )
                    && ![".pem", ".key", ".pfx", ".p12", ".kdbx"]
                        .iter()
                        .any(|suffix| s.ends_with(suffix))
            }
            _ => false,
        })
}
#[derive(Serialize, Deserialize, Debug)]
pub struct Change {
    pub before: Option<String>,
    pub after_hash: String,
}
pub struct Workspace {
    root: PathBuf,
    reads: HashMap<PathBuf, String>,
    pub changes: BTreeMap<PathBuf, Change>,
}
impl Workspace {
    pub fn new(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        ensure!(
            root.is_dir() && root.parent().is_some(),
            "choose a project directory"
        );
        Ok(Self {
            root,
            reads: HashMap::new(),
            changes: BTreeMap::new(),
        })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    fn resolve(&self, path: &Path) -> Result<PathBuf> {
        ensure!(allowed(path), PolicyError::Path);
        let mut current = self.root.clone();
        for part in path.components() {
            current.push(part);
            match current.symlink_metadata() {
                Ok(m) => {
                    ensure!(
                        !m.is_symlink() && (m.is_file() || m.is_dir()),
                        PolicyError::Path
                    );
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::MetadataExt;
                        ensure!(m.file_attributes() & 0x400 == 0, PolicyError::Path);
                    }
                    ensure!(
                        current.canonicalize()?.starts_with(&self.root),
                        PolicyError::Path
                    );
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(current)
    }
    pub fn read(&mut self, path: &Path) -> Result<String> {
        let file = self.resolve(path)?;
        ensure!(
            file.is_file() && file.metadata()?.len() <= 500_000,
            "not a regular text file under 500 KB"
        );
        let s = fs::read_to_string(file)?;
        ensure!(!s.contains('\0'), "binary file");
        self.reads.insert(path.into(), digest(s.as_bytes()));
        Ok(s)
    }
    pub fn list(&self, path: &Path) -> Result<Vec<PathBuf>> {
        let mut items = vec![];
        for entry in fs::read_dir(self.resolve(path)?)?.take(2000) {
            let file = entry?.path();
            let rel = file.strip_prefix(&self.root)?;
            if self.resolve(rel).is_ok() {
                items.push(rel.into())
            }
        }
        items.sort();
        Ok(items)
    }
    pub fn write(&mut self, path: &Path, content: &str) -> Result<()> {
        ensure!(
            content.len() <= 500_000 && !content.contains('\0'),
            "invalid text or too large"
        );
        let file = self.resolve(path)?;
        let parent = file.parent().context("missing parent")?;
        let before = if file.try_exists()? {
            let seen = self
                .reads
                .get(path)
                .context("read the file before editing")?;
            ensure!(
                file.is_file() && file.metadata()?.len() <= 500_000,
                "unsupported target"
            );
            let s = fs::read_to_string(&file)?;
            ensure!(&digest(s.as_bytes()) == seen, "stale edit, read again");
            if s == content {
                return Ok(());
            }
            Some(s)
        } else {
            ensure!(
                !self.reads.contains_key(path),
                "file disappeared since read"
            );
            None
        };
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
        ensure!(self.resolve(path)? == file, PolicyError::Path);
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(content.as_bytes())?;
        if before.is_some() {
            tmp.as_file()
                .set_permissions(file.metadata()?.permissions())?
        }
        tmp.as_file().sync_all()?;
        if let Some(ref original) = before {
            ensure!(
                self.resolve(path)? == file && fs::read(&file)? == original.as_bytes(),
                "concurrent change"
            );
            tmp.persist(&file)?;
        } else {
            tmp.persist_noclobber(&file)?;
        }
        let hash = digest(content.as_bytes());
        self.reads.insert(path.into(), hash.clone());
        let record = self.changes.entry(path.into()).or_insert(Change {
            before,
            after_hash: String::new(),
        });
        record.after_hash = hash;
        if record.before.as_deref() == Some(content) {
            self.changes.remove(path);
        }
        Ok(())
    }
    pub fn replace(&mut self, path: &Path, old: &str, new: &str, all: bool) -> Result<()> {
        let s = self.current(path)?;
        ensure!(
            !old.is_empty() && s.contains(old) && (all || s.matches(old).count() == 1),
            "replacement target is absent or ambiguous"
        );
        self.write(
            path,
            &if all {
                s.replace(old, new)
            } else {
                s.replacen(old, new, 1)
            },
        )
    }
    pub fn current(&self, path: &Path) -> Result<String> {
        let hash = self.reads.get(path).context("read before editing")?;
        let s = fs::read_to_string(self.resolve(path)?)?;
        ensure!(&digest(s.as_bytes()) == hash, "stale edit");
        Ok(s)
    }
    pub fn patch(&mut self, path: &Path, patch: &str) -> Result<()> {
        let current = self.current(path)?;
        let patch = diffy::Patch::from_str(patch)?;
        self.write(path, &diffy::apply(&current, &patch)?)
    }
    pub fn fingerprint(&self) -> Result<String> {
        let mut hasher = Sha256::new();
        for (p, c) in &self.changes {
            let hash = digest(&fs::read(self.resolve(p)?)?);
            if hash != c.after_hash {
                bail!("changed after edit: {}", p.display())
            }
            hasher.update(p.as_os_str().as_encoded_bytes());
            hasher.update(hash.as_bytes());
        }
        Ok(format!("{:x}", hasher.finalize()))
    }
    pub fn undo(&mut self) -> Result<()> {
        self.fingerprint()?;
        for (path, change) in &self.changes {
            let file = self.resolve(path)?;
            ensure!(
                digest(&fs::read(&file)?) == change.after_hash,
                "conflicting change"
            );
            match &change.before {
                Some(old) => {
                    let mut temp =
                        tempfile::NamedTempFile::new_in(file.parent().context("missing parent")?)?;
                    temp.write_all(old.as_bytes())?;
                    temp.as_file()
                        .set_permissions(file.metadata()?.permissions())?;
                    temp.persist(file)?;
                }
                None => fs::remove_file(file)?,
            }
        }
        self.changes.clear();
        self.reads.clear();
        Ok(())
    }
}
/// Hash the non-ignored source tree. A partial scan must never count as evidence.
pub fn tree_id(root: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut remaining = 256_000_000usize;
    let mut walker = ignore::WalkBuilder::new(root);
    walker
        .require_git(false)
        .follow_links(false)
        .sort_by_file_path(|a, b| a.cmp(b));
    for item in walker.build() {
        let item = item?;
        let path = item.path();
        let rel = path.strip_prefix(root)?;
        if !allowed(rel) || !item.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= remaining as u64,
            "workspace exceeds verification budget"
        );
        let bytes = fs::read(path)?;
        remaining = remaining
            .checked_sub(bytes.len())
            .context("workspace exceeds verification budget")?;
        hasher.update(rel.as_os_str().as_encoded_bytes());
        hasher.update([0]);
        hasher.update(Sha256::digest(&bytes));
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_preexisting_edits_and_detects_conflicts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut ws = Workspace::new(tmp.path())?;
        let p = Path::new("x");
        fs::write(tmp.path().join(p), "mine")?;
        assert!(ws.write(p, "overwrite").is_err());
        ws.read(p)?;
        ws.replace(p, "mine", "agent", false)?;
        ws.undo()?;
        assert_eq!(ws.read(p)?, "mine");
        ws.write(p, "agent")?;
        fs::write(tmp.path().join(p), "external")?;
        assert!(ws.undo().is_err());
        assert!(ws.write(p, "overwrite").is_err());
        assert_eq!(ws.read(p)?, "external");
        Ok(())
    }
    #[test]
    fn protected_paths() {
        for p in [
            "/tmp/file",
            "../secret",
            ".env",
            ".git/config",
            "C:\\Users\\name",
            "key.pem",
            "foo/../../file",
        ] {
            assert!(!allowed(Path::new(p)), "{p}")
        }
    }
    #[cfg(unix)]
    #[test]
    fn refuses_symlink() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("loop"))?;
        assert!(
            Workspace::new(tmp.path())?
                .write(Path::new("loop/file"), "x")
                .is_err()
        );
        Ok(())
    }
}
