//! Only commands explicitly approved by the user enter this executor.
#[cfg(windows)]
mod windows;
use anyhow::{Context, Result, ensure};
#[cfg(not(windows))]
use fixo_core::PolicyError;
use fixo_core::{CheckResult, Profile};
use std::sync::{Arc, Mutex};
use std::{
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
const STREAM_LIMIT: usize = 64 * 1024;

#[derive(Default)]
struct Capture {
    bytes: std::collections::VecDeque<u8>,
    total: usize,
    partial_start: bool,
}

#[derive(Default)]
pub struct Stream {
    pub text: String,
    pub total: usize,
    pub start: usize,
    /// Raw offset of the first byte not yet safe to publish. While a job
    /// runs this can be less than total because the last line is incomplete.
    pub end: usize,
    pub truncated: bool,
}
impl Capture {
    fn append(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len());
        self.bytes.extend(bytes);
        let excess = self.bytes.len().saturating_sub(STREAM_LIMIT);
        if excess > 0 {
            self.partial_start = self.bytes[excess - 1] != b'\n';
            self.bytes.drain(..excess);
        }
    }
    fn snapshot(&mut self, running: bool) -> Stream {
        let mut data: &[u8] = self.bytes.make_contiguous();
        // Never release a fragment whose prefix could contain a secret label.
        if self.partial_start {
            data = data
                .iter()
                .position(|&b| b == b'\n')
                .map_or(&[][..], |i| &data[i + 1..]);
        }
        let start = self.total.saturating_sub(data.len());
        if running {
            data = &data[..data.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)];
        }
        Stream {
            text: String::from_utf8_lossy(data).into_owned(),
            total: self.total,
            start,
            end: start + data.len(),
            truncated: self.total > STREAM_LIMIT,
        }
    }
}

