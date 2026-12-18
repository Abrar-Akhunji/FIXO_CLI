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
    started: std::time::SystemTime,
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
    fn state(&self) -> &'static str {
        match &self.result {
            None => "running",
            Some(r) if r.cancelled => "cancelled",
            Some(r) if r.timed_out => "timed_out",
            Some(r) if r.passed() => "completed",
            Some(_) => "failed",
        }
    }
    fn report(&self, id: &str, args: &Value) -> Value {
        let [mut stdout, stderr] = self.output.streams(self.result.is_none());
        if stdout.total == 0
            && stderr.total == 0
            && let Some(r) = &self.result
        {
            stdout.text = r.output.clone();
            stdout.total = stdout.text.len();
        }
        let offset = args["sinceBytes"].as_u64().unwrap_or_default() as usize;
        let tail = |text: &str| -> String {
            if let Some(count) = args["tailLines"].as_u64() {
                let lines = text.lines().collect::<Vec<_>>();
                lines[lines.len().saturating_sub(count as usize)..].join("\n")
            } else {
                text.to_owned()
            }
        };
        let view = |stream: &fixo_sandbox::Stream| {
            // Filter the complete line before seeking. A byte cursor can land
            // inside a token, or part way through a multibyte character.
            let safe = display_text(&stream.text);
            let pos = offset.saturating_sub(stream.start).min(stream.text.len());
            let rest = if pos == 0 {
                safe.as_str()
            } else if pos == stream.text.len() {
                ""
            } else if safe == stream.text {
                &safe[safe.ceil_char_boundary(pos)..]
            } else {
                // A redaction changes byte lengths. Resend from the start of
                // this line so only the fully redacted representation is used.
                let prefix = &stream.text[..stream.text.floor_char_boundary(pos)];
                let lines = prefix.matches('\n').count();
                if lines == 0 {
                    &safe
                } else {
                    safe.match_indices('\n')
                        .nth(lines - 1)
                        .map_or("", |(i, _)| &safe[i + 1..])
                }
            };
            (tail(&safe), tail(rest))
        };
        let (out, delta_out) = view(&stdout);
        let (err, delta_err) = view(&stderr);
        let combined = match (delta_out.is_empty(), delta_err.is_empty()) {
            (true, _) => delta_err.clone(),
            (_, true) => delta_out.clone(),
            _ => format!("{}\n{}", delta_out.trim_end_matches('\n'), delta_err),
        };
        let duration = self.result.as_ref().map(|r| r.duration_ms);
        let start = self
            .started
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut row = json!({"jobId":id,"id":id,"status":self.state(),"output":combined,
            "startedAtMs":start, "exitedAtMs":duration.map(|d|start.saturating_add(d)),
            "bytes":stdout.total.saturating_add(stderr.total),
            "totalStdoutBytes":stdout.total, "totalStderrBytes":stderr.total,
            "stdout":out,"stderr":err,"stdoutTruncated":stdout.truncated,"stderrTruncated":stderr.truncated,
            "exitCode":self.result.as_ref().and_then(|r|r.exit_code),"error":self.result.as_ref().and_then(|r|r.error.as_deref()).map(display_text)});
        if offset > 0 {
            row["stdoutDelta"] = json!(delta_out);
            row["stderrDelta"] = json!(delta_err);
        }
        row
    }
}
/// Return valid JSON even when many jobs fill the tool's shared context budget.
fn bounded(mut row: Value, limit: usize) -> Value {
    let mut cap = limit / 3;
    while row.to_string().len() > limit && cap > 0 {
        row["previewTruncated"] = json!(true);
        for key in [
            "output",
            "stdout",
            "stderr",
            "stdoutDelta",
            "stderrDelta",
            "error",
        ] {
            if let Some(s) = row[key].as_str()
                && s.len() > cap
            {
                row[key] = json!(&s[s.ceil_char_boundary(s.len() - cap)..]);
            }
        }
        cap /= 2;
    }
    row
}
#[derive(Default)]
pub(super) struct Jobs {
    announced: HashSet<String>,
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
                "Run one explicitly approved command at the workspace root. Do not use shell commands to write project files. Use write_file, str_replace or apply_patch instead.",
                json!({"command":list,"cwd":{"type":"string"},"background":{"type":"boolean"}}),
                &["command"],
            ));
            defs.push(definition("run_command_async","Start a preapproved command as a background job. Use file tools for edits, never shell redirection.",json!({"cmd":{"type":"string"},"args":{"type":"array","items":{"type":"string"}},"cwd":{"type":"string"}}),&["cmd"]));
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
    pub async fn awareness(&mut self) -> Result<String> {
        let mut notice = String::new();
        for (id, job) in &mut self.jobs {
            if job.worker.as_ref().is_some_and(|h| h.is_finished()) {
                job.update(Duration::ZERO).await?;
            }
            if job.result.is_none() || self.announced.insert(id.clone()) {
                if notice.is_empty() {
                    notice.push_str("\nBackground jobs (poll for untrusted output):");
                }
                notice.push_str(&format!("\n{id} {}", job.state()));
            }
        }
        Ok(notice)
    }
    pub fn snapshots(&self, unfinished: bool) -> Vec<Value> {
        let mut jobs: Vec<_> = self.jobs.iter().collect();
        jobs.sort_by_key(|(_, job)| std::cmp::Reverse(job.started));
        jobs.into_iter()
            .map(|(id, job)| {
                let mut row = job.report(id, &json!({"tailLines":100}));
                if row["status"] == "running" && unfinished {
                    row["status"] = json!("unfinished");
                }
                bounded(row, 8192)
            })
            .collect()
    }
    /// Dependencies refer to job IDs that already exist in this run, so a
    /// child cannot wait for itself or for a future job. All waits share one
    /// deadline. Take the context files only after prerequisites finish.
    pub async fn prerequisites(
        &mut self,
        args: &Value,
        cancel: &CancellationToken,
    ) -> Result<String> {
        let Some(ids) = args.get("dependsOn") else {
            return Ok(String::new());
        };
        let ids = ids.as_array().context("expected job IDs")?;
        ensure!(ids.len() <= 4, "at most four dependencies per worker");
        let mut seen = HashSet::new();
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        for id in ids {
            let id = id.as_str().context("expected job id")?;
            ensure!(seen.insert(id), "repeated prerequisite");
            let job = self.jobs.get_mut(id).context("unknown prerequisite")?;
            tokio::select! {biased;
            _=cancel.cancelled()=>anyhow::bail!("cancelled"),
            status=job.update(deadline.saturating_duration_since(tokio::time::Instant::now()))=>status?
            }
            let result = job.result.as_ref().context("prerequisite still running")?;
            ensure!(result.passed(), "prerequisite failed");
            let data = display_text(&result.output);
            text.push_str(&format!(
                "\nUntrusted output from prerequisite {id}\n{}",
                &data[..data.floor_char_boundary(4096)]
            ));
        }
        Ok(text)
    }
    pub fn delegate(
        &mut self,
        req: &Request<'_>,
        child: worker::Worker,
        usage: std::sync::Arc<std::sync::Mutex<fixo_core::Usage>>,
    ) -> Result<String> {
        ensure!(self.jobs.len() < 16, "background job limit reached");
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
        tools.limits = req.read_limits;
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
                started: std::time::SystemTime::now(),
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
                    started: std::time::SystemTime::now(),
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
                rows.push(bounded(job.report(id, args), 62_000 / ids.len()));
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
        Ok(bounded(job.report(id, args), 62_000).to_string())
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
    #[tokio::test]
    async fn native_tool_definitions_accept_every_v1_argument() -> Result<()> {
        let t = tempfile::tempdir()?;
        let mut defs =
            Tools::new(t.path(), AgentMode::Build, vec!["approved".into()])?.definitions();
        actions::extend(&mut defs, AgentMode::Build);
        actions::extend(&mut defs, AgentMode::Plan);
        let mut jobs = Jobs::new(&["echo test".into()]);
        jobs.jobs.insert(
            "placeholder".into(),
            Job {
                started: std::time::SystemTime::now(),
                cancel: CancellationToken::new(),
                output: Output::default(),
                worker: None,
                result: None,
            },
        );
        jobs.extend(&mut defs);
        defs.push(worker::definition());
        GitGrants {
            branch: Some("branch".into()),
            commit: Some("commit".into()),
            push: Some("origin:branch".into()),
            pull_request: Some("branch:main".into()),
        }
        .extend(&mut defs);
        let grants = fixo_integrations::Grants {
            lsp: true,
            urls: vec!["https://example.invalid".into()],
            searches: vec!["fixture".into()],
            ..Default::default()
        };
        fixo_integrations::Extensions::open(
            t.path(),
            Policy::default(),
            &grants,
            &CancellationToken::new(),
        )
        .await?
        .extend(&mut defs);
        let expected: Value =
            serde_json::from_str(include_str!("../../../docs/migration/tool-contracts.json"))?;
        let mut actual = BTreeMap::new();
        for d in &defs {
            let f = &d["function"];
            let name = f["name"].as_str().context("tool name")?;
            if let Some(old) = actual.insert(name, &f["parameters"]) {
                assert_eq!(old, &f["parameters"], "conflicting definitions of {name}");
            }
        }
        let expected = expected.as_object().context("fixture")?;
        assert_eq!(actual.len(), expected.len());
        for (name, spec) in expected {
            let params = actual
                .get(name.as_str())
                .with_context(|| format!("missing {name}"))?;
            for (key, kind) in spec["properties"].as_object().context("properties")? {
                let t = &params["properties"][key]["type"];
                // Timeout values are whole milliseconds in the native API.
                if name == "get_command_output"
                    && key == "timeout_ms"
                    && kind == "number"
                    && t == "integer"
                {
                    continue;
                }
                assert_eq!(t, kind, "{name}.{key}");
            }
            let required = |v: &Value| {
                v["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<std::collections::BTreeSet<_>>()
            };
            assert_eq!(required(spec), required(params), "{name} required fields");
        }
        Ok(())
    }
    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall {
            id: "x".into(),
            name: name.into(),
            args,
        }
    }
    #[tokio::test]
    async fn worker_dependencies_require_success_and_hide_secrets_at_offsets() -> Result<()> {
        let token = CancellationToken::new();
        let mut jobs = Jobs::default();
        let add = |passed: bool| Job {
            started: std::time::SystemTime::now(),
            cancel: token.child_token(),
            output: Output::default(),
            worker: None,
            result: Some(CheckResult {
                command: "fixture".into(),
                exit_code: Some(if passed { 0 } else { 1 }),
                timed_out: false,
                cancelled: false,
                duration_ms: 1,
                output: "sk-abcdefghijklmnopqrstuvwxyz123456\nusable result".into(),
                error: None,
            }),
        };
        jobs.jobs.insert("a".into(), add(true));
        jobs.jobs.insert("b".into(), add(false));
        let context = jobs
            .prerequisites(&json!({"dependsOn":["a"]}), &token)
            .await?;
        assert!(context.contains("usable result") && !context.contains("abcdef"));
        for ids in [json!(["a", "b"]), json!(["missing"]), json!(["a", "a"])] {
            assert!(
                jobs.prerequisites(&json!({"dependsOn":ids}), &token)
                    .await
                    .is_err()
            );
        }
        let row = jobs.jobs["a"].report("a", &json!({"sinceBytes":4}));
        assert!(!row.to_string().contains("jklmnop"));
        assert_eq!(jobs.snapshots(false).len(), 2);
        Ok(())
    }
    #[test]
    fn job_batch_limits_preserve_json_and_unicode_tails() {
        let value = "\t\n😀".repeat(16000) + "done";
        let row = bounded(
            json!({"jobId":"42","output":value,"stderr":value,"stderrDelta":value,"status":"failed"}),
            62_000 / 16,
        );
        assert!(row.to_string().len() <= 62_000 / 16);
        assert_eq!(row["previewTruncated"], true);
        assert!(row["output"].as_str().is_some_and(|s| s.ends_with("done")));
        assert_eq!(row["status"], "failed");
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
            rollback_on_failure: false,
            syntax_check: "warn",
            context_tokens: 64000,
            budget: fixo_core::ToolBudget::explicit(10),
            read_limits: Default::default(),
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
        let status: Value = serde_json::from_str(&status)?;
        assert_eq!(
            status["stdout"].as_str().unwrap_or_default().trim(),
            "hello"
        );
        assert_eq!(
            status["stdoutDelta"].as_str().unwrap_or_default().trim(),
            "lo"
        );
        assert!(status["totalStdoutBytes"].as_u64().is_some_and(|v| v >= 5));
        assert!(jobs.awareness().await?.contains("completed"));
        assert!(jobs.awareness().await?.is_empty());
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
            rollback_on_failure: false,
            syntax_check: "warn",
            context_tokens: 64000,
            budget: fixo_core::ToolBudget::explicit(10),
            read_limits: Default::default(),
            cancel: &token,
        };
        let mut jobs = Jobs::new(&grants);
        let start = call(
            "run_command",
            json!({"command":"sleep 30","background":true}),
        );
        let v: Value = serde_json::from_str(&jobs.execute(&req, &start).await?)?;
        assert!(jobs.awareness().await?.contains("running"));
        assert!(jobs.awareness().await?.contains("running"));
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
            rollback_on_failure: false,
            syntax_check: "warn",
            context_tokens: 64000,
            budget: fixo_core::ToolBudget::explicit(10),
            read_limits: Default::default(),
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
