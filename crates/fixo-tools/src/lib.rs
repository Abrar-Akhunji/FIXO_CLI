//! One registry controls both model visibility and dispatch. Never trust an
//! incoming name just because it was present in an earlier model request.
use anyhow::{Context, Result, bail, ensure};
use fixo_core::{AgentMode, PolicyError, ToolCall};
use fixo_workspace::{Workspace, allowed};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

struct Entry {
    name: &'static str,
    about: &'static str,
    fields: &'static [&'static str],
    writes: bool,
}
macro_rules! entry {
 ($name:literal,$about:literal,$writes:literal, $($key:literal),*)=>{Entry{name:$name,about:$about,writes:$writes,fields:&[$($key),*]}};
}
static TOOLS: &[Entry] = &[
    entry!(
        "read_file",
        "Read a small UTF-8 source file. Read before editing.",
        false,
        "path"
    ),
    entry!(
        "list_dir",
        "List a workspace directory. Use . for root.",
        false,
        "path"
    ),
    entry!(
        "extract_symbols",
        "List named declarations with line numbers.",
        false,
        "path"
    ),
    entry!("extract_imports", "List import statements.", false, "path"),
    entry!(
        "search_code",
        "Search for literal text in non-ignored project files.",
        false,
        "query"
    ),
    entry!(
        "glob_files",
        "Match project-relative paths using a glob.",
        false,
        "pattern"
    ),
    entry!(
        "write_file",
        "Create a text file or replace an already read file.",
        true,
        "path",
        "content"
    ),
    entry!(
        "str_replace",
        "Replace one unique exact substring in a previously read file.",
        true,
        "path",
        "oldString",
        "newString"
    ),
    entry!(
        "insert_after",
        "Insert text just after a unique exact anchor.",
        true,
        "path",
        "anchor",
        "content"
    ),
    entry!(
        "replace_range",
        "Replace a 1-based inclusive line range in a previously read file. Supply line numbers as strings.",
        true,
        "path",
        "startLine",
        "endLine",
        "content"
    ),
    entry!(
        "apply_patch",
        "Apply a single unified diff to a previously read file.",
        true,
        "path",
        "patch"
    ),
];
pub struct Tools {
    pub ws: Workspace,
    pub inspected: BTreeSet<PathBuf>,
    mode: AgentMode,
    edits: Vec<PathBuf>,
}
impl Tools {
    pub fn new(root: &Path, mode: AgentMode, edits: Vec<PathBuf>) -> Result<Self> {
        for p in &edits {
            ensure!(
                allowed(p) && p != Path::new("."),
                "use exact relative filenames for --allow-edit"
            );
        }
        Ok(Self {
            ws: Workspace::new(root)?,
            inspected: BTreeSet::new(),
            mode,
            edits,
        })
    }
    fn visible(&self, tool: &Entry) -> bool {
        self.mode != AgentMode::Scout
            && (!tool.writes || self.mode == AgentMode::Build && !self.edits.is_empty())
    }
    pub fn definitions(&self) -> Vec<Value> {
        TOOLS.iter().filter(|e|self.visible(e)).map(|e|{
 let properties:serde_json::Map<String,Value>=e.fields.iter().map(|k|(k.to_string(),json!({"type":"string"}))).collect();
 json!({"type":"function","function":{"name":e.name,"description":e.about,"parameters":{"type":"object","properties":properties,"required":e.fields,"additionalProperties":false}}})
 }).collect()
    }
    pub fn execute(&mut self, call: &ToolCall) -> Result<String> {
        let e = TOOLS
            .iter()
            .find(|e| e.name == call.name)
            .context("unsupported tool")?;
        ensure!(self.visible(e), PolicyError::Mode(self.mode));
        let a = &call.args;
        ensure!(
            a.as_object().is_some_and(|obj| obj.len() == e.fields.len())
                && e.fields.iter().all(|key| a[*key].is_string()),
            "invalid tool arguments"
        );
        let arg = |k: &str| a[k].as_str().unwrap_or_default();
        let path = Path::new(arg("path"));
        if e.writes {
            ensure!(self.edits.iter().any(|p| p == path), PolicyError::Approval);
        }
        match e.name {
            "read_file" => {
                let text = self.ws.read(path)?;
                self.inspected.insert(path.into());
                return Ok(text);
            }
            "list_dir" => return Ok(serde_json::to_string(&self.ws.list(path)?)?),
            "extract_symbols" | "extract_imports" => {
                let content = self.ws.read(path)?;
                return Ok(
                    fixo_context::outline(path, &content, e.name == "extract_imports")?.join("\n"),
                );
            }
            "glob_files" => return search(self.ws.root(), None, Some(arg("pattern"))),
            "search_code" => return search(self.ws.root(), Some(arg("query")), None),
            "write_file" => self.ws.write(path, arg("content"))?,
            "str_replace" => self
                .ws
                .replace(path, arg("oldString"), arg("newString"), false)?,
            "insert_after" => {
                let anchor = arg("anchor");
                self.ws
                    .replace(path, anchor, &format!("{anchor}{}", arg("content")), false)?
            }
            "apply_patch" => self.ws.patch(path, arg("patch"))?,
            "replace_range" => {
                ensure!(self.inspected.contains(path), "read before editing");
                let start: usize = arg("startLine").parse()?;
                let end: usize = arg("endLine").parse()?;
                let s = self.ws.current(path)?;
                let lines: Vec<_> = s.split_inclusive('\n').collect();
                ensure!(
                    start > 0 && end >= start && end <= lines.len(),
                    "range outside file"
                );
                let mut changed = lines[..start - 1].concat();
                changed.push_str(arg("content"));
                if end < lines.len() && !changed.ends_with('\n') {
                    changed.push('\n')
                }
                changed.push_str(&lines[end..].concat());
                self.ws.write(path, &changed)?;
            }
            _ => bail!("unknown tool"),
        }
        Ok("ok".into())
    }
}
fn search(root: &Path, needle: Option<&str>, glob: Option<&str>) -> Result<String> {
    let mut builder = ignore::WalkBuilder::new(root);
    if let Some(pattern) = glob {
        ensure!(!pattern.starts_with('!'), "negative glob not supported");
        let mut globs = ignore::overrides::OverrideBuilder::new(root);
        globs.add(pattern)?;
        builder.overrides(globs.build()?);
    }
    builder
        .require_git(false)
        .max_filesize(Some(500_000))
        .follow_links(false)
        .sort_by_file_path(|a, b| a.cmp(b));
    let mut hits = Vec::new();
    let mut remaining = 16_000_000usize;
    for item in builder.build().take(25_000).flatten() {
        let path = item.path();
        let rel = path.strip_prefix(root)?;
        if !allowed(rel) || !item.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if let Some(q) = needle {
            ensure!(!q.trim().is_empty(), "empty search");
            if !path.canonicalize()?.starts_with(root) {
                continue;
            }
            let len = item.metadata()?.len() as usize;
            if len > remaining {
                hits.push("search budget reached".into());
                break;
            }
            remaining -= len;
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            for (n, line) in text
                .lines()
                .enumerate()
                .filter(|(_, line)| line.contains(q))
                .take(100 - hits.len())
            {
                hits.push(format!(
                    "{}:{}: {}",
                    rel.display(),
                    n + 1,
                    line.chars().take(200).collect::<String>()
                ));
            }
        } else {
            hits.push(rel.display().to_string())
        }
        if hits.len() >= 100 {
            break;
        }
    }
    Ok(hits.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dispatch_rechecks_mode_and_exact_grants() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let write = ToolCall {
            id: "1".into(),
            name: "write_file".into(),
            args: json!({"path":"note.txt","content":"hi"}),
        };
        for mode in [AgentMode::Plan, AgentMode::Explore, AgentMode::Scout] {
            assert!(
                Tools::new(dir.path(), mode, vec!["note.txt".into()])?
                    .execute(&write)
                    .is_err()
            );
        }
        assert!(
            Tools::new(dir.path(), AgentMode::Build, vec!["other.txt".into()])?
                .execute(&write)
                .is_err()
        );
        assert!(!dir.path().join("note.txt").exists());
        let mut t = Tools::new(dir.path(), AgentMode::Build, vec!["note.txt".into()])?;
        t.execute(&write)?;
        assert_eq!(fs::read_to_string(dir.path().join("note.txt"))?, "hi");
        Ok(())
    }
}
