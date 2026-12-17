//! A command grant authorizes the exact shell text once per run, at its root.
//! Every background process is joined or cancelled before final verification.
use super::actions::definition;
use super::*;
use fixo_core::{CheckResult, ToolCall};
use fixo_sandbox::Output;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use tokio::task::JoinHandle;
struct Job {
    cancel: CancellationToken,
    output: Output,
    worker: Option<JoinHandle<CheckResult>>,
    result: Option<CheckResult>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.cancel()
    }
}
impl Job {
    async fn update(&mut self, limit: Duration) -> Result<()> {
        if let Some(worker) = self.worker.as_mut()
            && let Ok(result) = tokio::time::timeout(limit, worker).await
        {
            self.worker = None;
            self.result = Some(result?);
        }
        Ok(())
    }
    fn report(&self, id: &str, args: &Value) -> Value {
        let (mut output, mut bytes) = self
            .output
            .read(args["sinceBytes"].as_u64().unwrap_or_default() as usize);
        if bytes == 0
            && let Some(r) = &self.result
        {
            bytes = r.output.len();
            let offset = (args["sinceBytes"].as_u64().unwrap_or(0) as usize).min(bytes);
            output = r.output[r.output.ceil_char_boundary(offset)..].to_owned();
        }
        if let Some(n) = args["tailLines"].as_u64() {
            let lines = output.lines().collect::<Vec<_>>();
            output = lines[lines.len().saturating_sub(n as usize)..].join("\n");
        }
        let state = match &self.result {
            None => "running",
            Some(r) if r.cancelled => "cancelled",
            Some(r) if r.timed_out => "timed_out",
            Some(r) if r.passed() => "completed",
            Some(_) => "failed",
        };
        json!({"jobId":id,"status":state,"output":output,"bytes":bytes,"exitCode":self.result.as_ref().and_then(|r|r.exit_code),"error":self.result.as_ref().and_then(|r|r.error.as_deref())})
    }
}
#[derive(Default)]
pub(super) struct Jobs {
    grants: Vec<String>,
    jobs: BTreeMap<String, Job>,
    pub invoked: bool,
}
impl Jobs {
    pub fn new(approved: &[String]) -> Self {
        Self {
            grants: approved.to_vec(),
            ..Default::default()
        }
    }
    pub fn extend(&self, defs: &mut Vec<Value>) {
        if !self.grants.is_empty() {
            let list = json!({"type":"string","enum":self.grants});
            defs.push(definition(
                "run_command",
                "Run one explicitly approved command at the workspace root.",
                json!({"command":list,"cwd":{"type":"string"},"background":{"type":"boolean"}}),
                &["command"],
            ));
            defs.push(definition("run_command_async","Start a preapproved command as a background job.",json!({"cmd":{"type":"string"},"args":{"type":"array","items":{"type":"string"}},"cwd":{"type":"string"}}),&["cmd"]));
        }
        if !self.jobs.is_empty() {
            defs.push(definition("poll_command_status","Read a background job's status and bounded output.",json!({"jobId":{"type":"string"},"tailLines":{"type":"integer"},"sinceBytes":{"type":"integer"}}),&["jobId"]));
            defs.push(definition(
                "kill_command",
                "Cancel a background job.",
                json!({"jobId":{"type":"string"}}),
                &["jobId"],
            ));
            defs.push(definition("get_command_output","Wait for jobs with a shared timeout.",json!({"task_ids":{"type":"array","items":{"type":"string"}},"timeout_ms":{"type":"integer"}}),&["task_ids"]));
        }
    }
    pub fn delegate(
        &mut self,
        req: &Request<'_>,
        child: worker::Worker,
        usage: std::sync::Arc<std::sync::Mutex<fixo_core::Usage>>,
    ) -> Result<String> {
        ensure!(
            self.jobs
                .values()
                .filter(|j| j.worker.as_ref().is_some_and(|w| !w.is_finished()))
                .count()
                < 3,
            "wait for a background slot"
        );
        let mut tools = Tools::new(req.root, child.mode, vec![])?;
        tools.rules = req.rules.clone();
        let cancel = req.cancel.child_token();
        let token = cancel.clone();
        let worker = tokio::spawn(async move {
            let start = std::time::Instant::now();
            let mut used = fixo_core::Usage::default();
            let result = child.work(&mut tools, &token, &mut used).await;
            usage.lock().unwrap_or_else(|e| e.into_inner()).add(used);
            CheckResult {
                command: "spawn_subagent".into(),
                exit_code: Some(if result.is_ok() { 0 } else { 1 }),
                timed_out: false,
                cancelled: token.is_cancelled(),
                duration_ms: start.elapsed().as_millis() as u64,
                error: result.as_ref().err().map(|e| e.to_string()),
                output: result.unwrap_or_default(),
            }
        });
        let id = new_id();
        self.jobs.insert(
            id.clone(),
            Job {
                cancel,
                output: Output::default(),
                worker: Some(worker),
                result: None,
            },
        );
        Ok(json!({"jobId":id,"status":"running"}).to_string())
    }
    pub async fn execute(&mut self, req: &Request<'_>, call: &ToolCall) -> Result<String> {
        let args = &call.args;
        let name = call.name.as_str();
        let arg = |k: &str| args[k].as_str().unwrap_or_default();
        if matches!(name, "run_command" | "run_command_async") {
            let command = req.rules.command(call)?;
            let index = self
                .grants
                .iter()
                .position(|c| *c == command)
                .context("no matching command grant")?;
            ensure!(!command.trim().is_empty(), "empty command");
            let command = self.grants.remove(index);
            let limit = Duration::from_secs(120);
            self.invoked = true;
            if name == "run_command" && args["background"] != true {
                let result = req.policy.run(req.root, &command, limit, req.cancel).await;
                ensure!(
                    result.passed(),
                    "command failed {:?}: {} {}",
                    result.exit_code,
                    result.error.unwrap_or_default(),
                    result.output
                );
                return Ok(serde_json::to_string(&result)?);
            }
            ensure!(self.jobs.len() < 16, "background job limit reached");
            let cancel = req.cancel.child_token();
            let output = Output::default();
            let token = cancel.clone();
            let root = req.root.to_owned();
            let policy = req.policy;
            let log = output.clone();
            let worker = tokio::spawn(async move {
                policy.run_stream(&root, &command, limit, &token, log).await
            });
            let id = new_id();
            self.jobs.insert(
                id.clone(),
                Job {
                    cancel,
                    output,
                    worker: Some(worker),
                    result: None,
                },
            );
            return Ok(json!({"jobId":id,"status":"running"}).to_string());
        }
        if name == "get_command_output" {
            let ids = args["task_ids"].as_array().context("no job ids")?;
            ensure!((1..=16).contains(&ids.len()), "specify 1 to 16 jobs");
            let deadline = tokio::time::Instant::now()
                + Duration::from_millis(args["timeout_ms"].as_u64().unwrap_or(1000).min(30_000));
            let mut rows = vec![];
            for id in ids {
                let id = id.as_str().context("invalid id")?;
                let job = self.jobs.get_mut(id).context("unknown job")?;
                job.update(deadline.saturating_duration_since(tokio::time::Instant::now()))
                    .await?;
                rows.push(job.report(id, args));
            }
            return Ok(serde_json::to_string(&rows)?);
        }
        let id = arg("jobId");
        let job = self.jobs.get_mut(id).context("unknown job")?;
        if name == "kill_command" {
            job.cancel.cancel();
            job.update(Duration::from_secs(2)).await?;
        } else {
            job.update(Duration::ZERO).await?;
        }
        Ok(job.report(id, args).to_string())
    }
    pub async fn finish(&mut self) -> bool {
        let mut passed = true;
        for job in self.jobs.values_mut() {
            if job.update(Duration::from_millis(10)).await.is_err() || job.result.is_none() {
                job.cancel.cancel();
                let _ = job.update(Duration::from_secs(2)).await;
            }
            passed &= job.result.as_ref().is_some_and(CheckResult::passed);
        }
        passed
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall {
            id: "x".into(),
            name: name.into(),
            args,
        }
    }
    #[tokio::test]
    async fn background_lifecycle_and_grants() -> Result<()> {
        let root = std::env::current_dir()?;
        let token = CancellationToken::new();
        let grants = ["echo hello".into()];
        let req = Request {
            approvals: None,
            root: &root,
            context: "",
            grants: &Default::default(),
            rules: &Default::default(),
            git: &Default::default(),
            task: "",
            model: "",
            resume: None,
            mode: AgentMode::Build,
            edits: &[],
            commands: &grants,
            checks: &[],
            policy: Policy::default(),
            workers: 0,
            repairs: 0,
            syntax_check: "warn",
            context_tokens: 64000,
            investigation_multiplier: 1,
            max_turns: 10,
            cancel: &token,
        };
        let mut jobs = Jobs::new(&grants);
        let run = call("run_command_async", json!({"cmd":"echo","args":["hello"]}));
        let denied = call(
            "run_command_async",
            json!({"cmd":"echo","args":["goodbye"]}),
        );
        assert!(jobs.execute(&req, &denied).await.is_err());
        let v: Value = serde_json::from_str(&jobs.execute(&req, &run).await?)?;
        assert!(jobs.execute(&req, &run).await.is_err());
        let id = &v["jobId"];
        let output = jobs
            .execute(
                &req,
                &call(
                    "get_command_output",
                    json!({"task_ids":[id],"timeout_ms":5000}),
                ),
            )
            .await?;
        assert!(output.contains("hello") && output.contains("completed"));
        let status = jobs
            .execute(
                &req,
                &call("poll_command_status", json!({"jobId":id,"sinceBytes":3})),
            )
            .await?;
        assert!(!status.contains("hello"));
        assert!(jobs.finish().await);
        Ok(())
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn job_cancellation() -> Result<()> {
        let root = std::env::current_dir()?;
        let token = CancellationToken::new();
        let grants = ["sleep 30".into()];
        let req = Request {
            approvals: None,
            root: &root,
            context: "",
            grants: &Default::default(),
            rules: &Default::default(),
            git: &Default::default(),
            task: "",
            model: "",
            resume: None,
            mode: AgentMode::Build,
            edits: &[],
            commands: &grants,
            checks: &[],
            policy: Policy::default(),
            workers: 0,
            repairs: 0,
            syntax_check: "warn",
            context_tokens: 64000,
            investigation_multiplier: 1,
            max_turns: 10,
            cancel: &token,
        };
        let mut jobs = Jobs::new(&grants);
        let start = call(
            "run_command",
            json!({"command":"sleep 30","background":true}),
        );
        let v: Value = serde_json::from_str(&jobs.execute(&req, &start).await?)?;
        let result = jobs
            .execute(&req, &call("kill_command", json!({"jobId":v["jobId"]})))
            .await?;
        assert!(result.contains("cancelled"));
        assert!(!jobs.finish().await);
        Ok(())
    }

    #[tokio::test]
    async fn no_shell_syntax_can_extend_an_exact_grant() -> Result<()> {
        let root = std::env::current_dir()?;
        let token = CancellationToken::new();
        let grants = ["echo hello".into()];
        let req = Request {
            approvals: None,
            root: &root,
            context: "",
            grants: &Default::default(),
            rules: &Default::default(),
            git: &Default::default(),
            task: "",
            model: "",
            resume: None,
            mode: AgentMode::Build,
            edits: &[],
            commands: &grants,
            checks: &[],
            policy: Policy::default(),
            workers: 0,
            repairs: 0,
            syntax_check: "warn",
            context_tokens: 64000,
            investigation_multiplier: 1,
            max_turns: 10,
            cancel: &token,
        };
        let mut jobs = Jobs::new(&grants);

        for payload in [
            " > a",
            " >> file",
            " | tee output",
            " ; sed -i old src/x",
            " && mv a b",
            "\ncat > ../escape",
            " | python -c 'exit()'",
            " | node -e 'exit()'",
            " <<EOF\nvalue\nEOF",
        ] {
            for attempt in [
                call(
                    "run_command",
                    json!({"command":format!("echo hello{payload}")}),
                ),
                call(
                    "run_command_async",
                    json!({"cmd":"echo","args":[format!("hello{payload}")]}),
                ),
            ] {
                assert!(jobs.execute(&req, &attempt).await.is_err());
            }
        }
        assert!(!jobs.invoked);
        assert!(
            jobs.execute(&req, &call("run_command", json!({"command":"echo hello"})))
                .await?
                .contains("hello")
        );
        Ok(())
    }
}
