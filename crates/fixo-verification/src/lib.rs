use fixo_core::{CheckResult, Event, Publish, RunResult, TaskOutcome, VerificationStatus};
use fixo_sandbox::Policy;
use std::path::Path;
use tokio_util::sync::CancellationToken;

/// Never infer success from the contents of stdout or from a model response.
pub fn decide(checks: &[CheckResult], fresh: bool) -> VerificationStatus {
    if checks.is_empty() {
        VerificationStatus::Unverified
    } else if checks.iter().any(|r| !r.passed()) {
        VerificationStatus::Failed
    } else if !fresh {
        VerificationStatus::Stale
    } else {
        VerificationStatus::Passed
    }
}
pub async fn verify(
    root: &Path,
    required: &[String],
    policy: Policy,
    cancel: &CancellationToken,
    emit: &Publish<'_>,
    fingerprint: impl Fn() -> Option<String>,
) -> RunResult {
    let mut result = RunResult::new(TaskOutcome::Changed, "");
    let before = fingerprint();
    let mut readable = before.is_some();
    let mut fresh = readable;
    for cmd in required {
        if cancel.is_cancelled() {
            break;
        }
        emit(Event::Checking {
            command: cmd.clone(),
        });
        let check = policy.run(root, cmd, policy.command_timeout, cancel).await;
        result.checks.push(check);
        // A later check restoring the file cannot validate an earlier result.
        let after = fingerprint();
        readable &= after.is_some();
        fresh &= after == before;
    }
    result.verification = decide(
        &result.checks,
        fresh && required.len() == result.checks.len(),
    );
    if !readable && result.verification == VerificationStatus::Stale {
        result.reason = Some(format!(
            "could not fingerprint the full workspace, check access, concurrent edits and --workspace-limit-mb ({} MB)",
            policy.workspace_bytes / 1_000_000
        ));
    }
    result.evidence_id = before;
    if cancel.is_cancelled() {
        result.outcome = TaskOutcome::Cancelled
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn required_checks_run_in_both_orders() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let ok = if cfg!(windows) { "exit /b 0" } else { "exit 0" };
        let bad = if cfg!(windows) {
            "echo Status: 0 & exit /b 1"
        } else {
            "echo 'Status: 0'; exit 1"
        };
        for cmds in [[ok, bad], [bad, ok]] {
            let result = verify(
                temp.path(),
                &cmds.map(String::from),
                Policy::default(),
                &CancellationToken::new(),
                &|_| {},
                || Some("patch".into()),
            )
            .await;
            assert_eq!(result.checks.len(), 2);
            assert_eq!(result.status_line(), "incomplete: verification failed");
        }
        Ok(())
    }
    #[test]
    fn missing_and_stale_checks_never_pass() {
        assert_eq!(decide(&[], true), VerificationStatus::Unverified);
        let c = CheckResult {
            command: "test".into(),
            exit_code: Some(0),
            timed_out: false,
            cancelled: false,
            duration_ms: 1,
            error: None,
            output: "".into(),
        };
        assert_eq!(decide(&[c], false), VerificationStatus::Stale);
    }
}
