//! Windows process boundary. An unnamed kill-on-close job is attached by
//! CreateProcessW before execution. AppContainer access is granted only to
//! a disposable copy. No ACL on the caller's project is changed.
//!
//! Win32 requires owned handles, a mutable command line and an attribute list
//! whose entries borrow caller memory. Keep the FFI and all owners together.
#![allow(unsafe_code)]
use super::*;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        HANDLE, HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        Authorization::ConvertSidToStringSidW,
        FreeSid,
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        PSID, SECURITY_CAPABILITIES,
    },
    System::{JobObjects::*, SystemInformation::GetSystemDirectoryW, Threading::*},
};
fn wide(s: impl AsRef<OsStr>) -> Result<Vec<u16>> {
    let mut v = s.as_ref().encode_wide().collect::<Vec<_>>();
    ensure!(!v.contains(&0), "embedded NUL");
    v.push(0);
    Ok(v)
}
fn ok(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn system() -> Result<PathBuf> {
    let mut buf = vec![0u16; 32768];
    // SAFETY: The buffer has capacity for the specified number of UTF-16 units.
    let size = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    ensure!(size > 0 && size < buf.len(), "system directory unavailable");
    Ok(OsString::from_wide(&buf[..size]).into())
}
struct Container {
    name: Vec<u16>,
    sid: PSID,
}
impl Container {
    fn new() -> Result<Self> {
        let name = wide(format!("Fixo.Run.{}", uuid::Uuid::new_v4().simple()))?;
        let mut sid = null_mut();
        // SAFETY: All three names are live NUL-terminated strings. No capabilities.
        let hr = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                null(),
                0,
                &mut sid,
            )
        };
        ensure!(
            hr >= 0 && !sid.is_null(),
            "could not create AppContainer profile ({hr:#x})"
        );
        Ok(Self { name, sid })
    }
    fn grant(&self, folder: &Path, write: bool) -> Result<()> {
        let mut ptr = null_mut();
        // SAFETY: sid belongs to this profile. The API returns a LocalAlloc string.
        unsafe {
            ok(ConvertSidToStringSidW(self.sid, &mut ptr))?;
        }
        let mut len = 0;
        // SAFETY: Conversion succeeded and returned a NUL-terminated SID string.
        let sid = unsafe {
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let text = String::from_utf16(std::slice::from_raw_parts(ptr, len));
            LocalFree(ptr.cast());
            text?
        };
        let access = if write { "M" } else { "RX" };
        let command = system()?.join("icacls.exe");
        let status = std::process::Command::new(&command)
            .arg(folder)
            .arg("/grant")
            .arg(format!("*{sid}:(OI)(CI){access}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        ensure!(
            status.success(),
            "could not grant AppContainer access to the temporary snapshot"
        );
        if write {
            // AppContainer processes run at low integrity. Only lower the label
            // on the disposable devbox copy, never on the source workspace.
            let status = std::process::Command::new(command)
                .arg(folder)
                .args(["/setintegritylevel", "(OI)(CI)L", "/T", "/Q"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            ensure!(
                status.success(),
                "could not label the disposable devbox snapshot"
            );
        }
        Ok(())
    }
}
impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: Only a successfully created profile reaches this destructor.
        unsafe {
            FreeSid(self.sid);
            DeleteAppContainerProfile(self.name.as_ptr());
        }
    }
}
struct Attributes(Vec<usize>);
impl Attributes {
    fn new(count: u32) -> Result<Self> {
        let mut bytes = 0usize;
        // SAFETY: The size probe is documented to return failure and set the size.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), count, 0, &mut bytes);
        }
        ensure!(
            bytes > 0 && bytes <= 1024 * 1024,
            "invalid attribute list size"
        );
        let mut data = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        // SAFETY: Storage is pointer aligned and large enough. It stays allocated
        // until DeleteProcThreadAttributeList, including on spawn failure.
        unsafe {
            ok(InitializeProcThreadAttributeList(
                data.as_mut_ptr().cast(),
                count,
                0,
                &mut bytes,
            ))?;
        }
        Ok(Self(data))
    }
    // SAFETY: Each caller must keep the value and its pointees stable through launch.
    unsafe fn set<T>(&mut self, id: u32, v: &T) -> Result<()> {
        unsafe {
            ok(UpdateProcThreadAttribute(
                self.0.as_mut_ptr().cast(),
                0,
                id as usize,
                std::ptr::from_ref(v).cast(),
                size_of_val(v),
                null_mut(),
                null(),
            ))?;
        }
        Ok(())
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: new() completed successfully and owns the list.
        unsafe {
            DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast());
        }
    }
}
fn job() -> Result<OwnedHandle> {
    // SAFETY: The new, unnamed job is uniquely owned. Limits are a fully
    // initialized JOBOBJECT_EXTENDED_LIMIT_INFORMATION of the indicated size.
    unsafe {
        let raw = CreateJobObjectW(null(), null());
        if raw.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let owned = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        ok(SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
        Ok(owned)
    }
}
fn spawn(
    root: &Path,
    command: &str,
    container: Option<&Container>,
    job: &OwnedHandle,
    handles: [HANDLE; 3],
) -> Result<OwnedHandle> {
    ensure!(!command.trim().is_empty(), "empty command");
    let dir = system()?;
    let shell = dir.join("cmd.exe");
    let exe = wide(&shell)?;
    let mut line = wide(format!("\"{}\" /D /S /C \"{}\"", shell.display(), command))?;
    let cwd = wide(root)?;
    let mut env = Vec::new();
    for k in [
        "APPDATA",
        "CI",
        "COMSPEC",
        "HOME",
        "LANG",
        "LC_ALL",
        "LOCALAPPDATA",
        "PATH",
        "PATHEXT",
        "ProgramData",
        "SystemDrive",
        "SystemRoot",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "windir",
    ] {
        let val = match k {
            "CI" => Some(OsString::from("1")),
            "COMSPEC" => Some(shell.as_os_str().to_owned()),
            // Give CreateProcessW a complete profile environment for its
            // AppContainer redirection without pointing at personal files.
            "APPDATA" | "LOCALAPPDATA" | "TEMP" | "TMP" | "USERPROFILE" if container.is_some() => {
                Some(root.as_os_str().to_owned())
            }
            "HOME" if container.is_some() => None,
            _ => std::env::var_os(k),
        };
        if let Some(value) = val {
            let mut item = OsString::from(k);
            item.push("=");
            item.push(value);
            env.extend(wide(item)?);
        }
    }
    env.push(0u16);
    let jobs = [job.as_raw_handle()];
    let security = SECURITY_CAPABILITIES {
        AppContainerSid: container.map_or(null_mut(), |c| c.sid),
        ..Default::default()
    };
    let mut attrs = Attributes::new(if container.is_some() { 3 } else { 2 })?;
    let mut startup = STARTUPINFOEXW::default();
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: handles are owned by the caller throughout CreateProcessW. Only
    // NUL and the write pipes are inherited. All attribute values are live until
    // attrs is dropped. The mutable line is separate from the executable path.
    unsafe {
        for h in handles {
            ok(SetHandleInformation(
                h,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            ))?;
        }
        attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
        attrs.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
        if container.is_some() {
            attrs.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &security)?;
        }
        startup.lpAttributeList = attrs.0.as_mut_ptr().cast();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = handles[0];
        startup.StartupInfo.hStdOutput = handles[1];
        startup.StartupInfo.hStdError = handles[2];
        ok(CreateProcessW(
            exe.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut process,
        ))
        .context("launching Windows process")?;
        drop(OwnedHandle::from_raw_handle(process.hThread));
        Ok(OwnedHandle::from_raw_handle(process.hProcess))
    }
}
fn execute(
    policy: Policy,
    root: &Path,
    limit: Duration,
    cancel: &CancellationToken,
    output: Output,
    result: &mut CheckResult,
) -> Result<()> {
    let start = Instant::now();
    if cancel.is_cancelled() {
        result.cancelled = true;
        return Ok(());
    }
    let snapshot = if policy.isolate {
        let dir = tempfile::Builder::new().prefix("fixo-sandbox-").tempdir()?;
        fixo_workspace::snapshot_with_limit(root, dir.path(), policy.workspace_bytes)?;
        let profile = Container::new().context("creating AppContainer profile")?;
        profile.grant(dir.path(), policy.profile == Profile::Devbox)?;
        Some((dir, profile))
    } else {
        None
    };
    let cwd = snapshot.as_ref().map_or(root, |(dir, _)| dir.path());
    let container = snapshot.as_ref().map(|(_, profile)| profile);
    if cancel.is_cancelled() {
        result.cancelled = true;
        return Ok(());
    }
    let job = job()?;
    let input = File::open("NUL")?;
    let (reader, writer) = io::pipe()?;
    let (errors, error_writer) = io::pipe()?;
    let process = spawn(
        cwd,
        &result.command,
        container,
        &job,
        [
            input.as_raw_handle(),
            writer.as_handle().as_raw_handle(),
            error_writer.as_handle().as_raw_handle(),
        ],
    )?;
    drop((writer, error_writer, input));
    let capture = |mut reader: io::PipeReader, stderr: bool| {
        let log = output.clone();
        std::thread::spawn(move || -> io::Result<()> {
            let mut buf = [0u8; 4096];
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                log.push(stderr, &buf[..n]);
            }
        })
    };
    let readers = [capture(reader, false), capture(errors, true)];
    loop {
        if cancel.is_cancelled() {
            result.cancelled = true;
            break;
        }
        if start.elapsed() >= limit {
            result.timed_out = true;
            break;
        }
        // SAFETY: The process handle is owned for the wait and exit-code query.
        match unsafe { WaitForSingleObject(process.as_raw_handle(), 25) } {
            WAIT_OBJECT_0 => {
                let mut code = 0;
                unsafe {
                    ok(GetExitCodeProcess(process.as_raw_handle(), &mut code))?;
                }
                result.exit_code = Some(code as i32);
                break;
            }
            WAIT_TIMEOUT => continue,
            _ => return Err(io::Error::last_os_error().into()),
        }
    }
    drop(job);
    for read in readers {
        read.join()
            .map_err(|_| anyhow::anyhow!("output capture failed"))??;
    }
    result.output = output.read(0).0;
    Ok(())
}
pub(super) async fn run(
    policy: Policy,
    root: &Path,
    command: &str,
    limit: Duration,
    cancel: &CancellationToken,
    output: Output,
) -> CheckResult {
    let root = root.to_owned();
    let token = cancel.child_token();
    let _guard = token.clone().drop_guard();
    let mut result = CheckResult {
        command: command.into(),
        exit_code: None,
        timed_out: false,
        cancelled: false,
        error: None,
        duration_ms: 0,
        output: String::new(),
    };
    let mut failure = result.clone();
    match tokio::task::spawn_blocking(move || {
        let start = Instant::now();
        if let Err(e) = execute(policy, &root, limit, &token, output, &mut result) {
            result.error = Some(format!("{e:#}"))
        }
        result.duration_ms = start.elapsed().as_millis() as u64;
        result
    })
    .await
    {
        Ok(r) => r,
        Err(e) => {
            failure.error = Some(e.to_string());
            failure
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cancelling_a_job_stops_the_nested_command_before_it_can_write() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path();
        // A second cmd.exe waits for a local signal. Bound the loop even if the
        // child escapes the job. No external address or user data is involved.
        std::fs::write(
            path.join("fixture.cmd"),
            concat!(
                "@echo off\r\necho ready>ready.txt\r\n",
                "for /L %%i in (1,1,5) do (\r\n",
                "  if exist release.txt (echo leaked>late.txt & exit /b 0)\r\n",
                "  %SystemRoot%\\System32\\ping.exe -n 2 127.0.0.1 >nul\r\n",
                ")\r\n"
            ),
        )?;
        let cancel = CancellationToken::new();
        let signal = async {
            for _ in 0..200 {
                if path.join("ready.txt").is_file() {
                    cancel.cancel();
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            false
        };
        let (result, started) = tokio::join!(
            Policy::default().run(
                path,
                "cmd.exe /D /C fixture.cmd",
                Duration::from_secs(10),
                &cancel
            ),
            signal
        );
        ensure!(
            started && result.error.is_none() && result.cancelled && !result.timed_out,
            "{result:?}"
        );
        std::fs::write(path.join("release.txt"), "")?;
        tokio::time::sleep(Duration::from_millis(1300)).await;
        ensure!(
            result.duration_ms < 4500 && !path.join("late.txt").exists(),
            "child outlived job: {result:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn windows_isolation_enforces_profile_and_never_changes_original() -> Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("source.txt"), "fixture")?;
        let outside = tempfile::tempdir()?;
        let sibling = outside.path().join("sibling.txt");
        std::fs::write(&sibling, "unchanged")?;
        let target = sibling.to_str().context("non-Unicode fixture path")?;
        ensure!(
            !target.contains(['"', '%', '!', '\n', '\r']),
            "unsupported fixture path"
        );
        let script = format!(r#"echo changed > "{target}""#);
        for profile in [Profile::Devbox, Profile::Strict, Profile::ReadOnly] {
            let p = Policy {
                isolate: true,
                profile,
                ..Policy::default()
            };
            let token = CancellationToken::new();
            let read = p
                .run(
                    root.path(),
                    "type source.txt",
                    Duration::from_secs(30),
                    &token,
                )
                .await;
            ensure!(read.passed() && read.output.contains("fixture"), "{read:?}");
            let write = p
                .run(
                    root.path(),
                    "echo hello > output.txt",
                    Duration::from_secs(30),
                    &token,
                )
                .await;
            ensure!(
                write.error.is_none() && write.passed() == (profile == Profile::Devbox),
                "{write:?}"
            );
            assert!(!root.path().join("output.txt").exists());
            let denied = p
                .run(root.path(), &script, Duration::from_secs(30), &token)
                .await;
            ensure!(
                denied.error.is_none()
                    && denied.exit_code.is_some_and(|n| n != 0)
                    && !denied.timed_out
                    && !denied.cancelled,
                "{denied:?}"
            );
            assert_eq!(std::fs::read_to_string(&sibling)?, "unchanged");
        }
        Ok(())
    }
}
