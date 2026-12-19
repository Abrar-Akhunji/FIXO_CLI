//! A small, read-only project introduction for the terminal and explicit overview questions.
use super::*;
use fixo_telemetry::display_text;

const ROOT_FILES: &[&str] = &[
    "README.md",
    "README",
    "README.rst",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "Gemfile",
    "composer.json",
    "Makefile",
    "CMakeLists.txt",
    "Dockerfile",
    "requirements.txt",
    "deno.json",
    "main.py",
    "main.go",
    "index.js",
    "src",
    "apps",
    "crates",
    "packages",
    "lib",
    "docs",
    "tests",
    "examples",
];

#[derive(Default)]
pub struct Overview {
    pub text: String,
    pub has_summary_and_source: bool,
    pub source_sample: Option<(String, String)>,
    pub first_line: usize,
}

pub fn overview(root: &Path, rules: &Rules, limits: fixo_core::ReadLimits) -> Result<String> {
    Ok(project_brief(root, rules, limits)?.text)
}

pub fn project_brief(
    root: &Path,
    rules: &Rules,
    limits: fixo_core::ReadLimits,
) -> Result<Overview> {
    inspect(root, rules, limits, false)
}

/// Identify the language of one readable conventional entry point with a matching
/// manifest. Other projects need normal inspection. Never read the README here.
pub fn entry_language(
    root: &Path,
    rules: &Rules,
    limits: fixo_core::ReadLimits,
) -> Result<Option<String>> {
    let sample = inspect(root, rules, limits, true)?;
    Ok((!sample.text.is_empty()).then_some(sample.text))
}

