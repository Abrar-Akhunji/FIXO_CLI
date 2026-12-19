//! Drive the actual binary with a pseudo terminal. No host terminal, external network,
//! credentials, or external test application is required.
#![cfg(any(target_os = "macos", target_os = "linux"))]
use anyhow::{Result, bail, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{Winsize, tcgetattr, tcsetwinsize},
};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    process::{Child, Command},
    time::{Duration, Instant},
};
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn receive(master: &mut File, expected: &str) -> Result<String> {
    receive_with_timeout(master, expected, Duration::from_secs(5))
}
fn receive_with_timeout(master: &mut File, expected: &str, timeout: Duration) -> Result<String> {
    let deadline = Instant::now() + timeout;
    let mut seen = vec![];
    // Ratatui can skip unchanged spaces with cursor movements. Decode the
    // rendered cells as well as checking the raw alternate-screen controls.
    let mut parser = vt100::Parser::new(26, 100, 0);
    while Instant::now() < deadline {
        let mut p = [PollFd::new(master, PollFlags::IN)];
        if poll(
            &mut p,
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 100_000_000,
            }),
        )? == 0
        {
            continue;
        }
        let mut buf = [0u8; 8192];
        let n = master.read(&mut buf)?;
        if n == 0 {
            break;
        }
        seen.extend_from_slice(&buf[..n]);
        parser.process(&buf[..n]);
        let rendered = parser.screen().contents();
        let raw = String::from_utf8_lossy(&seen);
        if raw.contains(expected) || rendered.contains(expected) {
            return Ok(format!("{raw}\n{rendered}"));
        }
    }
    bail!(
        "did not receive {expected:?}, last output {:?}",
        String::from_utf8_lossy(&seen[seen.len().saturating_sub(450)..])
    )
}
fn terminal_pair() -> Result<(File, File)> {
    let master = File::from(openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?);
    grantpt(&master)?;
    unlockpt(&master)?;
    let path = ptsname(&master, Vec::new())?;
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.to_str()?)?;
    tcsetwinsize(
        &slave,
        Winsize {
            ws_row: 26,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )?;
    Ok((master, slave))
}

#[test]
fn interactive_draft_and_home_shortcuts_require_deliberate_input() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut master, slave) = terminal_pair()?;
    let mut child = Process(
        Command::new(env!("CARGO_BIN_EXE_fixo-rs"))
            .current_dir(tmp.path())
            .env("FIXO_HOME", tmp.path().join(".state"))
            .env_remove("FIXO_API_URL")
            .env_remove("FIXO_API_KEY")
            .env_remove("FIXO_PROVIDER")
            .env_remove("FIXO_MODEL")
            .env("TERM", "xterm-256color")
            .env("FIXO_UI", "inline")
            .args(["-i", "/exit"])
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave)
            .spawn()?,
    );
    let draft = receive(&mut master, "/exit▏")?;
    ensure!(draft.contains("\x1b[?1049h"));
    master.write_all(b"\x15")?;
    // Synchronize on a changed cell. Alt+Enter is already visible with a draft.
    receive(&mut master, "Sessions")?;
    master.write_all(b"\x1bOP")?;
    receive(&mut master, "close")?;
    master.write_all(b"/exit\r")?;
    receive(&mut master, "/exit")?;
    master.write_all(b"\x15\x1bOQ")?;
    receive(&mut master, "close")?;
    master.write_all(b"openai\r")?;
    receive(&mut master, "Enter model ID")?;
    master.write_all(b"demo-model\r")?;
    receive(&mut master, "demo-model")?;
    master.write_all(b"\x1bOR")?;
    receive(&mut master, "close")?;
    master.write_all(b"\x1b")?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"\x1bOS")?;
    receive(&mut master, "close")?;
    master.write_all(b"plan\r")?;
    receive(&mut master, "PLAN")?;
    master.write_all(b"/clear\r")?;
    receive(&mut master, "Sessions")?;
    master.write_all(b"/\r")?;
    receive(&mut master, "close")?;
    master.write_all(b"/exit\r\r")?;
    receive(&mut master, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    Ok(())
}

