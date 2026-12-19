use anyhow::{Result, ensure};
use fixo_workspace::{Workspace, allowed};
use regex::RegexBuilder;
use serde_json::Value;
use std::{fs, path::Path};
// Clip only after redaction. Cutting through a long credential first could reveal its tail.
fn excerpt(line: &str, re: &regex::Regex, offset: usize) -> String {
    let safe = fixo_telemetry::display_text(line);
    let at = if safe == line {
        offset
    } else {
        re.find(&safe).map_or(0, |m| m.start())
    };
    let start = safe[..at]
        .char_indices()
        .rev()
        .nth(79)
        .map_or(0, |(i, _)| i);
    let mut snippet = safe[start..].chars().take(240).collect::<String>();
    if start + snippet.len() < safe.len() {
        snippet.push('…');
    }
    if start > 0 {
        snippet.insert(0, '…');
    }
    snippet
}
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
        let compile = |s: &str| RegexBuilder::new(s).size_limit(1_000_000).build();
        // A model often supplies an incomplete call or index as a snippet.
        // Never reinterpret explicit regex requests or resource-limit failures.
        Some(match compile(&pattern) {
            Err(regex::Error::Syntax(_))
                if a.get("literal").is_none()
                    && q.ends_with(['(', '['])
                    && q[..q.len() - 1]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_') =>
            {
                compile(&regex::escape(q))?
            }
            result => result?,
        })
    } else {
        None
    };
    let limit = if matcher.is_some() {
        100
    } else {
        a["maxResults"].as_u64().unwrap_or(1000).clamp(1, 5000) as usize
    };
    let mut builder = ignore::WalkBuilder::new(&base);
    let filter =
        if let Some(pattern) = glob.or(a["file_pattern"].as_str().filter(|p| !p.is_empty())) {
            ensure!(
                !pattern.starts_with('!') && !pattern.trim().is_empty(),
                "expected a positive glob"
            );
            let directory = if base.is_dir() {
                base.as_path()
            } else {
                base.parent().unwrap_or(ws.root())
            };
            let mut globs = ignore::overrides::OverrideBuilder::new(directory);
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
    'scan: for (n, item) in builder.build().enumerate() {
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
            if len > 500_000 {
                continue;
            }
            if len > remaining {
                hits.push("[byte limit reached]".into());
                break;
            }
            remaining -= len;
            let Ok(text) = fs::read_to_string(ws.resolve(rel)?) else {
                continue;
            };
            if text.contains('\0') || fixo_telemetry::contains_private_key(&text) {
                continue;
            }
            for (n, line) in text.lines().enumerate() {
                let Some(found) = re.find(line) else {
                    continue;
                };
                if hits.len() == limit {
                    hits.push("[result limit reached]".into());
                    break 'scan;
                }
                let hit = format!(
                    "{}:{}: {}",
                    rel.display(),
                    n + 1,
                    excerpt(line, re, found.start())
                );
                bytes += hit.len() + 1;
                if bytes > 55_000 {
                    hits.push("[output byte limit reached]".into());
                    break 'scan;
                }
                hits.push(hit);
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
    fn search_reports_real_matches_and_marks_only_incomplete_results() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ws = Workspace::new(dir.path())?;
        let file = dir.path().join("one.rs");
        let rules = super::super::Rules::default();
        let args =
            json!({"query":"[needle]","path":"one.rs","literal":true,"file_pattern":"/one.rs"});
        fs::write(
            &file,
            format!(
                "first\n{} TOKEN={} [needle] {}",
                "字".repeat(500),
                "private".repeat(80),
                "🙂".repeat(500)
            ),
        )?;
        let result = find(&ws, &rules, &args)?;
        assert!(
            result.starts_with("one.rs:2: …") && result.ends_with('…'),
            "{result}"
        );
        assert!(result.contains("[redacted] [needle]") && !result.contains("private"));
        for n in [100, 101] {
            fs::write(&file, "[needle]\n".repeat(n))?;
            let result = find(&ws, &rules, &args)?;
            assert_eq!(result.matches("[needle]").count(), 100);
            assert_eq!(result.ends_with("[result limit reached]"), n > 100);
        }
        fs::write(&file, format!("[needle]{}\n", "🙂".repeat(250)).repeat(100))?;
        let result = find(&ws, &rules, &args)?;
        assert!(result.len() < 56_000 && result.ends_with("[output byte limit reached]"));
        assert!(find(&ws, &rules, &json!({"query":"x","file_pattern":"!"})).is_err());
        fs::write(&file, "pretty(1);\nvalue[0];\n")?;
        for snippet in ["pretty(", "value["] {
            let result = find(&ws, &rules, &json!({"query":snippet,"file_pattern":""}))?;
            assert!(result.contains(snippet));
            assert!(find(&ws, &rules, &json!({"query":snippet,"literal":false})).is_err());
        }
        for invalid in [" ", "(", "foo(bar"] {
            assert!(find(&ws, &rules, &json!({"query":invalid})).is_err());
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
