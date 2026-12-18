//! Resolve syntax-tree references only against already authorized, indexed files.
//! IDs are assigned in the map's lexical order, including on incremental refresh.
use super::*;

#[derive(Default)]
pub(super) struct Graph {
    pub(super) imports: Vec<Vec<usize>>,
    pub(super) dependents: Vec<Vec<usize>>,
    pub(super) rank: Vec<f64>,
}

fn resolve(ids: &BTreeMap<&Path, usize>, from: &Path, spec: &str) -> Option<usize> {
    let mut path = from.parent()?.to_path_buf();
    let id = |p: &Path| ids.get(p).copied();
    let ext = from.extension()?.to_str()?;
    match ext {
        "rs" => {
            let stem = from.file_stem()?.to_str()?;
            if !matches!(stem, "main" | "lib" | "mod") {
                path.push(stem);
            }
            path.push(spec.trim_start_matches("r#"));
            id(&path.with_extension("rs")).or_else(|| id(&path.join("mod.rs")))
        }
        "py" => {
            let tail = spec.trim_start_matches('.');
            if tail.is_empty() {
                return None;
            }
            for _ in 1..(spec.len() - tail.len()) {
                if !path.pop() {
                    return None;
                }
            }
            path.extend(tail.split('.'));
            id(&path.with_extension("py")).or_else(|| id(&path.join("__init__.py")))
        }
        _ => {
            if !(spec.starts_with("./") || spec.starts_with("../"))
                || spec.contains(['\\', ':', '?', '#'])
            {
                return None;
            }
            for part in spec.split('/') {
                match part {
                    "." | "" => (),
                    ".." => {
                        if !path.pop() {
                            return None;
                        }
                    }
                    name => path.push(name),
                }
            }
            if let Some(found) = id(&path) {
                return Some(found);
            }
            const SOURCES: &[&str] = &["ts", "tsx", "js", "jsx", "mts", "mjs", "cts", "cjs"];
            let exts: &[&str] = match path.extension().and_then(|e| e.to_str()) {
                Some("js") => &["ts", "tsx"],
                Some("jsx") => &["tsx"],
                Some("mjs") => &["mts"],
                Some("cjs") => &["cts"],
                Some(_) => return None,
                None => SOURCES,
            };
            if path.file_name().is_some() && !spec.ends_with('/') {
                for ext in exts {
                    if let Some(found) = id(&path.with_extension(ext)) {
                        return Some(found);
                    }
                }
            }
            if path.extension().is_some() {
                return None;
            }
            path.push("index");
            SOURCES.iter().find_map(|e| id(&path.with_extension(e)))
        }
    }
}

impl Graph {
    pub(super) fn build(files: &BTreeMap<PathBuf, File>) -> Self {
        let ids = files
            .keys()
            .enumerate()
            .map(|(i, p)| (p.as_path(), i))
            .collect();
        let mut imports = Vec::with_capacity(files.len());
        let mut dependents = vec![vec![]; files.len()];
        for (source, (path, file)) in files.iter().enumerate() {
            let mut targets: Vec<_> = file
                .modules
                .iter()
                .filter_map(|m| resolve(&ids, path, m))
                .filter(|&i| i != source)
                .collect();
            targets.sort_unstable();
            targets.dedup();
            for &target in &targets {
                dependents[target].push(source);
            }
            imports.push(targets);
        }
        let rank = page_rank(&imports);
        Self {
            imports,
            dependents,
            rank,
        }
    }
}