#[test]
fn fullscreen_switches_buffers_cancels_picker_and_restores_terminal() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let backup = {
        let db = fixo_storage::Store::open(&root.join(".state"))?;
        db.begin_run(
            root,
            "fixture-parent",
            None,
            "test",
            &[fixo_core::Message::User {
                text: "remembered-content".into(),
            }],
        )?;
        db.snapshot(root, "fixture-parent", None, "Saved topic")?
    };
    let (mut master, slave) = terminal_pair()?;
    let before = tcgetattr(&slave)?;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fixo-rs"));
    let mut child = Process(
        cmd.current_dir(root)
            .env("FIXO_HOME", root.join(".state"))
            .env_remove("FIXO_UI")
            .env("TERM", "xterm-256color")
            .args(["--check", "sleep 10", "--save-history"])
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave.try_clone()?)
            .spawn()?,
    );
    let opening = receive(&mut master, "Alt+Enter")?;
    ensure!(opening.contains("\x1b[?1049h"), "missing alternate buffer");
    ensure!(
        opening.contains("Commands") && opening.contains("Sessions") && opening.contains("██████")
    );
    master.write_all(b"/provi\t\r")?;
    receive(&mut master, "openai")?;
    master.write_all(b"\x12")?;
    let picker = receive(&mut master, "close")?;
    ensure!(
        picker.contains("Prompt") && picker.contains("history"),
        "wrong picker"
    );
    master.write_all(b"\x1b")?;
    receive(&mut master, "Alt+Enter")?;
    // A differential terminal renderer may emit a label in multiple cursor
    // moves. Synchronize on the picker footer, then check state in storage.
    // Start a draft, browse history and return to the original cursor.
    // Ctrl+W removes the placeholder without erasing the rest of the draft.
    master.write_all(b"/remember history-draft extra\x17\x1b[A\x1b[B\r")?;
    receive(&mut master, "locally")?;
    master.write_all(b"/session\r")?;
    receive(&mut master, "close")?;
    master.write_all(b"\rsaved\r")?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"/session\r")?;
    receive(&mut master, "close")?;
    master.write_all(b"rename\r")?;
    receive(&mut master, "/rename")?;
    master.write_all(b"Revised\r")?;
    receive(&mut master, "Renamed")?;
    master.write_all(b"/session\r")?;
    receive(&mut master, "close")?;
    master.write_all(b"delete\rrevised\r")?;
    receive(&mut master, "permanently")?;
    master.write_all(b"\r")?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"/sessions\r")?;
    receive(&mut master, "close")?;
    master.write_all(b"\x1b")?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"\x1b[200~/remember pty-note\x1b[201~")?;
    receive(&mut master, "pty-note")?;
    master.write_all(b"\r")?;
    receive(&mut master, "locally")?;
    master.write_all(b"/pastes\r")?;
    receive(&mut master, "bytes")?;
    master.write_all(b"/view 1\r")?;
    // Ratatui can render spaces by moving the cursor between words.
    receive(&mut master, "#1")?;
    master.write_all(b"/edit 1\r")?;
    receive(&mut master, "composer")?;
    master.write_all(b"-edited\r")?;
    receive(&mut master, "locally")?;
    master.write_all(b"/theme\r")?;
    receive(&mut master, "contrast")?;
    master.write_all(b"/variant\r")?;
    receive(&mut master, "Dark")?;
    master.write_all(b"/new\r/pastes\r")?;
    receive(&mut master, "attachments")?;
    master.write_all(b"/test\r")?;
    receive(&mut master, "Verifying")?;
    master.write_all(b"\x1b")?;
    receive(&mut master, "cancelled")?;
    master.write_all(b"/exit\r")?;
    receive(&mut master, "\x1b[?1049l")?;
    let start = Instant::now();
    while child.0.try_wait()?.is_none() {
        ensure!(
            start.elapsed() < Duration::from_secs(3),
            "terminal did not exit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    ensure!(child.0.wait()?.success(), "nonzero exit");
    let db = fixo_storage::Store::open(&root.join(".state"))?;
    let key = format!(
        "history-{}",
        fixo_workspace::digest(root.canonicalize()?.as_os_str().as_encoded_bytes())
    );
    assert_eq!(db.session(root, "Revised")?.0, backup);
    // The CLI resolves current_dir before computing the v1 memory key.
    let notes = db.memory(&root.canonicalize()?)?;
    assert!(
        notes.iter().any(|note| note == "pty-note-edited"),
        "{notes:?}"
    );
    assert!(
        notes.iter().any(|note| note == "history-draft"),
        "{notes:?}"
    );
    let history = db.preference(&key)?.to_string();
    ensure!(
        history.contains("/providers")
            && history.contains("/sessions")
            && !history.contains("pty-note"),
        "{history}"
    );
    let after = tcgetattr(&slave)?;
    assert_eq!(before.local_modes, after.local_modes);
    assert_eq!(before.input_modes, after.input_modes);
    Ok(())
}
mod common;

fn isolated_terminal(
    root: &std::path::Path,
    args: &[&str],
    endpoint: Option<&str>,
) -> Result<(File, Process)> {
    let (master, slave) = terminal_pair()?;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fixo-rs"));
    cmd.current_dir(root)
        .args(args)
        .env("FIXO_HOME", root.join(".state"))
        .env_remove("FIXO_API_URL")
        .env_remove("FIXO_API_KEY")
        .env_remove("FIXO_PROVIDER")
        .env_remove("FIXO_MODEL")
        .env_remove("FIXO_UI")
        .env("NO_PROXY", "127.0.0.1")
        .env("TERM", "xterm-256color");
    if let Some(endpoint) = endpoint {
        cmd.env("FIXO_API_URL", endpoint);
    }
    Ok((
        master,
        Process(
            cmd.stdin(slave.try_clone()?)
                .stdout(slave.try_clone()?)
                .stderr(slave)
                .spawn()?,
        ),
    ))
}

#[test]
fn palette_search_sidebar_and_keyboard_navigation_keep_the_draft() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut master, mut child) = isolated_terminal(tmp.path(), &[], None)?;
    receive(&mut master, "Commands")?;
    master.write_all(b"unfinished-prompt\x10")?;
    receive(&mut master, "Switch model")?;
    master.write_all(b"\x1b")?;
    receive(&mut master, "unfinished-prompt")?;
    master.write_all(b"\x1b[Z")?;
    receive(&mut master, "PLAN")?;
    master.write_all(b"\x15\x18b")?;
    receive(&mut master, "SESSION")?;
    // Closing the panel can leave the footer unchanged. Synchronize
    // with the subsequent command result instead of the footer.
    master.write_all(b"\x02/index\r")?;
    receive(&mut master, "reparsed")?;
    master.write_all(b"\x06")?;
    receive(&mut master, "Find in conversation")?;
    master.write_all(b"reparsed\r")?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"/settings\r")?;
    receive(&mut master, "Reduced motion")?;
    master.write_all(b"reduced\r\x1b")?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"\x11")?;
    receive(&mut master, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    let db = fixo_storage::Store::open(&tmp.path().join(".state"))?;
    ensure!(db.preference("terminal-appearance")?[2] == true);
    Ok(())
}

