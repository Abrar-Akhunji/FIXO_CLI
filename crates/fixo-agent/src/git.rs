//! User-specified Git operations. Keep unrelated tracked and untracked files
//! out of commits, and require current passing checks before publishing.
use super::*;
use actions::definition;
use fixo_core::ToolCall;
use serde_json::{Value, json};
#[derive(Clone, Default)]
pub struct GitGrants {
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub push: Option<String>,
    pub pull_request: Option<String>,
}
impl GitGrants {
    fn active(&self) -> bool {
        self.branch.is_some()
            || self.commit.is_some()
            || self.push.is_some()
            || self.pull_request.is_some()
    }
    pub(super) fn extend(&self, defs: &mut Vec<Value>) {
        for (name, key, description, value) in [
            (
                "create_branch",
                "branchName",
                "Create the authorized local branch.",
                self.branch.as_deref(),
            ),
            (
                "commit_changes",
                "message",
                "Commit only changes made by this run after required checks.",
                self.commit.as_deref(),
            ),
            (
                "push_branch",
                "remote",
                "Push the approved branch and remote after checks.",
                self.push
                    .as_deref()
                    .and_then(|v| v.split_once(':'))
                    .map(|p| p.0),
            ),
            (
                "create_pull_request",
                "baseBranch",
                "Open the approved draft PR after checks.",
                self.pull_request
                    .as_deref()
                    .and_then(|v| v.split_once(':'))
                    .map(|p| p.1),
            ),
        ] {
            if let Some(v) = value {
                let required = if matches!(key, "baseBranch" | "remote") {
                    vec![]
                } else {
                    vec![key]
                };
                defs.push(definition(
                    name,
                    description,
                    json!({(key):{"type":"string","enum":[v]}}),
                    &required,
                ));
            }
        }
    }
    pub(super) async fn check_start(&self, req: &Request<'_>) -> Result<()> {
        if !self.active() {
            return Ok(());
        }
        ensure!(
            !req.grants.launches_process() && req.commands.is_empty(),
            "run Git and external command grants separately"
        );
        for s in [&self.push, &self.pull_request].into_iter().flatten() {
            let (a, b) = s
                .split_once(':')
                .context("expected REMOTE:BRANCH or HEAD:BASE")?;
            ensure!(valid(a) && valid(b), "invalid Git grant");
        }
        if let Some(branch) = &self.branch {
            ensure!(valid(branch), "invalid branch");
        }
        if let Some(msg) = &self.commit {
            ensure!(
                !msg.trim().is_empty() && msg.len() <= 1024,
                "invalid commit message"
            );
        }
        if self.commit.is_some() || self.push.is_some() || self.pull_request.is_some() {
            ensure!(!req.checks.is_empty(), "Git writes require --check");
        }
        clean(req).await
    }
    pub(super) async fn execute(
        &mut self,
        req: &Request<'_>,
        ws: &fixo_workspace::Workspace,
        call: &ToolCall,
        emit: &Publish<'_>,
    ) -> Result<String> {
        let arg = |k: &str| call.args[k].as_str().unwrap_or_default();
        if call.name == "create_branch" {
            let name = self.branch.take().context("no branch grant")?;
            ensure!(
                ws.changes.is_empty() && name == arg("branchName") && valid(&name),
                "create the approved branch before editing"
            );
            clean(req).await?;
            return git(req, &["switch", "-c", &name]).await;
        }
        let verified =
            fixo_verification::verify(req.root, req.checks, req.policy, req.cancel, emit, || {
                ws.fingerprint().ok()?;
                fixo_workspace::tree_id(req.root).ok()
            })
            .await;
        ensure!(verified.exit_code() == 0, "current passing checks required");
        match call.name.as_str() {
            "commit_changes" => {
                let message = self.commit.take().context("no commit grant")?;
                ensure!(
                    message == arg("message") && !ws.changes.is_empty(),
                    "grant mismatch or empty change set"
                );
                ws.fingerprint()?;
                let files = ws
                    .changes
                    .keys()
                    .map(|p| p.to_str().context("invalid Git filename"))
                    .collect::<Result<Vec<_>>>()?;
                let mut args = vec!["add", "--"];
                args.extend_from_slice(&files);
                git(req, &args).await?;
                ws.fingerprint()?;
                let mut args = vec!["commit", "--only", "-m", &message, "--"];
                args.extend_from_slice(&files);
                git(req, &args).await
            }
            "push_branch" => {
                let grant = self.push.take().context("no push grant")?;
                let (remote, branch) = grant.split_once(':').context("invalid grant")?;
                ensure!(
                    call.args["remote"].as_str().unwrap_or("origin") == remote
                        && valid(remote)
                        && !remote.contains('/'),
                    "remote does not match grant"
                );
                assert_branch(req, branch).await?;
                let remotes = git(req, &["remote"]).await?;
                ensure!(remotes.lines().any(|s| s == remote), "unknown remote");
                git(
                    req,
                    &["push", "--", remote, &format!("HEAD:refs/heads/{branch}")],
                )
                .await
            }
            "create_pull_request" => {
                let grant = self.pull_request.take().context("no PR grant")?;
                let (head, base) = grant.split_once(':').context("invalid grant")?;
                ensure!(
                    call.args["baseBranch"].as_str().unwrap_or("main") == base
                        && valid(base)
                        && head != base,
                    "invalid PR base"
                );
                assert_branch(req, head).await?;
                req.policy
                    .program(
                        req.root,
                        "gh",
                        &[
                            "pr", "create", "--draft", "--fill", "--head", head, "--base", base,
                        ],
                        req.cancel,
                    )
                    .await
            }
            _ => anyhow::bail!("unknown Git operation"),
        }
    }
}
fn valid(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(['-', '/', '.'])
        && !s.ends_with(['.', '/'])
        && !s.contains("..")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_./-".contains(&c))
}
async fn git(req: &Request<'_>, args: &[&str]) -> Result<String> {
    req.policy.program(req.root, "git", args, req.cancel).await
}
async fn clean(req: &Request<'_>) -> Result<()> {
    ensure!(
        git(req, &["status", "--porcelain=v1", "--untracked-files=all"])
            .await?
            .is_empty(),
        "Git operations require a clean working tree and index"
    );
    Ok(())
}
async fn assert_branch(req: &Request<'_>, branch: &str) -> Result<()> {
    clean(req).await?;
    ensure!(
        valid(branch) && git(req, &["branch", "--show-current"]).await? == branch,
        "HEAD is not the approved branch"
    );
    Ok(())
}
#[cfg(test)]
#[test]
fn git_grants_require_plain_refs() {
    for name in [
        "",
        "-option",
        "/tmp/foo",
        "..",
        "a..b",
        "a b",
        "a:other",
        "@{1}",
        "https://host",
    ] {
        assert!(!valid(name))
    }
    assert!(valid("codex/my-work"));
}
