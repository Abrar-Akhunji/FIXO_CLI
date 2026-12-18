//! Restrict model access to regular workspace files. No user shell is involved.
use anyhow::{Context, Result, ensure};
use fixo_core::PolicyError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Read, Write},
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
    #[serde(default)]
    step: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    previous: Vec<Revision>,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    grouped: bool,
    pub before: Option<String>,
    pub after_hash: Option<String>,
    #[serde(default)]
    after_mode: Option<u32>,
    #[serde(default)]
    pub original_mode: Option<u32>,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Revision {
    #[serde(default)]
    grouped: bool,
    step: u64,
    content: Option<String>,
    mode: Option<u32>,
}
impl Change {
    // Keep a net-zero side of a rename until its other side can be undone too.
    fn keeps_rename(&self) -> bool {
        self.grouped || self.previous.iter().any(|r| r.grouped)
    }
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
/// A single in-memory redo point. The on-disk journal remains the source of truth.
pub struct Redo {
    root: PathBuf,
    ledger: String,
    edits: Vec<(PathBuf, Change, Change)>,
}
impl Redo {
    pub fn targets(&self) -> impl Iterator<Item = (&Path, bool)> {
        self.edits
            .iter()
            .map(|(p, restore, _)| (p.as_path(), restore.before.is_some()))
    }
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
// Staged contents stay private while the journal or a concurrent change can reject the edit.
fn inherit_permissions(tmp: &tempfile::NamedTempFile, source: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bits = source.metadata()?.permissions().mode() & 0o777;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(bits))?;
    }
    #[cfg(not(unix))]
    tmp.as_file()
        .set_permissions(source.metadata()?.permissions())?;
    tmp.as_file().sync_all()?;
    Ok(())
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
    fn next_step(&self) -> Result<u64> {
        self.changes
            .values()
            .map(|change| change.step)
            .max()
            .unwrap_or_default()
            .checked_add(1)
            .context("edit counter exhausted")
    }