#[test]
fn only_explicit_file_completion_attaches_content_for_one_turn() -> Result<()> {
    use common::{message, serve};
    let tmp = tempfile::tempdir()?;
    std::fs::write(
        tmp.path().join("example.rs"),
        "fn visible_to_local_fixture() {}",
    )?;
    let mut one = message("attached-successfully");
    one["_required_text"] = serde_json::json!("visible_to_local_fixture");
    let mut two = message("cleared-successfully");
    two["_exclude_text"] = serde_json::json!("visible_to_local_fixture");
    let (url, server) = serve(vec![one, two])?;
    let (mut master, mut child) = isolated_terminal(
        tmp.path(),
        &["--provider", "openai", "--model", "test"],
        Some(&url),
    )?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"Review @ex")?;
    receive(&mut master, "example.rs")?;
    master.write_all(b"\t")?;
    receive(&mut master, "detach")?;
    master.write_all(b"\r")?;
    receive(&mut master, "attached-successfully")?;
    master.write_all(b"/new\r")?;
    receive(&mut master, "██████")?;
    master.write_all(b"\x1b[200~Review @example.rs\x1b[201~\r")?;
    receive(&mut master, "cleared-successfully")?;
    master.write_all(b"/exit\r")?;
    receive(&mut master, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    server
        .join()
        .map_err(|_| anyhow::anyhow!("fixture failed"))??;
    Ok(())
}

#[test]
fn accessible_mode_uses_plain_lines_on_a_terminal() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut master, mut child) = isolated_terminal(tmp.path(), &["--accessible"], None)?;
    let start = receive(&mut master, "/help")?;
    ensure!(!start.contains('\x1b'));
    master.write_all(b"/start\r")?;
    receive(&mut master, "blank cancels")?;
    master.write_all(b"6\r")?;
    receive(&mut master, "trade-offs")?;
    master.write_all(b"1\r")?;
    let style = receive(&mut master, "Answer style · brief")?;
    ensure!(!style.contains('\x1b'));
    master.write_all(b"/connect openrouter\r")?;
    let choices = receive(&mut master, "blank cancels")?;
    ensure!(choices.contains("3. Use a key") && !choices.contains('\x1b'));
    master.write_all(b"3\r")?;
    receive(&mut master, "Input hidden")?;
    master.write_all(b"test-secret-only\r")?;
    let model = receive(&mut master, "manually")?;
    ensure!(!model.contains("test-secret-only") && !model.contains('\x1b'));
    master.write_all(b"1\rtest-model\r1\r")?;
    receive(&mut master, "expires")?;
    master.write_all(b"/connect status\r")?;
    receive(&mut master, "Key in memory")?;
    master.write_all(b"/index\r/exit\r")?;
    let report = receive(&mut master, "reparsed")?;
    ensure!(!report.contains('\x1b'));
    ensure!(child.0.wait()?.success());
    Ok(())
}

