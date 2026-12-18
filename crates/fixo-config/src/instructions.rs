//! Instruction files are plain text inputs, never capability grants.
use std::{
    fs,
    path::{Path, PathBuf},
};

const MAX_TOTAL: usize = 128 * 1024;
const MAX_RULE: usize = 50 * 1024;

// Reject links in every component below a trusted root. Ignore special
// files and oversized inputs instead of blocking or loading a partial rule.
fn ordinary(root: &Path, relative: &Path) -> bool {
    let mut path = root.to_owned();
    for part in relative.components() {
        path.push(part);
        if path.is_symlink() {
            return false;
        }
    }
    true
}

fn load(root: &Path, relative: &Path, limit: usize) -> Option<String> {
    use std::io::Read;
    let path = root.join(relative);
    let file = path.symlink_metadata().ok()?;
    if !file.is_file() || file.len() > limit as u64 || !ordinary(root, relative) {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(limit as u64 + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= limit && !text.trim().is_empty()).then_some(text)
}

fn rule_paths(root: &Path, dir: &str) -> Vec<PathBuf> {
    let sub = Path::new(dir);
    if !ordinary(root, sub) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(root.join(dir)) else {
        return Vec::new();
    };
    let mut paths = entries
        .take(512)
        .flatten()
        .filter(|item| item.file_type().is_ok_and(|f| f.is_file()))
        .map(|entry| sub.join(entry.file_name()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

pub fn guidance(
    home: &Path,
    cwd: &Path,
    trusted: bool,
    permitted: impl Fn(&Path) -> bool,
) -> String {
    let mut out = String::new();
    for (root, path, source) in [
        (cwd, ".fixo/FIXO.md", "project-fixo"),
        (cwd, "FIXO.md", "project-cwd"),
        (home, "FIXO.md", "user"),
    ] {
        let path = Path::new(path);
        if source != "user" && (!trusted || !permitted(path)) {
            continue;
        }
        if let Some(text) = load(root, path, 64 * 1024) {
            out = format!(
                "<project-instructions source=\"{source}\">\n{text}\n</project-instructions>\n"
            );
            break;
        }
    }
    let mut files = rule_paths(home, "rules")
        .into_iter()
        .map(|path| (home, path, "user"))
        .collect::<Vec<_>>();
    if trusted {
        // Use one spelling only on case-insensitive file systems.
        for name in ["AGENTS.md", "CLAUDE.md"] {
            let mut path = PathBuf::from(name);
            if !cwd.join(&path).exists() {
                path = PathBuf::from(name.to_ascii_lowercase());
            }
            files.push((cwd, path, "project"));
        }
        for dir in [".fixo/rules", ".cursor/rules", ".claude/rules"] {
            files.extend(
                rule_paths(cwd, dir)
                    .into_iter()
                    .map(|path| (cwd, path, "project")),
            );
        }
    }
    for (root, path, scope) in files.into_iter().take(64) {
        if scope == "project" && !permitted(&path) {
            continue;
        }
        let Some(text) = load(root, &path, MAX_RULE) else {
            continue;
        };
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.contains(['<', '>', '"']) || name.chars().any(char::is_control) {
            continue;
        }
        let block = format!("<rule scope=\"{scope}\" name=\"{name}\">\n{text}\n</rule>\n");
        if out.len() + block.len() <= MAX_TOTAL {
            out.push_str(&block);
        }
    }
    out
}

#[cfg(test)]
#[test]
fn discovery_obeys_trust_denials_and_bounded_regular_files() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("repo");
    let home = temp.path().join("state");
    for dir in [
        root.join(".fixo/rules"),
        root.join(".claude/rules"),
        root.join(".cursor/rules"),
        home.join("rules"),
    ] {
        fs::create_dir_all(dir)?;
    }
    fs::write(home.join("rules/global.md"), "global text")?;
    fs::write(root.join("AGENTS.md"), "agent rule")?;
    fs::write(root.join("claude.md"), "claude rule")?;
    fs::write(root.join(".cursor/rules/format.md"), "cursor rule")?;
    fs::write(root.join(".fixo/rules/testing.md"), "fixo rule")?;
    fs::write(root.join(".claude/rules/other.md"), "other rule")?;
    fs::write(root.join(".fixo/rules/big.md"), "x".repeat(MAX_RULE + 1))?;
    fs::write(root.join("FIXO.md"), [0xff])?;
    fs::write(root.join(".fixo/FIXO.md"), "private text")?;
    let untrusted = guidance(&home, &root, false, |_| true);
    assert!(untrusted.contains("global text") && !untrusted.contains("project"));
    let trusted = guidance(&home, &root, true, |path| {
        !path.starts_with(".fixo/FIXO.md")
    });
    for word in [
        "agent rule",
        "claude rule",
        "cursor rule",
        "fixo rule",
        "other rule",
        "global text",
    ] {
        assert_eq!(trusted.matches(word).count(), 1);
    }
    assert!(!trusted.contains("big.md") && !trusted.contains("private text"));
    #[cfg(unix)]
    {
        let external = temp.path().join("external");
        fs::create_dir(&external)?;
        fs::write(external.join("x.md"), "outside rule")?;
        fs::rename(root.join(".fixo/rules"), root.join(".fixo/old"))?;
        std::os::unix::fs::symlink(external, root.join(".fixo/rules"))?;
        assert!(!guidance(&home, &root, true, |_| true).contains("outside rule"));
    }
    Ok(())
}
