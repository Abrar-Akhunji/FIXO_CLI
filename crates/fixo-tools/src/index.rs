//! Bounded, per-workspace source index. Re-parse only changed content. No
//! persistent copy of repository source is required for search.
use super::*;
use std::collections::BTreeMap;
mod dependencies;
#[derive(Clone)]
struct File {
    hash: String,
    definitions: Vec<String>,
    exports: Vec<String>,
    imports: Vec<String>,
    modules: Vec<String>,
}
#[derive(Default)]
pub struct Index {
    files: BTreeMap<PathBuf, File>,
    graph: dependencies::Graph,
}
impl Index {
    pub fn refresh(&mut self, root: &Path) -> Result<(usize, usize)> {
        self.refresh_allowed(root, &Rules::default())
    }
    pub fn refresh_allowed(&mut self, root: &Path, rules: &Rules) -> Result<(usize, usize)> {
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
            if !entry.file_type().is_some_and(|t| t.is_file())
                || !allowed(path)
                || rules.check("read_file", &path.to_string_lossy()).is_err()
                || rules
                    .check("extract_symbols", &path.to_string_lossy())
                    .is_err()
                || rules
                    .check("extract_imports", &path.to_string_lossy())
                    .is_err()
            {
                continue;
            }
            let Ok(source) = ws.read(path) else { continue };
            remaining = remaining
                .checked_sub(source.len())
                .context("index exceeds 64 MB")?;
            let hash = fixo_workspace::digest(source.as_bytes());
            let file = if let Some(old) = self.files.get(path)
                && old.hash == hash
            {
                old.clone()
            } else {
                parsed += 1;
                let outline = fixo_context::index_source(path, &source)?;
                File {
                    hash,
                    definitions: outline.definitions,
                    exports: outline.exports,
                    imports: outline.imports,
                    modules: outline.modules,
                }
            };
            next.insert(path.to_owned(), file);
        }
        if parsed > 0 || self.files.len() != next.len() {
            self.graph = dependencies::Graph::build(&next);
        }
        self.files = next;
        Ok((self.files.len(), parsed))
    }
    /// Match paths and exports first, then use graph importance and lexical order.
    pub fn ranked(&self, query: &str, max_depth: usize, per_dir: usize, bytes: usize) -> String {
        use std::collections::BTreeSet;
        fn words(text: &str) -> impl Iterator<Item = String> + '_ {
            text.split(|c: char| !c.is_alphanumeric() && c != '_')
                .filter(|w| w.len() > 1)
                .map(str::to_lowercase)
        }
        let terms = words(query).take(48).collect::<BTreeSet<_>>();
        let mut ranked = Vec::new();
        for (id, (path, file)) in self.files.iter().enumerate() {
            if path.components().count() > max_depth.saturating_add(1) {
                continue;
            }
            let name = path.to_string_lossy();
            let score = words(&name).filter(|w| terms.contains(w)).count() * 20
                + file
                    .exports
                    .iter()
                    .filter(|d| words(d).any(|w| terms.contains(&w)))
                    .count()
                    .min(10)
                    * 8
                + usize::from(!file.exports.is_empty());
            ranked.push((score, self.graph.rank[id], path, file));
        }
        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| a.2.cmp(b.2))
        });
        let mut counts = BTreeMap::new();
        let mut result = String::new();
        for (_, _, path, file) in ranked {
            let count = counts.entry(path.parent()).or_insert(0usize);
            if *count >= per_dir {
                continue;
            }
            let mut row = path.to_string_lossy().to_string();
            if row.len() + result.len() + 1 > bytes {
                continue;
            }
            let mut symbols = file.exports.iter().collect::<Vec<_>>();
            symbols.sort_by_key(|s| !words(s).any(|w| terms.contains(&w)));
            for symbol in symbols.iter().take(6) {
                let symbol = symbol.split_whitespace().collect::<Vec<_>>().join(" ");
                if row.len() + symbol.len() + 4 > 480
                    || result.len() + row.len() + symbol.len() + 4 > bytes
                {
                    continue;
                }
                row.push_str(" | ");
                row.push_str(&symbol);
            }
            *count += 1;
            result.push_str(&row);
            result.push('\n');
            if result.len() >= bytes {
                break;
            }
        }
        result
    }
    pub fn lookup(&self, query: &str, explain: bool) -> Result<String> {
        let q = query.trim().to_lowercase();
        ensure!(!q.is_empty(), "provide a path or symbol");
        let mut matches = Vec::new();
        for (id, (path, file)) in self.files.iter().enumerate() {
            let p = path.display().to_string();
            let lower = p.to_lowercase();
            let symbol = file
                .definitions
                .iter()
                .find(|s| s.to_lowercase().contains(&q));
            let score = if path == Path::new(query.trim()) || lower == q {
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
            matches.push((score, p, symbol, file, id));
        }
        matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        if matches.is_empty() {
            return Ok("No indexed match".into());
        }
        let mut result = vec![];
        for (_, p, symbol, file, id) in matches.into_iter().take(if explain { 1 } else { 50 }) {
            if explain {
                let paths = self.files.keys().collect::<Vec<_>>();
                let list = |edges: &[usize]| {
                    let mut rows = edges
                        .iter()
                        .take(50)
                        .map(|&i| paths[i].display().to_string())
                        .collect::<Vec<_>>();
                    if edges.len() > rows.len() {
                        rows.push(format!("… {} more", edges.len() - rows.len()));
                    }
                    rows.join("\n")
                };
                result.push(format!(
                    "{p}\nDefinitions\n{}\nImports\n{}\nResolved imports\n{}\nDirect Dependents\n{}\nPageRank {:.8}",
                    file.definitions.join("\n"),
                    file.imports.join("\n"),
                    list(&self.graph.imports[id]),
                    list(&self.graph.dependents[id]),
                    self.graph.rank[id]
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
    fn ranked_maps_obey_caps_ignore_rules_and_deleted_sources() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        fs::create_dir(root.join(".fixo"))?;
        fs::write(
            root.join(".fixo/permissions.json"),
            json!({"rules":[{"decision":"deny","pattern":"Read(secret.rs)"}]}).to_string(),
        )?;
        fs::write(root.join("secret.rs"), "pub fn forbidden() {}")?;
        fs::write(root.join("a.rs"), "pub fn alpha() {}")?;
        fs::write(root.join("b.py"), "def beta():\n    pass\n")?;
        fs::create_dir(root.join("lib"))?;
        fs::write(root.join("lib/x.ts"), "export function nested() {}")?;
        fs::write(root.join("lib/y.go"), "package fixture\nfunc Exported() {}")?;
        fs::write(root.join(".gitignore"), "ignored.rs\n")?;
        fs::write(root.join("ignored.rs"), "pub fn hidden() {}")?;
        let mut index = Index::default();
        let rules = Rules::load(root, root)?;
        assert_eq!(index.refresh_allowed(root, &rules)?, (4, 4));
        let map = index.ranked("beta", 1, 5, 4096);
        assert!(
            map.starts_with("b.py")
                && map.contains("alpha")
                && map.contains("nested")
                && map.contains("Exported"),
            "{map}"
        );
        assert!(!map.contains("forbidden") && !map.contains("ignored"));
        assert_eq!(index.ranked("", 0, 1, 4096).lines().count(), 1);
        assert_eq!(index.ranked("", 1, 1, 4096).lines().count(), 2);
        assert!(index.ranked("", 10, 5, 20).len() <= 20);
        fs::remove_file(root.join("a.rs"))?;
        index.refresh_allowed(root, &rules)?;
        assert!(!index.ranked("", 1, 5, 4096).contains("alpha"));
        Ok(())
    }
    #[test]
    fn maps_show_public_declarations_while_lookup_retains_private_definitions() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        for (path, content) in [
            (
                "lib.ts",
                "export class Cache {}\nexport interface Options {}\nexport type Identifier = string;\nexport enum Status {Ok}\nexport const VERSION='1';\nexport async function load() {const hiddenLocal=1;}\nclass HiddenClass {}\nconst hiddenVariable=1;",
            ),
            (
                "lib.py",
                "class PythonApi:\n    def hidden_method(self): pass\n@decorator\ndef public_fn(): pass\ndef _hidden_fn(): pass\nclass _Hidden: pass\n",
            ),
            (
                "lib.go",
                "package lib\nfunc ExportedFn() {}\nfunc hiddenFn() {}\ntype ExportedStruct struct{}\ntype ExportedIface interface{}\ntype hiddenType struct{}\n",
            ),
            (
                "lib.rs",
                "pub fn build() {}\nfn hidden() {}\npub struct Config;\npub enum Mode { A }\npub trait Strategy {}\npub const RELEASE:u8=1;\npub(crate) struct Hidden;",
            ),
        ] {
            fs::write(root.join(path), content)?;
        }
        let mut index = Index::default();
        index.refresh(root)?;
        let map = index.ranked("hidden", 2, 10, 8192);
        for name in [
            "Cache",
            "Options",
            "Identifier",
            "Status",
            "VERSION",
            "load",
            "PythonApi",
            "public_fn",
            "ExportedFn",
            "ExportedStruct",
            "ExportedIface",
            "build",
            "Config",
            "Mode",
            "Strategy",
            "RELEASE",
        ] {
            assert!(map.contains(name), "missing {name} in {map}");
        }
        assert!(!map.to_lowercase().contains("hidden"), "{map}");
        assert!(index.lookup("HiddenClass", false)?.contains("lib.ts"));
        Ok(())
    }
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