#[test]
fn connector_encrypts_unlocks_and_authenticates_after_restart() -> Result<()> {
    use common::{message, serve};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let auth = "authorization: bearer synthetic-secret";
    let catalog =
        serde_json::json!({"_slow_unlock":true,"_models":true,"_auth":auth,"data":[{"id":"test"}]});
    let mut chat = message("credential-confirmed");
    chat["_slow_unlock"] = true.into();
    chat["_auth"] = auth.into();
    let (url, server) = serve(vec![catalog.clone(), catalog.clone(), catalog, chat])?;
    let (mut m, mut child) = isolated_terminal(root, &[], None)?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"/connector add\r")?;
    receive(&mut m, "Provider ID")?;
    m.write_all(b"local-test\r")?;
    receive(&mut m, "Base URL")?;
    m.write_all(format!("{url}\r").as_bytes())?;
    receive(&mut m, "protocol")?;
    m.write_all(b"\r")?;
    receive(&mut m, "Register")?;
    m.write_all(b"\r")?;
    receive(&mut m, "Access")?;
    m.write_all(b"encrypt\r")?;
    receive(&mut m, "hidden")?;
    m.write_all(b"\x1b[200~synthetic-secret\x1b[201~\r")?;
    let output = receive(&mut m, "manually")?;
    ensure!(!output.contains("synthetic-secret"));
    m.write_all(b"\x1b[B\r")?;
    receive(&mut m, "live catalog")?;
    m.write_all(b"\r")?;
    receive(&mut m, "defaults")?;
    m.write_all(b"test\r")?;
    receive(&mut m, "reachable")?;
    m.write_all(b"\r")?;
    receive(&mut m, "defaults")?;
    m.write_all(b"\x1b[B\r")?;
    receive(&mut m, "Create passphrase")?;
    m.write_all(b"sample phrase for tests\r")?;
    let out = receive(&mut m, "onfirm")?;
    ensure!(!out.contains("sample phrase"));
    m.write_all(b"sample phrase for tests\r")?;
    receive_with_timeout(&mut m, "Defaults saved", Duration::from_secs(25))?;
    m.write_all(b"\x11")?;
    receive(&mut m, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());

    let (mut m, mut child) = isolated_terminal(root, &[], None)?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"/connect status\r")?;
    receive(&mut m, "locked")?;
    m.write_all(b"/connect test\r")?;
    receive(&mut m, "cancel")?;
    m.write_all(b"sample phrase for tests\r")?;
    receive_with_timeout(&mut m, "reachable", Duration::from_secs(25))?;
    m.write_all(b"/lock\r")?;
    receive(&mut m, "cleared")?;
    m.write_all(b"answer now\r")?;
    receive(&mut m, "cancel")?;
    m.write_all(b"sample phrase for tests\r")?;
    receive_with_timeout(&mut m, "credential-confirmed", Duration::from_secs(25))?;
    m.write_all(b"\x11")?;
    receive(&mut m, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    server
        .join()
        .map_err(|_| anyhow::anyhow!("local server failed"))??;
    let home = root.join(".state");
    let data = std::fs::read(home.join("v2/state.db"))?;
    for pattern in ["synthetic-secret", "sample phrase for tests"] {
        ensure!(!data.windows(pattern.len()).any(|s| s == pattern.as_bytes()));
    }
    let out = Command::new(env!("CARGO_BIN_EXE_fixo-rs"))
        .current_dir(root)
        .env("FIXO_HOME", &home)
        .args([
            "provider",
            "forget-local",
            "local-test",
            "confirm",
            "--json",
        ])
        .output()?;
    ensure!(out.status.success());
    ensure!(fixo_storage::Store::open(&home)?.preference("default_provider")?["model"] == "test");
    Ok(())
}

#[test]
fn connector_cancel_does_not_persist_and_temporary_key_expires() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut m, mut child) = isolated_terminal(tmp.path(), &[], None)?;
    receive(&mut m, "Alt+Enter")?;
    for cancel in [true, false] {
        m.write_all(b"/connect openrouter\r")?;
        receive(&mut m, "Access")?;
        m.write_all(if cancel { b"encrypt\r" } else { b"session\r" })?;
        receive(&mut m, "hidden")?;
        m.write_all(b"temporary-secret\r\r")?;
        let out = receive(&mut m, "Keep API keys")?;
        ensure!(!out.contains("temporary-secret"));
        m.write_all(b"~recursive/flint-latest:free\r")?;
        receive(&mut m, "defaults")?;
        if cancel {
            m.write_all(b"\x1b")?;
            receive(&mut m, "Setup cancelled")?;
            ensure!(
                fixo_storage::Store::open(&tmp.path().join(".state"))?
                    .preference("default_provider")?
                    .is_null()
            );
        } else {
            m.write_all(b"\r")?;
            receive(&mut m, "expires")?;
            m.write_all(b"/model save\r")?;
            receive(&mut m, "Defaults saved")?;
        }
    }
    m.write_all(b"\x11")?;
    receive(&mut m, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    let db = fixo_storage::Store::open(&tmp.path().join(".state"))?;
    ensure!(!db.has_protected("openrouter")?);
    ensure!(db.preference("default_provider")?["model"] == "~recursive/flint-latest:free");
    Ok(())
}

#[test]
fn project_question_recovers_empty_scopes_in_the_terminal() -> Result<()> {
    use common::{message, reply, serve};
    use serde_json::json;
    let tmp = tempfile::tempdir()?;
    std::fs::write(
        tmp.path().join("README.md"),
        "# Pantry\nA tiny grocery price app.",
    )?;
    std::fs::write(tmp.path().join("tiny.rs"), "fn cheapest_store() {}")?;
    let mut search = reply(
        "search_code",
        json!({"path":"","literal":true,"query":"cheapest_store"}),
    );
    search["choices"][0]["message"]["tool_calls"][0]["id"] = json!("search2");
    search["_required_text"] = json!("tiny.rs");
    let mut done = message("Pantry compares grocery prices.");
    done["_required_text"] = json!("cheapest_store");
    done["_exclude_text"] = json!("Error: path outside");
    let (url, server) = serve(vec![reply("list_dir", json!({"path":""})), search, done])?;
    let (mut m, mut child) = isolated_terminal(
        tmp.path(),
        &["--provider", "groq", "--model", "test"],
        Some(&url),
    )?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"hey\r")?;
    receive(&mut m, "choose a task")?;
    m.write_all(b"can you explain me this project ?\r")?;
    let out = receive(&mut m, "grocery prices")?;
    ensure!(!out.contains("tool failed"));
    m.write_all(b"\x11")?;
    receive(&mut m, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    server
        .join()
        .map_err(|_| anyhow::anyhow!("project fixture"))??;
    Ok(())
}

