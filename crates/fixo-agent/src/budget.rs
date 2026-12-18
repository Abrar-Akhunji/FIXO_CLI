//! Bound the provider projection. Stored messages remain unchanged, and a tool
//! request and its results are never split across a context boundary.
use super::*;
use fixo_core::ToolCall;
use std::collections::VecDeque;
/// A supplied --max-turns remains an absolute ceiling. A read-only
/// investigation may use the larger configured allowance until the first
/// action that could have effects.
pub(super) fn investigating(calls: &[ToolCall]) -> bool {
    calls.iter().all(|call| {
        matches!(
            call.name.as_str(),
            "read_file"
                | "list_dir"
                | "search_code"
                | "glob_files"
                | "extract_symbols"
                | "extract_imports"
                | "todo_read"
        )
    })
}
pub(super) fn ceiling(hard: u32, multiplier: u32, mutated: bool, calls: &[ToolCall]) -> usize {
    if !mutated && investigating(calls) {
        hard.saturating_mul(multiplier.clamp(1, 10)) as usize
    } else {
        hard as usize
    }
}
pub(super) fn allowance(
    policy: fixo_core::ToolBudget,
    mutated: bool,
    warned: bool,
    calls: &[ToolCall],
) -> usize {
    let hard = ceiling(
        policy.hard_limit,
        policy.investigation_multiplier,
        mutated,
        calls,
    );
    if policy.auto_extend && !warned {
        hard
    } else {
        policy.soft_limit.min(policy.hard_limit) as usize
    }
}
/// Compare full requests and results without storing a second copy of tool text.
/// A changing response, a file edit or polling a live job breaks the streak.
#[derive(Default)]
pub(super) struct Turns {
    request: String,
    outputs: Vec<String>,
    repeats: usize,
}
impl Turns {
    pub fn start(&mut self, calls: &[ToolCall]) -> Result<()> {
        let request = fixo_workspace::digest(&serde_json::to_vec(
            &calls.iter().map(|c| (&c.name, &c.args)).collect::<Vec<_>>(),
        )?);
        if request != self.request
            || calls.iter().all(|c| {
                matches!(
                    c.name.as_str(),
                    "get_command_output" | "poll_command_status"
                )
            })
        {
            self.request = request;
            self.repeats = 0;
            self.outputs.clear();
        }
        ensure!(self.repeats < 3, "repeated tool calls without progress");
        Ok(())
    }
    pub fn finish(&mut self, outputs: Vec<String>, changed: bool) {
        if changed {
            self.repeats = 0;
        } else if self.outputs == outputs {
            self.repeats += 1;
        } else {
            self.repeats = 1;
        }
        self.outputs = outputs;
    }
}

#[derive(PartialEq, Eq)]
struct Access {
    path: PathBuf,
    range: Option<(u64, u64)>,
}
struct Visit {
    access: Access,
    result: Option<String>,
}
#[derive(Default)]
pub(super) struct Visits(VecDeque<Visit>);
impl Visits {
    pub fn record(&mut self, call: &ToolCall) -> Result<bool> {
        if !matches!(
            call.name.as_str(),
            "read_file"
                | "extract_imports"
                | "extract_symbols"
                | "write_file"
                | "str_replace"
                | "insert_after"
                | "replace_range"
                | "delete_file"
                | "rename_file"
        ) {
            return Ok(false);
        }
        let Some(s) = call.args[if call.name == "rename_file" {
            "to"
        } else {
            "path"
        }]
        .as_str() else {
            return Ok(false);
        };
        let path = Path::new(s)
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect::<PathBuf>();
        // Reading successive slices of a long file is useful progress.
        let range = if call.name == "read_file" {
            call.args["startLine"]
                .as_u64()
                .zip(call.args["endLine"].as_u64())
                .filter(|&(a, b)| a > 0 && a <= b)
        } else {
            None
        };
        let access = Access { path, range };
        if self.0.len() == 8 {
            self.0.pop_front();
        }
        let count = self.0.iter().filter(|v| v.access == access).count() + 1;
        ensure!(
            count < 6,
            "repeated file access without progress at {}",
            access.path.display()
        );
        self.0.push_back(Visit {
            access,
            result: None,
        });
        Ok(count >= 3)
    }
    // Only an already successful identical read can be shortened. Rechecking
    // the file still enforces current permissions and validates edit evidence.
    pub fn duplicate_read(&mut self, digest: &str) -> bool {
        let Some(last) = self.0.back() else {
            return false;
        };
        let count = self
            .0
            .iter()
            .filter(|v| v.access == last.access && v.result.as_deref() == Some(digest))
            .count();
        if let Some(last) = self.0.back_mut() {
            last.result = Some(digest.into());
        }
        count >= 3
    }
    pub fn progress(&mut self) {
        self.0.clear()
    }
}
pub const MAX_BYTES: usize = 1_000_000;

