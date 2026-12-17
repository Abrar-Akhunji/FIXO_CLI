//! Only commands explicitly approved by the user enter this executor.
use anyhow::{Context, Result, ensure};
use fixo_core::{CheckResult, PolicyError, Profile};
use std::{
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;

#[derive(Default, Clone, Copy)]
pub struct Policy {
    pub isolate: bool,
    pub profile: Profile,
}
pub fn backend() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    if Path::new("/usr/bin/bwrap").is_file() {
        return Some("/usr/bin/bwrap");
    }
    #[cfg(target_os = "macos")]
    if Path::new("/usr/bin/sandbox-exec").is_file() {
        return Some("/usr/bin/sandbox-exec");
    }
    None
}
impl Policy {
    fn shell(&self, root: &Path, command: &str) -> Result<Command> {
        ensure!(!command.trim().is_empty(), "empty command");
        let mut c = if self.isolate {
            let mut c = Command::new(backend().ok_or(PolicyError::SandboxUnavailable)?);
            let path = root.to_str().context("invalid workspace")?;
            ensure!(
                !path.contains(['\n', '\r', '"', '\\']),
                "unsupported sandbox path"
            );
            if cfg!(target_os = "linux") {
                c.args([
                    "--die-with-parent",
                    "--unshare-pid",
                    "--ro-bind",
                    "/",
                    "/",
                    "--dev",
                    "/dev",
                    "--proc",
                    "/proc",
                    "--tmpfs",
                    "/tmp",
                ]);
                if self.profile == Profile::Strict {
                    c.arg("--unshare-net");
                }
                if self.profile == Profile::Devbox {
                    c.args(["--bind", path, path]);
                }
                c.args(["--chdir", path, "--", "/bin/sh", "-c"]);
            } else {
                let mut profile = String::from(
                    "(version 1)(deny default)(allow process*)(allow file-read*)(allow sysctl-read)(allow file-write* (literal \"/dev/null\"))",
                );
                if self.profile != Profile::Strict {
                    profile.push_str("(allow network*)");
                }
                if self.profile == Profile::Devbox {
                    profile.push_str(&format!("(allow file-write* (subpath \"{path}\"))"));
                }
                c.args(["-p", &profile, "/bin/sh", "-c"]);
            }
            c
        } else if cfg!(windows) {
            let mut c = Command::new("cmd.exe");
            c.args(["/D", "/S", "/C"]);
            c
        } else {
            let mut c = Command::new("/bin/sh");
            c.arg("-c");
            c
        };
        c.arg(command)
            .current_dir(root)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear();
        for key in [
            "PATH",
            "SystemRoot",
            "COMSPEC",
            "PATHEXT",
            "LANG",
            "LC_ALL",
            "HOME",
            "USERPROFILE",
            "TMPDIR",
            "TMP",
            "TEMP",
        ] {
            if let Some(v) = std::env::var_os(key) {
                c.env(key, v);
            }
        }
        c.env("CI", "1");
        #[cfg(unix)]
        c.process_group(0);
        Ok(c)
    }
    pub async fn run(
        self,
        root: &Path,
        command: &str,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> CheckResult {
        let start = Instant::now();
        let mut res = CheckResult {
            command: command.into(),
            exit_code: None,
            timed_out: false,
            cancelled: cancel.is_cancelled(),
            error: None,
            duration_ms: 0,
            output: String::new(),
        };
        if res.cancelled {
            return res;
        }
        let mut child = match root
            .canonicalize()
            .map_err(anyhow::Error::from)
            .and_then(|p| self.shell(&p, command))
            .and_then(|mut cmd| Ok(cmd.spawn()?))
        {
            Ok(c) => c,
            Err(e) => {
                res.error = Some(e.to_string());
                return res;
            }
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        #[cfg(unix)]
        let pid = child
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id as i32));
        let wait = async {
            let (status, out, err) = tokio::join!(child.wait(), capture(stdout), capture(stderr));
            (status, out, err)
        };
        tokio::select! {
        biased;
        _=cancel.cancelled()=>res.cancelled=true,
        _=tokio::time::sleep(limit)=>res.timed_out=true,
        (status,out,err)=wait=>{
        match status{Ok(s)=>res.exit_code=s.code(),Err(e)=>res.error=Some(e.to_string())}
        res.output=format!("{out}\n{err}").trim().to_owned();
        }
        }
        if res.cancelled || res.timed_out {
            #[cfg(unix)]
            if let Some(id) = pid {
                let _ = rustix::process::kill_process_group(id, rustix::process::Signal::KILL);
            }
            let _ = child.kill().await;
        }
        res.duration_ms = start.elapsed().as_millis() as u64;
        res
    }
}
async fn capture<R: AsyncRead + Unpin>(stream: Option<R>) -> String {
    let Some(mut stream) = stream else {
        return String::new();
    };
    let mut result = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = stream.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let keep = n.min(65536 - result.len());
        result.extend_from_slice(&buf[..keep]);
    }
    String::from_utf8_lossy(&result).into_owned()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cancellation_blocks_start() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = Policy::default()
            .run(
                dir.path(),
                "echo started > marker",
                Duration::from_secs(10),
                &cancel,
            )
            .await;
        assert!(result.cancelled && !result.passed());
        assert!(!dir.path().join("marker").exists());
        Ok(())
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_descendants() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let result = Policy::default()
            .run(
                dir.path(),
                "(sleep 0.3; echo late > marker) & wait",
                Duration::from_millis(50),
                &CancellationToken::new(),
            )
            .await;
        assert!(result.timed_out && !result.passed());
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!dir.path().join("marker").exists());
        Ok(())
    }
}