#[test]
fn short_prompts_rate_limits_and_empty_undo_work_in_one_conversation() -> Result<()> {
    use common::{message, serve};
    use serde_json::json;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    std::fs::create_dir(root.join("src"))?;
    std::fs::write(root.join("src/main.rs"), "fn main(){compare_prices()}")?;
    std::fs::write(
        root.join("README.md"),
        "# Pantry\nCompare grocery prices from two CSV files and select the cheapest store for each product.",
    )?;
    let mut brief = message("Pantry compares prices.\nIt reads offers.\nStart in src/main.rs.");
    brief["_tools"] = json!([]);
    brief["_required_text"] = json!("compare_prices");
    let (url, worker) = serve(vec![
        brief,
        json!({"_http":429,"_retry_after":"36","_tools":["read_file","search_code","list_dir"],"_exclude_text":"Pantry compares prices.","_required_text":"compare_prices"}),
    ])?;
    let (mut m, mut child) =
        isolated_terminal(root, &["--provider", "groq", "--model", "test"], Some(&url))?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"explain me this repo in 3 line\r")?;
    receive(&mut m, "Pantry compares")?;
    m.write_all(b"hwts up bro\r")?;
    receive(&mut m, "Ready to keep")?;
    m.write_all(b"Can you identify three critical issues in this entire project and give it to me in three lines that I can easily understand as a non-tech person?\r")?;
    receive(&mut m, "HTTP 429")?;
    m.write_all(b"/retry\r")?;
    receive(&mut m, "Reattach")?;
    m.write_all(b"\r")?;
    receive(&mut m, "Draft kept.")?;
    m.write_all(b"\x03/undo\r")?;
    let out = receive(&mut m, "No tracked edits")?;
    ensure!(!out.contains("Query returned no rows"));
    m.write_all(b"\x11")?;
    ensure!(child.0.wait()?.success());
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("rate limit fixture"))??;
    ensure!(
        fixo_storage::Store::open(&root.join(".state"))?
            .list(root)?
            .len()
            == 2
    );
    Ok(())
}

#[test]
fn shift_selection_replaces_text_and_local_evidence_works_without_network() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    std::fs::write(
        tmp.path().join("demo.rs"),
        "// test\npub const SIZE: usize = 92;",
    )?;
    let (mut m, mut child) = isolated_terminal(
        tmp.path(),
        &["--provider", "groq", "--model", "test"],
        Some("http://127.0.0.1:1/v1"),
    )?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"Read demo.rs and return only the integer assigned to SIZEzz\x1b[1;2D\x1b[1;2D")?;
    receive(&mut m, "deselect")?;
    m.write_all(b".\r")?;
    receive(&mut m, "/evidence")?;
    m.write_all(b"/evidence\r")?;
    receive(&mut m, "demo.rs:2")?;
    m.write_all(b"\x11")?;
    ensure!(child.0.wait()?.success());
    Ok(())
}

#[test]
fn word_navigation_deletion_and_undo_submit_the_correct_draft() -> Result<()> {
    use common::{message, serve};
    let tmp = tempfile::tempdir()?;
    let mut response = message("edited-draft-received");
    response["_required_text"] = serde_json::json!("explain corrected");
    response["_exclude_text"] = serde_json::json!("typo");
    let (url, server) = serve(vec![response])?;
    let (mut m, mut child) = isolated_terminal(
        tmp.path(),
        &["--provider", "groq", "--model", "test"],
        Some(&url),
    )?;
    receive(&mut m, "Alt+Enter")?;
    // Alt+B, Alt+D, Ctrl+Z, Ctrl+Y, then type the replacement.
    m.write_all(b"explain typo\x1bb\x1bd\x1a\x19corrected\r")?;
    receive(&mut m, "edited-draft-received")?;
    m.write_all(b"\x11")?;
    ensure!(child.0.wait()?.success());
    server
        .join()
        .map_err(|_| anyhow::anyhow!("word edit fixture"))??;
    Ok(())
}

#[test]
fn accessible_stream_recovery_then_manual_buffered_mode() -> Result<()> {
    use common::{message, serve};
    use serde_json::json;
    let tmp = tempfile::tempdir()?;
    let mut answer = message("Recovered safely");
    answer["_expect_stream"] = json!(false);
    let mut buffered = message("Buffered answer");
    buffered["_expect_stream"] = json!(false);
    let (url, worker) = serve(vec![
        json!({"_stream":"data: {\"error\":{\"type\":\"server_error\"}}\n\n"}),
        answer,
        buffered,
    ])?;
    let (mut m, mut child) = isolated_terminal(
        tmp.path(),
        &["--accessible", "--provider", "groq", "--model", "test"],
        Some(&url),
    )?;
    receive(&mut m, "/help")?;
    m.write_all(b"Show the result\r")?;
    receive(&mut m, "Recovered safely")?;
    m.write_all(b"/stream\r")?;
    receive(&mut m, "blank cancels")?;
    m.write_all(b"3\r")?;
    receive(&mut m, "Streaming off")?;
    m.write_all(b"Show another result\r")?;
    receive(&mut m, "Buffered answer")?;
    m.write_all(b"/exit\r")?;
    ensure!(child.0.wait()?.success());
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("stream fixture"))??;
    Ok(())
}