fn page_rank(edges: &[Vec<usize>]) -> Vec<f64> {
    if edges.is_empty() {
        return vec![];
    }
    let n = edges.len() as f64;
    let mut rank = vec![1.0 / n; edges.len()];
    let mut next = vec![0.0; edges.len()];
    const DAMPING: f64 = 0.85;
    for _ in 0..24 {
        let dangling: f64 = edges
            .iter()
            .zip(&rank)
            .filter(|(e, _)| e.is_empty())
            .map(|(_, r)| r)
            .sum();
        next.fill((1.0 - DAMPING + DAMPING * dangling) / n);
        for (targets, r) in edges.iter().zip(&rank) {
            if targets.is_empty() {
                continue;
            }
            let weight = DAMPING * r / targets.len() as f64;
            for &i in targets {
                next[i] += weight;
            }
        }
        let delta: f64 = rank.iter().zip(&next).map(|(r, s)| (r - s).abs()).sum();
        std::mem::swap(&mut rank, &mut next);
        if delta < 1e-9 {
            break;
        }
    }
    rank
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn imports_rank_dependents_and_refresh_without_disclosing_excluded_files() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        fs::create_dir(root.join("other"))?;
        fs::create_dir(root.join(".fixo"))?;
        fs::write(
            root.join(".fixo/permissions.json"),
            json!({"rules":[{"decision":"deny","pattern":"Read(private.ts)"}]}).to_string(),
        )?;
        fs::write(root.join("private.ts"), "export const secret = 42;")?;
        fs::write(root.join("fileA.ts"), "export const a = 1;")?;
        fs::write(root.join("other/fileA.ts"), "export const a = 0;")?;
        fs::write(
            root.join("fileB.ts"),
            r#"
            import { a } from "./fileA.js";
            export { a } from "./fileA.js";
            import "fileA";
            import "./private";
            import "../other/fileA";
            export const b = a;
        "#,
        )?;
        let rules = Rules::load(root, root)?;
        let mut index = Index::default();
        assert_eq!(index.refresh_allowed(root, &rules)?, (3, 3));
        assert_eq!(index.graph.imports[1], [0]);
        assert_eq!(index.graph.dependents[0], [1]);
        assert!(index.graph.dependents[2].is_empty());
        assert!(index.graph.rank[0] > index.graph.rank[1]);
        assert!(
            index
                .lookup("fileA.ts", true)?
                .contains("Direct Dependents\nfileB.ts\nPageRank")
        );
        assert!(
            index
                .lookup("fileB.ts", true)?
                .contains("Resolved imports\nfileA.ts\nDirect Dependents")
        );
        assert!(index.ranked("", 5, 10, 500).starts_with("fileA.ts"));
        assert!(index.ranked("fileB", 5, 10, 500).starts_with("fileB.ts"));
        assert_eq!(index.refresh_allowed(root, &rules)?, (3, 0));
        fs::remove_file(root.join("fileA.ts"))?;
        assert_eq!(index.refresh_allowed(root, &rules)?, (2, 0));
        assert!(index.graph.imports.iter().all(Vec::is_empty));
        Ok(())
    }
    #[test]
    fn static_module_paths_use_the_importers_directory_and_support_cycles() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        fs::create_dir(root.join("pkg"))?;
        fs::create_dir(root.join("lib"))?;
        for (path, content) in [
            ("entry.ts", "export * from './pkg';"),
            ("pkg/index.ts", "import '../entry.js';"),
            ("lib.rs", "mod lib2; mod pkg;"),
            ("lib2.rs", ""),
            ("pkg/mod.rs", ""),
            ("lib/client.py", "from ..pkg.shared import parse"),
            ("pkg/shared.py", ""),
        ] {
            fs::write(root.join(path), content)?;
        }
        let mut index = Index::default();
        index.refresh(root)?;
        for (from, to) in [
            ("entry.ts", "pkg/index.ts"),
            ("pkg/index.ts", "entry.ts"),
            ("lib.rs", "pkg/mod.rs"),
            ("lib.rs", "lib2.rs"),
            ("lib/client.py", "pkg/shared.py"),
        ] {
            let text = index.lookup(from, true)?;
            let (_, imports) = text
                .split_once("Resolved imports\n")
                .context("missing imports")?;
            let imports = imports
                .split_once("Direct Dependents")
                .context("missing dependents")?
                .0;
            assert!(
                imports.lines().any(|s| Path::new(s) == Path::new(to)),
                "{text}"
            );
        }
        assert!((index.graph.rank.iter().sum::<f64>() - 1.0).abs() < 1e-8);
        assert_eq!(index.graph.rank, page_rank(&index.graph.imports));
        Ok(())
    }
}