#[derive(Clone, Default)]
pub struct Output(Arc<Mutex<[Capture; 2]>>);
impl Output {
    pub fn streams(&self, running: bool) -> [Stream; 2] {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .each_mut()
            .map(|buf| buf.snapshot(running))
    }
    pub fn read(&self, offset: usize) -> (String, usize) {
        let [out, err] = self.streams(false);
        let data = format!("{}\n{}", out.text, err.text).trim().to_owned();
        (
            data[data.ceil_char_boundary(offset.min(data.len()))..].to_owned(),
            data.len(),
        )
    }
    fn push(&self, stderr: bool, bytes: &[u8]) {
        self.0.lock().unwrap_or_else(|e| e.into_inner())[usize::from(stderr)].append(bytes);
    }
}
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
pub struct Policy {
    pub isolate: bool,
    pub profile: Profile,
    pub command_timeout: Duration,
    pub workspace_bytes: u64,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            isolate: false,
            profile: Profile::default(),
            command_timeout: Duration::from_secs(fixo_core::DEFAULT_COMMAND_SECONDS),
            workspace_bytes: fixo_core::DEFAULT_WORKSPACE_BYTES,
        }
    }
}
#[cfg(windows)]
pub fn backend() -> Option<&'static str> {
    Some("AppContainer")
}
#[cfg(not(windows))]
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
#[cfg(unix)]
struct ProcessGroup(Option<rustix::process::Pid>);
#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(id) = self.0.take() {
            let _ = rustix::process::kill_process_group(id, rustix::process::Signal::KILL);
        }
    }
}
impl Policy {
    #[cfg(not(windows))]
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
                // /tmp may hide the original checkout on CI or in a disposable project.
                // Restore the exact checkout mount, read-only except in devbox.
                c.args([
                    if self.profile == Profile::Devbox {
                        "--bind"
                    } else {
                        "--ro-bind"
                    },
                    path,
                    path,
                ]);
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
        } else {
            let mut c = Command::new("/bin/sh");
            c.arg("-c");
            c
        };
        c.arg(command);
        Ok(Self::prepare(c, root))
    }
    fn prepare(mut c: Command, root: &Path) -> Command {
        c.current_dir(root)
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
        c
    }
    /// Fixed host programs receive an argv vector. Repository or model strings
    /// never become shell expressions.
    pub async fn program(
        self,
        root: &Path,
        program: &str,
        argv: &[&str],
        cancel: &CancellationToken,
    ) -> Result<String> {
        ensure!(
            !self.isolate && matches!(program, "git" | "gh"),
            "program unavailable under this policy"
        );
        let mut c = Command::new(program);
        c.args(argv);
        let mut c = Self::prepare(c, &root.canonicalize()?);
        c.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GH_PROMPT_DISABLED", "1");
        let capture = Output::default();
        let result = Self::collect(
            Ok(c),
            program,
            self.command_timeout,
            cancel,
            capture.clone(),
        )
        .await;
        let [stdout, stderr] = capture.streams(false);
        ensure!(
            !stdout.truncated && !stderr.truncated,
            "{program} output exceeded the host limit"
        );
        ensure!(
            result.passed(),
            "{program} failed: {} {}",
            result.error.unwrap_or_default(),
            result.output
        );
        // Git writes warnings and progress to stderr even on successful commands.
        // Keep those out of machine-readable path, branch and remote lists.
        Ok(stdout.text.trim_end_matches(['\n', '\r']).to_owned())
    }
    pub async fn run(
        self,
        root: &Path,
        command: &str,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> CheckResult {
        self.run_stream(root, command, limit, cancel, Output::default())
            .await
    }
    pub async fn run_stream(
        self,
        root: &Path,
        command: &str,
        limit: Duration,
        cancel: &CancellationToken,
        output: Output,
    ) -> CheckResult {
        #[cfg(windows)]
        {
            windows::run(self, root, command, limit, cancel, output).await
        }
        #[cfg(not(windows))]
        {
            let cmd = root
                .canonicalize()
                .map_err(anyhow::Error::from)
                .and_then(|p| self.shell(&p, command));
            Self::collect(cmd, command, limit, cancel, output).await
        }
    }
    async fn collect(
        cmd: Result<Command>,
        command: &str,
        limit: Duration,
        cancel: &CancellationToken,
        output: Output,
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
        let mut child = match cmd.and_then(|mut cmd| Ok(cmd.spawn()?)) {
            Ok(c) => c,
            Err(e) => {
                res.error = Some(e.to_string());
                return res;
            }
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        #[cfg(unix)]
        let group = ProcessGroup(
            child
                .id()
                .and_then(|id| rustix::process::Pid::from_raw(id as i32)),
        );
        {
            let exit = async {
                let status = child.wait().await;
                // Closing the pipes should not let a detached grandchild survive a
                // successful shell. The guard also runs when this future is dropped.
                #[cfg(unix)]
                drop(group);
                status
            };
            let wait = async {
                tokio::join!(
                    exit,
                    capture(stdout, &output, false),
                    capture(stderr, &output, true)
                )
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
        }
        if res.cancelled || res.timed_out {
            let _ = child.kill().await;
            res.output = output.read(0).0;
        }
        res.duration_ms = start.elapsed().as_millis() as u64;
        res
    }
}
async fn capture<R: AsyncRead + Unpin>(stream: Option<R>, output: &Output, stderr: bool) -> String {
    let Some(mut stream) = stream else {
        return String::new();
    };
    let mut result = Vec::new();
    let mut buf = vec![0u8; 4096];
    while let Ok(n) = stream.read(&mut buf).await {
        if n == 0 {
            break;
        }
        output.push(stderr, &buf[..n]);
        let keep = n.min(STREAM_LIMIT - result.len());
        result.extend_from_slice(&buf[..keep]);
    }
    String::from_utf8_lossy(&result).into_owned()
}
/// A duplex subprocess for a host-approved language or tool server. This is
/// never called for a model-supplied executable. Refuse unsupported isolation.
pub struct Server(tokio::process::Child);
impl Policy {
    pub fn server(self, root: &Path, program: &str, args: &[String]) -> Result<Server> {
        ensure!(
            !self.isolate,
            "external servers unavailable under OS isolation"
        );
        ensure!(!program.trim().is_empty(), "missing server executable");
        let mut c = Command::new(program);
        c.args(args)
            .current_dir(root.canonicalize()?)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for key in [
            "PATH",
            "SystemRoot",
            "PATHEXT",
            "HOME",
            "USERPROFILE",
            "TMPDIR",
            "LANG",
            "TEMP",
            "TMP",
        ] {
            if let Some(v) = std::env::var_os(key) {
                c.env(key, v);
            }
        }
        #[cfg(unix)]
        c.process_group(0);
        Ok(Server(c.spawn().context("launching configured server")?))
    }
}
impl Server {
    pub async fn wait(&mut self) -> Result<()> {
        let status = self.0.wait().await?;
        ensure!(status.success(), "extension failed with status {status}");
        Ok(())
    }
    pub fn take_io(&mut self) -> Result<(tokio::process::ChildStdin, tokio::process::ChildStdout)> {
        Ok((
            self.0.stdin.take().context("server stdin")?,
            self.0.stdout.take().context("server stdout")?,
        ))
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self
            .0
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id as i32))
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        let _ = self.0.start_kill();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stream_snapshots_keep_complete_recent_lines_and_independent_counters() {
        let log = Output::default();
        log.push(false, b"bearer ");
        log.push(true, b"error\n");
        log.push(false, &vec![b'a'; STREAM_LIMIT + 172]);
        assert!(log.streams(true)[0].text.is_empty());
        log.push(false, "\nlatest 消息\npart".as_bytes());
        let [out, err] = log.streams(true);
        assert_eq!(out.text, "latest 消息\n");
        assert!(out.truncated && out.total > STREAM_LIMIT);
        assert_eq!(out.end, out.total - 4);
        assert_eq!(err.end, err.total);
        log.push(false, b"ial\n");
        let next = &log.streams(true)[0];
        assert_eq!(&next.text[out.end - next.start..], "partial\n");
        assert_eq!(next.end, next.total);
        assert_eq!(err.text, "error\n");
        assert_eq!(err.total, 6);
        assert!(!err.truncated);
        assert_eq!(log.streams(false)[0].text, "latest 消息\npartial\n");
    }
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
    async fn successful_exit_reaps_redirected_descendants() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let result = Policy::default()
            .run(
                dir.path(),
                "(sleep 0.25; echo late > marker) </dev/null >/dev/null 2>&1 & exit 0",
                Duration::from_secs(3),
                &CancellationToken::new(),
            )
            .await;
        assert!(result.passed(), "{result:?}");
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!dir.path().join("marker").exists());
        Ok(())
    }
    // Use the same local endpoint for positive and negative controls. A missing
    // client, failed process launch, or unusable backend must never pass as denial.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn unix_network_profiles_control_actual_loopback_connections() -> Result<()> {
        if backend().is_none() {
            return Ok(());
        }
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        #[cfg(target_os = "macos")]
        let script = format!("/usr/bin/nc -z -w 2 127.0.0.1 {port}");
        #[cfg(target_os = "linux")]
        let script = format!("/bin/bash -c 'exec 3<>/dev/tcp/127.0.0.1/{port}'");
        for profile in [Profile::ReadOnly, Profile::Strict, Profile::Devbox] {
            let result = Policy {
                isolate: true,
                profile,
                ..Policy::default()
            }
            .run(
                &root,
                &script,
                Duration::from_secs(6),
                &CancellationToken::new(),
            )
            .await;
            ensure!(
                result.exit_code.is_some()
                    && result.error.is_none()
                    && !result.timed_out
                    && !result.cancelled,
                "{profile:?}: {result:?}"
            );
            let connected = match listener.accept() {
                Ok(_) => true,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
                Err(e) => return Err(e.into()),
            };
            assert_eq!(
                connected,
                profile != Profile::Strict,
                "{profile:?}: {result:?}"
            );
            assert_eq!(result.passed(), connected, "{profile:?}: {result:?}");
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_isolation_does_not_fall_back_to_host_shell() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("workspace");
        std::fs::create_dir(&root)?;
        std::fs::write(root.join("input"), "ok")?;
        let token = CancellationToken::new();
        let run = |profile, script| {
            Policy {
                isolate: true,
                profile,
                ..Policy::default()
            }
            .run(&root, script, Duration::from_secs(8), &token)
        };
        let read = run(Profile::Strict, "cat input").await;
        if backend().is_some() {
            ensure!(read.passed() && read.output == "ok", "{read:?}");
        } else {
            assert!(!read.passed());
        }
        for profile in [Profile::Strict, Profile::ReadOnly, Profile::Devbox] {
            let write = run(profile, "echo yes > inside").await;
            let allowed = profile == Profile::Devbox && backend().is_some();
            assert_eq!(allowed, write.passed(), "{write:?}");
            assert_eq!(allowed, root.join("inside").exists());
            let _ = run(profile, "echo no > ../outside").await;
            assert!(!temp.path().join("outside").exists());
        }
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