#[test]
fn accessible_retry_requires_an_explicit_confirmation() -> Result<()> {
    use common::{message, serve};
    let tmp = tempfile::tempdir()?;
    let mut next = message("recovered-accessibly");
    next["_required_text"] = "previously failed".into();
    let (url, worker) = serve(vec![serde_json::json!({"_http":413}), next])?;
    let (mut m, mut child) = isolated_terminal(
        tmp.path(),
        &["--accessible", "--provider", "groq", "--model", "test"],
        Some(&url),
    )?;
    receive(&mut m, "/help")?;
    m.write_all(b"previously failed\r")?;
    receive(&mut m, "Use /retry")?;
    m.write_all(b"/retry\r")?;
    receive(&mut m, "Type send")?;
    m.write_all(b"\r/retry\r")?;
    receive(&mut m, "Type send")?;
    m.write_all(b"send\r")?;
    receive(&mut m, "recovered-accessibly")?;
    m.write_all(b"/exit\r")?;
    ensure!(child.0.wait()?.success());
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("accessible retry fixture"))??;
    Ok(())
}

#[test]
fn retry_restores_failed_text_for_review_without_replaying_actions() -> Result<()> {
    use common::{message, serve};
    let tmp = tempfile::tempdir()?;
    let (url, server) = serve(vec![
        serde_json::json!({"_http":413}),
        message("second-turn-ok"),
    ])?;
    let (mut m, mut child) = isolated_terminal(
        tmp.path(),
        &["--provider", "groq", "--model", "test"],
        Some(&url),
    )?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"Explain this directory\r")?;
    receive(&mut m, "Use /retry")?;
    m.write_all(b"/retry\r")?;
    receive(&mut m, "Reattach")?;
    m.write_all(b" briefly\r")?;
    receive(&mut m, "second-turn-ok")?;
    m.write_all(b"\x11")?;
    receive(&mut m, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    server
        .join()
        .map_err(|_| anyhow::anyhow!("retry fixture"))??;
    Ok(())
}

#[test]
fn guided_local_overview_and_answer_styles_work_without_provider() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    std::fs::write(
        tmp.path().join("README.md"),
        "# Pantry\nCompare cereal prices",
    )?;
    let (mut m, mut child) = isolated_terminal(tmp.path(), &[], None)?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"/start\r")?;
    receive(&mut m, "What would you like")?;
    m.write_all(b"\r")?;
    receive(&mut m, "cereal prices")?;
    m.write_all(b"/style\r")?;
    receive(&mut m, "trade-offs")?;
    m.write_all(b"detailed\r")?;
    receive(&mut m, "detailed")?;
    m.write_all(b"\x11")?;
    receive(&mut m, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    ensure!(
        fixo_storage::Store::open(&tmp.path().join(".state"))?.preference("reply_style")?
            == "detailed"
    );
    Ok(())
}

#[test]
fn guided_setup_restores_unsent_draft_and_saves_only_on_request() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut master, mut child) = isolated_terminal(tmp.path(), &[], None)?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"sample-draft\r")?;
    receive(&mut master, "1/4")?;
    // Enter keeps existing credentials, then chooses manual model entry.
    // The terminal sends only changed cells, so intermediate labels may be split.
    master.write_all(b"openai\r\r\r")?;
    receive(&mut master, "Keep API keys")?;
    master.write_all(b"demo-local\r")?;
    receive(&mut master, "session only")?;
    let db = fixo_storage::Store::open(&tmp.path().join(".state"))?;
    ensure!(db.preference("default_provider")?.is_null());
    master.write_all(b"\x1b[B\r")?;
    receive(&mut master, "sample-draft")?;
    ensure!(db.preference("default_provider")?["model"] == "demo-local");
    master.write_all(b"\x15\x1b[Z")?;
    receive(&mut master, "PLAN")?;
    master.write_all(b"/exit\r")?;
    receive(&mut master, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    Ok(())
}

#[test]
fn search_models_and_use_selection_for_a_real_turn() -> Result<()> {
    use common::{message, serve};
    let tmp = tempfile::tempdir()?;
    let (url, server) = serve(vec![
        serde_json::json!({"_models":true,"data":[{"id":"old-model"},{"id":"test"}]}),
        message("model-selected"),
    ])?;
    let (mut master, mut child) = isolated_terminal(
        tmp.path(),
        &["--provider", "openai", "--model", "old-model"],
        Some(&url),
    )?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"\x1b[15~")?;
    let picker = receive(&mut master, "close")?;
    ensure!(picker.contains("current") && picker.contains("test"));
    master.write_all(b"tes\r")?;
    receive(&mut master, "Alt+Enter")?;
    master.write_all(b"say hello\r")?;
    let reply = receive(&mut master, "model-selected")?;
    ensure!(reply.contains("You") && reply.contains("FIXO"));
    master.write_all(b"/exit\r")?;
    receive(&mut master, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    Ok(())
}

