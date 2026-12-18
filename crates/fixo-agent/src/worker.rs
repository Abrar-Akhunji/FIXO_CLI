//! Workers get a fresh transcript and the parent's provider. Only the parent
//! may start processes, delegate again or decide whether changes are verified.
use super::*;
use fixo_core::{ToolCall, Usage};
use serde_json::{Value, json};

pub fn definition() -> Value {
    actions::definition(
        "spawn_subagent",
        "Delegate one focused task. Explore and Plan workers are read-only. Only read-only workers may run in background. Use get_command_output to join. dependsOn requires successful earlier job IDs before startup.",
        json!({
        "task":{"type":"string"},"type":{"type":"string","enum":["general-purpose","statusline-setup","Explore","Plan"]},
        "dependsOn":{"type":"array","items":{"type":"string"}},"contextFiles":{"type":"array","items":{"type":"string"}},"runInBackground":{"type":"boolean"}
        }),
        &["task"],
    )
}
pub(super) struct Worker {
    pub mode: AgentMode,
    pub background: bool,
    provider: Provider,
    system: String,
    task: String,
    pub allowance: usize,
    policy: Policy,
    check: PreSave,
}
impl Worker {
    pub fn create(
        req: &Request<'_>,
        provider: &Provider,
        call: &ToolCall,
        allowance: usize,
    ) -> Result<Self> {
        let a = &call.args;
        let mode = match a["type"].as_str() {
            Some("Plan") => AgentMode::Plan,
            Some("Explore") => AgentMode::Explore,
            _ => AgentMode::Build,
        };
        let background = a["runInBackground"] == true;
        ensure!(
            mode != AgentMode::Build || !background,
            "background workers must be read-only"
        );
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
            if mode == AgentMode::Build {
                req.edits
            } else {
                &[]
            },
        );
        system.push_str("\nYou are a worker. Return a concise summary of evidence and unresolved problems to the parent. Never claim final verification.");
        Ok(Self {
            mode,
            background,
            policy: req.policy,
            check: if mode == AgentMode::Build {
                PreSave::from_request(req)
            } else {
                PreSave::Off
            },
            provider: provider.clone().with_images(vec![]),
            system,
            task: display_text(&task),
            allowance,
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
    pub async fn work(
        self,
        tools: &mut Tools,
        cancel: &CancellationToken,
        usage: &mut Usage,
    ) -> Result<String> {
        let mut messages = vec![Message::User { text: self.task }];
        let defs = tools.definitions();
        let mut remaining = self.allowance;
        let mut seen = HashSet::new();
        loop {
            let projected = budget::project(&messages, 256_000)?;
            let reply = self
                .provider
                .chat(&self.system, &projected, &defs, cancel, &|_| {})
                .await?;
            usage.add(reply.usage);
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
            messages.push(Message::Assistant {
                reply: reply.clone(),
            });
            for call in reply.calls {
                ensure!(!cancel.is_cancelled(), "cancelled worker action");
                let mut text = display_text(
                    &execute_checked(tools, &call, &[], self.policy, self.check, cancel).await?,
                );
                text.truncate(text.floor_char_boundary(32_000));
                messages.push(Message::Tool { id: call.id, text });
            }
        }
    }
}