    fn intent(&self, path: &Path, intended: &Change) -> Result<()> {
        if let Some(write) = &self.journal {
            write(&serde_json::json!({"intentVersion":1,"applied":self.changes,"path":path,"intended":intended})).context("could not persist edit intent")?;
        }
        Ok(())
    }
    fn prepare(
        &mut self,
        path: &Path,
        before: Option<&str>,
        original_mode: Option<u32>,
        next: Option<(&str, Option<u32>)>,
        group: Option<u64>,
    ) -> Result<Change> {
        let step = match group {
            Some(n) => n,
            None => self.next_step()?,
        };
        let mut intended = if let Some(change) = self.changes.get(path) {
            self.check(path, change)?;
            let mut current = change.clone();
            current.previous.push(Revision {
                grouped: change.grouped,
                step: change.step,
                content: before.map(str::to_owned),
                mode: original_mode,
            });
            current
        } else {
            Change {
                before: before.map(str::to_owned),
                original_mode,
                after_hash: None,
                after_mode: None,
                step,
                previous: Vec::new(),
                truncated: false,
                grouped: false,
            }
        };
        intended.step = step;
        intended.grouped = group.is_some();
        intended.after_hash = next.map(|(s, _)| digest(s.as_bytes()));
        intended.after_mode = next.and_then(|(_, m)| m);
        self.intent(path, &intended)?;
        self.journal_pending = self.journal.is_some();
        Ok(intended)
    }
    fn record(&mut self, path: &Path, change: Change) {
        if change.before.as_deref().map(|s| digest(s.as_bytes())) == change.after_hash
            && change.original_mode == change.after_mode
            && !change.keeps_rename()
        {
            self.changes.remove(path);
        } else {
            self.changes.insert(path.to_owned(), change);
        }
        self.trim_history();
    }
    // Retain the original snapshot for full rollback even after the intermediate
    // history reaches its budget. Evict the oldest intermediate revisions first.
    fn trim_history(&mut self) {
        let mut bytes = 0usize;
        let mut count = 0usize;
        for entry in self.changes.values().flat_map(|c| &c.previous) {
            bytes += entry.content.as_ref().map_or(0, String::len);
            count += 1;
        }
        while count > 64 || bytes > 4 * 1024 * 1024 {
            let Some((_, change)) = self
                .changes
                .values_mut()
                .filter_map(|c| Some((c.previous.first()?.step, c)))
                .min_by_key(|(n, _)| *n)
            else {
                break;
            };
            let removed = change.previous.remove(0);
            bytes -= removed.content.as_ref().map_or(0, String::len);
            count -= 1;
            change.truncated = true;
        }
    }
    /// A rename uses one step for both paths. Check both before changing either,
    /// and restore deleted sources first so an interruption cannot lose both copies.
    pub fn undo_last(&mut self) -> Result<Vec<PathBuf>> {
        let step = self
            .changes
            .values()
            .map(|c| c.step)
            .max()
            .context("empty change set")?;
        ensure!(step != 0, "no recorded edit steps, use full undo");
        let mut pending = Vec::new();
        for (path, current) in &self.changes {
            if current.step != step {
                continue;
            }
            self.check(path, current)?;
            let mut intended = current.clone();
            let mut restore = current.clone();
            if let Some(previous) = intended.previous.pop() {
                restore.before = previous.content;
                restore.original_mode = previous.mode;
                intended.step = previous.step;
                intended.grouped = previous.grouped;
            } else {
                ensure!(
                    !current.truncated,
                    "older edit steps expired, use full undo"
                );
                intended.step = 0;
                intended.grouped = false;
            }
            intended.after_hash = restore.before.as_deref().map(|s| digest(s.as_bytes()));
            intended.after_mode = restore.original_mode;
            pending.push((path.clone(), restore, intended));
        }
        pending.sort_by_key(|(_, restore, _)| restore.before.is_none());
        let mut paths = vec![];
        for (path, restore, intended) in pending {
            self.intent(&path, &intended)?;
            let mut single = Self::new(&self.root)?;
            single.changes.insert(path.clone(), restore);
            single.undo()?;
            self.record(&path, intended);
            self.reads.remove(&path);
            self.read_ranges.remove(&path);
            paths.push(path);
        }
        Ok(paths)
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
            if original == actual
                && intended.original_mode == intended.after_mode
                && !intended.keeps_rename()
            {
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
        self.trim_history();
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
            file.try_exists()?,
            "File does not exist: {}",
            path.display()
        );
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
        let next_mode = if before.is_some() {
            original_mode
        } else {
            mode(tmp.path())?
        };
        tmp.as_file().sync_all()?;
        let intended = self.prepare(
            path,
            before.as_deref(),
            original_mode,
            Some((content, next_mode)),
            None,
        )?;
        ensure!(self.resolve(path)? == file, PolicyError::Path);
        if let Some(ref original) = before {
            ensure!(
                mode(&file)? == original_mode && fs::read(&file)? == original.as_bytes(),
                "concurrent change"
            );
            inherit_permissions(&tmp, &file)?;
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
        self.record(path, intended);
        Ok(())
    }
    pub fn delete(&mut self, path: &Path) -> Result<()> {
        self.delete_at(path, None)
    }
    fn delete_at(&mut self, path: &Path, step: Option<u64>) -> Result<()> {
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
        let intended = self.prepare(path, Some(&before), original_mode, None, step)?;
        ensure!(
            self.resolve(path)? == file
                && mode(&file)? == original_mode
                && fs::read(&file)? == before.as_bytes(),
            "concurrent change"
        );
        fs::remove_file(&file)?;
        self.reads.remove(path);
        self.record(path, intended);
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
        let source_mode = mode(&source)?;
        tmp.as_file().sync_all()?;
        let step = self.next_step()?;
        let intended = self.prepare(to, None, None, Some((&content, source_mode)), Some(step))?;
        ensure!(
            self.resolve(to)? == target && self.resolve(from)? == source,
            PolicyError::Path
        );
        ensure!(
            mode(&source)? == source_mode && fs::read(&source)? == content.as_bytes(),
            "concurrent change"
        );
        inherit_permissions(&tmp, &source)?;
        tmp.persist_noclobber(&target)?;
        let hash = digest(content.as_bytes());
        self.reads.insert(to.into(), hash);
        self.record(to, intended);
        if let Err(e) = self.delete_at(from, Some(step)) {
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
            anyhow::bail!(
                "exact target missing from the last read. Copy a unique substring verbatim from the read result into oldString, including spaces and punctuation"
            );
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
        let hash = self.reads.get(path).context("read before editing: call read_file with only path, wait for its output, then retry the edit")?;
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
                    && (change.after_mode.is_none() || mode(&file)? == change.after_mode)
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
            if c.before.as_deref().unwrap_or_default() == after
                && c.before.is_some() == c.after_hash.is_some()
            {
                continue;
            }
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
    fn capture_redo(&self, last: bool) -> Result<Redo> {
        let latest = self.changes.values().map(|c| c.step).max();
        let mut edits = Vec::new();
        let mut budget = 4usize * 1024 * 1024;
        for (path, change) in &self.changes {
            if last && Some(change.step) != latest {
                continue;
            }
            self.check(path, change)?;
            let before = if let Some(hash) = &change.after_hash {
                let content = self.inspect(path)?;
                ensure!(
                    digest(content.as_bytes()) == *hash,
                    "file changed during undo"
                );
                Some(content)
            } else {
                None
            };
            let cost = serde_json::to_vec(change)?.len() + before.as_ref().map_or(0, String::len);
            budget = budget
                .checked_sub(cost)
                .context("redo snapshot too large")?;
            let restore = Change {
                before,
                original_mode: change.after_mode,
                after_hash: None,
                after_mode: None,
                step: 0,
                previous: Vec::new(),
                truncated: false,
                grouped: false,
            };
            edits.push((path.clone(), restore, change.clone()));
        }
        Ok(Redo {
            root: self.root.clone(),
            ledger: String::new(),
            edits,
        })
    }
    pub fn undo_reversible(&mut self, last: bool) -> Result<(Vec<PathBuf>, Option<Redo>)> {
        // Undo remains available for legacy, oversized and interrupted journals.
        let mut redo = self.capture_redo(last).ok();
        let paths = if last {
            self.undo_last()?
        } else {
            let paths = self.changes.keys().cloned().collect();
            self.undo()?;
            paths
        };
        if let Some(point) = &mut redo {
            point.ledger = digest(&serde_json::to_vec(&self.changes)?);
            for (path, restore, original) in &mut point.edits {
                if let Some(current) = self.changes.get(path) {
                    restore.after_hash = current.after_hash.clone();
                    restore.after_mode = current.after_mode;
                } else {
                    restore.after_hash = original.before.as_deref().map(|s| digest(s.as_bytes()));
                    restore.after_mode = original.original_mode;
                }
            }
        }
        Ok((paths, redo))
    }
    pub fn redo(&mut self, mut point: Redo) -> Result<()> {
        ensure!(
            self.root == point.root && point.ledger == digest(&serde_json::to_vec(&self.changes)?),
            "Edit history changed since undo. Redo cancelled."
        );
        for (path, restore, _) in &point.edits {
            self.ensure_editable(path)?;
            self.check(path, restore)
                .context("Files changed since undo. Redo cancelled.")?;
        }
        // Restore destinations before removing sources in a rename.
        point
            .edits
            .sort_by_key(|(_, restore, _)| restore.before.is_none());
        for (path, restore, intended) in point.edits {
            self.intent(&path, &intended)?;
            let mut single = Self::new(&self.root)?;
            single.changes.insert(path.clone(), restore);
            single.undo()?;
            self.record(&path, intended);
            self.reads.remove(&path);
            self.read_ranges.remove(&path);
        }
        Ok(())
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
    tree_id_with_limit(root, fixo_core::DEFAULT_WORKSPACE_BYTES)
}
pub fn tree_id_with_limit(root: &Path, limit: u64) -> Result<String> {
    scan(root, None, limit)
}
/// Copy the exact set of files covered by verification into a new private directory.
pub fn snapshot(root: &Path, destination: &Path) -> Result<String> {
    snapshot_with_limit(root, destination, fixo_core::DEFAULT_WORKSPACE_BYTES)
}

pub fn snapshot_with_limit(root: &Path, destination: &Path, limit: u64) -> Result<String> {
    let dest = destination.canonicalize()?;
    let root = root.canonicalize()?;
    ensure!(
        dest.is_dir() && !dest.starts_with(&root) && fs::read_dir(&dest)?.next().is_none(),
        "snapshot requires an empty destination outside the project"
    );
    let id = scan(&root, Some(&dest), limit)?;
    ensure!(
        tree_id_with_limit(&root, limit)? == id && tree_id_with_limit(&dest, limit)? == id,
        "workspace changed during snapshot"
    );
    Ok(id)
}
fn scan(root: &Path, dest: Option<&Path>, limit: u64) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut remaining = limit;
    let mut buffer = vec![0u8; 64 * 1024];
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
        ensure!(
            path.symlink_metadata()?.is_file(),
            "workspace entry changed type"
        );
        let mut source = fs::File::open(path)?;
        let meta = source.metadata()?;
        ensure!(meta.is_file(), "not a regular workspace file");
        remaining = remaining.checked_sub(meta.len()).with_context(||format!(
            "workspace exceeds {limit} bytes, adjust --workspace-limit-mb or ignore generated files"
        ))?;
        let mut output = if let Some(base) = dest {
            let file = base.join(rel);
            fs::create_dir_all(file.parent().context("missing directory")?)?;
            Some(fs::File::create_new(file)?)
        } else {
            None
        };
        // Hash exactly the bytes written. A concurrent append cannot allocate
        // beyond the budget or be mistaken for an unchanged snapshot.
        let mut file_hash = Sha256::new();
        let mut unread = meta.len();
        loop {
            let count = source.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            unread = unread
                .checked_sub(count as u64)
                .context("file grew during workspace scan")?;
            let chunk = &buffer[..count];
            file_hash.update(chunk);
            if let Some(file) = &mut output {
                file.write_all(chunk)?;
            }
        }
        ensure!(unread == 0, "file shrank during workspace scan");
        #[cfg(unix)]
        if let Some(file) = output {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(
                meta.permissions().mode() & 0o777,
            ))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hasher.update((meta.permissions().mode() & 0o777).to_le_bytes());
        }
        hasher.update(rel.as_os_str().as_encoded_bytes());
        hasher.update([0]);
        hasher.update(file_hash.finalize());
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
    fn redo_after_last_edit_and_rename_checks_every_target_first() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut ws = Workspace::new(tmp.path())?;
        let a = Path::new("first.txt");
        let b = Path::new("second.txt");
        fs::write(tmp.path().join(a), "original")?;
        ws.read(a)?;
        ws.write(a, "revised")?;
        ws.rename(a, b)?;
        let (_, redo) = ws.undo_reversible(true)?;
        assert_eq!(ws.inspect(a)?, "revised");
        ws.redo(redo.context("missing rename redo")?)?;
        assert_eq!(ws.inspect(b)?, "revised");
        assert!(!tmp.path().join(a).exists());
        let (_, redo) = ws.undo_reversible(false)?;
        assert_eq!(ws.inspect(a)?, "original");
        fs::write(tmp.path().join(b), "independent")?;
        assert!(ws.redo(redo.context("missing full redo")?).is_err());
        assert_eq!(ws.inspect(a)?, "original");
        assert_eq!(ws.inspect(b)?, "independent");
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
    fn multi_chunk_snapshots_respect_exact_limits_and_match_legacy_hashes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dest = tempfile::tempdir()?;
        let bytes = (0..195_123usize)
            .map(|i| (i % 251) as u8)
            .collect::<Vec<_>>();
        let size = bytes.len() as u64;
        let source = root.path().join("asset.bin");
        fs::write(&source, &bytes)?;
        let mut legacy = Sha256::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            legacy.update((source.metadata()?.permissions().mode() & 0o777).to_le_bytes());
        }
        legacy.update(b"asset.bin\0");
        legacy.update(Sha256::digest(&bytes));
        let expected = format!("{:x}", legacy.finalize());
        assert!(tree_id_with_limit(root.path(), size - 1).is_err());
        assert!(snapshot_with_limit(root.path(), dest.path(), size - 1).is_err());
        assert_eq!(
            snapshot_with_limit(root.path(), dest.path(), size)?,
            expected
        );
        assert_eq!(fs::read(dest.path().join("asset.bin"))?, bytes);
        fs::write(root.path().join("next"), "x")?;
        assert!(tree_id_with_limit(root.path(), size).is_err());
        assert_ne!(tree_id_with_limit(root.path(), size + 1)?, expected);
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
    fn sibling_prefixes_are_outside_and_missing_files_report_relative_paths() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let root = parent.path().join("cli");
        let sibling = parent.path().join("cli-other");
        fs::create_dir(&root)?;
        fs::create_dir(&sibling)?;
        fs::write(sibling.join("file.ts"), "outside")?;
        let ws = Workspace::new(&root)?;
        assert!(ws.resolve(Path::new("file.ts")).is_ok());
        assert!(ws.resolve(Path::new("../cli-other/file.ts")).is_err());
        assert!(ws.resolve(&sibling.join("file.ts")).is_err());
        let err = ws
            .inspect(Path::new("nonexistent.txt"))
            .err()
            .context("expected a missing file error")?;
        assert_eq!(err.to_string(), "File does not exist: nonexistent.txt");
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

#[cfg(test)]
mod step_tests {
    use super::*;
    #[test]
    #[cfg(unix)]
    fn rejected_stages_are_private_and_permission_changes_block_undo() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir()?;
        let path = Path::new("program");
        let file = t.path().join(path);
        fs::write(&file, "before")?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
        let mut ws = Workspace::new(t.path())?;
        ws.read(path)?;
        let dir = t.path().to_owned();
        ws.set_journal(move |_| {
            let staged = fs::read_dir(&dir)?
                .filter_map(Result::ok)
                .find(|p| p.file_name() != "program")
                .context("stage absent")?;
            assert_eq!(mode(&staged.path())?, Some(0o600));
            assert_eq!(fs::read_to_string(staged.path())?, "after");
            anyhow::bail!("reject stage")
        });
        let err = ws
            .write(path, "after")
            .err()
            .context("unexpected publication")?;
        assert_eq!(err.root_cause().to_string(), "reject stage");
        assert_eq!(fs::read_dir(t.path())?.count(), 1);
        assert_eq!(fs::read_to_string(&file)?, "before");
        ws.set_journal(|_| Ok(()));
        ws.write(path, "after")?;
        assert_eq!(mode(&file)?, Some(0o755));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700))?;
        assert!(ws.undo().is_err());
        assert!(ws.undo_last().is_err());
        assert_eq!(mode(&file)?, Some(0o700));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
        ws.undo_last()?;
        assert_eq!(mode(&file)?, Some(0o755));
        assert_eq!(fs::read_to_string(&file)?, "before");
        Ok(())
    }
    #[test]
    fn last_edit_preflights_both_rename_paths_and_preserves_earlier_steps() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let a = Path::new("a");
        let b = Path::new("b");
        for existing in [true, false] {
            let mut ws = Workspace::new(root)?;
            if existing {
                fs::write(root.join(a), "uncommitted original")?;
                ws.read(a)?;
            }
            ws.write(a, "first")?;
            ws.write(a, "second")?;
            ws.rename(a, b)?;
            let serialized = serde_json::to_value(&ws.changes)?;
            let mut ws = Workspace::new(root)?;
            ws.load_changes(serialized)?;
            fs::write(root.join(b), "outside")?;
            assert!(ws.undo_last().is_err());
            assert!(!root.join(a).exists());
            fs::write(root.join(b), "second")?;
            assert_eq!(ws.undo_last()?, [a.to_owned(), b.to_owned()]);
            assert_eq!(ws.inspect(a)?, "second");
            assert!(!root.join(b).exists());
            assert_eq!(ws.undo_last()?, [a.to_owned()]);
            assert_eq!(ws.inspect(a)?, "first");
            ws.undo_last()?;
            assert!(ws.undo_last().is_err());
            if existing {
                assert_eq!(ws.inspect(a)?, "uncommitted original");
                fs::remove_file(root.join(a))?
            } else {
                assert!(!root.join(a).exists())
            }
        }
        Ok(())
    }
    #[test]
    fn bounded_history_never_substitutes_full_undo_for_an_expired_step() -> Result<()> {
        let t = tempfile::tempdir()?;
        let path = Path::new("src");
        let mut ws = Workspace::new(t.path())?;
        for i in 0..70 {
            ws.write(path, &format!("edit {i}"))?;
        }
        assert_eq!(ws.changes[path].previous.len(), 64);
        for _ in 0..64 {
            ws.undo_last()?;
        }
        assert_eq!(ws.inspect(path)?, "edit 5");
        assert!(ws.undo_last().is_err());
        assert_eq!(ws.inspect(path)?, "edit 5");
        ws.undo()?;
        assert!(!t.path().join(path).exists());
        Ok(())
    }
    #[test]
    fn old_ledgers_and_deleted_files_can_still_be_restored_safely() -> Result<()> {
        let t = tempfile::tempdir()?;
        let path = Path::new("note");
        fs::write(t.path().join(path), "changed")?;
        let mut ws = Workspace::new(t.path())?;
        ws.load_changes(
            serde_json::json!({"note":{"before":"prior","after_hash":digest(b"changed")}}),
        )?;
        assert!(ws.undo_last().is_err());
        ws.read(path)?;
        ws.delete(path)?;
        ws.undo_last()?;
        assert_eq!(ws.inspect(path)?, "changed");
        assert!(ws.undo_last().is_err());
        ws.undo()?;
        assert_eq!(ws.inspect(path)?, "prior");
        Ok(())
    }
}
