//! Activated hooks are immutable for the duration of the run. A change to
//! .fixo/hooks.json cannot alter a command already approved for this task.
use anyhow::{Context, Result, bail, ensure};
use fixo_core::ToolCall;
use fixo_sandbox::Policy;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
struct Hook {
    event: String,
    command: String,
    args: Vec<String>,
    limit: Duration,
}
pub struct Hooks {
    entries: Vec<Hook>,
    root: PathBuf,
    policy: Policy,
}
impl Hooks {
    pub fn load(root: &Path, policy: Policy, trusted: bool, ids: &[String]) -> Result<Self> {
        let mut hooks = Self {
            entries: vec![],
            root: root.into(),
            policy,
        };
        if ids.is_empty() {
            return Ok(hooks);
        }
        ensure!(
            trusted && !policy.isolate,
            "hooks require explicit project trust and a compatible execution policy"
        );
        let dir = root.join(".fixo");
        let path = dir.join("hooks.json");
        ensure!(
            !dir.is_symlink()
                && path.symlink_metadata()?.is_file()
                && path.metadata()?.len() <= 1024 * 1024,
            "invalid hooks file"
        );
        let config: Value = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(config["version"] == 1, "unsupported hooks version");
        let specs = config["hooks"].as_array().context("invalid hook specs")?;
        ensure!(specs.len() <= 256, "too many hooks");
        for id in ids {
            ensure!(!id.trim().is_empty(), "empty hook id");
            ensure!(
                specs.iter().filter(|s| s["id"] == *id).count() == 1,
                "hook id absent or ambiguous"
            );
        }
        for s in specs {
            if !ids.iter().any(|i| s["id"] == *i) {
                continue;
            }
            ensure!(
                s.get("enabled").is_none_or(Value::is_boolean),
                "invalid hook enabled flag"
            );
            if s["enabled"] == false {
                continue;
            }
            let command = s["command"]
                .as_str()
                .context("missing hook command")?
                .to_owned();
            let event = s["event"]
                .as_str()
                .context("missing hook event")?
                .to_owned();
            ensure!(
                matches!(event.as_str(), "PreToolUse" | "PostToolUse"),
                "unsupported hook event"
            );
            let args = s
                .get("args")
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()?
                .unwrap_or_default();
            ensure!(!command.trim().is_empty(), "empty hook command");
            let timeout = s
                .get("timeoutMs")
                .map(|v| v.as_u64().context("invalid hook timeout"))
                .transpose()?
                .unwrap_or(5000);
            let limit = Duration::from_millis(timeout.clamp(1, 30_000));
            hooks.entries.push(Hook {
                event,
                command,
                args,
                limit,
            });
        }
        Ok(hooks)
    }
    pub async fn fire(
        &self,
        event: &str,
        session: &str,
        call: &mut ToolCall,
        cancel: &CancellationToken,
    ) -> Result<()> {
        for hook in self.entries.iter().filter(|h| h.event == event) {
            let payload=json!({"event":event,"tool":call.name,"args":call.args,"sessionId":session,"cwd":self.root}).to_string();
            let work = async {
                let mut child = self.policy.server(&self.root, &hook.command, &hook.args)?;
                let (mut stdin, stdout) = child.take_io()?;
                let send = async move {
                    stdin.write_all(payload.as_bytes()).await?;
                    stdin.shutdown().await
                };
                let mut output = vec![];
                let receive = async { stdout.take(65537).read_to_end(&mut output).await };
                tokio::try_join!(send, receive)?;
                ensure!(output.len() <= 65536, "hook output limit reached");
                child.wait().await?;
                if output.iter().all(u8::is_ascii_whitespace) {
                    return Ok(());
                }
                let response: Value = serde_json::from_slice(&output)?;
                match response["decision"].as_str() {
                    Some("allow") => Ok(()),
                    Some("modify") if event == "PreToolUse" => {
                        ensure!(
                            response["modifiedArgs"].is_object(),
                            "invalid modified arguments"
                        );
                        call.args = response["modifiedArgs"].clone();
                        Ok(())
                    }
                    Some("deny") => bail!(
                        "hook denied tool: {}",
                        response["reason"].as_str().unwrap_or("no reason")
                    ),
                    _ => bail!("invalid hook response"),
                }
            };
            tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),r=tokio::time::timeout(hook.limit,work)=>r.context("hook timed out")??}
        }
        Ok(())
    }
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn hook_events_are_scoped_ordered_and_stop_on_first_denial() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir(root.join(".fixo"))?;
        let path = root.join(".fixo/hooks.json");
        let ids = ["disabled", "rewrite", "observe", "deny", "late", "post"].map(String::from);
        let hook = |name: &str, event: &str, script: &str| json!({"id":name,"event":event,"command":"/bin/sh","args":["-c",script]});
        let load = || Hooks::load(root, Policy::default(), true, &ids);
        for invalid in [
            "{",
            r#"{"version":2,"hooks":[]}"#,
            r#"{"version":1,"hooks":[]}"#,
        ] {
            fs::write(&path, invalid)?;
            assert!(load().is_err());
        }
        let mut disabled = hook("disabled", "PreToolUse", "cat > disabled");
        disabled["enabled"] = json!(false);
        let mut config = json!({"version":1,"hooks":[disabled,
            hook("rewrite","PreToolUse",r#"cat >/dev/null; echo '{"decision":"modify","modifiedArgs":{"path":"next"}}'"#),
            hook("observe","PreToolUse","cat > captured"),
            hook("deny","PreToolUse",r#"cat >/dev/null; echo '{"decision":"deny","reason":"stop here"}'"#),
            hook("late","PreToolUse","cat > late"),
            hook("post","PostToolUse","cat > post")
        ]});
        fs::write(&path, config.to_string())?;
        let hooks = load()?;
        let mut call = ToolCall {
            id: "id".into(),
            name: "read_file".into(),
            args: json!({"path":"original"}),
        };
        let token = CancellationToken::new();
        let error = hooks
            .fire("PreToolUse", "run", &mut call, &token)
            .await
            .err()
            .context("missing denial")?;
        assert!(error.to_string().contains("stop here"));
        let sent: Value = serde_json::from_slice(&fs::read(root.join("captured"))?)?;
        assert_eq!(
            sent,
            json!({"event":"PreToolUse","tool":"read_file","args":{"path":"next"},"sessionId":"run","cwd":root})
        );
        for name in ["disabled", "late", "post"] {
            assert!(!root.join(name).exists());
        }
        hooks.fire("PostToolUse", "run", &mut call, &token).await?;
        assert!(root.join("post").is_file());
        config["hooks"][0]["enabled"] = json!("false");
        fs::write(&path, config.to_string())?;
        assert!(load().is_err());
        Ok(())
    }
    #[tokio::test]
    async fn trusted_hooks_modify_deny_and_timeout() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let dir = root.join(".fixo");
        fs::create_dir(&dir)?;
        let mut call = ToolCall {
            id: "a".into(),
            name: "read_file".into(),
            args: json!({"path":"a"}),
        };
        for (script, ok) in [
            (
                r#"cat >/dev/null; echo '{"decision":"modify","modifiedArgs":{"path":"b"}}'"#,
                true,
            ),
            (r#"cat >/dev/null; echo '{"decision":"deny"}'"#, false),
            ("cat >/dev/null; exit 1", false),
            ("sleep 3", false),
        ] {
            let spec = json!({"version":1,"hooks":[{"id":"demo","event":"PreToolUse","command":"/bin/sh","args":["-c",script],"timeoutMs":300}]});
            fs::write(dir.join("hooks.json"), spec.to_string())?;
            assert!(Hooks::load(root, Policy::default(), false, &["demo".into()]).is_err());
            let hooks = Hooks::load(root, Policy::default(), true, &["demo".into()])?;
            assert_eq!(
                hooks
                    .fire("PreToolUse", "s", &mut call, &CancellationToken::new())
                    .await
                    .is_ok(),
                ok
            );
            assert_eq!(call.args["path"], "b");
        }
        Ok(())
    }
}
