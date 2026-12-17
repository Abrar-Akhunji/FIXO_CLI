//! Values shared by all front ends. Only the evaluator can mark a mutation verified.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum AgentMode {
    #[default]
    Build,
    Plan,
    Explore,
    Scout,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcome {
    Answered,
    PlanSaved,
    Changed,
    Checked,
    NeedsInput,
    Blocked,
    Cancelled,
    Failed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    Passed,
    Failed,
    Unverified,
    Stale,
    NotApplicable,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionDecision {
    Allow,
    Ask,
    Deny,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    #[default]
    Devbox,
    Strict,
    ReadOnly,
}
/// An interactive decision is scoped to a single request. It never enters the
/// serialized event stream, transcripts, background tasks or stored settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditChoice {
    Deny,
    Once,
    ThisTask,
}
pub struct EditPrompt {
    pub operation: String,
    pub paths: Vec<PathBuf>,
    pub preview: String,
    pub decide: Box<dyn FnOnce(EditChoice) + Send>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub command: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub duration_ms: u64,
    pub error: Option<String>,
    pub output: String,
}
impl CheckResult {
    pub fn passed(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out && !self.cancelled && self.error.is_none()
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<Value>,
    pub outcome: TaskOutcome,
    pub verification: VerificationStatus,
    pub response: String,
    pub reason: Option<String>,
    pub session_id: Option<String>,
    pub modified: Vec<PathBuf>,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub previous_checks: Vec<Vec<CheckResult>>,
    pub checks: Vec<CheckResult>,
    pub evidence_id: Option<String>,
}
impl RunResult {
    pub fn new(outcome: TaskOutcome, response: impl Into<String>) -> Self {
        Self {
            fallback: None,
            jobs: vec![],
            outcome,
            verification: if outcome == TaskOutcome::Changed {
                VerificationStatus::Unverified
            } else {
                VerificationStatus::NotApplicable
            },
            response: response.into(),
            reason: None,
            session_id: None,
            modified: vec![],
            usage: Usage::default(),
            previous_checks: vec![],
            checks: vec![],
            evidence_id: None,
        }
    }
    pub fn exit_code(&self) -> u8 {
        if self.outcome == TaskOutcome::Cancelled {
            return 130;
        }
        if self.reason.is_some() || self.checks.iter().any(|c| !c.passed()) {
            return 1;
        }
        match self.outcome {
            TaskOutcome::Answered | TaskOutcome::PlanSaved
                if self.modified.is_empty()
                    && self.verification == VerificationStatus::NotApplicable =>
            {
                0
            }
            TaskOutcome::Changed | TaskOutcome::Checked
                if self.verification == VerificationStatus::Passed
                    && !self.checks.is_empty()
                    && self.evidence_id.is_some() =>
            {
                0
            }
            _ => 1,
        }
    }
    pub fn status_line(&self) -> String {
        if self.exit_code() == 0 {
            return if self.outcome == TaskOutcome::PlanSaved {
                "plan-only"
            } else {
                "done"
            }
            .into();
        }
        let reason = self
            .reason
            .as_deref()
            .unwrap_or(match (self.outcome, self.verification) {
                (TaskOutcome::Cancelled, _) => "cancelled",
                (TaskOutcome::NeedsInput, _) => "needs input",
                (_, VerificationStatus::Failed) => "verification failed",
                (_, VerificationStatus::Stale) => "stale verification",
                (TaskOutcome::Changed | TaskOutcome::Checked, _) => "unverified",
                _ => "task failed",
            });
        format!("incomplete: {reason}")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Usage {
    #[serde(default)]
    pub fallback_requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reported_requests: u64,
    pub requests: u64,
    pub retries: u64,
}
impl Usage {
    pub fn add(&mut self, other: Self) {
        self.fallback_requests = self
            .fallback_requests
            .saturating_add(other.fallback_requests);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.reported_requests = self
            .reported_requests
            .saturating_add(other.reported_requests);
        self.requests = self.requests.saturating_add(other.requests);
        self.retries = self.retries.saturating_add(other.retries);
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Reply {
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub calls: Vec<ToolCall>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    User { text: String },
    Assistant { reply: Reply },
    Tool { id: String, text: String },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Started { mode: AgentMode },
    Fallback { provider: String, model: String },
    Retry { attempt: u8, delay_ms: u64 },
    Text { delta: String },
    ToolStarted { id: String, name: String },
    ToolFinished { id: String, ok: bool },
    Checking { command: String },
    Finished { result: Box<RunResult> },
}
pub type Publish<'a> = dyn Fn(Event) + Send + Sync + 'a;

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("operation denied by {0:?} mode")]
    Mode(AgentMode),
    #[error("path outside the authorized workspace or protected")]
    Path,
    #[error("explicit approval required")]
    Approval,
    #[error("requested sandbox unavailable on this host")]
    SandboxUnavailable,
}
pub fn duration(ms: u64) -> String {
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let total = ms.saturating_add(500) / 1000;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    match (h, m, s) {
        (0, 0, _) => format!("{s}s"),
        (0, _, 0) => format!("{m}m"),
        (0, _, _) => format!("{m}m {s}s"),
        (_, 0, _) => format!("{h}h"),
        _ => format!("{h}h {m}m"),
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn elapsed_format() {
        for (n, label) in [
            (0, "0ms"),
            (250, "250ms"),
            (999, "999ms"),
            (1000, "1s"),
            (59499, "59s"),
            (60000, "1m"),
            (134000, "2m 14s"),
            (120000, "2m"),
            (3600000, "1h"),
            (3750000, "1h 2m"),
            (7320000, "2h 2m"),
        ] {
            assert_eq!(super::duration(n), label);
        }
    }
    use super::*;
    #[test]
    fn impossible_completion_states_fail_closed() {
        let mut r = RunResult::new(TaskOutcome::Changed, "done");
        assert_eq!(r.status_line(), "incomplete: unverified");
        r.verification = VerificationStatus::Passed;
        assert_eq!(r.exit_code(), 1);
        r.outcome = TaskOutcome::Answered;
        r.modified.push("new".into());
        assert_eq!(r.exit_code(), 1);
    }
}
