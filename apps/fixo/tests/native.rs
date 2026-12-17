//! Full native executable with deterministic HTTP responses, real files and processes.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

fn cli(root: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_fixo-rs"));
    c.current_dir(root)
        .env("FIXO_HOME", root.join(".state"))
        .env_remove("FIXO_API_URL")
        .env_remove("FIXO_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("FIXO_PROVIDER")
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1");
    c
}
fn run(c: &mut Command, want: i32) -> Result<Value> {
    let out = c.arg("--json").output()?;
    ensure!(
        out.status.code() == Some(want),
        "got {:?} instead of {want}: {} {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}
fn reply(name: &str, args: Value) -> Value {
    json!({"choices":[{"message":{"content":"","tool_calls":[{"id":"call1","type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]})
}
fn message(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}]})
}
fn serve(responses: Vec<Value>) -> Result<(String, thread::JoinHandle<Result<()>>)> {
    let server = TcpListener::bind("127.0.0.1:0")?;
    server.set_nonblocking(true)?;
    let addr = server.local_addr()?;
    let worker = thread::spawn(move || {
        for response in responses {
            let deadline = Instant::now() + Duration::from_secs(8);
            let (mut client, _) = loop {
                match server.accept() {
                    Ok(pair) => break pair,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            client.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = BufReader::new(&client);
            let mut line = String::new();
            let mut len = 0;
            reader.read_line(&mut line)?;
            ensure!(
                line.starts_with("POST /v1/chat/completions "),
                "unexpected request"
            );
            loop {
                line.clear();
                ensure!(reader.read_line(&mut line)? > 0, "unexpected eof");
                if line.trim().is_empty() {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse::<usize>()?
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body)?;
            let req: Value = serde_json::from_slice(&body)?;
            ensure!(req["model"] == "test", "wrong model");
            let data = response.to_string();
            write!(
                client,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                data.len(),
                data
            )?;
        }
        Ok(())
    });
    Ok((format!("http://{addr}/v1"), worker))
}
fn agent(root: &Path, responses: Vec<Value>, args: &[&str], exit: i32) -> Result<Value> {
    let (endpoint, server) = serve(responses)?;
    let result = run(
        cli(root)
            .env("FIXO_API_URL", endpoint)
            .args(["--model", "test"])
            .args(args),
        exit,
    )?;
    server
        .join()
        .map_err(|_| anyhow::anyhow!("fixture server failed"))??;
    Ok(result)
}
fn fail() -> &'static str {
    if cfg!(windows) { "exit /b 1" } else { "exit 1" }
}
fn pass() -> &'static str {
    if cfg!(windows) { "exit /b 0" } else { "exit 0" }
}
#[test]
fn native_startup_does_not_write_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    for flag in ["--help", "--version", "doctor"] {
        let out = cli(root.path()).env("PATH", "").arg(flag).output()?;
        assert!(out.status.success());
    }
    assert!(!root.path().join(".state").exists());
    Ok(())
}
#[test]
fn no_action_is_incomplete_but_chat_can_finish() -> Result<()> {
    let t = tempfile::tempdir()?;
    let v = agent(t.path(), vec![message("finished")], &["Add a note"], 1)?;
    assert_eq!(v["status"], "incomplete: no action taken");
    let a = agent(t.path(), vec![message("4")], &["What is 2+2?"], 0)?;
    assert_eq!(a["status"], "done");
    Ok(())
}
#[test]
fn verification_controls_and_undo() -> Result<()> {
    for (checks, expected) in [
        (vec![], 1),
        (vec![fail()], 1),
        (vec![pass(), fail()], 1),
        (vec![pass()], 0),
    ] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let mut args = vec!["--allow-edit", "note.txt"];
        for check in &checks {
            args.extend(["--check", check]);
        }
        args.push("Change note.txt");
        let v = agent(
            root,
            vec![
                reply("write_file", json!({"path":"note.txt","content":"test"})),
                message("Finished"),
            ],
            &args,
            expected,
        )?;
        assert_eq!(
            v["result"]["checks"].as_array().context("checks")?.len(),
            checks.len()
        );
        assert_eq!(fs::read_to_string(root.join("note.txt"))?, "test");
        if checks.is_empty() {
            assert_eq!(v["status"], "incomplete: unverified");
        }
        if checks.contains(&fail()) {
            assert_eq!(v["status"], "incomplete: verification failed");
        }
        let id = v["result"]["session_id"].as_str().context("session")?;
        run(cli(root).args(["undo", id]), 0)?;
        assert!(!root.join("note.txt").exists());
    }
    Ok(())
}
#[test]
fn plan_requires_evidence_and_a_saved_revision() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("src.ts"), "let x=1")?;
    let task = ["/plan update src.ts"];
    let read = reply("read_file", json!({"path":"src.ts"}));
    let invalid = agent(
        root,
        vec![read.clone(), message("What should change?")],
        &task,
        1,
    )?;
    assert_eq!(invalid["status"], "incomplete: needs input");
    run(cli(root).arg("/view-plan"), 1)?;
    let valid = agent(
        root,
        vec![read, message("## Phase 1 — Change\n- [ ] Update src.ts")],
        &task,
        0,
    )?;
    assert_eq!(valid["status"], "plan-only");
    let saved = run(cli(root).arg("/view-plan"), 0)?;
    assert_eq!(saved["data"]["revision"], 1);
    assert_eq!(fs::read_to_string(root.join("src.ts"))?, "let x=1");
    Ok(())
}
#[test]
fn check_credentials_are_redacted_and_no_terminal_codes_on_pipes() -> Result<()> {
    let t = tempfile::tempdir()?;
    let out = cli(t.path())
        .args(["verify", "--jsonl", "--check", "echo sk-1234567890"])
        .output()?;
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout)?;
    assert!(!text.contains("1234567890") && !text.contains('\u{1b}'));
    for line in text.lines() {
        let _: Value = serde_json::from_str(line)?;
    }
    Ok(())
}
#[test]
fn check_detects_source_drift() -> Result<()> {
    let t = tempfile::tempdir()?;
    let value = run(
        cli(t.path()).args(["verify", "--check", "echo edited > source.txt"]),
        1,
    )?;
    assert_eq!(value["result"]["verification"], "stale");
    assert_eq!(value["result"]["outcome"], "checked");
    Ok(())
}
#[test]
fn failed_action_cannot_be_hidden_by_an_unrelated_read() -> Result<()> {
    let t = tempfile::tempdir()?;
    let denied = reply(
        "write_file",
        json!({"path":"secret.txt","content":"denied"}),
    );
    let mut read = reply("list_dir", json!({"path":"."}));
    read["choices"][0]["message"]["tool_calls"][0]["id"] = json!("call2");
    let v = agent(
        t.path(),
        vec![denied, read, message("Finished")],
        &["Please inspect the directory"],
        1,
    )?;
    assert_eq!(v["status"], "incomplete: tool failed");
    assert!(!t.path().join("secret.txt").exists());
    Ok(())
}