#[test]
fn accessible_edits_require_the_current_confirmation_and_preserve_terminal() -> Result<()> {
    use common::{message, reply, serve};
    use serde_json::json;
    for approve in [false, true] {
        let tmp = tempfile::tempdir()?;
        let (url, worker) = serve(vec![
            reply(
                "write_file",
                json!({"path":"note.txt","content":"new-note"}),
            ),
            message("finished"),
        ])?;
        let (mut m, mut child) = isolated_terminal(
            tmp.path(),
            &[
                "--accessible",
                "--check",
                "true",
                "--model",
                "test",
                "--provider",
                "openai",
            ],
            Some(&url),
        )?;
        receive(&mut m, "/help")?;
        m.write_all(b"create a file\r")?;
        let prompt = receive(&mut m, "Press Enter to deny.")?;
        ensure!(
            !prompt.contains('\x1b') && prompt.contains("note.txt") && prompt.contains("new-note")
        );
        let phrase = prompt
            .rsplit_once("Type approve ")
            .and_then(|(_, s)| s.split_whitespace().next())
            .ok_or_else(|| anyhow::anyhow!("missing prompt"))?;
        ensure!(!tmp.path().join("note.txt").exists());
        if approve {
            m.write_all(format!("approve {phrase}\r").as_bytes())?;
        } else {
            m.write_all(b"yes\r")?;
        }
        receive(&mut m, if approve { "finished" } else { "tool failed" })?;
        ensure!(tmp.path().join("note.txt").exists() == approve);
        m.write_all(b"/exit\r")?;
        ensure!(child.0.wait()?.success());
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("server failed"))??;
    }
    Ok(())
}

#[test]
fn side_question_never_joins_context_and_exports_follow_the_timeline() -> Result<()> {
    use common::{message, serve};
    use serde_json::json;
    let tmp = tempfile::tempdir()?;
    let mut aside = message("side-only-result");
    aside["_tools"] = json!([]);
    aside["_exclude_text"] = json!("only-in-main");
    aside["_required_text"] = json!("short side question");
    let mut next = message("second-answer");
    next["_exclude_text"] = json!("side-only-result");
    next["_required_text"] = json!("only-in-main");
    let (url, worker) = serve(vec![message("first-answer"), aside, next])?;
    let (mut m, mut child) = isolated_terminal(
        tmp.path(),
        &["--accessible", "--provider", "groq", "--model", "test"],
        Some(&url),
    )?;
    receive(&mut m, "/help")?;
    m.write_all(b"only-in-main\r")?;
    receive(&mut m, "first-answer")?;
    m.write_all(b"/btw short side question\r")?;
    receive(&mut m, "side-only-result")?;
    m.write_all(b"explain more\r")?;
    receive(&mut m, "second-answer")?;
    m.write_all(b"/export example.md\r")?;
    receive(&mut m, "Saved example.md")?;
    let exported = std::fs::read_to_string(tmp.path().join("example.md"))?;
    ensure!(
        exported.contains("first-answer")
            && exported.contains("second-answer")
            && !exported.contains("side")
    );
    m.write_all(b"/timeline\r")?;
    receive(&mut m, "blank cancels")?;
    m.write_all(b"2\r")?;
    receive(&mut m, "Branch after")?;
    m.write_all(b"2\r")?;
    receive(&mut m, "Branched conversation")?;
    m.write_all(b"/export example.md\r")?;
    receive(&mut m, "Cannot export")?;
    ensure!(std::fs::read_to_string(tmp.path().join("example.md"))? == exported);
    m.write_all(b"/export branch.md\r")?;
    receive(&mut m, "Saved branch.md")?;
    let branch = std::fs::read_to_string(tmp.path().join("branch.md"))?;
    ensure!(branch.contains("first-answer") && !branch.contains("second-answer"));
    m.write_all(b"/commands\r")?;
    receive(&mut m, "blank cancels")?;
    m.write_all(b"terminal-setup\r1\r")?;
    receive(&mut m, "Clipboard")?;
    m.write_all(b"/exit\r")?;
    ensure!(child.0.wait()?.success());
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("side question fixture"))??;
    Ok(())
}

#[test]
fn side_question_picker_returns_to_the_unsent_draft() -> Result<()> {
    use common::{message, serve};
    let tmp = tempfile::tempdir()?;
    let mut reply = message("separate-answer");
    reply["_exclude_text"] = serde_json::json!("unfinished");
    reply["_required_text"] = serde_json::json!("short question");
    let (url, worker) = serve(vec![reply])?;
    let (mut m, mut child) = isolated_terminal(
        tmp.path(),
        &["--provider", "groq", "--model", "test"],
        Some(&url),
    )?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"unfinished\x10")?;
    receive(&mut m, "close")?;
    m.write_all(b"/btw\r")?;
    receive(&mut m, "Side question")?;
    m.write_all(b"short question\r")?;
    receive(&mut m, "separate-answer")?;
    m.write_all(b"\x18s")?;
    receive(&mut m, "Draft saved")?;
    m.write_all(b"\x18r")?;
    receive(&mut m, "unfinished")?;
    m.write_all(b"\r")?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"\x11")?;
    receive(&mut m, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("side question fixture"))??;
    Ok(())
}

