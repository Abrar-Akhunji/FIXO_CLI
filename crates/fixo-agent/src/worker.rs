//! Workers get a fresh transcript and the parent's provider. Only the parent
//! may start processes, delegate again or decide whether changes are verified.
use super::*;
use fixo_core::ToolCall;
use serde_json::{Value, json};

pub fn definition() -> Value {
    actions::definition(
        "spawn_subagent",
        "Delegate one focused task. Explore and Plan workers are read-only. Background BUILD workers edit a private snapshot of visible files. Use get_command_output to join and apply explicitly granted changes before finishing. Conflicts fail without overwriting the conflicting file. dependsOn requires successful earlier job IDs before startup. Alternatively pass only task and subtasks to run a foreground graph. Assign code tasks exact approved files. Reviewers must inspect files and explicitly approve.",
        json!({
        "subtasks":super::pool::schema(),"task":{"type":"string"},"type":{"type":"string","enum":["general-purpose","statusline-setup","Explore","Plan"]},
        "dependsOn":{"type":"array","items":{"type":"string"}},"contextFiles":{"type":"array","items":{"type":"string"}},"runInBackground":{"type":"boolean"}
        }),
        &["task"],
    )
}
pub(super) struct Worker {
    pub mode: AgentMode,
    pub background: bool,
    provider: Provider,
    model: String,
    context_tokens: usize,
    system: String,
    task: String,
    pub allowance: usize,
    edits: Vec<PathBuf>,
    policy: Policy,
}
impl Worker {
    pub fn create(
        req: &Request<'_>,
        provider: &Provider,
        call: &ToolCall,
        allowance: usize,
    ) -> Result<Self> {
        Self::scoped(req, provider, call, allowance, req.edits)
    }
    pub fn scoped(
        req: &Request<'_>,
        provider: &Provider,
        call: &ToolCall,
        allowance: usize,
        edits: &[PathBuf],
    ) -> Result<Self> {
        ensure!(
            edits.iter().all(|p| req.edits.contains(p)),
            "worker file outside parent grants"
        );
        ensure!(
            !req.cancel.is_cancelled(),
            "cancelled before worker startup"
        );
        let a = &call.args;
        let mode = match a["type"].as_str() {
            Some("Plan") => AgentMode::Plan,
            Some("Explore") => AgentMode::Explore,
            None if a["type"].is_null() => AgentMode::Build,
            Some("general-purpose" | "statusline-setup") => AgentMode::Build,
            _ => anyhow::bail!("unknown worker type"),
        };
        let background = a["runInBackground"] == true;
        let mut task = a["task"]
            .as_str()
            .context("missing task")?
            .trim()
            .to_owned();
        ensure!(
            !task.is_empty() && task.len() <= 16_000 && allowance > 0,
            "invalid task or exhausted worker budget"
        );
        let ws = fixo_workspace::Workspace::new(req.root)?;
        if let Some(paths) = a["contextFiles"].as_array() {
            for value in paths {
                let file = value.as_str().context("invalid context file")?;
                req.rules.check("read_file", file)?;
                let body = ws.inspect(Path::new(file))?;
                ensure!(
                    task.len() + body.len() < 128_000,
                    "worker context limit reached"
                );
                task.push_str(&format!("\nContext file {file}\n{body}"));
            }
        }
        let mut system = instructions(
            mode,
            mode == AgentMode::Plan,
            if mode == AgentMode::Build { edits } else { &[] },
        );
        system.push_str("\nYou are a worker. Return a concise summary of evidence and unresolved problems to the parent. Never claim final verification.");
        Ok(Self {
            mode,
            background,
            policy: req.policy,
            provider: provider.clone().with_images(vec![]),
            model: req.model.to_owned(),
            context_tokens: req.context_tokens,
            system,
            task: display_text(&task),
            allowance,
            edits: edits.to_vec(),
        })
    }
    pub fn include_results(&mut self, results: &str) -> Result<()> {
        ensure!(
            self.task.len() + results.len() <= 128_000,
            "worker context limit reached"
        );
        self.task.push_str(results);
        Ok(())
    }
    /// Each child gets a fresh read set. Stage writable work in a private
    /// snapshot, then re-enter the parent's validated write path at collection.
    pub async fn isolated(self, req: &Request<'_>, parent: &mut Tools) -> Result<String> {
        let (mut tools, scratch) = self.prepare(req)?;
        let text = self.work(&mut tools, req.cancel).await?;
        if scratch.is_some() {
            let proposal = Proposal::capture(&tools)?;
            drop(scratch);
            proposal.apply(req, parent).await?;
        }
        Ok(text)
    }

