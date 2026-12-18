use anyhow::{Result, ensure};
use fixo_workspace::{Workspace, allowed};
use regex::RegexBuilder;
use serde_json::Value;
use std::{fs, path::Path};
pub fn find(ws: &Workspace, rules: &super::Rules, a: &Value) -> Result<String> {
    let glob = a["pattern"].as_str();
    let query = a["query"].as_str();
    ensure!(
        a["includeHidden"] != true && a["followSymlinks"] != true,
        "hidden and linked entries are unavailable under workspace policy"
    );
    let base = ws.resolve(Path::new(
        a["cwd"].as_str().or(a["path"].as_str()).unwrap_or("."),
    ))?;
    ensure!(
        base.exists() && (glob.is_none() || base.is_dir()),
        "invalid search root"
    );
    let matcher = if let Some(q) = query {
        ensure!(
            !q.trim().is_empty() && q.len() <= 4096,
            "expected search text up to 4096 bytes"
        );
        let pattern = if a["literal"] == true {
            regex::escape(q)
        } else {
            q.to_owned()
        };
        Some(RegexBuilder::new(&pattern).size_limit(1_000_000).build()?)
    } else {
        None
    };
    let limit = if matcher.is_some() {
        100
    } else {
        a["maxResults"].as_u64().unwrap_or(1000).clamp(1, 5000) as usize
    };
    let mut builder = ignore::WalkBuilder::new(&base);
    let filter = if let Some(pattern) = glob.or(a["file_pattern"].as_str()) {
        ensure!(
            !pattern.starts_with('!') && !pattern.trim().is_empty(),
            "expected a positive glob"
        );
        let mut globs = ignore::overrides::OverrideBuilder::new(&base);
        globs.add(pattern)?;
        for ignore in a["ignore"]
            .as_str()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            globs.add(&format!("!{ignore}"))?;
        }
        Some(globs.build()?)
    } else {
        None
    };
    let mut total = 0usize;
    let mut truncated = false;
    let mut bytes = 0usize;
    builder
        .require_git(false)
        .max_filesize(matcher.as_ref().map(|_| 500_000))
        .follow_links(false)
        .sort_by_file_path(|a, b| a.cmp(b));
    let mut hits = vec![];
    let mut remaining = 16_000_000usize;
    for (n, item) in builder.build().enumerate() {
        if n >= 25_000 {
            if glob.is_none() {
                hits.push("[entry limit reached]".into());
            }
            truncated = true;
            break;
        }
        let item = item?;
        let path = item.path();
        let rel = path.strip_prefix(ws.root())?;
        if filter
            .as_ref()
            .is_some_and(|f| f.matched(path, false).is_ignore())
            || !allowed(rel)
            || rules.check("read_file", &rel.to_string_lossy()).is_err()
            || !item.file_type().is_some_and(|t| t.is_file())
        {
            continue;
        }
        if let Some(re) = &matcher {
            let len = item.metadata()?.len() as usize;
            if len > remaining {
                hits.push("[byte limit reached]".into());
                break;
            }
            remaining -= len;
            let Ok(text) = fs::read_to_string(ws.resolve(rel)?) else {
                continue;
            };
            if text.contains('\0') {
                continue;
            }
            for (n, line) in text
                .lines()
                .enumerate()
                .filter(|(_, line)| re.is_match(line))
                .take(limit - hits.len())
            {
                hits.push(format!(
                    "{}:{}: {}",
                    rel.display(),
                    n + 1,
                    line.chars().take(240).collect::<String>()
                ));
            }
        } else if !rel.components().any(|p| p.as_os_str() == "dist") {
            total += 1;
            let name = rel.to_string_lossy().replace('\\', "/");
            let cost = serde_json::to_string(&name)?.len() + 1;
            if hits.len() < limit && bytes + cost <= 55_000 {
                hits.push(name);
                bytes += cost;
            } else {
                truncated = true;
            }
        }
        if matcher.is_some() && hits.len() >= limit {
            break;
        }
    }
    if let Some(pattern) = glob {
        return Ok(serde_json::json!({"pattern":pattern,"matches":hits,"total":total,"truncated":truncated}).to_string());
    }
    Ok(hits.join("\n"))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn glob_reports_limits_and_never_includes_ignored_content() -> Result<()> {
        let root = tempfile::tempdir()?;
        let ws = Workspace::new(root.path())?;
        for dir in [
            "nested",
            "dist",
            "node_modules",
            ".git",
            ".fixocli",
            ".fixo",
            "ignored",
        ] {
            let folder = root.path().join(dir);
            fs::create_dir_all(&folder)?;
            fs::write(folder.join("inside.ts"), "")?;
        }
        fs::write(root.path().join(".gitignore"), "ignored/\n")?;
        for i in 0..50 {
            fs::write(root.path().join(format!("a{i:02}.ts")), "")?;
        }
        for limit in [10, 50, 100, 99999] {
            let raw = find(
                &ws,
                &Default::default(),
                &json!({"pattern":"**/*.ts","maxResults":limit}),
            )?;
            let result: Value = serde_json::from_str(&raw)?;
            assert_eq!(result["truncated"], limit < 51);
            assert_eq!(result["total"], 51);
            assert_eq!(
                result["matches"].as_array().map(Vec::len),
                Some(limit.min(51))
            );
            if limit > 50 {
                assert!(raw.contains("nested/inside.ts"));
            }
        }
        Ok(())
    }
    #[test]
    fn scoped_regex_globs_and_limits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ws = Workspace::new(dir.path())?;
        fs::create_dir(dir.path().join("src"))?;
        for f in [
            "a.rs",
            "src/lib.rs",
            "src/other.rs",
            "src/lib.txt",
            "src/.env",
        ] {
            fs::write(dir.path().join(f), "café[1]")?;
        }
        let hits = find(
            &ws,
            &super::super::Rules::default(),
            &json!({"query":"^café","path":"src","file_pattern":"*.rs"}),
        )?;
        assert_eq!(hits.lines().count(), 2);
        let rules = super::super::Rules::default();
        let one: Value = serde_json::from_str(&find(
            &ws,
            &rules,
            &json!({"pattern":"*.rs","cwd":"src","ignore":"other.rs"}),
        )?)?;
        assert_eq!(one["matches"], json!(["src/lib.rs"]));
        assert_eq!(one["truncated"], false);
        let two: Value = serde_json::from_str(&find(
            &ws,
            &rules,
            &json!({"pattern":"**/*","maxResults":2}),
        )?)?;
        assert_eq!(two["matches"].as_array().map(Vec::len), Some(2));
        assert_eq!(two["total"], 4);
        assert_eq!(two["truncated"], true);
        assert!(
            find(
                &ws,
                &super::super::Rules::default(),
                &json!({"pattern":"*","cwd":".."})
            )
            .is_err()
        );
        Ok(())
    }
}