fn inspect(
    root: &Path,
    rules: &Rules,
    limits: fixo_core::ReadLimits,
    language_only: bool,
) -> Result<Overview> {
    rules.check("list_dir", ".")?;
    let mut tools = Tools::new(root, AgentMode::Explore, vec![])?;
    tools.rules = rules.clone();
    tools.limits = limits;
    let mut found = BTreeSet::new();
    let mut candidates = BTreeSet::new();
    // Look at root entries, src/ and conventional apps/<name>/src entry points only.
    let policy = rules.clone();
    let base = root.to_owned();
    for entry in ignore::WalkBuilder::new(root)
        .require_git(false)
        .max_depth(Some(4))
        .filter_entry(move |e| {
            if e.depth() == 0 || e.file_type().is_none_or(|t| !t.is_dir()) {
                return true;
            }
            let Ok(relative) = e.path().strip_prefix(&base) else {
                return false;
            };
            let folder = relative.to_string_lossy().replace('\\', "/");
            let descend = match e.depth() {
                1 => matches!(
                    folder.as_str(),
                    "src" | "apps" | "docs" | "crates" | "packages" | "tests" | "examples" | "lib"
                ),
                2 => folder.starts_with("apps/"),
                3 => folder.starts_with("apps/") && folder.ends_with("/src"),
                _ => false,
            };
            descend
                && allowed(relative)
                && policy.check("list_dir", &folder).is_ok()
                && policy.check("read_file", &folder).is_ok()
        })
        .follow_links(false)
        .build()
        .flatten()
        .take(2001)
    {
        if entry.depth() == 4
            && entry.file_name() == "main.rs"
            && let Ok(path) = entry.path().strip_prefix(root)
        {
            candidates.insert(path.to_string_lossy().replace('\\', "/"));
        }
        if entry.depth() == 2
            && entry.path().parent() == Some(root.join("src").as_path())
            && let Some(s) = entry.file_name().to_str()
            && matches!(
                s,
                "main.rs"
                    | "lib.rs"
                    | "index.ts"
                    | "index.js"
                    | "main.py"
                    | "main.ts"
                    | "main.go"
                    | "app.py"
            )
        {
            candidates.insert(format!("src/{s}"));
        }
        if entry.depth() != 1 {
            continue;
        }
        let Some(name) = entry.file_name().to_str() else {
            continue;
        };
        if ROOT_FILES.iter().any(|p| p.eq_ignore_ascii_case(name))
            && rules.check("read_file", name).is_ok()
            && tools.ws.resolve(Path::new(name)).is_ok()
        {
            if matches!(name, "main.go" | "main.py" | "index.js") {
                candidates.insert(name.to_owned());
            }
            found.insert(name.to_owned());
        }
    }
    let language = if language_only {
        let manifests: Vec<_> = ROOT_FILES
            .iter()
            .copied()
            .filter(|p| {
                found.contains(*p)
                    && matches!(
                        *p,
                        "Cargo.toml"
                            | "pyproject.toml"
                            | "go.mod"
                            | "package.json"
                            | "deno.json"
                            | "pom.xml"
                            | "build.gradle"
                            | "Gemfile"
                            | "composer.json"
                            | "CMakeLists.txt"
                    )
            })
            .collect();
        let entry = candidates.first().map(String::as_str).unwrap_or_default();
        let extension = Path::new(entry).extension().and_then(|v| v.to_str());
        if candidates.len() != 1
            || !entry
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        {
            return Ok(Overview::default());
        }
        let language = match (manifests.as_slice(), extension) {
            (["Cargo.toml"], Some("rs")) => "Rust",
            (["pyproject.toml"], Some("py")) => "Python",
            (["go.mod"], Some("go")) => "Go",
            (["package.json"], Some("ts")) => "TypeScript",
            (["package.json"], Some("js")) => "JavaScript",
            _ => return Ok(Overview::default()),
        };
        Some((language, manifests[0]))
    } else {
        None
    };
    let mut lines = vec![];
    let mut summary = false;
    let mut source = None;
    let mut first_line = 1;
    if !language_only
        && let Some(name) = found
            .iter()
            .find(|s| s.to_ascii_lowercase().starts_with("readme"))
        && let Ok(text) = tools.execute(&ToolCall {
            id: "overview".into(),
            name: "read_file".into(),
            args: json!({"path":name}),
        })
        && !text.starts_with("[Context-Budget Guard]")
    {
        let safe = display_text(&text);
        let mut excerpt = String::new();
        let mut fenced = false;
        for raw in safe.lines().take(70) {
            let s = raw.trim();
            if s.starts_with("~~~") || s.starts_with("```") {
                fenced = !fenced;
                continue;
            }
            if fenced
                || s.is_empty()
                || s.starts_with(['!', '<', '|'])
                || s.starts_with('[')
                || s.contains("](") && s.contains("shields.io")
            {
                continue;
            }
            if excerpt.len() > 100 && s.starts_with("##") {
                break;
            }
            if !excerpt.is_empty() {
                excerpt.push('\n')
            }
            let left = 1080usize.saturating_sub(excerpt.len());
            if s.len() > left {
                if excerpt.len() < 100 {
                    excerpt.push_str(&s[..s.floor_char_boundary(left)]);
                    excerpt.push('…');
                }
                break;
            }
            excerpt.push_str(s);
            if excerpt.len() >= 1076 || excerpt.lines().count() >= 8 {
                break;
            }
        }
        if !excerpt.is_empty() {
            summary = excerpt.chars().count() >= 60;
            lines.push(format!("From {name}\n{excerpt}"));
        }
    }
    let mut candidates = candidates.into_iter().collect::<Vec<_>>();
    if found.contains("Cargo.toml") {
        candidates.sort_by_key(|name| (!name.ends_with("main.rs"), !name.ends_with(".rs")));
    }
    for name in candidates {
        if let Ok(sample) = tools.execute(&ToolCall {
            id: "entry".into(),
            name: "read_file".into(),
            args: json!({"path":name,"startLine":1,"endLine":16}),
        }) && !sample.starts_with("[Context-Budget Guard]")
            && !sample.trim().is_empty()
        {
            if let Some((language, manifest)) = language {
                return Ok(Overview {
                    text: format!("The project uses {language}, based on {name} and {manifest}."),
                    ..Default::default()
                });
            }
            // Some library entry points start with pages of documentation
            // badges. Prefer an actual declaration and keep its line offset.
            let mut sample = display_text(&sample);
            if name.ends_with(".rs")
                && sample
                    .lines()
                    .all(|s| s.trim().is_empty() || s.trim_start().starts_with("//"))
                && let Ok(page) = tools.execute(&ToolCall {
                    id: "entry-page".into(),
                    name: "read_file".into(),
                    args: json!({"path":name,"startLine":1,"endLine":160}),
                })
                && !page.starts_with("[Context-Budget Guard]")
                && let Some(index) = page.lines().position(|line| {
                    [
                        "pub fn ",
                        "pub struct ",
                        "pub trait ",
                        "fn main(",
                        "pub use ",
                        "pub mod ",
                    ]
                    .iter()
                    .any(|p| line.starts_with(p))
                })
            {
                first_line = index + 1;
                sample = display_text(
                    &page
                        .lines()
                        .skip(index)
                        .take(16)
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
            let excerpt = &sample[..sample.floor_char_boundary(640)];
            let excerpt = if sample.len() > 640
                && let Some((complete, _)) = excerpt.rsplit_once('\n')
                && !complete.trim().is_empty()
            {
                complete
            } else {
                excerpt
            };
            let location = if first_line == 1 {
                "opening lines".to_owned()
            } else {
                format!("line {first_line} onward")
            };
            lines.push(format!("From {name} · {location}\n{}", excerpt.trim_end()));
            source = Some((name, excerpt.trim_end_matches(['\r', '\n']).to_owned()));
            break;
        }
    }
    if language_only {
        return Ok(Overview::default());
    }
    if !found.is_empty() {
        lines.push(format!(
            "Selected project paths · names only\n{}",
            found.into_iter().collect::<Vec<_>>().join("  ·  ")
        ));
    }
    Ok(Overview {
        text: lines.join("\n\n"),
        has_summary_and_source: summary && source.is_some(),
        source_sample: source,
        first_line,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overview_is_bounded_and_obeys_ignore_and_read_rules() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        std::fs::write(
            root.join("README.md"),
            format!("# Demo\n![badge](url)\n{}", "猫".repeat(900)),
        )?;
        std::fs::write(root.join("Cargo.toml"), "private manifest contents")?;
        std::fs::write(root.join("main.py"), "ignored")?;
        std::fs::write(root.join(".gitignore"), "main.py\n")?;
        let text = overview(root, &Rules::default(), Default::default())?;
        std::fs::create_dir_all(root.join("apps/cli/src"))?;
        std::fs::create_dir_all(root.join("src"))?;
        std::fs::write(root.join("apps/cli/src/main.rs"), "fn main(){}")?;
        std::fs::write(root.join("src/index.ts"), "legacy entry")?;
        let brief = project_brief(root, &Rules::default(), Default::default())?;
        assert!(
            brief.has_summary_and_source
                && brief.text.contains("apps/cli/src/main.rs")
                && !brief.text.contains("legacy entry")
        );
        assert!(entry_language(root, &Rules::default(), Default::default())?.is_none());
        assert!(text.contains("Demo") && text.contains("Cargo.toml") && text.len() < 1200);
        assert!(
            !text.contains("badge")
                && !text.contains("private manifest")
                && !text.contains("main.py")
        );
        std::fs::create_dir(root.join(".fixo"))?;
        std::fs::write(
            root.join(".fixo/permissions.json"),
            json!({"rules":[{"decision":"deny","pattern":"Read(README.md)"}]}).to_string(),
        )?;
        let denied = overview(root, &Rules::load(root, root)?, Default::default())?;
        assert!(!denied.contains("Demo") && !denied.contains("README"));
        Ok(())
    }
}