    pub fn prepare(&self, req: &Request<'_>) -> Result<(Tools, Option<tempfile::TempDir>)> {
        let writable = self.mode == AgentMode::Build && !self.edits.is_empty();
        let scratch = if writable {
            let dir = tempfile::Builder::new().prefix("fixo-worker-").tempdir()?;
            fixo_workspace::snapshot_with_limit(req.root, dir.path(), req.policy.workspace_bytes)?;
            Some(dir)
        } else {
            None
        };
        let root = scratch.as_ref().map_or(req.root, |dir| dir.path());
        let mut tools = Tools::new(
            root,
            self.mode,
            if writable { self.edits.clone() } else { vec![] },
        )?;
        tools.rules = req.rules.clone();
        tools.limits = req.read_limits;
        if req.syntax_check == "off" {
            tools.ws.write_check = None;
        }
        tools.ws.block_invalid = matches!(req.syntax_check, "block" | "sandbox-mock");
        // Server checks use the live project's configuration only after the
        // parent has checked all proposed paths for conflicts.
        Ok((tools, scratch))
    }
    pub async fn work(self, tools: &mut Tools, cancel: &CancellationToken) -> Result<String> {
        let mut messages = vec![Message::User { text: self.task }];
        let defs = tools.definitions();
        let mut remaining = self.allowance;
        let mut seen = HashSet::new();
        let mut turns = budget::Turns::default();
        loop {
            ensure!(!cancel.is_cancelled(), "cancelled worker");
            let projected =
                budget::for_request(&messages, &self.model, self.context_tokens, 0, 256_000)?;
            let reply = self
                .provider
                .chat(&self.system, &projected, &defs, cancel, &|_| {})
                .await?;
            ensure!(!cancel.is_cancelled(), "cancelled worker");
            if reply.calls.is_empty() {
                let mut text = display_text(&reply.text);
                text.truncate(text.floor_char_boundary(16_000));
                return Ok(text);
            }
            remaining = remaining
                .checked_sub(reply.calls.len())
                .context("worker tool budget exhausted")?;
            ensure!(
                reply.calls.iter().all(|c| seen.insert(c.id.clone())),
                "repeated worker action"
            );
            turns.start(&reply.calls)?;
            let mut results = Vec::new();
            let mut changed = false;
            messages.push(Message::Assistant {
                reply: reply.clone(),
            });
            budget::account_reads(
                tools,
                &self.model,
                self.context_tokens,
                0,
                &projected,
                messages.last().context("missing reply")?,
            );
            for call in reply.calls {
                ensure!(!cancel.is_cancelled(), "cancelled worker action");
                let before = tools
                    .ws
                    .changes
                    .iter()
                    .map(|(p, c)| (p.clone(), c.after_hash.clone()))
                    .collect::<Vec<_>>();
                let mut text = display_text(
                    &execute_checked(tools, &call, &[], self.policy, PreSave::Off, cancel).await?,
                );
                results.push(fixo_workspace::digest(text.as_bytes()));
                changed |= !tools
                    .ws
                    .changes
                    .iter()
                    .map(|(p, c)| (p.clone(), c.after_hash.clone()))
                    .eq(before);
                text.truncate(text.floor_char_boundary(32_000));
                budget::account_output(tools, &text);
                messages.push(Message::Tool { id: call.id, text });
            }
            turns.finish(results, changed);
        }
    }
}

/// A background BUILD worker never receives the live checkout for writes.
/// Keep just its proposed file transitions once its private copy closes.
#[derive(Default)]
pub(super) struct Proposal(Vec<Edit>);
struct Edit {
    path: PathBuf,
    before: Option<String>,
    after: Option<String>,
}

