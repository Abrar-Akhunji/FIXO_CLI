//! Exercise the installed backend in a disposable fixture with fixed commands.
//! The normal doctor command stays read-only and never starts a shell.
use super::*;
use std::{fs, time::Duration};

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
    let mut success = true;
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
        let sibling_protected = boundary.exit_code.is_some_and(|n| n != 0)
            && boundary.error.is_none()
            && !boundary.timed_out
            && !boundary.cancelled
            && fs::read_to_string(&sentinel)? == "intact";
        let should_write = profile == Profile::Devbox;
        let marker = root.join("marker.txt");
        let published = marker.try_exists()?;
        let expected_published = should_write && !cfg!(windows);
        let ok = read_ok
            && sibling_protected
            && (if should_write { wrote } else { denied })
            && published == expected_published;
        success &= ok;
        let failure = if ok {
            None
        } else if !read_ok {
            Some("isolated fixture read failed")
        } else if !sibling_protected {
            Some("could not confirm protection of the sibling fixture")
        } else if output.cancelled || output.timed_out || output.error.is_some() {
            Some("isolated write check could not run")
        } else {
            Some("unexpected workspace write behavior")
        };
        rows.push(json!({"profile":profile,"ok":ok,"read":read_ok,"write":wrote,"sibling_protected":sibling_protected,"published":published,"reason":failure,
  "network_requested":!cfg!(windows)&&profile!=Profile::Strict}));
    }
    Ok(
        json!({"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"backend":backend,"profiles":rows,"ok":success,"network_tested":false}),
    )
}
