//! Restrict model access to regular workspace files. No user shell is involved.
use anyhow::{Context, Result, ensure};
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
                !s.chars().any(char::is_control)
                    && !s.starts_with('.')
                    && !s.contains([':', '\\', '\0'])
                    && !s.ends_with([' ', '.'])
                    && !matches!(
                        s.as_str(),
                        "node_modules"
                            | "target"
                            | "id_rsa"
                            | "id_ed25519"
                            | "id_ecdsa"
                            | "id_dsa"
                            | "authorized_keys"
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
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Change {
    pub before: Option<String>,
    pub after_hash: Option<String>,
    #[serde(default)]
    pub original_mode: Option<u32>,
}
pub type WriteCheck = fn(&Path, &str) -> Result<Option<String>>;
type Journal = Box<dyn Fn(&serde_json::Value) -> Result<()> + Send + Sync>;
pub struct Draft {
    pub path: PathBuf,
    pub content: String,
    pub before: Option<String>,
}
impl Draft {
    pub fn diff(&self) -> String {
        let mut opts = diffy::DiffOptions::new();
        let label = self.path.display();
        opts.set_original_filename(if self.before.is_some() {
            format!("a/{label}")
        } else {
            "/dev/null".into()
        });
        opts.set_modified_filename(format!("b/{label}"));
        opts.create_patch(self.before.as_deref().unwrap_or_default(), &self.content)
            .to_string()
    }
}
enum WriteMode {
    Live,
    Preview(Option<Draft>),
}
pub struct Workspace {
    mode: WriteMode,
    journal: Option<Journal>,
    pub journal_pending: bool,
    pub write_check: Option<WriteCheck>,
    pub block_invalid: bool,
    pub warning: Option<String>,
    root: PathBuf,
    reads: HashMap<PathBuf, String>,
    read_ranges: HashMap<PathBuf, std::ops::Range<usize>>,
    pub changes: BTreeMap<PathBuf, Change>,
}
fn mode(file: &Path) -> Result<Option<u32>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(Some(file.metadata()?.permissions().mode() & 0o777))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(None)
    }
}
impl Workspace {
    pub fn new(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        ensure!(
            root.is_dir() && root.parent().is_some(),
            "choose a project directory"
        );
        Ok(Self {
            mode: WriteMode::Live,
            journal: None,
            journal_pending: false,
            write_check: None,
            block_invalid: false,
            warning: None,
            root,
            reads: HashMap::new(),
            read_ranges: HashMap::new(),
            changes: BTreeMap::new(),
        })
    }
    /// Persist a single transition with the prior ledger before touching the
    /// destination. A rename has two transitions, including its rollback path.
    pub fn set_journal(
        &mut self,
        writer: impl Fn(&serde_json::Value) -> Result<()> + Send + Sync + 'static,
    ) {
        self.journal = Some(Box::new(writer));
    }
    fn prepare(
        &mut self,
        path: &Path,
        before: Option<&str>,
        original_mode: Option<u32>,
        next: Option<&str>,
    ) -> Result<()> {
        if let Some(change) = self.changes.get(path) {
            self.check(path, change)?;
        }
        let Some(write) = &self.journal else {
            return Ok(());
        };
        let mut intended = self.changes.get(path).cloned().unwrap_or_else(|| Change {
            before: before.map(str::to_owned),
            original_mode,
            after_hash: None,
        });
        intended.after_hash = next.map(|s| digest(s.as_bytes()));
        write(&serde_json::json!({"intentVersion":1,"applied":self.changes,"path":path,"intended":intended})).context("could not persist edit intent")?;
        self.journal_pending = true;
        Ok(())
    }
    /// Old ledgers contain a path map. An interrupted write also contains a
    /// candidate transition. Only recognize the before and after hashes.
    pub fn load_changes(&mut self, mut data: serde_json::Value) -> Result<()> {
        if data.get("intentVersion").and_then(|v| v.as_u64()) != Some(1) {
            self.changes = serde_json::from_value(data)?;
            return Ok(());
        }
        let path: PathBuf = serde_json::from_value(data["path"].take())?;
        let intended: Change = serde_json::from_value(data["intended"].take())?;
        let mut applied: BTreeMap<PathBuf, Change> =
            serde_json::from_value(data["applied"].take())?;
        let file = self.resolve(&path)?;
        let actual = if file.try_exists()? {
            Some(digest(self.inspect(&path)?.as_bytes()))
        } else {
            None
        };
        let original = intended.before.as_deref().map(|s| digest(s.as_bytes()));
        let prior = applied.get(&path).map_or(&original, |c| &c.after_hash);
        if actual == intended.after_hash {
            if original == actual {
                applied.remove(&path);
            } else {
                applied.insert(path, intended);
            }
        } else {
            ensure!(
                &actual == prior,
                "conflict after interrupted edit: {}",
                path.display()
            );
        }
        self.changes = applied;
        Ok(())
    }
    fn platform_root(&self) -> Option<&Path> {
        self.root.ancestors().find(|dir| {
            (dir.join("src/workspace-guard.ts").is_file() && dir.join("package.json").is_file())
                || (dir.join("crates/fixo-workspace/src/lib.rs").is_file()
                    && dir.join("apps/fixo/Cargo.toml").is_file())
        })
    }
    pub fn platform(&self) -> bool {
        self.platform_root().is_some()
    }
    pub fn ensure_editable(&self, path: &Path) -> Result<()> {
        let Some(platform) = self.platform_root() else {
            return Ok(());
        };
        let relative = self.root.strip_prefix(platform)?.join(path);
        for c in relative.components() {
            let name = c.as_os_str().to_string_lossy().to_lowercase();
            ensure!(
                !matches!(
                    name.as_str(),
                    "src"
                        | "node_modules"
                        | "dist"
                        | "crates"
                        | "apps"
                        | "xtask"
                        | "package.json"
                        | "package-lock.json"
                        | "cargo.toml"
                        | "cargo.lock"
                        | "rust-toolchain.toml"
                ) && !(name.starts_with("tsconfig") && name.ends_with(".json")),
                "protected FIXO runtime path {}",
                relative.display()
            );
        }
        Ok(())
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn resolve(&self, path: &Path) -> Result<PathBuf> {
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
    pub fn inspect(&self, path: &Path) -> Result<String> {
        let file = self.resolve(path)?;
        ensure!(
            file.is_file() && file.metadata()?.len() <= 500_000,
            "not a regular text file under 500 KB"
        );
        let s = fs::read_to_string(file)?;
        ensure!(!s.contains('\0'), "binary file");
        Ok(s)
    }
    pub fn read(&mut self, path: &Path) -> Result<String> {
        let s = self.inspect(path)?;
        self.record_read(path, &s, 0..s.len())?;
        Ok(s)
    }
    /// Record exactly the snapshot used for the tool result. The full digest
    /// protects against stale writes even when only a few lines were shown.
    pub fn record_read(
        &mut self,
        path: &Path,
        s: &str,
        range: std::ops::Range<usize>,
    ) -> Result<()> {
        ensure!(s.get(range.clone()).is_some(), "invalid read range");
        let hash = digest(s.as_bytes());
        if let Some(old) = self.changes.get(path) {
            ensure!(
                old.after_hash.as_ref() == Some(&hash),
                "file changed outside this run"
            );
        }
        self.reads.insert(path.into(), hash);
        if range == (0..s.len()) {
            self.read_ranges.remove(path);
        } else {
            self.read_ranges.insert(path.to_owned(), range);
        }
        Ok(())
    }
    pub fn forget_read(&mut self, path: &Path) {
        self.reads.remove(path);
        self.read_ranges.remove(path);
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
    pub fn preview_next(&mut self) {
        self.mode = WriteMode::Preview(None);
    }
    pub fn take_preview(&mut self) -> Option<Draft> {
        match std::mem::replace(&mut self.mode, WriteMode::Live) {
            WriteMode::Live => None,
            WriteMode::Preview(draft) => draft,
        }
    }
    pub fn write(&mut self, path: &Path, content: &str) -> Result<()> {
        self.ensure_editable(path)?;
        ensure!(
            content.len() <= 500_000 && !content.contains('\0'),
            "invalid text or too large"
        );
        let file = self.resolve(path)?;
        let parent = file.parent().context("missing parent")?;
        let original_mode = if file.try_exists()? {
            mode(&file)?
        } else {
            None
        };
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
            if let Some(range) = self.read_ranges.get(path) {
                let prefix = s.get(..range.start).context("invalid read prefix")?;
                let suffix = s.get(range.end..).context("invalid read suffix")?;
                ensure!(
                    content.len() >= prefix.len() + suffix.len()
                        && content.starts_with(prefix)
                        && content.ends_with(suffix),
                    "edit outside the last read range, read the affected lines first"
                );
            }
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
        self.warning = None;
        if let Some(check) = self.write_check
            && let Some(warning) = check(path, content)?
        {
            ensure!(
                !self.block_invalid,
                "syntax check failed before writing: {warning}"
            );
            self.warning = Some(warning)
        }
        if let WriteMode::Preview(draft) = &mut self.mode {
            *draft = Some(Draft {
                path: path.to_owned(),
                content: content.to_owned(),
                before,
            });
            return Ok(());
        }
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
        self.prepare(path, before.as_deref(), original_mode, Some(content))?;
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
        // A successful edit can shift line numbers. Require another range
        // read before making a second edit to a partially inspected file.
        if self.read_ranges.remove(path).is_some() {
            self.reads.remove(path);
        } else {
            self.reads.insert(path.into(), hash.clone());
        }
        let record = self.changes.entry(path.into()).or_insert(Change {
            before,
            original_mode,
            after_hash: None,
        });
        record.after_hash = Some(hash);
        if record.before.as_deref() == Some(content) {
            self.changes.remove(path);
        }
        Ok(())
    }
    pub fn delete(&mut self, path: &Path) -> Result<()> {
        ensure!(
            matches!(self.mode, WriteMode::Live),
            "cannot delete while drafting"
        );
        self.ensure_editable(path)?;
        ensure!(
            !self.read_ranges.contains_key(path),
            "read the whole file before deleting it"
        );
        let before = self.current(path)?;
        let file = self.resolve(path)?;
        let original_mode = mode(&file)?;
        self.prepare(path, Some(&before), original_mode, None)?;
        ensure!(
            self.resolve(path)? == file && fs::read(&file)? == before.as_bytes(),
            "concurrent change"
        );
        fs::remove_file(&file)?;
        self.reads.remove(path);
        let record = self.changes.entry(path.into()).or_insert(Change {
            before: Some(before),
            original_mode,
            after_hash: None,
        });
        record.after_hash = None;
        if record.before.is_none() {
            self.changes.remove(path);
        }
        Ok(())
    }
    pub fn rename(&mut self, from: &Path, to: &Path) -> Result<()> {
        ensure!(
            matches!(self.mode, WriteMode::Live),
            "cannot rename while drafting"
        );
        self.ensure_editable(from)?;
        self.ensure_editable(to)?;
        ensure!(
            !self.read_ranges.contains_key(from),
            "read the whole file before renaming it"
        );
        let source = self.resolve(from)?;
        let target = self.resolve(to)?;
        ensure!(!target.try_exists()?, "rename destination exists");
        let content = self.current(from)?;
        let parent = target.parent().context("missing parent")?;
        fs::create_dir_all(parent)?;
        ensure!(self.resolve(to)? == target, PolicyError::Path);
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(content.as_bytes())?;
        tmp.as_file()
            .set_permissions(source.metadata()?.permissions())?;
        tmp.as_file().sync_all()?;
        self.prepare(to, None, None, Some(&content))?;
        ensure!(self.resolve(to)? == target, PolicyError::Path);
        tmp.persist_noclobber(&target)?;
        let hash = digest(content.as_bytes());
        self.reads.insert(to.into(), hash.clone());
        let entry = self.changes.entry(to.into()).or_insert(Change {
            before: None,
            original_mode: None,
            after_hash: None,
        });
        entry.after_hash = Some(hash);
        if entry.before.as_deref() == Some(&content) {
            self.changes.remove(to);
        }
        if let Err(e) = self.delete(from) {
            self.delete(to)
                .context("source changed and destination could not be rolled back")?;
            return Err(e);
        }
        Ok(())
    }
    pub fn replace(&mut self, path: &Path, old: &str, new: &str, all: bool) -> Result<()> {
        self.replace_text(path, old, new, all, !all)
    }
    pub fn replace_text(
        &mut self,
        path: &Path,
        old: &str,
        new: &str,
        all: bool,
        unique: bool,
    ) -> Result<()> {
        use std::borrow::Cow;
        ensure!(!old.is_empty(), "empty replacement target");
        let mut source = self.current(path)?;
        // Account for models that normalize CRLF in a file excerpt. Do not
        // rewrite line endings in mixed files or trim meaningful whitespace.
        let crlf = source.contains("\r\n")
            && source
                .match_indices('\n')
                .all(|(i, _)| i > 0 && source.as_bytes()[i - 1] == b'\r');
        fn endings(text: &str, crlf: bool) -> Cow<'_, str> {
            if crlf && text.contains('\n') && !text.contains('\r') {
                Cow::Owned(text.replace('\n', "\r\n"))
            } else {
                Cow::Borrowed(text)
            }
        }
        let old = endings(old, crlf);
        let new = endings(new, crlf);
        ensure!(old != new, "replacement is identical");
        let old = old.as_ref();
        let new = new.as_ref();
        let scope = self
            .read_ranges
            .get(path)
            .cloned()
            .unwrap_or(0..source.len());
        let excerpt = source.get(scope.clone()).context("invalid read range")?;
        let Some(first) = excerpt.find(old) else {
            let hint = old.lines().map(str::trim).find(|s| !s.is_empty());
            if let Some(line) = hint.and_then(|h| {
                excerpt
                    .lines()
                    .position(|l| l.split_whitespace().eq(h.split_whitespace()))
            }) {
                let start = source[..scope.start]
                    .bytes()
                    .filter(|b| *b == b'\n')
                    .count();
                anyhow::bail!(
                    "exact target missing. Check spacing and surrounding lines near line {}",
                    start + line + 1
                );
            }
            anyhow::bail!("exact target missing from the last read. Read the relevant lines again");
        };
        ensure!(
            all || !unique || excerpt.rfind(old) == Some(first),
            "ambiguous replacement target. Include surrounding text or select a smaller read range"
        );
        let occurrences = if all { source.matches(old).count() } else { 1 };
        ensure!(
            source.len().saturating_add(
                new.len()
                    .saturating_sub(old.len())
                    .saturating_mul(occurrences)
            ) <= 500_000,
            "replacement exceeds the text file limit"
        );
        if all {
            ensure!(
                source.find(old).is_some_and(|i| i >= scope.start)
                    && source
                        .rfind(old)
                        .is_some_and(|i| i + old.len() <= scope.end),
                "replaceAll would change text outside the last read range"
            );
            source = source.replace(old, new);
        } else {
            let offset = scope.start + first;
            source.replace_range(offset..offset + old.len(), new);
        }
        self.write(path, &source)
    }
    pub fn current(&self, path: &Path) -> Result<String> {
        let hash = self.reads.get(path).context("read before editing")?;
        let file = self.resolve(path)?;
        ensure!(
            file.is_file() && file.metadata()?.len() <= 500_000,
            "unsupported target"
        );
        let s = fs::read_to_string(file)?;
        ensure!(&digest(s.as_bytes()) == hash, "stale edit");
        Ok(s)
    }
    pub fn patch_target(diff: &str) -> Result<PathBuf> {
        let patch = diffy::Patch::from_str(diff)?;
        let original = patch.original().context("missing original filename")?;
        let modified = patch.modified().context("missing modified filename")?;
        let old = original.strip_prefix("a/").unwrap_or(original);
        let new = modified.strip_prefix("b/").unwrap_or(modified);
        ensure!(old == new, "patch filenames must agree");
        Ok(PathBuf::from(old))
    }
    pub fn apply_diff(
        &mut self,
        diff: &str,
        grants: &[PathBuf],
        specified: Option<&str>,
    ) -> Result<()> {
        let target = Self::patch_target(diff)?;
        let path = target.as_path();
        ensure!(
            specified.is_none_or(|s| Path::new(s) == path),
            "patch filenames must agree"
        );
        ensure!(grants.iter().any(|p| p == path), PolicyError::Approval);
        self.patch(path, diff)
    }
    pub fn patch(&mut self, path: &Path, patch: &str) -> Result<()> {
        let current = self.current(path)?;
        let patch = diffy::Patch::from_str(patch)?;
        self.write(path, &diffy::apply(&current, &patch)?)
    }
    fn check(&self, path: &Path, change: &Change) -> Result<()> {
        let file = self.resolve(path)?;
        match &change.after_hash {
            Some(expected) => ensure!(
                file.is_file()
                    && file.metadata()?.len() <= 500_000
                    && digest(&fs::read(&file)?) == *expected,
                "changed after edit: {}",
                path.display()
            ),
            None => ensure!(
                !file.try_exists()?,
                "recreated after deletion: {}",
                path.display()
            ),
        }
        Ok(())
    }
    pub fn diff(&self) -> Result<String> {
        self.fingerprint()?;
        let mut text = String::new();
        for (p, c) in &self.changes {
            let after = if c.after_hash.is_some() {
                fs::read_to_string(self.resolve(p)?)?
            } else {
                String::new()
            };
            let label = p.display();
            let mut opts = diffy::DiffOptions::new();
            opts.set_original_filename(if c.before.is_some() {
                format!("a/{label}")
            } else {
                "/dev/null".into()
            });
            opts.set_modified_filename(if c.after_hash.is_some() {
                format!("b/{label}")
            } else {
                "/dev/null".into()
            });
            text.push_str(
                &opts
                    .create_patch(c.before.as_deref().unwrap_or(""), &after)
                    .to_string(),
            );
        }
        Ok(text)
    }
    pub fn fingerprint(&self) -> Result<String> {
        let mut hasher = Sha256::new();
        for (p, c) in &self.changes {
            self.check(p, c)?;
            hasher.update(p.as_os_str().as_encoded_bytes());
            hasher.update([0]);
            hasher.update(c.after_hash.as_deref().unwrap_or("deleted").as_bytes());
        }
        Ok(format!("{:x}", hasher.finalize()))
    }
    pub fn undo(&mut self) -> Result<()> {
        // Another undo may have stopped midway. Validate every remaining target
        // before restoring any, and leave already-restored files untouched.
        let mut pending = vec![];
        for (path, change) in &self.changes {
            let file = self.resolve(path)?;
            let restored = match &change.before {
                Some(original) => {
                    file.try_exists()?
                        && self.inspect(path)? == *original
                        && change
                            .original_mode
                            .is_none_or(|value| mode(&file).ok().flatten() == Some(value))
                }
                None => !file.try_exists()?,
            };
            if !restored {
                self.check(path, change)?;
                pending.push((path, change));
            }
        }
        for (path, change) in pending {
            let file = self.resolve(path)?;
            self.check(path, change)?;
            match &change.before {
                Some(old) => {
                    let mut temp =
                        tempfile::NamedTempFile::new_in(file.parent().context("missing parent")?)?;
                    temp.write_all(old.as_bytes())?;
                    #[cfg(unix)]
                    if let Some(mode) = change.original_mode {
                        use std::os::unix::fs::PermissionsExt;
                        temp.as_file()
                            .set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
                    } else if file.exists() {
                        temp.as_file()
                            .set_permissions(file.metadata()?.permissions())?;
                    }
                    temp.as_file().sync_all()?;
                    self.check(path, change)?;
                    if change.after_hash.is_some() {
                        temp.persist(file)?;
                    } else {
                        temp.persist_noclobber(file)?;
                    }
                }
                None => fs::remove_file(file)?,
            }
        }
        self.changes.clear();
        self.reads.clear();
        self.read_ranges.clear();
        Ok(())
    }
}
/// Hash the non-ignored source tree. A partial scan must never count as evidence.
pub fn tree_id(root: &Path) -> Result<String> {
    scan(root, None)
}
/// Copy the exact set of files covered by verification into a new private directory.
pub fn snapshot(root: &Path, destination: &Path) -> Result<String> {
    let dest = destination.canonicalize()?;
    let root = root.canonicalize()?;
    ensure!(
        dest.is_dir() && !dest.starts_with(&root) && fs::read_dir(&dest)?.next().is_none(),
        "snapshot requires an empty destination outside the project"
    );
    let id = scan(&root, Some(&dest))?;
    ensure!(
        tree_id(&root)? == id && tree_id(&dest)? == id,
        "workspace changed during snapshot"
    );
    Ok(id)
}
fn scan(root: &Path, dest: Option<&Path>) -> Result<String> {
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
        if let Some(base) = dest {
            let file = base.join(rel);
            fs::create_dir_all(file.parent().context("missing directory")?)?;
            let mut f = fs::File::create_new(&file)?;
            f.write_all(&bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(fs::Permissions::from_mode(
                    meta.permissions().mode() & 0o777,
                ))?;
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hasher.update((meta.permissions().mode() & 0o777).to_le_bytes());
        }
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
    fn failed_journal_or_concurrent_edit_discards_the_temporary_file() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("original.txt");
        fs::write(&path, "user work")?;
        let mut ws = Workspace::new(tmp.path())?;
        let rel = Path::new("original.txt");
        ws.read(rel)?;
        ws.set_journal(|_| anyhow::bail!("fixture journal unavailable"));
        assert!(ws.replace(rel, "user work", "edit", false).is_err());
        assert_eq!(fs::read_to_string(&path)?, "user work");
        assert!(ws.changes.is_empty());
        let other = path.clone();
        ws.set_journal(move |_| {
            fs::write(&other, "external edit")?;
            Ok(())
        });
        assert!(ws.replace(rel, "user work", "edit", false).is_err());
        assert_eq!(fs::read_to_string(path)?, "external edit");
        assert!(ws.changes.is_empty());
        assert_eq!(fs::read_dir(tmp.path())?.count(), 1);
        Ok(())
    }
    #[test]
    fn replacements_preserve_crlf_and_undo_refuses_to_discard_unrelated_work() -> Result<()> {
        let root = tempfile::tempdir()?;
        let file = Path::new("notes");
        let original = "a\r\n  with space\r\nlast\r\n";
        fs::write(root.path().join(file), original)?;
        let mut ws = Workspace::new(root.path())?;
        ws.read(file)?;
        let error = ws
            .replace(file, "  with    space", "wrong", false)
            .err()
            .context("missing hint")?;
        assert!(error.to_string().contains("line 2"));
        assert!(ws.replace(file, "", "new", false).is_err());
        assert!(ws.replace(file, "a", "a", false).is_err());
        assert!(ws.changes.is_empty());
        ws.replace(file, "a\n  with space", "first\n字", false)?;
        assert_eq!(
            fs::read_to_string(root.path().join(file))?,
            "first\r\n字\r\nlast\r\n"
        );
        ws.write(Path::new("created"), "new")?;
        fs::write(root.path().join("mine"), "independent")?;
        ws.undo()?;
        assert_eq!(fs::read_to_string(root.path().join(file))?, original);
        assert!(!root.path().join("created").exists());
        assert_eq!(fs::read_to_string(root.path().join("mine"))?, "independent");
        Ok(())
    }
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
        assert!(ws.read(p).is_err());
        assert_eq!(fs::read_to_string(tmp.path().join(p))?, "external");
        Ok(())
    }
    #[test]
    fn rename_delete_undo_and_preflight() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut ws = Workspace::new(tmp.path())?;
        let a = Path::new("a");
        let b = Path::new("sub/b");
        fs::write(tmp.path().join(a), "original\n")?;
        assert!(ws.delete(a).is_err());
        ws.read(a)?;
        ws.write(a, "changed\n")?;
        ws.rename(a, b)?;
        assert!(ws.diff()?.contains("-original"));
        let saved = serde_json::to_string(&ws.changes)?;
        ws.changes = serde_json::from_str(&saved)?;
        fs::write(tmp.path().join(a), "elsewhere")?;
        assert!(ws.undo().is_err());
        assert_eq!(ws.read(b)?, "changed\n");
        fs::remove_file(tmp.path().join(a))?;
        ws.undo()?;
        assert_eq!(ws.read(a)?, "original\n");
        assert!(!tmp.path().join(b).exists());
        ws.write(b, "keep")?;
        assert!(ws.rename(a, b).is_err());
        ws.delete(b)?;
        assert!(ws.changes.is_empty());
        ws.delete(a)?;
        ws.undo()?;
        assert_eq!(ws.read(a)?, "original\n");
        Ok(())
    }
    #[test]
    fn protected_fixo_paths_include_nested_invocations_and_both_layouts() -> Result<()> {
        for (manifest, source) in [
            ("package.json", "src/workspace-guard.ts"),
            ("apps/fixo/Cargo.toml", "crates/fixo-workspace/src/lib.rs"),
        ] {
            let tmp = tempfile::tempdir()?;
            for file in [manifest, source] {
                let file = tmp.path().join(file);
                fs::create_dir_all(file.parent().context("parent")?)?;
                fs::write(file, "")?;
            }
            let mut ws = Workspace::new(tmp.path())?;
            for path in [
                "sRC/a",
                "Dist/test",
                "Package.json",
                "package-lock.json",
                "TSconfig.Build.JSON",
                "node_modules/a",
                "crates/lib.rs",
                "apps/fixo/new",
                "Cargo.toml",
                "Cargo.lock",
                "xtask/code",
            ] {
                let error = ws
                    .ensure_editable(Path::new(path))
                    .err()
                    .context("expected rejection")?;
                assert!(error.to_string().contains(path));
            }
            for path in [
                "README.md",
                "docs/spec.md",
                "tests/sample.ts",
                "resource/file",
                "user-src/file",
                "subsrc/file",
            ] {
                ws.write(Path::new(path), "ok")?;
            }
            let src = tmp.path().join(source);
            let mut nested = Workspace::new(src.parent().context("directory")?)?;
            assert!(nested.platform());
            assert!(nested.write(Path::new("other"), "x").is_err());
            assert!(ws.write(&src, "x").is_err());
        }
        Ok(())
    }
    #[test]
    fn workspace_reads_only_bounded_relative_regular_text_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ws = Workspace::new(root)?;
        fs::create_dir(root.join("dir"))?;
        fs::write(root.join("text"), "ok")?;
        fs::write(root.join("binary"), b"ok\0binary")?;
        fs::write(root.join("large"), vec![b'a'; 500_001])?;
        assert_eq!(ws.inspect(Path::new("./text"))?, "ok");
        for file in [
            "dir",
            "missing",
            "binary",
            "large",
            "dir/../text",
            "../outside",
        ] {
            assert!(ws.inspect(Path::new(file)).is_err());
        }
        assert!(ws.inspect(&root.join("text")).is_err());
        #[cfg(unix)]
        {
            let out = tempfile::tempdir()?;
            fs::write(out.path().join("text"), "outside")?;
            std::os::unix::fs::symlink(out.path(), root.join("link"))?;
            assert!(ws.inspect(Path::new("link/text")).is_err());
        }
        Ok(())
    }
    #[test]
    fn self_protection_applies_only_inside_fixo() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut ws = Workspace::new(tmp.path())?;
        let p = Path::new("src/a");
        ws.write(p, "ok")?;
        fs::write(tmp.path().join("src/workspace-guard.ts"), "")?;
        fs::write(tmp.path().join("package.json"), "{}")?;
        assert!(ws.write(p, "blocked").is_err());
        assert!(ws.delete(p).is_err());
        assert!(ws.rename(p, Path::new("b")).is_err());
        assert!(ws.write(Path::new("xtask/a"), "x").is_err());
        ws.write(Path::new("notes/a"), "ok")?;
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn executable_bit_is_part_of_evidence_and_is_preserved_in_snapshots() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir()?;
        let dest = tempfile::tempdir()?;
        let file = root.path().join("check.sh");
        fs::write(&file, "#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
        let old = tree_id(root.path())?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
        let new = snapshot(root.path(), dest.path())?;
        assert_ne!(old, new);
        assert_eq!(new, tree_id(dest.path())?);
        assert_eq!(
            fs::metadata(dest.path().join("check.sh"))?
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        Ok(())
    }
    #[test]
    fn isolated_snapshot_preserves_visible_source_and_omits_ignored_data() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dest = tempfile::tempdir()?;
        fs::create_dir(root.path().join("src"))?;
        fs::write(root.path().join("src/main.rs"), "fn main(){}")?;
        fs::write(root.path().join(".env"), "private")?;
        fs::write(root.path().join(".gitignore"), "cache.txt\n")?;
        fs::write(root.path().join("cache.txt"), "x")?;
        assert_eq!(snapshot(root.path(), dest.path())?, tree_id(root.path())?);
        assert!(dest.path().join("src/main.rs").is_file());
        assert!(!dest.path().join(".env").exists());
        assert!(!dest.path().join("cache.txt").exists());
        assert!(snapshot(root.path(), dest.path()).is_err());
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
            ".env.local",
            ".ssh/id_rsa",
            "secrets/credentials",
            "authorized_keys",
            "private.key",
            "providers.json",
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