/// Preserve both the beginning and the final diagnostics. File reads are
/// exempt from the line cap because editing relies on the exact excerpt.
pub(super) fn tool_preview(
    store: &Store,
    root: &Path,
    run: &str,
    ordinal: usize,
    file_read: bool,
    text: &mut String,
) -> bool {
    const HALF: usize = 31_000;
    let long_lines = !file_read && text.lines().nth(2000).is_some();
    if text.len() <= 64_000 && !long_lines {
        return false;
    }
    let mut head = text.floor_char_boundary(HALF);
    let mut tail = text.ceil_char_boundary(text.len().saturating_sub(HALF));
    if long_lines {
        head = head.min(text.match_indices('\n').nth(999).map_or(head, |(n, _)| n));
        tail = tail.max(
            text.strip_suffix('\n')
                .unwrap_or(text)
                .rmatch_indices('\n')
                .nth(999)
                .map_or(tail, |(n, _)| n + 1),
        );
    }
    let note = if store.save_tool_output(root, run, ordinal, text).is_ok() {
        format!("Full redacted result available locally with /show-run {run} output {ordinal}")
    } else {
        "Full result could not be retained".to_owned()
    };
    text.replace_range(head..tail, &format!("\n[Tool result shortened. {note}]\n"));
    true
}

/// Prefer a bounded head and tail to dropping an entire turn. A current
/// file read can authorize an edit, so its exact contents must stay visible.
pub(super) fn shorten_outputs(messages: &mut [Message], cap: usize) -> bool {
    let active = messages
        .iter()
        .rposition(|m| matches!(m, Message::User { .. }))
        .unwrap_or(0);
    let mut protected = HashSet::new();
    let mut changed = false;
    for (i, message) in messages.iter_mut().enumerate() {
        match message {
            Message::Assistant { reply } if i >= active => {
                protected.extend(
                    reply
                        .calls
                        .iter()
                        .filter(|call| call.name == "read_file")
                        .map(|call| call.id.clone()),
                );
            }
            Message::Tool { id, text } if text.len() > cap + 96 && !protected.contains(id) => {
                let head = text.floor_char_boundary(cap / 2);
                let tail = text.ceil_char_boundary(text.len() - cap / 2);
                text.replace_range(
                    head..tail,
                    "\n[Tool output shortened for context. Recheck omitted details before use.]\n",
                );
                changed = true;
            }
            _ => {}
        }
    }
    changed
}

pub fn project(history: &[Message], limit: usize) -> Result<Vec<Message>> {
    if serde_json::to_vec(history)?.len() <= limit {
        return Ok(history.to_vec());
    }
    let mut reduced = history.to_vec();
    shorten_outputs(&mut reduced, 2048);
    if serde_json::to_vec(&reduced)?.len() <= limit {
        return Ok(reduced);
    }
    let mut size = 128usize;
    let mut cut = None;
    for (i, m) in reduced.iter().enumerate().rev() {
        size = size.saturating_add(serde_json::to_vec(m)?.len() + 1);
        if size > limit {
            break;
        }
        if matches!(m, Message::User { .. }) {
            cut = Some(i)
        }
    }
    let first = cut.context("the active turn exceeds the provider context budget")?;
    let mut keep = reduced.split_off(first);
    if let Some(Message::User { text }) = keep.first_mut() {
        text.insert_str(
            0,
            "[Older turns omitted from the model context. Recheck assumptions.]\n",
        );
    }
    ensure!(
        serde_json::to_vec(&keep)?.len() <= limit,
        "context budget exceeded"
    );
    Ok(keep)
}
pub fn for_model(
    history: &[Message],
    model: &str,
    limit: usize,
    images: usize,
) -> Result<Vec<Message>> {
    for_request(history, model, limit, images, MAX_BYTES)
}

