//! Explicit local worktree commands. Assistant output is never parsed as
//! permission to create, merge or remove a checkout.
use super::*;

struct Repository<'a> {
    rules: &'a fixo_tools::Rules,
    policy: Policy,
    root: &'a Path,
    cancel: &'a CancellationToken,
}
fn simple(name: &str) -> Result<&str> {
    ensure!(
        name.len() <= 100
            && name
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
        "use a short name containing letters, digits, - or _"
    );
    Ok(name)
}
impl Repository<'_> {
    async fn git(&self, root: &Path, args: &[&str]) -> Result<String> {
        self.rules
            .check("run_command", &format!("git {}", args.join(" ")))?;
        let output = self.policy.program(root, "git", args, self.cancel).await?;
        ensure!(output.len() < 65536, "git output too large");
        Ok(output.trim_end().to_owned())
    }
    async fn clean(&self, path: &Path, ignored: bool) -> Result<()> {
        let mut args = vec![
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ];
        if ignored {
            args.push("--ignored")
        }
        ensure!(
            self.git(path, &args).await?.is_empty(),
            "checkout has local files or changes, refusing operation"
        );
        Ok(())
    }
    async fn run(&self, words: &[String]) -> Result<Value> {
        let root = self.root.canonicalize()?;
        let top = self.git(&root, &["rev-parse", "--show-toplevel"]).await?;
        ensure!(
            Path::new(&top).canonicalize()? == root,
            "run worktree operations from the repository root"
        );
        if words == ["list"] {
            return Ok(
                json!({"worktrees":self.git(&root,&["worktree","list","--porcelain"]).await?}),
            );
        }
        let (action, branch, extra) = match words {
            [action, branch, rest @ ..] if rest.len() <= 2 => {
                (action.as_str(), branch.as_str(), rest)
            }
            _ => bail!(
                "worktree list | create BRANCH [BASE [NAME]] | merge BRANCH [NAME] | remove BRANCH [NAME] | delete-branch BRANCH"
            ),
        };
        ensure!(
            branch.len() <= 160 && branch.split('/').all(|part| simple(part).is_ok()),
            "invalid branch"
        );
        self.git(&root, &["check-ref-format", "--branch", branch])
            .await?;
        let name = match (action, extra) {
            ("create", [_, name]) | ("merge" | "remove", [name]) => Some(simple(name)?),
            ("create", [_]) | ("create" | "merge" | "remove" | "delete-branch", []) => None,
            _ => bail!("invalid worktree operation or arguments"),
        };
        let folder = name
            .map(str::to_owned)
            .unwrap_or_else(|| branch.replace('/', "__"));
        let repo = root
            .file_name()
            .and_then(|s| s.to_str())
            .context("repository name must be UTF-8")?;
        let path = root
            .parent()
            .context("no parent directory")?
            .join(format!("{repo}.fixo-{folder}"));
        // Git for Windows rejects the verbatim prefix produced by canonicalize.
        // Keep canonical paths for validation and pass the verified sibling
        // relative to the repository root as a single argv element.
        let target = format!("../{repo}.fixo-{folder}");
        let target = target.as_str();
        let reference = format!("refs/heads/{branch}");
        match action {
            "create" => {
                self.clean(&root, false).await?;
                ensure!(
                    !path.try_exists()? && !path.is_symlink(),
                    "checkout path already exists"
                );
                let base = extra.first().map_or("HEAD", String::as_str);
                ensure!(
                    base.len() <= 160 && base.split('/').all(|part| simple(part).is_ok()),
                    "invalid base revision"
                );
                let commit = self
                    .git(
                        &root,
                        &[
                            "rev-parse",
                            "--verify",
                            "--end-of-options",
                            &format!("{base}^{{commit}}"),
                        ],
                    )
                    .await?;
                ensure!(
                    [40, 64].contains(&commit.len())
                        && commit.bytes().all(|b| b.is_ascii_hexdigit()),
                    "invalid commit"
                );
                self.git(&root, &["worktree", "add", "-b", branch, target, &commit])
                    .await?;
            }
            "delete-branch" => {
                self.git(&root, &["merge-base", "--is-ancestor", &reference, "HEAD"])
                    .await?;
                self.git(&root, &["branch", "-d", "--", branch]).await?;
                return Ok(json!({"action":action,"branch":branch}));
            }
            "merge" | "remove" => {
                ensure!(
                    !path.is_symlink()
                        && path.canonicalize()? == path
                        && path.join(".git").symlink_metadata()?.is_file(),
                    "expected a linked checkout"
                );
                let common = |dir: &Path, value: String| dir.join(value).canonicalize();
                let shared = ["rev-parse", "--git-common-dir"];
                ensure!(
                    common(&root, self.git(&root, &shared).await?)?
                        == common(&path, self.git(&path, &shared).await?)?,
                    "unrelated repository"
                );
                ensure!(
                    self.git(&path, &["symbolic-ref", "HEAD"]).await? == reference,
                    "wrong checkout branch"
                );
                self.clean(&path, action == "remove").await?;
                if action == "merge" {
                    self.clean(&root, false).await?;
                    self.git(
                        &root,
                        &[
                            "merge",
                            "--no-overwrite-ignore",
                            "--ff-only",
                            "--no-edit",
                            &reference,
                        ],
                    )
                    .await?;
                } else {
                    self.git(&root, &["worktree", "remove", target]).await?;
                }
            }
            _ => unreachable!(),
        }
        Ok(json!({"action":action,"branch":branch,"path":path}))
    }
}
pub async fn execute(
    root: &Path,
    args: &Args,
    rules: &fixo_tools::Rules,
    policy: Policy,
    cancel: &CancellationToken,
) -> Result<Value> {
    ensure!(
        args.trust_project && !policy.isolate && policy.profile != Profile::ReadOnly,
        "local worktree commands require --trust-project and an unrestricted Git process"
    );
    rules.check("run_command", "git worktree")?;
    rules.check("worktree", &args.words[1..].join(" "))?;
    Repository {
        root,
        policy,
        cancel,
        rules,
    }
    .run(&args.words[1..])
    .await
}
