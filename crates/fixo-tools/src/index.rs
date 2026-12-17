//! Bounded, per-workspace source index. Re-parse only changed content. No
//! persistent copy of repository source is required for search.
use super::*;
use std::collections::BTreeMap;
struct File {
    hash: String,
    definitions: Vec<String>,
    imports: Vec<String>,
}
#[derive(Default)]
pub struct Index {
    files: BTreeMap<PathBuf, File>,
}
impl Index {
    pub fn refresh(&mut self, root: &Path) -> Result<(usize, usize)> {
        let mut ws = Workspace::new(root)?;
        let mut builder = ignore::WalkBuilder::new(ws.root());
        builder
            .require_git(false)
            .max_filesize(Some(500_000))
            .sort_by_file_path(|a, b| a.cmp(b))
            .follow_links(false);
        let mut next = BTreeMap::new();
        let mut remaining = 64_000_000usize;
        let mut parsed = 0;
        for (n, entry) in builder.build().enumerate() {
            ensure!(n < 50_000, "index exceeds 50,000 entries");
            let entry = entry?;
            let path = entry.path().strip_prefix(ws.root())?;
            if !entry.file_type().is_some_and(|t| t.is_file()) || !allowed(path) {
                continue;
            }
            let Ok(source) = ws.read(path) else { continue };
            remaining = remaining
                .checked_sub(source.len())
                .context("index exceeds 64 MB")?;
            let hash = fixo_workspace::digest(source.as_bytes());
            let file = if let Some(old) = self.files.remove(path)
                && old.hash == hash
            {
                old
            } else {
                parsed += 1;
                File {
                    hash,
                    definitions: fixo_context::outline(path, &source, false)?,
                    imports: fixo_context::outline(path, &source, true)?,
                }
            };
            next.insert(path.to_owned(), file);
        }
        self.files = next;
        Ok((self.files.len(), parsed))
    }
    pub fn lookup(&self, query: &str, explain: bool) -> Result<String> {
        let q = query.trim().to_lowercase();
        ensure!(!q.is_empty(), "provide a path or symbol");
        let mut matches = Vec::new();
        for (path, file) in &self.files {
            let p = path.display().to_string();
            let lower = p.to_lowercase();
            let symbol = file
                .definitions
                .iter()
                .find(|s| s.to_lowercase().contains(&q));
            let score = if lower == q {
                0
            } else if symbol.is_some() {
                1
            } else if lower.contains(&q) {
                2
            } else if file.imports.iter().any(|s| s.to_lowercase().contains(&q)) {
                3
            } else {
                continue;
            };
            matches.push((score, p, symbol, file));
        }
        matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        if matches.is_empty() {
            return Ok("No indexed match".into());
        }
        let mut result = vec![];
        for (_, p, symbol, file) in matches.into_iter().take(if explain { 1 } else { 50 }) {
            if explain {
                result.push(format!(
                    "{p}\nDefinitions\n{}\nImports\n{}",
                    file.definitions.join("\n"),
                    file.imports.join("\n")
                ))
            } else {
                result.push(format!(
                    "{p}  {}",
                    symbol.map(String::as_str).unwrap_or_default()
                ))
            }
        }
        Ok(result.join("\n"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn refresh_only_reparses_changes_and_forgets_deletions() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let path = root.join("lib.rs");
        fs::write(&path, "use std::path;\nfn foo() {}")?;
        fs::write(root.join(".env"), "secret")?;
        let mut index = Index::default();
        assert_eq!(index.refresh(root)?, (1, 1));
        assert_eq!(index.refresh(root)?, (1, 0));
        assert!(index.lookup("foo", true)?.contains("std::path"));
        fs::write(&path, "fn bar() {}")?;
        assert_eq!(index.refresh(root)?, (1, 1));
        assert_eq!(index.lookup("foo", false)?, "No indexed match");
        fs::remove_file(path)?;
        assert_eq!(index.refresh(root)?, (0, 0));
        Ok(())
    }
}