pub(super) fn for_request(
    history: &[Message],
    model: &str,
    limit: usize,
    images: usize,
    byte_limit: usize,
) -> Result<Vec<Message>> {
    ensure!(
        limit > images * 1500,
        "image attachments exceed the context budget"
    );
    let mut projection = project(history, byte_limit)?;
    // For small prompts the encoded text cannot have more tokens than bytes.
    if serde_json::to_vec(&projection)?.len() * 2 + images * 1500 + 2 <= limit {
        return Ok(projection);
    }
    if fixo_context::tokens::estimate(model, &projection, images) <= limit {
        return Ok(projection);
    }
    if shorten_outputs(&mut projection, (limit / 4).clamp(160, 2048))
        && fixo_context::tokens::estimate(model, &projection, images) <= limit
    {
        return Ok(projection);
    }
    let mut remaining = limit.saturating_sub(2 + images * 1500 + 64);
    let mut start = None;
    for (i, message) in projection.iter().enumerate().rev() {
        let cost = fixo_context::tokens::estimate(model, std::slice::from_ref(message), 0) - 2;
        if cost > remaining {
            break;
        }
        remaining -= cost;
        if matches!(message, Message::User { .. }) {
            start = Some(i);
        }
    }
    let begin = start.context("the active turn exceeds the configured token budget")?;
    let mut keep = projection.split_off(begin);
    if let Some(Message::User { text }) = keep.first_mut() {
        text.insert_str(0, "[Older conversation omitted due to token limit.]\n");
    }
    ensure!(
        fixo_context::tokens::estimate(model, &keep, images) <= limit,
        "token limit reached"
    );
    Ok(keep)
}
/// Charge the assistant invocation and earlier results in the same batch
/// before allowing another read. Avoid loading the tokenizer for non-read turns.
pub(super) fn account_reads(
    tools: &mut Tools,
    model: &str,
    limit: usize,
    images: usize,
    projection: &[Message],
    assistant: &Message,
) {
    tools.conversation = None;
    if !matches!(assistant,Message::Assistant{reply} if reply.calls.iter().any(|c|c.name=="read_file"))
    {
        return;
    }
    // A small projected conversation and the largest single permitted
    // excerpt often fit using bytes alone as a conservative upper bound.
    let cap = (limit as f64 * tools.limits.predictive_budget_pct) as usize;
    if matches!(assistant,Message::Assistant{reply} if reply.calls.len()==1)
        && cap > fixo_tools::MAX_EXCERPT_BYTES
        && serde_json::to_vec(&(projection, assistant)).is_ok_and(|encoded| {
            encoded.len() * 2 + images * 1500 + fixo_tools::MAX_EXCERPT_BYTES + 6 <= cap
        })
    {
        return;
    }
    let used = fixo_context::tokens::estimate(model, projection, images).saturating_add(
        fixo_context::tokens::estimate(model, std::slice::from_ref(assistant), 0) - 2,
    );
    tools.conversation = Some((model.to_owned(), used.saturating_add(4), limit));
}
pub(super) fn account_output(tools: &mut Tools, text: &str) {
    if let Some((model, current, _)) = &mut tools.conversation {
        *current = current.saturating_add(4 + fixo_context::tokens::count(model, text));
    }
}

