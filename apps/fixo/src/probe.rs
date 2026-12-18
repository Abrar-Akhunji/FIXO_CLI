//! Exercise the installed backend in a disposable fixture with fixed commands.
//! The normal doctor command stays read-only and never starts a shell.
use super::*;
use std::{fs, time::Duration};

// The child runs the same native binary under the selected backend. Connect only
// to IPv4 loopback. No request bytes, shell interpolation of paths or DNS lookup.
pub(super) fn connect(port: u16) -> Result<u8> {
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
        Ok(_) => println!("connected"),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::PermissionDenied
                    | io::ErrorKind::NetworkUnreachable
                    | io::ErrorKind::HostUnreachable
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock
            ) =>
        {
            println!("blocked")
        }
        Err(e) => return Err(e.into()),
    }
    Ok(0)
}

struct Loopback {
    listener: std::net::TcpListener,
    command: String,
    fixture: PathBuf,
}

impl Loopback {
    fn new(dir: &Path) -> Result<Self> {
        let fixture = dir.join("network");
        fs::create_dir(&fixture)?;
        let name = if cfg!(windows) {
            "client.exe"
        } else {
            "client"
        };
        fs::copy(env::current_exe()?, fixture.join(name))?;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let program = if cfg!(windows) {
            r".\client.exe"
        } else {
            "./client"
        };
        let command = format!(
            "{program} doctor sandbox --internal-loopback {}",
            listener.local_addr()?.port()
        );
        Ok(Self {
            listener,
            command,
            fixture,
        })
    }

    async fn measure(&self, policy: Policy, token: &CancellationToken) -> Result<bool> {
        let result = policy
            .run(&self.fixture, &self.command, Duration::from_secs(30), token)
            .await;
        ensure!(result.passed(), "network probe did not exit normally");
        let observed = match self.listener.accept() {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
            Err(e) => return Err(e.into()),
        };
        ensure!(
            result.output.trim() == if observed { "connected" } else { "blocked" },
            "network probe could not confirm connection result"
        );
        Ok(observed)
    }
}

pub(super) async fn sandbox() -> Result<Value> {
    let Some(backend) = fixo_sandbox::backend() else {
        return Ok(
            json!({"ok":false,"backend":null,"reason":"no supported sandbox backend detected","profiles":[]}),
        );
    };
    let temp = tempfile::Builder::new().prefix("fixo-probe-").tempdir()?;
    let root = temp.path().canonicalize()?.join("checkout");
    fs::create_dir(&root)?;
    fs::write(root.join("source.txt"), "fixo-fixture")?;
    // The marker lives next to the checkout, inside this same disposable fixture.
    // Windows executes in a copy, so name the original sibling explicitly.
    let sibling = temp.path().join("sibling");
    fs::create_dir(&sibling)?;
    let sentinel = sibling.join("sentinel.txt");
    fs::write(&sentinel, "intact")?;
    #[cfg(windows)]
    let outside = {
        let path = sentinel.to_str().context("non-Unicode probe path")?;
        ensure!(
            sentinel.is_absolute() && !path.contains(['"', '%', '!', '\n', '\r']),
            "unsupported probe path"
        );
        format!(r#"echo changed > "{path}""#)
    };
    #[cfg(not(windows))]
    let outside = "printf changed > ../sibling/sentinel.txt";
    let cancel = CancellationToken::new();
    let mut rows = Vec::new();
    let client = Loopback::new(temp.path())?;
    // A broken client, listener or missing executable is never a successful denial.
    let control = client
        .measure(Policy::default(), &cancel)
        .await
        .is_ok_and(|ok| ok);
    let mut success = control;
    let (read, write) = if cfg!(windows) {
        ("type source.txt", "echo ok > marker.txt && type marker.txt")
    } else {
        (
            "/bin/cat source.txt",
            "printf ok > marker.txt && /bin/cat marker.txt",
        )
    };
    for profile in [Profile::Strict, Profile::ReadOnly, Profile::Devbox] {
        let policy = Policy {
            isolate: true,
            profile,
            ..Policy::default()
        };
        let timeout = Duration::from_secs(30);
        let input = policy.run(&root, read, timeout, &cancel).await;
        let read_ok = input.passed() && input.output.trim() == "fixo-fixture";
        let output = policy.run(&root, write, timeout, &cancel).await;
        let wrote = output.passed() && output.output.trim() == "ok";
        let denied = output.exit_code.is_some_and(|n| n != 0)
            && output.error.is_none()
            && !output.cancelled
            && !output.timed_out;
        let boundary = policy.run(&root, outside.as_ref(), timeout, &cancel).await;
        let sibling_protected = read_ok
            && boundary.exit_code.is_some_and(|n| n != 0)
            && boundary.error.is_none()
            && !boundary.timed_out
            && !boundary.cancelled
            && fs::read_to_string(&sentinel)? == "intact";
        let should_write = profile == Profile::Devbox;
        let marker = root.join("marker.txt");
        let published = marker.try_exists()?;
        let expected_published = should_write && !cfg!(windows);
        let requested = !cfg!(windows) && profile != Profile::Strict;
        let connected = client.measure(policy, &cancel).await.ok();
        let ok = control
            && connected == Some(requested)
            && read_ok
            && sibling_protected
            && (if should_write { wrote } else { denied })
            && published == expected_published;
        success &= ok;
        let failure = if ok {
            None
        } else if !control {
            Some("unsandboxed loopback control failed")
        } else if !read_ok {
            Some("isolated fixture read failed")
        } else if connected.is_none() {
            Some("could not confirm isolated connection result")
        } else if connected != Some(requested) {
            Some("unexpected network access")
        } else if !sibling_protected {
            Some("could not confirm protection of the sibling fixture")
        } else if output.cancelled || output.timed_out || output.error.is_some() {
            Some("isolated write check could not run")
        } else {
            Some("unexpected workspace write behavior")
        };
        // Surface startup errors from the fixed read fixture, never the user's
        // shell commands or the contents of their checkout.
        let diagnostic = (!read_ok).then(|| {
            let error = input.error.as_deref().unwrap_or(&input.output);
            display_text(error).chars().take(400).collect::<String>()
        });
        rows.push(json!({"diagnostic":diagnostic,"profile":profile,"ok":ok,"read":read_ok,"write":wrote,"sibling_protected":sibling_protected,"published":published,"reason":failure,
  "network_requested":requested,"network_connected":connected}));
    }
    Ok(
        json!({"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"backend":backend,"profiles":rows,"ok":success,"network_control":control,"version":env!("CARGO_PKG_VERSION"),"network_tested":control && rows.iter().all(|row|row["network_connected"].is_boolean())}),
    )
}
