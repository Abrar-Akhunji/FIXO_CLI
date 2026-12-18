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
            self.result = Some(match result {
                Ok(mut check) => {
                    check.cancelled |= self.cancel.is_cancelled();
                    check
                }
                Err(err) => CheckResult {
                    command: "background job".into(),
                    exit_code: None,
                    timed_out: false,
                    cancelled: err.is_cancelled() || self.cancel.is_cancelled(),
                    duration_ms: self.started.elapsed().unwrap_or_default().as_millis() as u64,
                    error: Some("background worker stopped without a result".into()),
                    output: String::new(),
                },
            });
        }
        Ok(())
    }
    async fn stop(&mut self, discard: bool, deadline: tokio::time::Instant) -> Result<()> {
        self.cancel.cancel();
        self.update(deadline.saturating_duration_since(tokio::time::Instant::now()))
            .await?;
        if let Some(worker) = self.worker.as_mut() {
            worker.abort();
            self.update(Duration::from_secs(1)).await?;
        }
        if discard && let Some(result) = self.result.as_mut() {
            result.cancelled = true;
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
            stdout.end = stdout.total;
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
            } else if stream.text.contains('\r') && safe == stream.text.replace('\r', "") {
                // Offsets count raw bytes. Terminal cleanup strips CRs even
                // from ordinary Windows output. Keep the redaction path below
                // whenever anything else changed.
                let removed = stream.text.as_bytes()[..pos]
                    .iter()
                    .filter(|&&b| b == b'\r')
                    .count();
                &safe[safe.ceil_char_boundary(pos - removed)..]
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
            "stdoutCursor":stdout.end, "stderrCursor":stderr.end,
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
    proposals: BTreeMap<String, tokio::sync::oneshot::Receiver<worker::Proposal>>,
    announced: BTreeMap<String, &'static str>,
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
                "Run one explicitly approved command at the workspace root. After 60 seconds, use the returned jobId to poll the same process. Do not write through the shell (cat > file, sed -i, python3 -c). Use write_file, str_replace or apply_patch for tracked changes.",
                json!({"command":list,"cwd":{"type":"string"},"background":{"type":"boolean"}}),
                &["command"],
            ));
            defs.push(definition("run_command_async","Start a preapproved command as a background job. Use file tools for edits, never shell redirection.",json!({"cmd":{"type":"string"},"args":{"type":"array","items":{"type":"string"}},"cwd":{"type":"string"}}),&["cmd"]));
        }
        if !self.jobs.is_empty() {
            defs.push(definition("poll_command_status","Read a background job's status and bounded output. Use stdoutCursor or stderrCursor for sinceBytes on the stream being followed. Byte totals can include an unfinished line.",json!({"jobId":{"type":"string"},"tailLines":{"type":"integer"},"sinceBytes":{"type":"integer"}}),&["jobId"]));
            defs.push(definition(
                "kill_command",
                "Cancel a background job.",
                json!({"jobId":{"type":"string"}}),
                &["jobId"],
            ));
            defs.push(definition("get_command_output","Wait for jobs with a shared timeout. Collect completed BUILD workers and apply their authorized edits. Polling status alone never applies edits.",json!({"task_ids":{"type":"array","items":{"type":"string"}},"timeout_ms":{"type":"integer"}}),&["task_ids"]));
        }
    }
    pub async fn awareness(&mut self) -> Result<String> {
        const HEADER: &str = "\nBackground jobs (poll for untrusted output):";
        const TRUNCATED: &str = "\n[truncated]";
        let mut pending = Vec::new();
        for (id, job) in &mut self.jobs {
            if job.worker.as_ref().is_some_and(|h| h.is_finished()) {
                job.update(Duration::ZERO).await?;
            }
            if job.result.is_none() || self.announced.get(id).copied() != Some(job.state()) {
                pending.push((id, job));
            }
        }
        if pending.is_empty() {
            return Ok(String::new());
        }
        // Send newly finished jobs before repeating running statuses. Never copy
        // output or command text into a system message, even on failure.
        pending.sort_by_key(|(_, job)| job.result.is_none());
        let mut notice = HEADER.to_owned();
        for (id, job) in pending {
            let mut line = format!("\n{id} {}", job.state());
            if let Some(code) = job.result.as_ref().and_then(|r| r.exit_code) {
                line.push_str(&format!(" (exit {code})"));
            }
            if self.proposals.contains_key(id)
                && job.result.as_ref().is_none_or(CheckResult::passed)
            {
                line.push_str(" · collect with get_command_output before finishing");
            }
            if notice.len() + line.len() + TRUNCATED.len() > 1500 {
                notice.push_str(TRUNCATED);
                break;
            }
            notice.push_str(&line);
            if job.result.is_some() {
                self.announced.insert(id.clone(), job.state());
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
        ensure!(!cancel.is_cancelled(), "cancelled");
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
            ensure!(
                !self.proposals.contains_key(id),
                "collect this worker with get_command_output before using its result"
            );
            let job = self.jobs.get_mut(id).context("unknown prerequisite")?;
            tokio::select! {biased;
            _=cancel.cancelled()=>anyhow::bail!("cancelled"),
            status=job.update(deadline.saturating_duration_since(tokio::time::Instant::now()))=>status?
            }
            ensure!(
                !cancel.is_cancelled() && !job.cancel.is_cancelled(),
                "cancelled prerequisite"
            );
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
    pub fn delegate(&mut self, req: &Request<'_>, child: worker::Worker) -> Result<String> {
        ensure!(
            !req.cancel.is_cancelled(),
            "cancelled before worker startup"
        );
        ensure!(self.jobs.len() < 16, "background job limit reached");
        ensure!(self.running() < 3, "wait for a background slot");
        let id = new_id();
        let (mut tools, scratch) = child.prepare(req)?;
        ensure!(
            !req.cancel.is_cancelled(),
            "cancelled before worker startup"
        );
        let writable = scratch.is_some();
        let (send, receive) = tokio::sync::oneshot::channel();
        if writable {
            self.proposals.insert(id.clone(), receive);
        }
        let cancel = req.cancel.child_token();
        let token = cancel.clone();
        let worker = tokio::spawn(async move {
            let start = std::time::Instant::now();
            let result = child.work(&mut tools, &token).await.and_then(|output| {
                if writable && !token.is_cancelled() {
                    send.send(worker::Proposal::capture(&tools)?)
                        .map_err(|_| anyhow::anyhow!("worker collection cancelled"))?;
                }
                Ok(output)
            });
            drop(scratch);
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
    pub fn running(&self) -> usize {
        self.jobs
            .values()
            .filter(|j| {
                j.worker
                    .as_ref()
                    .is_some_and(|handle| !handle.is_finished())
            })
            .count()
    }
    pub fn pending_edits(&self) -> bool {
        !self.proposals.is_empty()
    }
    pub async fn collect(
        &mut self,
        req: &Request<'_>,
        parent: &mut Tools,
        call: &ToolCall,
    ) -> Result<String> {
        ensure!(
            !req.cancel.is_cancelled(),
            "cancelled before worker collection"
        );
        let response = self.execute(req, call).await?;
        ensure!(
            !req.cancel.is_cancelled(),
            "cancelled during worker collection"
        );
        let rows: Vec<Value> = serde_json::from_str(&response)?;
        let ready = rows
            .iter()
            .filter(|r| r["status"] == "completed")
            .filter_map(|r| r["jobId"].as_str())
            .filter_map(|id| self.proposals.remove(id).map(|rx| (id, rx)))
            .collect::<Vec<_>>();
        if ready.is_empty() {
            return Ok(response);
        }
        let ids = ready.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let result: Result<()> = async {
            let mut batch = worker::Proposal::default();
            for (_, mut pending) in ready {
                batch.join(pending.try_recv().context("missing worker result")?)?;
            }
            batch.apply(req, parent).await
        }
        .await;
        if let Err(err) = result {
            for id in ids {
                if let Some(result) = self.jobs.get_mut(id).and_then(|j| j.result.as_mut()) {
                    result.error = Some(display_text(&err.to_string()));
                    result.exit_code = Some(1);
                }
            }
            return Err(err);
        }
        Ok(response)
    }
    async fn start_command(
        &mut self,
        req: &Request<'_>,
        call: &ToolCall,
        wait: Duration,
    ) -> Result<String> {
        let command = req.rules.command(call)?;
        let index = self
            .grants
            .iter()
            .position(|c| *c == command)
            .context("no matching command grant")?;
        let foreground = call.name == "run_command" && call.args["background"] != true;
        let can_detach = self.jobs.len() < 16;
        ensure!(foreground || can_detach, "background job limit reached");
        ensure!(!req.cancel.is_cancelled(), "command cancelled before start");
        let command = self.grants.remove(index);
        self.invoked = true;
        let cancel = req.cancel.child_token();
        let output = Output::default();
        let token = cancel.clone();
        let root = req.root.to_owned();
        let policy = req.policy;
        let log = output.clone();
        let started = std::time::SystemTime::now();
        let worker = tokio::spawn(async move {
            policy
                .run_stream(&root, &command, policy.command_timeout, &token, log)
                .await
        });
        let mut job = Job {
            started,
            cancel,
            output,
            worker: Some(worker),
            result: None,
        };
        if foreground {
            // Wait on a borrowed handle so expiry never cancels or repeats the command.
            if can_detach {
                job.update(wait).await?;
            } else if let Some(handle) = job.worker.take() {
                job.result = Some(handle.await?);
            }
            if let Some(result) = &mut job.result {
                ensure!(
                    result.passed(),
                    "command failed {:?}: {} {}",
                    result.exit_code,
                    result.error.as_deref().unwrap_or_default(),
                    result.output
                );
                // Redact before JSON escapes line breaks and delimiters.
                result.output = display_text(&result.output);
                result.command = display_text(&result.command);
                return Ok(serde_json::to_string(result)?);
            }
        }
        let id = new_id();
        self.jobs.insert(id.clone(), job);
        Ok(json!({"jobId":id,"status":"running","movedToBackground":foreground}).to_string())
    }
    pub async fn execute(&mut self, req: &Request<'_>, call: &ToolCall) -> Result<String> {
        let args = &call.args;
        let name = call.name.as_str();
        let arg = |k: &str| args[k].as_str().unwrap_or_default();
        if matches!(name, "run_command" | "run_command_async") {
            return self.start_command(req, call, Duration::from_secs(60)).await;
        }
        if name == "get_command_output" {
            let ids = args["task_ids"].as_array().context("no job ids")?;
            ensure!((1..=16).contains(&ids.len()), "specify 1 to 16 jobs");
            let mut unique = HashSet::new();
            for id in ids {
                ensure!(
                    id.as_str()
                        .is_some_and(|s| self.jobs.contains_key(s) && unique.insert(s)),
                    "unknown job"
                );
            }
            let deadline = tokio::time::Instant::now()
                + Duration::from_millis(args["timeout_ms"].as_u64().unwrap_or(1000).min(30_000));
            let mut rows = vec![];
            for id in ids {
                let id = id.as_str().context("invalid id")?;
                let job = self.jobs.get_mut(id).context("unknown job")?;
                tokio::select! {biased;
                  _=req.cancel.cancelled()=>anyhow::bail!("cancelled during job wait"),
                  status=job.update(deadline.saturating_duration_since(tokio::time::Instant::now()))=>status?,
                }
                rows.push(bounded(job.report(id, args), 62_000 / ids.len()));
            }
            return Ok(serde_json::to_string(&rows)?);
        }
        let id = arg("jobId");
        let job = self.jobs.get_mut(id).context("unknown job")?;
        if name == "kill_command" {
            let discard = self.proposals.remove(id).is_some();
            job.stop(
                discard,
                tokio::time::Instant::now() + Duration::from_secs(2),
            )
            .await?;
        } else {
            job.update(Duration::ZERO).await?;
        }
        Ok(bounded(job.report(id, args), 62_000).to_string())
    }
    pub async fn finish(&mut self) -> bool {
        let mut passed = true;
        let grace = tokio::time::Instant::now() + Duration::from_millis(10);
        for job in self.jobs.values_mut() {
            let _ = job
                .update(grace.saturating_duration_since(tokio::time::Instant::now()))
                .await;
            if job.result.is_none() {
                job.cancel.cancel()
            }
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        for (id, job) in &mut self.jobs {
            if job.result.is_none() {
                let _ = job.stop(false, deadline).await;
            }
            if let Some(mut proposal) = self.proposals.remove(id)
                && let Some(result) = job.result.as_mut()
                && result.passed()
                && !proposal.try_recv().is_ok_and(|p| p.is_empty())
            {
                result.error = Some("uncollected worker edits discarded".into());
                result.exit_code = Some(1);
            }
            passed &= job.result.as_ref().is_some_and(CheckResult::passed);
        }
        passed
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_guidance_and_tool_descriptions_direct_edits_through_the_ledger() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut tools = Tools::new(temp.path(), AgentMode::Build, vec!["a".into()])?.definitions();
        Jobs::new(&["echo hello".into()]).extend(&mut tools);
        let system = instructions(AgentMode::Build, false, &[]);
        for name in [
            "write_file",
            "str_replace",
            "apply_patch",
            "insert_after",
            "replace_range",
            "rename_file",
            "delete_file",
            "cat > file",
            "tee",
            "sed -i",
            "perl -i",
            "mv",
            "cp",
            "python3 -c",
            "node -e",
            "heredocs",
        ] {
            assert!(system.contains(name), "{name}");
        }
        for tool in ["run_command", "run_command_async", "write_file"] {
            let description = tools
                .iter()
                .find(|t| t["function"]["name"] == tool)
                .and_then(|t| t["function"]["description"].as_str())
                .context("description")?;
            assert!(description.contains("shell"), "{description}");
        }
        Ok(())
    }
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
    async fn job_notices_are_bounded_repeat_running_and_never_lose_completions() -> Result<()> {
        let mut jobs = Jobs::default();
        assert!(jobs.awareness().await?.is_empty());
        for i in 0..40 {
            let id = format!("job-{i:02}-{}", "a".repeat(32));
            jobs.jobs.insert(
                id,
                Job {
                    started: std::time::SystemTime::now(),
                    cancel: CancellationToken::new(),
                    output: Output::default(),
                    worker: None,
                    result: Some(CheckResult {
                        command: "untrusted command".into(),
                        exit_code: Some(7),
                        timed_out: false,
                        cancelled: false,
                        duration_ms: 1,
                        output: "untrusted body".into(),
                        error: Some("untrusted error".into()),
                    }),
                },
            );
        }
        let first = jobs.awareness().await?;
        assert!(first.len() <= 1500 && first.ends_with("[truncated]"));
        let second = jobs.awareness().await?;
        assert!(second.len() <= 1500 && jobs.awareness().await?.is_empty());
        let both = first + &second;
        assert!(
            !both.contains("untrusted command")
                && !both.contains("untrusted body")
                && !both.contains("untrusted error")
        );
        assert_eq!(both.matches("failed (exit 7)").count(), 40);
        for id in jobs.jobs.keys() {
            assert_eq!(both.matches(id.as_str()).count(), 1);
        }
        let job = jobs.jobs.values_mut().next().context("missing fixture")?;
        job.result.as_mut().context("result")?.cancelled = true;
        assert!(jobs.awareness().await?.contains("cancelled"));
        assert!(jobs.awareness().await?.is_empty());
        jobs.jobs.values_mut().next().context("job")?.result = None;
        for _ in 0..2 {
            assert!(jobs.awareness().await?.contains("running"));
        }
        Ok(())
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
        let mut job = add(true);
        job.result
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("missing result"))?
            .output = "abc\r\nhello\r\n".into();
        for (offset, expected) in [(3, "\nhello\n"), (4, "\nhello\n"), (8, "lo\n"), (12, "")] {
            let row = job.report("test", &json!({"sinceBytes":offset}));
            assert_eq!(row["stdoutDelta"], expected);
        }
        job.result
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("missing result"))?
            .output = "token=1234567890\r\n".into();
        assert!(
            !job.report("test", &json!({"sinceBytes":7}))
                .to_string()
                .contains("34567890")
        );
        Ok(())
    }
    #[tokio::test]
    async fn cancellation_wins_over_a_ready_worker_and_never_unlocks_a_dependent() -> Result<()> {
        let token = CancellationToken::new();
        let mut jobs = Jobs::default();
        let handle = tokio::spawn(async {
            CheckResult {
                command: "fixture".into(),
                cancelled: false,
                timed_out: false,
                error: None,
                exit_code: Some(0),
                duration_ms: 1,
                output: "unpublished".into(),
            }
        });
        while !handle.is_finished() {
            tokio::task::yield_now().await
        }
        let mut job = Job {
            started: std::time::SystemTime::now(),
            cancel: token.child_token(),
            output: Output::default(),
            worker: Some(handle),
            result: None,
        };
        job.stop(true, tokio::time::Instant::now() + Duration::from_secs(1))
            .await?;
        assert_eq!(job.state(), "cancelled");
        jobs.jobs.insert("previous".into(), job);
        assert!(
            jobs.prerequisites(&json!({"dependsOn":["previous"]}), &token)
                .await
                .is_err()
        );
        token.cancel();
        for args in [json!({}), json!({"dependsOn":[]})] {
            assert!(jobs.prerequisites(&args, &token).await.is_err());
        }
        assert!(!jobs.finish().await);
        Ok(())
    }
    #[tokio::test]
    async fn a_stalled_task_is_aborted_and_joined_instead_of_reporting_success() -> Result<()> {
        let mut job = Job {
            started: std::time::SystemTime::now(),
            cancel: CancellationToken::new(),
            output: Output::default(),
            worker: Some(tokio::spawn(std::future::pending())),
            result: None,
        };
        job.stop(true, tokio::time::Instant::now()).await?;
        assert_eq!(job.state(), "cancelled");
        assert!(job.worker.is_none());
        Ok(())
    }
    #[tokio::test]
    async fn uncollected_edits_or_cancelled_workers_cannot_succeed() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut tools = Tools::new(tmp.path(), AgentMode::Build, vec!["note".into()])?;
        tools.execute(&call(
            "write_file",
            json!({"path":"note","content":"candidate"}),
        ))?;
        for cancelled in [false, true] {
            let mut jobs = Jobs::default();
            let (tx, rx) = tokio::sync::oneshot::channel();
            assert!(tx.send(worker::Proposal::capture(&tools)?).is_ok());
            jobs.proposals.insert("id".into(), rx);
            jobs.jobs.insert(
                "id".into(),
                Job {
                    cancel: CancellationToken::new(),
                    output: Output::default(),
                    worker: None,
                    started: std::time::SystemTime::now(),
                    result: Some(CheckResult {
                        command: "spawn_subagent".into(),
                        cancelled,
                        exit_code: Some(0),
                        timed_out: false,
                        duration_ms: 1,
                        error: None,
                        output: "worker finished".into(),
                    }),
                },
            );
            assert!(jobs.pending_edits());
            assert!(!jobs.finish().await);
            assert!(!jobs.pending_edits());
            assert_eq!(
                jobs.snapshots(true)[0]["status"],
                if cancelled { "cancelled" } else { "failed" }
            );
        }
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
            guidance: None,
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
            repair_from: &[],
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
        assert_eq!(status["stdoutCursor"], status["totalStdoutBytes"]);
        assert!(jobs.awareness().await?.contains("completed"));
        assert!(jobs.awareness().await?.is_empty());
        assert!(jobs.finish().await);
        let missing = "fixo_nonexistent_command_7bc2d916";
        let mut failing = Jobs::new(&[missing.to_owned()]);
        let job: Value = serde_json::from_str(
            &failing
                .execute(&req, &call("run_command_async", json!({"cmd":missing})))
                .await?,
        )?;
        let failed: Value = serde_json::from_str(
            &failing
                .execute(
                    &req,
                    &call(
                        "get_command_output",
                        json!({"task_ids":[job["jobId"]],"timeout_ms":5000}),
                    ),
                )
                .await?,
        )?;
        assert_eq!(failed[0]["status"], "failed");
        assert!(!failing.finish().await);
        Ok(())
    }
    #[tokio::test]
    async fn shutdown_joins_live_jobs_and_lists_newest_first() -> Result<()> {
        let mut jobs = Jobs::default();
        for (index, id) in ["older", "newer"].into_iter().enumerate() {
            let cancel = CancellationToken::new();
            let token = cancel.clone();
            let worker = tokio::spawn(async move {
                token.cancelled().await;
                CheckResult {
                    command: "fixture".into(),
                    exit_code: None,
                    timed_out: false,
                    cancelled: true,
                    duration_ms: 1,
                    error: None,
                    output: String::new(),
                }
            });
            jobs.jobs.insert(
                id.into(),
                Job {
                    started: std::time::UNIX_EPOCH + Duration::from_secs(index as u64),
                    cancel,
                    output: Output::default(),
                    worker: Some(worker),
                    result: None,
                },
            );
        }
        let pending = jobs.snapshots(true);
        assert_eq!(pending[0]["id"], "newer");
        assert_eq!(pending[1]["id"], "older");
        assert!(pending.iter().all(|row| row["status"] == "unfinished"));
        assert!(!jobs.finish().await);
        assert!(
            jobs.jobs
                .values()
                .all(|job| job.worker.is_none() && job.state() == "cancelled")
        );
        Ok(())
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn foreground_handoff_keeps_one_process_and_one_grant() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().to_path_buf();
        let token = CancellationToken::new();
        let cmd =
            "echo once >> starts.txt && sleep 0.2 && echo line1 && echo line2 && echo problem >&2";
        let grants = [cmd.to_string()];
        let req = Request {
            approvals: None,
            root: &root,
            context: "",
            guidance: None,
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
            repair_from: &[],
            rollback_on_failure: false,
            syntax_check: "warn",
            context_tokens: 64000,
            budget: fixo_core::ToolBudget::explicit(10),
            read_limits: Default::default(),
            cancel: &token,
        };

        let mut jobs = Jobs::new(&grants);
        let run = call("run_command", json!({"command":cmd}));
        let row: Value = serde_json::from_str(
            &jobs
                .start_command(&req, &run, Duration::from_millis(10))
                .await?,
        )?;
        assert_eq!(row["movedToBackground"], true);
        assert!(jobs.execute(&req, &run).await.is_err());
        let id = row["jobId"].as_str().context("job id")?;
        for ids in [json!([]), json!(["missing"]), json!([id, id])] {
            assert!(
                jobs.execute(&req, &call("get_command_output", json!({"task_ids":ids})))
                    .await
                    .is_err()
            );
        }
        assert!(
            jobs.execute(&req, &call("kill_command", json!({"jobId":"missing"})))
                .await
                .is_err()
        );
        let results: Value = serde_json::from_str(
            &jobs
                .execute(
                    &req,
                    &call(
                        "get_command_output",
                        json!({"task_ids":[id],"timeout_ms":5000}),
                    ),
                )
                .await?,
        )?;
        assert_eq!(results[0]["status"], "completed");
        let tail: Value = serde_json::from_str(
            &jobs
                .execute(
                    &req,
                    &call("poll_command_status", json!({"jobId":id,"tailLines":1})),
                )
                .await?,
        )?;
        assert_eq!(tail["stdout"], "line2");
        assert_eq!(tail["stderr"], "problem");
        assert_eq!(std::fs::read_to_string(root.join("starts.txt"))?, "once\n");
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
            guidance: None,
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
            repair_from: &[],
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
            guidance: None,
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
            repair_from: &[],
            rollback_on_failure: false,
            syntax_check: "warn",
            context_tokens: 64000,
            budget: fixo_core::ToolBudget::explicit(10),
            read_limits: Default::default(),
            cancel: &token,
        };
        let mut jobs = Jobs::new(&grants);

        for attempt in [
            call("run_command", json!({"command":"echo hello","cwd":".."})),
            call(
                "run_command_async",
                json!({"cmd":"echo hello","cwd":"elsewhere"}),
            ),
            call("run_command_async", json!({"cmd":"","args":["hello"]})),
            call("run_command", json!({"command":"","cwd":"."})),
            call("run_command_async", json!({"cmd":"echo hello","args":[1]})),
            call(
                "run_command",
                json!({"command":"echo hello","args":["extra"]}),
            ),
        ] {
            assert!(jobs.execute(&req, &attempt).await.is_err());
        }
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
