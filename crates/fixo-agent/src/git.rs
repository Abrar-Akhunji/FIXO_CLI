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
/// Bind grants to a checkout and one configured push destination for the task.
/// Only the digest of the remote URL is retained, never its embedded credentials.
#[derive(PartialEq, Eq)]
pub(super) struct Repository {
    branch: String,
    oid: String,
    push: Option<(String, String)>,
    pr_remotes: Option<String>,
}
impl Repository {
    async fn read(req: &Request<'_>, remote: Option<&str>) -> Result<Self> {
        let status = git(
            req,
            &[
                "status",
                "--porcelain=v2",
                "--branch",
                "--untracked-files=no",
            ],
        )
        .await?;
        let mut lines = status.lines();
        let oid = lines
            .next()
            .and_then(|line| line.strip_prefix("# branch.oid "))
            .context("missing Git object ID")?;
        ensure!(
            oid == "(initial)"
                || matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Git object ID"
        );
        let branch = lines
            .next()
            .and_then(|line| line.strip_prefix("# branch.head "))
            .context("missing Git branch")?;
        let push = if let Some(name) = remote {
            ensure!(valid(name) && !name.contains('/'), "invalid Git remote");
            let urls = git(req, &["remote", "get-url", "--push", "--all", name]).await?;
            ensure!(
                urls.lines().count() == 1,
                "push requires one configured destination"
            );
            Some((name.to_owned(), fixo_workspace::digest(urls.as_bytes())))
        } else {
            None
        };
        // gh selects a repository from the checkout. Refuse to create a
        // draft if its list of candidate remotes changes during a task.
        let pr_remotes = if req.git.pull_request.is_some() {
            let remotes = git(req, &["remote", "-v"]).await?;
            ensure!(!remotes.is_empty(), "a draft PR needs a configured remote");
            Some(fixo_workspace::digest(remotes.as_bytes()))
        } else {
            None
        };
        Ok(Self {
            pr_remotes,
            branch: branch.to_owned(),
            oid: oid.to_owned(),
            push,
        })
    }
    async fn current(&self, req: &Request<'_>) -> Result<Self> {
        Self::read(req, self.push.as_ref().map(|(remote, _)| remote.as_str())).await
    }
    async fn check(&self, req: &Request<'_>) -> Result<()> {
        ensure!(
            self.current(req).await? == *self,
            "Git branch, commit or push destination changed since approval"
        );
        Ok(())
    }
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
    pub(super) async fn check_start(&self, req: &Request<'_>) -> Result<Option<Repository>> {
        if !self.active() {
            return Ok(None);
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
        clean(req).await?;
        let remote = self
            .push
            .as_deref()
            .and_then(|v| v.split_once(':'))
            .map(|(r, _)| r);
        Ok(Some(Repository::read(req, remote).await?))
    }
    pub(super) async fn execute(
        &mut self,
        req: &Request<'_>,
        state: &mut Repository,
        ws: &fixo_workspace::Workspace,
        call: &ToolCall,
        emit: &Publish<'_>,
    ) -> Result<String> {
        state.check(req).await?;
        let arg = |k: &str| call.args[k].as_str().unwrap_or_default();
        if call.name == "create_branch" {
            let name = self.branch.take().context("no branch grant")?;
            ensure!(
                ws.changes.is_empty() && name == arg("branchName") && valid(&name),
                "create the approved branch before editing"
            );
            clean(req).await?;
            let output = git(req, &["switch", "-c", &name]).await?;
            state.branch = name;
            state.check(req).await?;
            return Ok(output);
        }
        let verified =
            fixo_verification::verify(req.root, req.checks, req.policy, req.cancel, emit, || {
                ws.fingerprint().ok()?;
                fixo_workspace::tree_id_with_limit(req.root, req.policy.workspace_bytes).ok()
            })
            .await;
        ensure!(verified.exit_code() == 0, "current passing checks required");
        state.check(req).await?;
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
                state.check(req).await?;
                let output = git(req, &args).await?;
                let after = state.current(req).await?;
                ensure!(
                    after.branch == state.branch
                        && after.push == state.push
                        && after.pr_remotes == state.pr_remotes
                        && after.oid != state.oid,
                    "unexpected Git state after commit"
                );
                *state = after;
                Ok(output)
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
                ensure!(state.oid != "(initial)", "no commit to push");
                state.check(req).await?;
                git(
                    req,
                    &[
                        "push",
                        "--",
                        remote,
                        &format!("{}:refs/heads/{branch}", state.oid),
                    ],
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
                ensure!(state.oid != "(initial)", "no commit for draft PR");
                assert_branch(req, head).await?;
                state.check(req).await?;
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