#[test]
fn stash_restore_and_edit_history_preserve_the_draft_without_submitting() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut m, mut child) = isolated_terminal(tmp.path(), &[], None)?;
    receive(&mut m, "Alt+Enter")?;
    m.write_all(b"waiting-draft")?;
    receive(&mut m, "draft")?;
    m.write_all(b"\x0c")?;
    let redrawn = receive(&mut m, "waiting-draft")?;
    ensure!(!redrawn.contains("\x1b[6n"));
    m.write_all(b"\x18s")?;
    receive(&mut m, "Draft saved")?;
    m.write_all(b"\x18r")?;
    receive(&mut m, "restore to composer")?;
    m.write_all(b"\r")?;
    receive(&mut m, "waiting-draft")?;
    m.write_all(b"\x1b[200~ added-text\x1b[201~")?;
    receive(&mut m, "added-text")?;
    m.write_all(b"\x1a\x19")?;
    receive(&mut m, "added-text")?;
    m.write_all(b"\x03/terminal-setup\r")?;
    receive(&mut m, "Clipboard")?;
    m.write_all(b"\x11")?;
    receive(&mut m, "\x1b[?1049l")?;
    ensure!(child.0.wait()?.success());
    ensure!(
        fixo_storage::Store::open(&tmp.path().join(".state"))?
            .list(tmp.path())?
            .is_empty()
    );
    Ok(())
}

#[test]
fn fullscreen_edits_require_deliberate_local_approval() -> Result<()> {
    use common::{message, reply, serve};
    use serde_json::json;
    for (keys, approved) in [
        (&b"\r"[..], false),
        (&b"\x1b[B\r"[..], true),
        (&b"\x1b[B\x1b[B\r"[..], true),
    ] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let mut edit = reply(
            "write_file",
            json!({"path":"review.txt","content":"controlled"}),
        );
        edit["choices"][0]["message"]["tool_calls"][0]["id"] = json!("edit2");
        edit["_required_text"] = json!("User selected option 2: Plain text");
        let (endpoint, server) = serve(vec![
            reply(
                "ask_user_question",
                json!({"question":"Choose the format","options":["Markdown","Plain text"]}),
            ),
            edit,
            message("finished"),
        ])?;
        let mut master = File::from(openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?);
        grantpt(&master)?;
        unlockpt(&master)?;
        let path = ptsname(&master, Vec::new())?;
        let slave = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.to_str()?)?;
        tcsetwinsize(
            &slave,
            Winsize {
                ws_row: 26,
                ws_col: 100,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )?;
        let mut child = Process(
            Command::new(env!("CARGO_BIN_EXE_fixo-rs"))
                .current_dir(root)
                .env("FIXO_HOME", root.join(".state"))
                .env_remove("FIXO_UI")
                .env_remove("FIXO_API_KEY")
                .env("FIXO_API_URL", endpoint)
                .env("NO_PROXY", "127.0.0.1")
                .env("TERM", "xterm-256color")
                .args(["--check", "true", "--model", "test", "--provider", "openai"])
                .stdin(slave.try_clone()?)
                .stdout(slave.try_clone()?)
                .stderr(slave.try_clone()?)
                .spawn()?,
        );
        receive(&mut master, "Alt+Enter")?;
        master.write_all(b"create a note\r")?;
        receive(&mut master, "Markdown")?;
        master.write_all(b"\x1b[B\r")?;
        let patch = receive(&mut master, "hunks")?;
        ensure!(patch.contains("review.txt") && patch.contains("+controlled"));
        ensure!(!root.join("review.txt").exists());
        master.write_all(keys)?;
        receive(
            &mut master,
            if approved { "finished" } else { "tool failed" },
        )?;
        ensure!(root.join("review.txt").exists() == approved);
        if approved {
            let original = std::fs::read(root.join("review.txt"))?;
            master.write_all(b"/undo\r")?;
            receive(&mut master, "Restored tracked edits")?;
            ensure!(!root.join("review.txt").exists());
            master.write_all(b"/redo\r")?;
            receive(&mut master, "Reapplied tracked edits")?;
            ensure!(std::fs::read(root.join("review.txt"))? == original);
        }
        master.write_all(b"/exit\r")?;
        receive(&mut master, "\x1b[?1049l")?;
        ensure!(child.0.wait()?.success());
        server
            .join()
            .map_err(|_| anyhow::anyhow!("fixture failed"))??;
    }
    Ok(())
}

#[test]
fn cancelling_credential_entry_does_not_echo_or_access_the_vault() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut master = File::from(openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?);
    grantpt(&master)?;
    unlockpt(&master)?;
    let path = ptsname(&master, Vec::new())?;
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.to_str()?)?;
    tcsetwinsize(
        &slave,
        Winsize {
            ws_row: 25,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )?;
    let before = tcgetattr(&slave)?;
    let mut child = Process(
        Command::new(env!("CARGO_BIN_EXE_fixo-rs"))
            .current_dir(temp.path())
            .env("FIXO_HOME", temp.path().join(".state"))
            .env("TERM", "xterm-256color")
            .args(["provider", "login", "openai"])
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave.try_clone()?)
            .spawn()?,
    );
    receive(&mut master, "hidden")?;
    master.write_all(b"\x1b[200~synthetic-value\n\x1b[201~\x1b")?;
    let output = receive(&mut master, "cancelled")?;
    assert!(!output.contains("synthetic-value"));
    assert!(!child.0.wait()?.success());
    assert_eq!(before.local_modes, tcgetattr(&slave)?.local_modes);
    Ok(())
}
