//! One registry controls both model visibility and dispatch. Never trust an
//! incoming name just because it was present in an earlier model request.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
mod overview;
pub use overview::{entry_language, overview, project_brief};
mod rules;
mod search;
pub use rules::Rules;
pub mod index;
use anyhow::{Context, Result, bail, ensure};
use fixo_core::{AgentMode, PolicyError, ToolCall};
use fixo_workspace::{Workspace, allowed};
use serde_json::{Value, json};

struct Entry {
    name: &'static str,
    about: &'static str,
    fields: &'static [&'static str],
    writes: bool,
}
macro_rules! entry {
 ($name:literal,$about:literal,$writes:literal, $($key:literal),*)=>{Entry{name:$name,about:$about,writes:$writes,fields:&[$($key),*]}};
}
pub const MAX_EXCERPT_BYTES: usize = 32_000;
static TOOLS: &[Entry] = &[
    entry!(
        "read_file",
        "Read UTF-8 text before editing. Use optional startLine and endLine together for an inclusive 1-based range. Only that range can be edited until the next read. Use extract_symbols or extract_imports to locate code in large files.",
        false,
        "path"
    ),
    entry!(
        "list_dir",
        "List a workspace directory. Omit path or use . for the project root.",
        false,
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
        "Search project text or regex. Omit path or use . for the project root.",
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
        "Use for new files or full rewrites. For existing files prefer str_replace for one region or apply_patch for multiple regions. Read before editing. Keep changes in the workspace ledger. Avoid shell writes such as cat > file and heredocs.",
        true,
        "path",
        "content"
    ),
    entry!(
        "str_replace",
        "Default for any in-place edit. Replace a unique exact substring in the last read range. Use replaceAll only if every match is visible.",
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
        "patch"
    ),
    entry!(
        "rename_file",
        "Move a previously read file to a new approved filename without overwriting.",
        true,
        "from",
        "to"
    ),
    entry!(
        "delete_file",
        "Delete a previously read approved file.",
        true,
        "path"
    ),
];
fn optional(name: &str) -> &'static [(&'static str, &'static str)] {
    match name {
        "read_file" => &[("startLine", "integer"), ("endLine", "integer")],
        "list_dir" | "apply_patch" => &[("path", "string")],
        "str_replace" => &[("replaceAll", "boolean"), ("expectUnique", "boolean")],
        "search_code" => &[
            ("path", "string"),
            ("file_pattern", "string"),
            ("literal", "boolean"),
        ],
        "glob_files" => &[
            ("cwd", "string"),
            ("ignore", "string"),
            ("maxResults", "integer"),
            ("includeHidden", "boolean"),
            ("followSymlinks", "boolean"),
        ],
        _ => &[],
    }
}
/// Some providers serialize an omitted search root as an empty string.
/// Only optional directory scopes have a default. File paths always stay exact.
pub fn normalize_scope(call: &mut ToolCall) {
    let field = match call.name.as_str() {
        "list_dir" | "search_code" => "path",
        "glob_files" => "cwd",
        _ => return,
    };
    if call.args[field].as_str() == Some("") {
        call.args[field] = json!(".");
    }
}