impl Proposal {
    pub fn capture(tools: &Tools) -> Result<Self> {
        tools.ws.fingerprint()?;
        let mut changes = Vec::new();
        for (path, change) in &tools.ws.changes {
            let after = if change.after_hash.is_some() {
                Some(tools.ws.inspect(path)?)
            } else {
                None
            };
            ensure!(
                after
                    .as_ref()
                    .map(|text| fixo_workspace::digest(text.as_bytes()))
                    == change.after_hash,
                "staged edit changed"
            );
            if change.before == after {
                continue;
            }
            changes.push(Edit {
                path: path.clone(),
                before: change
                    .before
                    .as_ref()
                    .map(|s| fixo_workspace::digest(s.as_bytes())),
                after,
            });
        }
        Ok(Self(changes))
    }
    pub fn join(&mut self, other: Self) -> Result<()> {
        for edit in other.0 {
            ensure!(
                !self.0.iter().any(|e| e.path == edit.path),
                "two workers edited the same path, retry with separate targets"
            );
            self.0.push(edit);
        }
        Ok(())
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub async fn apply(self, req: &Request<'_>, parent: &mut Tools) -> Result<()> {
        let mut actions = vec![];
        // Reject the entire batch on any known conflict. Revalidate policy for
        // the normalized operation as well as the worker tool that produced it.
        for edit in &self.0 {
            ensure!(
                req.edits.contains(&edit.path),
                "worker proposed an unapproved file"
            );
            let file = parent.ws.resolve(&edit.path)?;
            parent.ws.ensure_editable(&edit.path)?;
            let observed = if file.try_exists()? {
                Some(fixo_workspace::digest(
                    parent.ws.inspect(&edit.path)?.as_bytes(),
                ))
            } else {
                None
            };
            ensure!(
                observed == edit.before,
                "worker edit conflicts with {}",
                edit.path.display()
            );
            let (name, args) = if let Some(text) = &edit.after {
                ("write_file", json!({"path":edit.path,"content":text}))
            } else {
                ("delete_file", json!({"path":edit.path}))
            };
            let call = ToolCall {
                id: new_id(),
                name: name.into(),
                args,
            };
            ensure!(
                parent.unapproved(&call)?.is_empty(),
                "worker edit requires explicit permission"
            );
            actions.push(call);
        }
        // A rejected diagnostic on the last candidate must not expose an
        // earlier edit. Use a separate read set for this validation pass.
        let mut preview = Tools::new(req.root, AgentMode::Build, req.edits.to_vec())?;
        preview.rules = req.rules.clone();
        preview.ws.write_check = parent.ws.write_check;
        preview.ws.block_invalid = parent.ws.block_invalid;
        for (edit, call) in self.0.iter().zip(&actions) {
            ensure!(!req.cancel.is_cancelled(), "cancelled");
            if edit.before.is_some() {
                preview.ws.read(&edit.path)?;
            }
            preflight(
                &mut preview,
                call,
                &[],
                req.policy,
                PreSave::from_request(req),
                req.cancel,
            )
            .await?;
        }
        for (edit, call) in self.0.into_iter().zip(actions) {
            ensure!(!req.cancel.is_cancelled(), "cancelled");
            // The worker's read authorizes only this precise transition. Do
            // not give its read access to subsequent parent tool calls.
            let applied: Result<()> = (|| {
                if let Some(expected) = edit.before {
                    let current = parent.ws.read(&edit.path)?;
                    ensure!(
                        fixo_workspace::digest(current.as_bytes()) == expected,
                        "worker target changed"
                    );
                } else {
                    ensure!(
                        !parent.ws.resolve(&edit.path)?.try_exists()?,
                        "worker destination appeared"
                    );
                }
                parent.execute_once(&call, &[])?;
                Ok(())
            })();
            parent.ws.forget_read(&edit.path);
            parent.inspected.remove(&edit.path);
            applied?;
        }
        Ok(())
    }
}