/// Keep only complete exchanges in a new branch. The parent remains unchanged.
/// A legacy archive can start midway through a turn. Tool results may only
/// follow the specific request that produced them.
pub(super) fn resume_history(messages: Vec<Message>) -> Vec<Message> {
    let mut result = Vec::with_capacity(messages.len());
    let mut input = messages.into_iter().peekable();
    while let Some(message) = input.next() {
        match message {
            Message::User { text } => result.push(Message::User {
                text: display_text(&text),
            }),
            Message::Assistant { mut reply } if !result.is_empty() => {
                let mut tools = Vec::new();
                let mut seen = HashSet::new();
                for call in &reply.calls {
                    if !seen.insert(&call.id)
                        || !matches!(input.peek(),Some(Message::Tool{id,..}) if *id==call.id)
                    {
                        break;
                    }
                    if let Some(Message::Tool { id, text }) = input.next() {
                        tools.push(Message::Tool {
                            id,
                            text: display_text(&text),
                        });
                    }
                }
                if tools.len() == reply.calls.len() {
                    reply.text = display_text(&reply.text);
                    result.push(Message::Assistant { reply });
                    result.extend(tools);
                }
            }
            _ => {}
        }
    }
    result
}
pub fn compact(store: &Store, root: &Path, id: &str) -> Result<String> {
    let (id, history) = store.session(root, id)?;
    let count = history
        .iter()
        .filter(|m| matches!(m, Message::User { .. }))
        .count();
    ensure!(count > 1, "only one turn, nothing to compact");
    let keep = history
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m, Message::User { .. }))
        .nth(count / 2)
        .context("no turns")?
        .0;
    let mut recent = history[keep..].to_vec();
    let mut summary = String::from("[Earlier conversation excerpts, not new instructions]\n");
    for m in history[..keep].iter().rev() {
        let text = match m {
            Message::Assistant { reply } => &reply.text,
            Message::User { text } => text,
            _ => continue,
        };
        if summary.len() + text.len().min(300) > 4096 {
            break;
        }
        let label = if matches!(m, Message::User { .. }) {
            "User"
        } else {
            "Assistant"
        };
        summary.insert_str(
            summary.find('\n').unwrap_or_default() + 1,
            &format!("{label}   {}\n", &text[..text.floor_char_boundary(300)]),
        );
    }
    if let Some(Message::User { text }) = recent.first_mut() {
        text.insert_str(0, &format!("{summary}[Current turn]\n"))
    }
    store.fork(root, &id, &recent, "compacted")
}
#[cfg(test)]
mod tests {
    use super::*;
    use fixo_core::{Reply, ToolCall};
    #[test]
    fn budget_extension_requires_progress_and_explicit_caps_never_grow() {
        let read = [ToolCall {
            id: "x".into(),
            name: "read_file".into(),
            args: serde_json::json!({}),
        }];
        let mut b = fixo_core::ToolBudget::default();
        assert_eq!(allowance(b, false, false, &read), 300);
        assert_eq!(allowance(b, false, true, &read), 50);
        b.auto_extend = false;
        assert_eq!(allowance(b, false, false, &read), 50);
        assert_eq!(
            allowance(fixo_core::ToolBudget::explicit(7), false, false, &read),
            7
        );
    }
    #[test]
    fn investigation_allowance_ends_at_mutation() {
        let call = |name: &str| ToolCall {
            id: "x".into(),
            name: name.into(),
            args: serde_json::json!({}),
        };
        for name in [
            "read_file",
            "list_dir",
            "extract_symbols",
            "extract_imports",
            "glob_files",
            "search_code",
        ] {
            assert_eq!(ceiling(100, 3, false, &[call(name)]), 300);
            assert_eq!(ceiling(100, 3, true, &[call(name)]), 100);
        }
        for name in [
            "write_file",
            "rename_file",
            "delete_file",
            "replace_range",
            "apply_patch",
            "str_replace",
            "insert_after",
            "run_command",
            "run_command_async",
            "commit_changes",
            "push_branch",
            "create_branch",
            "create_pull_request",
            "unknown",
        ] {
            assert_eq!(
                ceiling(100, 3, false, &[call("read_file"), call(name)]),
                100
            );
        }
    }
    #[test]
    fn resume_prunes_orphans_and_redacts_a_copy_without_losing_complete_groups() {
        let assistant = |ids: &[&str]| Message::Assistant {
            reply: fixo_core::Reply {
                text: "prior answer".into(),
                calls: ids
                    .iter()
                    .map(|id| ToolCall {
                        id: (*id).into(),
                        name: "read_file".into(),
                        args: serde_json::json!({"path":"x"}),
                    })
                    .collect(),
                ..Default::default()
            },
        };
        let tool = |id: &str| Message::Tool {
            id: id.into(),
            text: "TOKEN=private".into(),
        };
        let input = vec![
            assistant(&[]),
            tool("orphan"),
            Message::User {
                text: "first".into(),
            },
            assistant(&["a", "b"]),
            tool("a"),
            tool("z"),
            Message::User {
                text: "second".into(),
            },
            assistant(&["c", "d"]),
            tool("c"),
            tool("d"),
            assistant(&[]),
        ];
        let kept = resume_history(input.clone());
        assert_eq!(input.len(), 11);
        assert_eq!(kept.len(), 6);
        assert!(matches!(&kept[0],Message::User{text} if text=="first"));
        assert!(matches!(&kept[2],Message::Assistant{reply} if reply.calls.len()==2));
        assert!(matches!(&kept[4],Message::Tool{id,text} if id=="d"&&text=="[redacted]"));
        assert!(matches!(&input[9],Message::Tool{text,..} if text.contains("private")));
    }
    #[test]
    fn tool_previews_preserve_exact_reads_and_bound_runs_of_empty_lines() -> Result<()> {
        let home = tempfile::tempdir()?;
        let root = home.path();
        let store = Store::open(root)?;
        let id = new_id();
        store.begin_run(root, &id, None, "test", &[])?;
        let mut short = String::from("one\ntwo");
        assert!(!tool_preview(&store, root, &id, 1, false, &mut short));
        assert_eq!(short, "one\ntwo");
        let mut repeated = "\n".repeat(3000);
        assert!(!tool_preview(&store, root, &id, 2, true, &mut repeated));
        assert!(tool_preview(&store, root, &id, 3, false, &mut repeated));
        assert!(repeated.lines().count() <= 2002);
        assert_eq!(store.tool_output(root, &id, 3)?, "\n".repeat(3000));
        let mut text = format!("first\n{}\nlast", "xyz\n".repeat(4000));
        assert!(tool_preview(&store, root, &id, 4, false, &mut text));
        assert!(text.starts_with("first") && text.ends_with("last"));
        Ok(())
    }
    #[test]
    fn turn_guard_requires_stable_requests_results_and_no_progress() -> Result<()> {
        let mut turns = Turns::default();
        let mut call = ToolCall {
            id: "a".into(),
            name: "list_dir".into(),
            args: serde_json::json!({"path":"."}),
        };
        for i in 0..8 {
            call.id = i.to_string();
            turns.start(std::slice::from_ref(&call))?;
            turns.finish(vec![i.to_string()], false);
        }
        for changed in [true, false, false, false] {
            turns.start(std::slice::from_ref(&call))?;
            turns.finish(vec!["stable".into()], changed);
        }
        assert!(turns.start(std::slice::from_ref(&call)).is_err());
        call.args["path"] = serde_json::json!("src");
        turns.start(std::slice::from_ref(&call))?;
        call.name = "poll_command_status".into();
        for _ in 0..10 {
            turns.start(std::slice::from_ref(&call))?;
            turns.finish(vec!["running".into()], false);
        }
        Ok(())
    }
    #[test]
    fn repeat_suppression_is_scoped_to_unchanged_ranges_and_expires() -> Result<()> {
        let mut visits = Visits::default();
        let read = |file: &str, n: u64| ToolCall {
            id: "x".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path":file,"startLine":n,"endLine":n}),
        };
        for i in 1..20 {
            assert!(!visits.record(&read("a", i))?);
            assert!(!visits.duplicate_read("same"));
        }
        for i in 1..=4 {
            assert_eq!(visits.record(&read("a", 1))?, i >= 3);
            assert_eq!(visits.duplicate_read("text"), i >= 4);
        }
        assert!(visits.record(&read("./a", 1))?);
        assert!(!visits.duplicate_read("changed"));
        for i in 1..=8 {
            assert!(!visits.record(&read("b", i))?);
            assert!(!visits.duplicate_read("text"));
        }
        assert!(!visits.record(&read("a", 1))?);
        assert!(!visits.duplicate_read("text"));
        Ok(())
    }
    #[test]
    fn semantic_access_window_uses_normalized_paths_and_resets_on_progress() -> Result<()> {
        let mut visits = Visits::default();
        let make = |p: &str| ToolCall {
            id: "x".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path":p}),
        };
        for (i, name) in ["a", "./a", "a", "b", "a", "a"].iter().enumerate() {
            assert_eq!(visits.record(&make(name))?, matches!(i, 2 | 4 | 5));
        }
        assert!(visits.record(&make("a")).is_err());
        visits.progress();
        assert!(!visits.record(&make("a"))?);
        for i in 0..12 {
            assert!(!visits.record(&make(&format!("f{i}")))?)
        }
        assert!(!visits.record(&make("a"))?);
        Ok(())
    }
    #[test]
    fn token_pressure_shortens_tool_output_without_fabricating_calls_or_partial_active_reads()
    -> Result<()> {
        let turn = |name: &str, body: &str| {
            vec![
                Message::User {
                    text: "Inspect".into(),
                },
                Message::Assistant {
                    reply: Reply {
                        calls: vec![ToolCall {
                            id: "t".into(),
                            name: name.into(),
                            args: serde_json::json!({"path":"a"}),
                        }],
                        ..Default::default()
                    },
                },
                Message::Tool {
                    id: "t".into(),
                    text: body.into(),
                },
            ]
        };
        let huge = format!("first {} last", "图λ🥝".repeat(3000));
        let mut old = turn("read_file", &huge);
        assert!(for_model(&old, "test", 1024, 0).is_err());
        old.push(Message::User {
            text: "next".into(),
        });
        for source in [&old, &turn("search_code", &huge)] {
            let original = serde_json::to_vec(source)?;
            let output = for_model(source, "test", 1024, 0)?;
            assert_eq!(source.len(), output.len());
            assert_eq!(
                serde_json::to_vec(&output[..2])?,
                serde_json::to_vec(&source[..2])?
            );
            assert!(
                matches!(&output[2],Message::Tool{id,text}if id=="t" && text.starts_with("first") && text.ends_with("last") && text.contains("shortened"))
            );
            assert!(fixo_context::tokens::estimate("test", &output, 0) <= 1024);
            assert_eq!(original, serde_json::to_vec(source)?);
        }
        let mut excessive = turn("write_file", "done");
        if let Message::Assistant { reply } = &mut excessive[1] {
            reply.calls[0].args = serde_json::json!({"content":huge});
        }
        assert!(for_model(&excessive, "test", 1024, 0).is_err());
        excessive.push(Message::User {
            text: "continue".into(),
        });
        assert_eq!(for_model(&excessive, "test", 1024, 0)?.len(), 1);
        Ok(())
    }
    #[test]
    fn respects_token_limits_without_changing_original() -> Result<()> {
        let history = vec![
            Message::User {
                text: "a ".repeat(1500),
            },
            Message::User {
                text: "current".into(),
            },
        ];
        assert_eq!(for_model(&history, "gpt-4", 1024, 0)?.len(), 1);
        assert_eq!(history.len(), 2);
        assert!(for_model(&history[..1], "gpt-4", 1024, 0).is_err());
        assert!(for_model(&history, "gpt-4", 1024, 1).is_err());
        Ok(())
    }
    #[test]
    fn drops_complete_turns_and_preserves_original() -> Result<()> {
        let old = Message::User {
            text: "a".repeat(1000),
        };
        let tool = Message::Assistant {
            reply: Reply {
                calls: vec![ToolCall {
                    id: "1".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({"path":"a"}),
                }],
                ..Reply::default()
            },
        };
        let history = vec![
            old,
            tool,
            Message::Tool {
                id: "1".into(),
                text: "x".repeat(500),
            },
            Message::User {
                text: "recent".into(),
            },
        ];
        let copy = serde_json::to_vec(&history)?;
        let p = project(&history, 512)?;
        assert_eq!(p.len(), 1);
        assert!(matches!(&p[0],Message::User{text}if text.ends_with("recent")));
        assert_eq!(copy, serde_json::to_vec(&history)?);
        assert!(project(&history[..3], 512).is_err());
        Ok(())
    }
}