pub struct Tools {
    pub limits: fixo_core::ReadLimits,
    pub ws: Workspace,
    pub conversation: Option<(String, usize, usize)>,
    pub rules: Rules,
    pub inspected: BTreeSet<PathBuf>,
    pub deferred_reads: u64,
    maps: std::collections::BTreeMap<PathBuf, String>,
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
        let mut ws = Workspace::new(root)?;
        ws.write_check = Some(fixo_context::check_syntax);
        Ok(Self {
            limits: Default::default(),
            conversation: None,
            rules: Rules::default(),
            ws,
            inspected: BTreeSet::new(),
            deferred_reads: 0,
            maps: Default::default(),
            mode,
            edits,
        })
    }
    fn visible(&self, tool: &Entry) -> bool {
        self.mode != AgentMode::Scout
            && (!tool.writes || self.mode == AgentMode::Build && !self.edits.is_empty())
    }
    pub fn definitions(&self) -> Vec<Value> {
        self.available(false)
    }
    pub fn available(&self, prompt: bool) -> Vec<Value> {
        TOOLS.iter().filter(|e|self.visible(e)||prompt&&self.mode==AgentMode::Build&&e.writes).map(|e|{
 let mut properties:serde_json::Map<String,Value>=e.fields.iter().map(|k|(k.to_string(),json!({"type":"string"}))).collect();
 for (k,t) in optional(e.name){properties.insert(k.to_string(),json!({"type":t}));}
 json!({"type":"function","function":{"name":e.name,"description":e.about,"parameters":{"type":"object","properties":properties,"required":e.fields,"additionalProperties":false}}})
 }).collect()
    }
    pub fn unapproved(&self, call: &ToolCall) -> Result<Vec<PathBuf>> {
        if !TOOLS.iter().any(|e| e.writes && e.name == call.name) {
            return Ok(vec![]);
        }
        ensure!(self.mode == AgentMode::Build, PolicyError::Mode(self.mode));
        self.rules.authorize(call)?;
        let field = |key: &str| -> Result<PathBuf> {
            Ok(PathBuf::from(
                call.args[key].as_str().context("missing path")?,
            ))
        };
        let mut paths = match call.name.as_str() {
            "apply_patch" => vec![Workspace::patch_target(
                call.args["patch"].as_str().context("missing patch")?,
            )?],
            "rename_file" => vec![field("from")?, field("to")?],
            _ => vec![field("path")?],
        };
        for path in &paths {
            self.ws.resolve(path)?;
            self.ws.ensure_editable(path)?;
        }
        paths.retain(|path| !self.edits.contains(path));
        Ok(paths)
    }
    /// Reuse the same argument validation, read-set and patch machinery as
    /// execution. Only the final filesystem write is deferred.
    pub fn draft(
        &mut self,
        call: &ToolCall,
        grants: &[PathBuf],
    ) -> Result<Option<fixo_workspace::Draft>> {
        if !matches!(
            call.name.as_str(),
            "write_file" | "str_replace" | "insert_after" | "replace_range" | "apply_patch"
        ) {
            return Ok(None);
        }
        self.ws.preview_next();
        let result = self.execute_once(call, grants);
        let draft = self.ws.take_preview();
        result?;
        Ok(draft)
    }
    pub fn execute(&mut self, call: &ToolCall) -> Result<String> {
        self.execute_once(call, &[])
    }
    pub fn execute_once(&mut self, call: &ToolCall, grants: &[PathBuf]) -> Result<String> {
        let mut scoped;
        let call = if call.args["path"] == "" || call.args["cwd"] == "" {
            scoped = call.clone();
            normalize_scope(&mut scoped);
            &scoped
        } else {
            call
        };
        let e = TOOLS
            .iter()
            .find(|e| e.name == call.name)
            .context("unsupported tool")?;
        ensure!(
            self.visible(e) || !grants.is_empty() && e.writes && self.mode == AgentMode::Build,
            PolicyError::Mode(self.mode)
        );
        let edits = if grants.is_empty() {
            std::borrow::Cow::Borrowed(self.edits.as_slice())
        } else {
            std::borrow::Cow::Owned([self.edits.as_slice(), grants].concat())
        };
        self.ws.warning = None;
        self.rules.authorize(call)?;
        let a = &call.args;
        let obj = a.as_object().context("object expected")?;
        ensure!(
            e.fields.iter().all(|key| a[*key].is_string()),
            "missing tool argument"
        );
        for (k, v) in obj {
            if e.fields.contains(&k.as_str()) {
                continue;
            }
            let valid = optional(e.name).iter().any(|(key, t)| {
                *key == k
                    && match *t {
                        "boolean" => v.is_boolean(),
                        "integer" => v.is_u64(),
                        _ => v.is_string(),
                    }
            });
            ensure!(valid, "invalid tool argument {k}");
        }
        let arg = |k: &str| a[k].as_str().unwrap_or_default();
        let path = Path::new(a["path"].as_str().unwrap_or("."));
        if e.name == "rename_file" {
            let (from, to) = (Path::new(arg("from")), Path::new(arg("to")));
            ensure!(
                [from, to]
                    .iter()
                    .all(|path| edits.iter().any(|p| p == path)),
                PolicyError::Approval
            );
            self.ws.rename(from, to)?;
            return Ok("ok".into());
        }
        if e.name == "apply_patch" {
            self.ws
                .apply_diff(arg("patch"), &edits, a["path"].as_str())?;
            return Ok(self.receipt());
        }
        if e.writes {
            ensure!(edits.iter().any(|p| p == path), PolicyError::Approval);
        }
        match e.name {
            "read_file" => {
                let text = self.ws.inspect(path)?;
                ensure!(
                    !fixo_telemetry::contains_private_key(&text),
                    "file contains private key material"
                );
                let range = match (a.get("startLine"), a.get("endLine")) {
                    (None, None) => 0..text.len(),
                    (Some(start), Some(end)) => {
                        let start = usize::try_from(start.as_u64().context("invalid startLine")?)?;
                        let end = usize::try_from(end.as_u64().context("invalid endLine")?)?;
                        ensure!(start > 0 && start <= end, "invalid line range");
                        let mut lo = None;
                        let mut hi = None;
                        let mut offset = 0;
                        for (i, line) in text.split_inclusive('\n').enumerate() {
                            if i + 1 == start {
                                lo = Some(offset);
                            }
                            offset += line.len();
                            if i + 1 == end {
                                hi = Some(offset);
                                break;
                            }
                        }
                        let hint = || {
                            format!(
                                "file has {} lines. Retry read_file with path only or request an existing range",
                                text.lines().count()
                            )
                        };
                        // An oversized first page of a small file is equivalent
                        // to reading it whole. Partial Build reads remain strict.
                        let whole_small_file = self.mode == AgentMode::Build
                            && start == 1
                            && text.len()
                                <= self.limits.large_file_gate_bytes.min(MAX_EXCERPT_BYTES)
                            && text.lines().count() <= self.limits.large_file_gate_lines;
                        if (self.mode == AgentMode::Explore || whole_small_file)
                            && lo.is_some()
                            && hi.is_none()
                        {
                            hi = Some(text.len());
                        }
                        lo.with_context(|| format!("startLine outside file: {}", hint()))?
                            ..hi.with_context(|| format!("endLine outside file: {}", hint()))?
                    }
                    _ => bail!("provide both startLine and endLine"),
                };
                let excerpt = &text[range.clone()];
                if (excerpt.len() > self.limits.large_file_gate_bytes
                    || excerpt.lines().count() > self.limits.large_file_gate_lines)
                    && self.maps.get(path) != Some(&fixo_workspace::digest(text.as_bytes()))
                {
                    return Ok("[Context-Budget Guard] Call extract_symbols or extract_imports before reading this large file.".into());
                }
                if excerpt.len() > MAX_EXCERPT_BYTES {
                    return Ok("[Context-Budget Guard] Read a smaller range using startLine and endLine to avoid truncated content.".into());
                }
                if let Some((model, current, limit)) = &self.conversation
                    && !excerpt.is_empty()
                    && !model.is_empty()
                    && self.limits.predictive_budget_pct < 1.0
                {
                    let cap = (*limit as f64 * self.limits.predictive_budget_pct) as usize;
                    if excerpt.len().saturating_add(*current) > cap
                        && fixo_context::tokens::count(model, excerpt).saturating_add(*current)
                            > cap
                    {
                        self.deferred_reads += 1;
                        return Ok("[Context-Budget Guard] This file exceeds the remaining context. Use extract_symbols, extract_imports or search_code.".into());
                    }
                }
                self.ws.record_read(path, &text, range)?;
                self.inspected.insert(path.into());
                return Ok(excerpt.to_owned());
            }
            "list_dir" => {
                let mut entries = self.ws.list(path)?;
                entries.retain(|p| self.rules.check("read_file", &p.to_string_lossy()).is_ok());
                return Ok(serde_json::to_string(&entries)?);
            }
            "extract_symbols" | "extract_imports" => {
                self.rules.check("read_file", arg("path"))?;
                let content = self.ws.inspect(path)?;
                let outline = fixo_context::outline(path, &content, e.name == "extract_imports")?;
                self.maps
                    .insert(path.into(), fixo_workspace::digest(content.as_bytes()));
                let kind = if e.name == "extract_imports" {
                    "Imports"
                } else {
                    "Symbols"
                };
                return Ok(format!(
                    "{kind} in {}\n{}",
                    path.display(),
                    outline.join("\n")
                ));
            }
            "glob_files" | "search_code" => return search::find(&self.ws, &self.rules, a),
            "delete_file" => self.ws.delete(path)?,
            "write_file" => self.ws.write(path, arg("content"))?,
            "str_replace" => {
                let old = arg("oldString");
                let new = arg("newString");
                self.ws.replace_text(
                    path,
                    old,
                    new,
                    a["replaceAll"] == true,
                    a["expectUnique"] != false,
                )?;
            }
            "insert_after" => {
                let anchor = arg("anchor");
                self.ws
                    .replace(path, anchor, &format!("{anchor}{}", arg("content")), false)?
            }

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
                let crlf = lines[start - 1].ends_with("\r\n")
                    || start > 1
                        && !lines[start - 1].ends_with('\n')
                        && lines[start - 2].ends_with("\r\n");
                let content = arg("content");
                if crlf && !content.contains('\r') {
                    changed.push_str(&content.replace('\n', "\r\n"));
                } else {
                    changed.push_str(content);
                }
                if end < lines.len() && !changed.ends_with('\n') && !content.is_empty() {
                    changed.push_str(if crlf { "\r\n" } else { "\n" });
                }
                changed.push_str(&lines[end..].concat());
                self.ws.write(path, &changed)?;
            }
            _ => bail!("unknown tool"),
        }
        Ok(self.receipt())
    }
    fn receipt(&mut self) -> String {
        if let Some(w) = self.ws.warning.take() {
            format!("Written with syntax warning: {w}")
        } else {
            "ok".into()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: name.into(),
            args,
        }
    }
    #[test]
    fn large_file_guard_requires_fresh_map_then_read() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let path = root.join("source.rs");
        let mut tools = Tools::new(root, AgentMode::Build, vec!["source.rs".into()])?;
        let args = json!({"path":"source.rs"});
        let read = call("read_file", args.clone());
        let outline = call("extract_symbols", args.clone());
        for large in ["fn a(){}\n".repeat(351), " ".repeat(15 * 1024 + 1)] {
            fs::write(&path, &large)?;
            assert!(tools.execute(&read)?.contains("Context-Budget Guard"));
            tools.execute(&outline)?;
            assert!(tools.execute(&call("delete_file", args.clone())).is_err());
            assert_eq!(tools.execute(&read)?, large);
        }
        Ok(())
    }
    #[test]
    fn typescript_symbols_imports_and_missing_paths_are_distinct() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut tools = Tools::new(root.path(), AgentMode::Explore, vec![])?;
        let args = json!({"path":"mod.ts"});
        for name in ["read_file", "extract_symbols", "extract_imports"] {
            assert!(tools.execute(&call(name, args.clone())).is_err());
        }
        let source = "import {join} from 'node:path';\nexport class Foo {}\nexport interface Bar { x: number }\nexport function baz() {}\nexport const Q = 1;\n";
        fs::write(root.path().join("mod.ts"), source)?;
        let symbols = tools.execute(&call("extract_symbols", args.clone()))?;
        let imports = tools.execute(&call("extract_imports", args.clone()))?;
        for name in ["Symbols in mod.ts", "Foo", "Bar", "baz", "Q"] {
            assert!(symbols.contains(name), "{name} missing in {symbols}");
            assert!(!imports.contains(name));
        }
        assert!(
            imports.contains("Imports in mod.ts")
                && imports.contains("node:path")
                && !symbols.contains("node:path")
        );
        assert_eq!(tools.execute(&call("read_file", args))?, source);
        Ok(())
    }
    #[test]
    fn predictive_gate_skips_empty_reads_and_can_be_disabled_independently() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut tools = Tools::new(temp.path(), AgentMode::Build, vec!["file".into()])?;
        fs::write(temp.path().join("file"), "hello")?;
        fs::write(temp.path().join("empty"), "")?;
        let read = |p: &str| call("read_file", json!({"path":p}));
        tools.conversation = Some(("test".into(), 1000, 1000));
        assert_eq!(tools.execute(&read("empty"))?, "");
        assert!(tools.execute(&read("missing")).is_err());
        assert!(
            tools
                .execute(&read("file"))?
                .contains("Context-Budget Guard")
        );
        assert!(!tools.inspected.contains(Path::new("file")));
        assert!(
            tools
                .execute(&call("write_file", json!({"path":"file","content":"new"})))
                .is_err()
        );
        tools.limits.predictive_budget_pct = 1.0;
        assert_eq!(tools.execute(&read("file"))?, "hello");
        tools.limits.predictive_budget_pct = 0.85;
        tools.conversation = Some((String::new(), 1000, 1000));
        assert_eq!(tools.execute(&read("file"))?, "hello");
        assert_eq!(tools.deferred_reads, 1);
        Ok(())
    }
    #[test]
    fn build_can_read_a_small_first_page_past_eof_but_cannot_expand_a_partial_range() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("tiny");
        fs::write(&path, "one\ntwo")?;
        let mut t = Tools::new(dir.path(), AgentMode::Build, vec!["tiny".into()])?;
        let page = |start| {
            call(
                "read_file",
                json!({"path":"tiny","startLine":start,"endLine":80}),
            )
        };
        assert!(t.execute(&page(2)).is_err());
        assert!(t.inspected.is_empty());
        assert_eq!(t.execute(&page(1))?, "one\ntwo");
        fs::write(&path, "different")?;
        assert!(
            t.execute(&call(
                "write_file",
                json!({"path":"tiny","content":"stale"})
            ))
            .is_err()
        );
        assert_eq!(fs::read_to_string(path)?, "different");
        Ok(())
    }
    #[test]
    fn exploration_can_clamp_partial_reads_at_eof() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("tiny"), "one\ntwo")?;
        let mut t = Tools::new(dir.path(), AgentMode::Explore, vec![])?;
        assert_eq!(
            t.execute(&call(
                "read_file",
                json!({"path":"tiny","startLine":2,"endLine":100})
            ))?,
            "two"
        );
        assert!(
            t.execute(&call(
                "read_file",
                json!({"path":"tiny","startLine":3,"endLine":100})
            ))
            .is_err()
        );
        Ok(())
    }
    #[test]
    fn range_reads_limit_edits_to_the_returned_snapshot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut t = Tools::new(dir.path(), AgentMode::Build, vec!["a".into(), "b".into()])?;
        let path = dir.path().join("a");
        let original = format!("top\n你好\n{}", "bottom\n".repeat(6000));
        fs::write(&path, &original)?;
        t.execute(&call("extract_symbols", json!({"path":"a"})))?;
        let full = t.execute(&call("read_file", json!({"path":"a"})))?;
        assert!(full.contains("startLine") && !t.inspected.contains(Path::new("a")));
        for args in [
            json!({"path":"a","startLine":1}),
            json!({"path":"a","startLine":0,"endLine":1}),
            json!({"path":"a","startLine":2,"endLine":9999}),
        ] {
            assert!(t.execute(&call("read_file", args)).is_err());
        }
        let problem = t
            .execute(&call(
                "read_file",
                json!({"path":"a","startLine":1,"endLine":6003}),
            ))
            .err()
            .context("expected range rejection")?;
        assert!(problem.to_string().contains("6002 lines"));
        assert!(!t.inspected.contains(Path::new("a")));
        let read = call("read_file", json!({"path":"a","startLine":2,"endLine":2}));
        assert_eq!(t.execute(&read)?, "你好\n");
        for c in [
            call("delete_file", json!({"path":"a"})),
            call("rename_file", json!({"from":"a","to":"b"})),
            call("write_file", json!({"path":"a","content":"new"})),
            call(
                "str_replace",
                json!({"path":"a","oldString":"top","newString":"changed"}),
            ),
            call(
                "replace_range",
                json!({"path":"a","startLine":"1","endLine":"1","content":"changed"}),
            ),
            call(
                "apply_patch",
                json!({"patch":"--- a/a\n+++ b/a\n@@ -1 +1 @@\n-top\n+changed\n"}),
            ),
            call(
                "str_replace",
                json!({"path":"a","oldString":"o","newString":"x".repeat(500_000),"replaceAll":true}),
            ),
        ] {
            assert!(t.execute(&c).is_err(), "{}", c.name);
            assert_eq!(fs::read_to_string(&path)?, original);
        }
        let edit = call(
            "str_replace",
            json!({"path":"a","oldString":"你好","newString":"hello"}),
        );
        assert!(t.draft(&edit, &[])?.is_some());
        assert_eq!(fs::read_to_string(&path)?, original);
        t.execute(&edit)?;
        assert_eq!(
            fs::read_to_string(&path)?,
            original.replace("你好", "hello")
        );
        assert!(
            t.execute(&call("delete_file", json!({"path":"a"})))
                .is_err()
        );
        t.ws.undo()?;
        assert_eq!(fs::read_to_string(&path)?, original);
        Ok(())
    }
    #[test]
    fn exact_replacement_handles_overlapping_matches_and_stays_in_the_excerpt() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("a");
        let original = "xx\nxx\nxxx\n";
        fs::write(&file, original)?;
        let mut tools = Tools::new(temp.path(), AgentMode::Build, vec!["a".into()])?;
        let replace = |options: Value| call("str_replace", options);
        let read = |line| {
            call(
                "read_file",
                json!({"path":"a","startLine":line,"endLine":line}),
            )
        };
        let edit = json!({"path":"a","oldString":"xx","newString":"updated"});
        tools.execute(&read(3))?;
        assert!(tools.execute(&replace(edit.clone())).is_err());
        tools.execute(&read(2))?;
        let mut all = edit.clone();
        all["replaceAll"] = json!(true);
        assert!(tools.execute(&replace(all)).is_err());
        tools.execute(&replace(edit.clone()))?;
        assert_eq!(fs::read_to_string(&file)?, "xx\nupdated\nxxx\n");
        tools.execute(&read(3))?;
        let mut first = edit;
        first["expectUnique"] = json!(false);
        tools.execute(&replace(first))?;
        assert_eq!(fs::read_to_string(&file)?, "xx\nupdated\nupdatedx\n");
        tools.ws.undo()?;
        assert_eq!(fs::read_to_string(&file)?, original);
        Ok(())
    }
    #[test]
    fn edits_with_legacy_arguments_and_grants() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut t = Tools::new(dir.path(), AgentMode::Build, vec!["a".into(), "b".into()])?;
        fs::write(dir.path().join("a"), "x x\n")?;
        t.execute(&call("read_file", json!({"path":"a"})))?;
        let mut args = json!({"path":"a","oldString":"x","newString":"y"});
        assert!(t.execute(&call("str_replace", args.clone())).is_err());
        args["replaceAll"] = json!(true);
        t.execute(&call("str_replace", args))?;
        let patch = "--- a/a\n+++ b/a\n@@ -1 +1 @@\n-y y\n+ok\n";
        t.execute(&call("apply_patch", json!({"patch":patch})))?;
        assert!(
            t.execute(&call("rename_file", json!({"from":"a","to":"c"})))
                .is_err()
        );
        t.execute(&call("rename_file", json!({"from":"a","to":"b"})))?;
        assert_eq!(fs::read_to_string(dir.path().join("b"))?, "ok\n");
        t.execute(&call("delete_file", json!({"path":"b"})))?;
        t.ws.undo()?;
        assert_eq!(fs::read_to_string(dir.path().join("a"))?, "x x\n");
        Ok(())
    }
    #[test]
    fn preflight_can_block_before_writing_or_report_warnings() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let path = root.join("a.ts");
        fs::write(&path, "const x = 2;")?;
        let mut tools = Tools::new(root, AgentMode::Build, vec!["a.ts".into()])?;
        let read = call("read_file", json!({"path":"a.ts"}));
        tools.conversation = Some(("test".into(), 1023, 1024));
        assert!(tools.execute(&read)?.contains("Budget Guard"));
        tools.conversation = None;
        tools.execute(&read)?;
        let invalid = call(
            "write_file",
            json!({"path":"a.ts","content":"function f(){"}),
        );
        tools.ws.block_invalid = true;
        assert!(tools.execute(&invalid).is_err());
        assert!(tools.ws.changes.is_empty());
        assert_eq!(fs::read_to_string(&path)?, "const x = 2;");
        tools.ws.block_invalid = false;
        assert!(tools.execute(&invalid)?.contains("syntax warning"));
        assert_eq!(fs::read_to_string(path)?, "function f(){");
        Ok(())
    }
    #[test]
    fn line_edits_are_bounded_and_undoable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("file");
        fs::write(&p, "one\ntwo\nthree\n")?;
        let mut t = Tools::new(dir.path(), AgentMode::Build, vec!["file".into()])?;
        let range = |start: &str, end: &str| {
            call(
                "replace_range",
                json!({"path":"file","startLine":start,"endLine":end,"content":"edited"}),
            )
        };
        assert!(t.execute(&range("2", "2")).is_err());
        t.execute(&call("read_file", json!({"path":"file"})))?;
        for (s, e) in [("0", "1"), ("1", "4"), ("2", "1"), ("x", "1")] {
            assert!(t.execute(&range(s, e)).is_err())
        }
        t.execute(&range("2", "2"))?;
        t.execute(&call(
            "insert_after",
            json!({"path":"file","anchor":"one","content":"!"}),
        ))?;
        assert_eq!(fs::read_to_string(&p)?, "one!\nedited\nthree\n");
        t.ws.undo()?;
        assert_eq!(fs::read_to_string(p)?, "one\ntwo\nthree\n");
        Ok(())
    }
    #[test]
    fn replace_range_preserves_windows_boundaries_and_removes_empty_replacements() -> Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("source");
        fs::write(&file, "first\r\nsecond\r\nthird\r\n")?;
        let mut tools = Tools::new(root.path(), AgentMode::Build, vec!["source".into()])?;
        tools.execute(&call("read_file", json!({"path":"source"})))?;
        for (from, to, text, expected) in [
            ("2", "2", "new\nlines", "first\r\nnew\r\nlines\r\nthird\r\n"),
            ("1", "2", "", "lines\r\nthird\r\n"),
        ] {
            tools.execute(&call(
                "replace_range",
                json!({"path":"source","startLine":from,"endLine":to,"content":text}),
            ))?;
            assert_eq!(fs::read_to_string(&file)?, expected);
        }
        Ok(())
    }
    #[test]
    fn edit_descriptions_steer_surgical_changes() {
        let description = |name: &str| {
            TOOLS
                .iter()
                .find(|t| t.name == name)
                .map_or("", |t| t.about)
        };
        let write = description("write_file");
        let replace = description("str_replace");
        for phrase in ["new files or full rewrites", "str_replace", "apply_patch"] {
            assert!(write.contains(phrase))
        }
        assert!(replace.contains("Default for any in-place edit") && replace.contains("unique"));
        assert!(
            TOOLS
                .iter()
                .all(|t| !t.about.is_empty() && t.about.chars().count() <= 800)
        );
    }
    #[test]
    fn directory_listing_respects_workspace_and_read_denials() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        fs::create_dir(root.join(".fixo"))?;
        fs::write(
            root.join(".fixo/permissions.json"),
            json!({"rules":[{"decision":"deny","pattern":"Read(secret*)"}]}).to_string(),
        )?;
        for f in ["secret.rs", "lib.rs", ".env", "main.rs", "credentials.json"] {
            fs::write(root.join(f), "")?;
        }
        let mut tools = Tools::new(root, AgentMode::Explore, vec![])?;
        tools.rules = Rules::load(root, root)?;
        let result = tools.execute(&call("list_dir", json!({})))?;
        assert_eq!(
            tools.execute(&call("list_dir", json!({"path":""})))?,
            result
        );
        for (name, args, field) in [
            ("search_code", json!({"query":"needle","path":""}), "path"),
            ("glob_files", json!({"pattern":"*.rs","cwd":""}), "cwd"),
        ] {
            let mut explicit = args.clone();
            explicit[field] = json!(".");
            assert_eq!(
                tools.execute(&call(name, args))?,
                tools.execute(&call(name, explicit.clone()))?
            );
            for path in ["../", "/", ".env", " "] {
                explicit[field] = json!(path);
                assert!(tools.execute(&call(name, explicit.clone())).is_err());
            }
        }
        assert!(
            tools
                .execute(&call("read_file", json!({"path":""})))
                .is_err()
        );
        assert_eq!(
            serde_json::from_str::<Value>(&result)?,
            json!(["lib.rs", "main.rs"])
        );
        assert!(
            tools
                .execute(&call("list_dir", json!({"path":"../"})))
                .is_err()
        );
        assert!(
            tools
                .execute(&call("read_file", json!({"path":"secret.rs"})))
                .is_err()
        );
        Ok(())
    }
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
