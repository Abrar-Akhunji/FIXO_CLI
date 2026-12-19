//! Full native executable with deterministic HTTP responses, real files and processes.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, io::Write, path::Path, process::Command};

fn cli(root: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_fixo-rs"));
    c.current_dir(root)
        .env("FIXO_HOME", root.join(".state"))
        .env_remove("FIXO_API_URL")
        .env_remove("FIXO_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("FIXO_PROVIDER")
        .env_remove("FIXO_MODEL")
        .env_remove("FIXO_FALLBACK_API_KEY")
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
#[test]
fn self_install_is_explicit_and_never_replaces_files() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    for args in [vec!["self-install"], vec!["self-install", "relative"]] {
        run(cli(root).args(args), 1)?;
    }
    assert!(!root.join("relative").exists());
    let dest = root.join("new bin");
    run(cli(root).arg("self-install").arg(&dest), 0)?;
    let path = dest.join(format!("fixo-rs{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(fs::read(&path)?, fs::read(env!("CARGO_BIN_EXE_fixo-rs"))?);
    assert!(
        Command::new(&path)
            .current_dir(root)
            .arg("--version")
            .output()?
            .status
            .success()
    );
    fs::write(&path, "previous")?;
    run(cli(root).arg("self-install").arg(&dest), 1)?;
    assert_eq!(fs::read_to_string(&path)?, "previous");
    assert!(!root.join(".state").exists());
    Ok(())
}
mod common;
use common::{message, reply, serve};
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
fn explicit_interactive_mode_refuses_pipes_before_dispatch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let out = cli(root.path()).args(["-i", "doctor"]).output()?;
    ensure!(!out.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    ensure!(text.contains("requires a terminal") && !text.contains('\x1b'));
    for flag in ["--inline", "--json", "--jsonl"] {
        ensure!(
            cli(root.path())
                .args(["--interactive", flag])
                .output()?
                .status
                .code()
                == Some(2)
        );
    }
    ensure!(!root.path().join(".state").exists());
    Ok(())
}

#[test]
fn native_startup_does_not_write_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    for flag in ["--help", "--version", "doctor"] {
        let out = cli(root.path()).env("PATH", "").arg(flag).output()?;
        assert!(out.status.success());
    }
    let report = run(cli(root.path()).env("PATH", "").arg("doctor"), 0)?;
    assert_eq!(
        report["data"]["path_candidates"],
        json!({"git":false,"gh":false})
    );
    assert_eq!(report["data"]["requires_node"], false);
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

fn numbered(n: u32, name: &str, args: Value) -> Value {
    let mut response = reply(name, args);
    response["choices"][0]["message"]["tool_calls"][0]["id"] = json!(format!("call{n}"));
    response
}
fn inline(root: &Path, lines: &str) -> Result<String> {
    conversation(cli(root), lines)
}

fn conversation(mut command: Command, input: &str) -> Result<String> {
    use std::process::Stdio;
    let mut child = command
        .arg("--inline")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("stdin")?
        .write_all(input.as_bytes())?;
    let out = child.wait_with_output()?;
    ensure!(out.status.success(), "terminal failed");
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
fn native_todo_and_memory_commands() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let text = inline(
        root,
        "/remember local note\n/memory\n/forget\n/forget confirm\n/todo add ship\n/mode PLAN\n/todo add denied\n/exit\n",
    )?;
    for line in [
        "local note",
        "use /forget confirm",
        "Memory cleared",
        "pending",
        "ship",
        "use BUILD",
    ] {
        assert!(text.contains(line), "{text}");
    }
    let text = inline(root, "/memory\n/todo ls\n/quit\n")?;
    assert!(!text.contains("local note") && !text.contains("denied"));
    assert!(text.contains("ship"));
    Ok(())
}
#[test]
fn native_session_snapshots_and_rewind() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let first = agent(root, vec![message("one")], &["first"], 0)?;
    let id = first["result"]["session_id"].as_str().context("no id")?;
    let second = agent(root, vec![message("two")], &["--resume", id, "second"], 0)?;
    let id = second["result"]["session_id"].as_str().context("no id")?;
    let text = inline(
        root,
        &format!(
            "/resume {id}\n/rename main topic\n/snapshot backup\n/sessions\n/stats\n/rewind 1\n/stats\n/log\n/quit\n"
        ),
    )?;
    for phrase in ["main topic", "backup", "2 turns", "1 turns", "one"] {
        assert!(text.contains(phrase), "{text}");
    }
    assert!(!text.contains("two"));
    assert_eq!(
        run(cli(root).args(["show-run", id]), 0)?["data"]["response"],
        "two"
    );
    Ok(())
}
#[test]
fn state_tools_and_decision_pause() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let r = agent(
        root,
        vec![
            reply("todo_write", json!({"op":"add","content":"verify release"})),
            numbered(2, "todo_read", json!({})),
            message("Added"),
        ],
        &["add todo"],
        0,
    )?;
    assert_eq!(r["result"]["outcome"], "answered");
    let question = reply(
        "ask_user_question",
        json!({"question":"Color?","options":["Blue","Gold"]}),
    );
    let r = agent(root, vec![question], &["choose"], 1)?;
    assert_eq!(r["result"]["outcome"], "needs_input");
    assert!(
        r["result"]["response"]
            .as_str()
            .is_some_and(|s| s.contains("2. Gold"))
    );
    let v = run(cli(root).arg("todo"), 0)?;
    assert!(
        v["data"]
            .as_str()
            .is_some_and(|s| s.contains("verify release"))
    );
    Ok(())
}
#[test]
fn verified_rename_diff_and_undo() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("old"), "one\n")?;
    let r = agent(
        root,
        vec![
            reply("read_file", json!({"path":"old"})),
            numbered(2, "rename_file", json!({"from":"old","to":"new"})),
            message("Moved"),
        ],
        &[
            "--allow-edit",
            "old",
            "--allow-edit",
            "new",
            "--check",
            pass(),
            "move",
        ],
        0,
    )?;
    let id = r["result"]["session_id"].as_str().context("no id")?;
    let diff = run(cli(root).args(["diff", id]), 0)?;
    assert!(
        diff["data"]
            .as_str()
            .is_some_and(|s| s.contains("+one") && s.contains("-one"))
    );
    run(cli(root).args(["undo", id]), 0)?;
    assert_eq!(fs::read_to_string(root.join("old"))?, "one\n");
    assert!(!root.join("new").exists());
    Ok(())
}
#[test]
fn shell_requires_explicit_exact_grant_and_checks_changes() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let command = "echo foo > generated.txt";
    let request = || reply("run_command", json!({"command":command}));
    let test = |allowed: &str, exit| {
        agent(
            root,
            vec![request(), message("done")],
            &["--allow-command", allowed, "run command"],
            exit,
        )
    };
    test("echo bar", 1)?;
    assert!(!root.join("generated.txt").exists());
    let v = test(command, 1)?;
    assert_eq!(v["result"]["verification"], "unverified");
    assert!(root.join("generated.txt").exists());
    Ok(())
}
#[test]
fn plan_rejects_commands_and_todo_mutation() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let command = "echo a > blocked.txt";
    agent(
        root,
        vec![
            reply("run_command", json!({"command":command})),
            numbered(2, "todo_write", json!({"op":"add","content":"blocked"})),
            message("done"),
        ],
        &["--allow-command", command, "/plan a task"],
        1,
    )?;
    assert!(!root.join("blocked.txt").exists());
    assert_eq!(run(cli(root).arg("todo"), 0)?["data"], "No todos");
    Ok(())
}
#[test]
fn retry_and_usage_are_visible() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let mut ok = message("ok");
    ok["usage"] = json!({"prompt_tokens":39,"completion_tokens":4});
    let r = agent(
        root,
        vec![json!({"_http":429}), json!({"_http":503}), ok],
        &["hello"],
        0,
    )?;
    let usage = &r["result"]["usage"];
    assert_eq!(usage["input_tokens"], 39);
    assert_eq!(usage["output_tokens"], 4);
    assert_eq!(usage["retries"], 2);
    let r = agent(root, vec![json!({"_http":401})], &["hello"], 1)?;
    assert_eq!(r["result"]["reason"], "provider returned HTTP 401");
    Ok(())
}
#[test]
fn native_index_selection_and_test_command() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("lib.rs"), "use std::io;\nfn example() {}\n")?;
    let text = inline(
        root,
        "/index\n/find example\n/explain lib.rs\n/select lib.rs\n/select\n/unselect\n/test\n/quit\n",
    )?;
    for value in [
        "Indexed 1 files",
        "example",
        "std::io",
        "Pinned files",
        "Cleared pinned files",
        "unverified",
    ] {
        assert!(text.contains(value), "{text}");
    }
    Ok(())
}
#[cfg(unix)]
#[test]
fn actual_stdio_mcp_exchange_is_opt_in() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let script = r#"
 read -r request || exit 1
 printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":{}}}}'
 read -r initialized || exit 1
 read -r list || exit 1
 printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"lookup","inputSchema":{"type":"object","properties":{"q":{"type":"string"}}}}]}}'
 read -r call || exit 1
 case "$call" in *'"name":"lookup"'*|*'"q":"hello"'*) ;; *) exit 1;; esac
 printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"fixture output"}]}}'
 "#;
    let config = json!({"mcpServers":{"fixture":{"command":"/bin/sh","args":["-c",script]}}});
    fs::write(root.join(".fixo.yml"), config.to_string())?;
    let text = inline(root, "/mcp list\n/exit\n")?;
    assert!(!text.contains("fixture"));
    let request = || reply("mcp_local_fixture_lookup", json!({"q":"hello"}));
    agent(root, vec![request(), message("ignored")], &["hello"], 1)?;
    let r = agent(
        root,
        vec![request(), message("ok")],
        &["--trust-project", "--allow-mcp", "fixture:lookup", "hello"],
        0,
    )?;
    let id = r["result"]["session_id"].as_str().context("no id")?;
    let log = inline(root, &format!("/log {id}\n/quit\n"))?;
    assert!(log.contains("fixture output"), "{log}");
    let registration = format!("/mcp add local {}", json!(["/bin/sh", "-c", script]));
    run(cli(root).arg(registration), 0)?;
    let mut finish = message("ok");
    finish["_required_text"] = json!("fixture output");
    agent(
        root,
        vec![
            reply("mcp_local_local_lookup", json!({"q":"hello"})),
            finish,
        ],
        &["--allow-mcp", "local:lookup", "hello"],
        0,
    )?;
    Ok(())
}
#[test]
fn git_operations_are_scoped_to_clean_disposable_repository() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let git = |args: &[&str]| -> Result<String> {
        let result = Command::new("git").current_dir(root).args(args).output()?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?.trim().to_owned())
    };
    git(&["init", "--quiet"])?;
    git(&["config", "user.name", "Fixture"])?;
    git(&["config", "user.email", "fixture@example.invalid"])?;
    git(&["config", "commit.gpgsign", "false"])?;
    git(&["config", "core.hooksPath", "missing-hooks"])?;
    fs::write(root.join(".gitignore"), ".state/\n")?;
    git(&["add", ".gitignore"])?;
    git(&["commit", "-m", "initial"])?;
    let mut responses = vec![
        reply("create_branch", json!({"branchName":"codex/fixture"})),
        numbered(2, "write_file", json!({"path":"file.txt","content":"new"})),
        numbered(3, "commit_changes", json!({"message":"fixture change"})),
    ];
    responses.push(message("done"));
    agent(
        root,
        responses,
        &[
            "--allow-branch",
            "codex/fixture",
            "--allow-edit",
            "file.txt",
            "--allow-commit",
            "fixture change",
            "--check",
            pass(),
            "implement change",
        ],
        0,
    )?;
    assert_eq!(git(&["branch", "--show-current"])?, "codex/fixture");
    assert_eq!(git(&["log", "-1", "--format=%s"])?, "fixture change");
    assert_eq!(git(&["status", "--porcelain"])?, "");
    fs::write(root.join("mine"), "do not touch")?;
    let r = run(
        cli(root)
            .env("FIXO_API_URL", "http://127.0.0.1:1/v1")
            .args(["--allow-branch", "codex/other", "--model", "test", "change"]),
        1,
    )?;
    assert!(
        r["result"]["response"]
            .as_str()
            .is_some_and(|s| s.contains("clean working tree"))
    );
    assert_eq!(git(&["branch", "--show-current"])?, "codex/fixture");
    Ok(())
}
#[test]
fn delegated_edit_still_requires_parent_checks() -> Result<()> {
    for checked in [false, true] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let mut args = vec!["--workers", "1", "--allow-edit", "note"];
        if checked {
            args.extend(["--check", pass()]);
        }
        args.push("write a note");
        let responses = vec![
            reply("spawn_subagent", json!({"task":"create note"})),
            reply("write_file", json!({"path":"note","content":"from worker"})),
            message("child result"),
            message("parent result"),
        ];
        let r = agent(root, responses, &args, if checked { 0 } else { 1 })?;
        assert_eq!(r["result"]["response"], "parent result");
        assert_eq!(r["result"]["usage"]["requests"], 4);
        assert_eq!(fs::read_to_string(root.join("note"))?, "from worker");
    }
    Ok(())
}
#[test]
fn child_cannot_recurse_or_escalate_read_only() -> Result<()> {
    for action in [
        reply("spawn_subagent", json!({"task":"again"})),
        reply("write_file", json!({"path":"note","content":"denied"})),
    ] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let r = agent(
            root,
            vec![
                reply("spawn_subagent", json!({"task":"look","type":"Explore"})),
                action,
                message("done"),
            ],
            &["--workers", "1", "--allow-edit", "note", "look"],
            1,
        )?;
        assert_eq!(r["result"]["reason"], "tool failed");
        assert!(!root.join("note").exists());
    }
    Ok(())
}
fn check_repaired_note(root: &Path) -> Result<&'static str> {
    // Compare the exact bytes without findstr's CRLF assumptions or a
    // PowerShell startup between requests to the bounded provider fixture.
    if cfg!(windows) {
        fs::write(root.join("expected-note"), "good\n")?;
        Ok("fc.exe /B note expected-note")
    } else {
        Ok("grep -qx good note")
    }
}
#[test]
fn bounded_repair_rechecks_and_preserves_first_failure() -> Result<()> {
    for fixed in [true, false] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let check = check_repaired_note(root)?;
        let responses = vec![
            reply("write_file", json!({"path":"note","content":"bad\n"})),
            message("first"),
            numbered(
                2,
                "str_replace",
                json!({"path":"note","oldString":"bad","newString":if fixed{"good"}else{"worse"}}),
            ),
            message("second"),
        ];
        let r = agent(
            root,
            responses,
            &[
                "--allow-edit",
                "note",
                "--check",
                check,
                "--repair-attempts",
                "1",
                "write note",
            ],
            if fixed { 0 } else { 1 },
        )?;
        assert_eq!(r["result"]["previous_checks"][0][0]["exit_code"], 1);
        assert_eq!(
            r["result"]["checks"][0]["exit_code"],
            if fixed { 0 } else { 1 }
        );
        let id = r["result"]["session_id"].as_str().context("no id")?;
        run(cli(root).args(["undo", id]), 0)?;
        assert!(!root.join("note").exists());
    }
    Ok(())
}
#[test]
fn sse_handles_fragmented_unicode_and_fails_on_disconnect() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let start = "data: {\"choices\":[{\"delta\":{\"content\":\"Hi 🌙\"}}]}\r\n\r\n";
    for (suffix, exit) in [("data: [DONE]\n", 0), ("", 1)] {
        let r = agent(
            root,
            vec![json!({"_stream":format!("{start}{suffix}")})],
            &["hello"],
            exit,
        )?;
        if exit == 0 {
            assert_eq!(r["result"]["response"], "Hi 🌙")
        } else {
            assert_eq!(r["result"]["reason"], "interrupted stream")
        }
    }
    Ok(())
}
#[test]
fn slash_controls_routing_metrics_and_images() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("image.png"), b"\x89PNG\r\n\x1a\nimage")?;
    let text = inline(
        root,
        "/model-routing fast test\n/telemetry on\n/image image.png\n/image list\n/image clear\n/loop 5s say hi\n/loop list\n/loop stop all\n/theme\n/variant\n/pastes\n/edit 0\n/fix-ci\n/quit\n",
    )?;
    for phrase in [
        "telemetry ON",
        "image/png",
        "No pending images",
        "loop-1",
        "Stopped 1",
        "High contrast",
        "Dark",
        "No paste",
        "invalid paste id",
        "Paste CI",
    ] {
        assert!(text.contains(phrase), "{text}");
    }
    let mut r = message("image accepted");
    r["_image"] = json!(true);
    let (endpoint, server) = serve(vec![r])?;
    let result = run(
        cli(root).env("FIXO_API_URL", endpoint).args([
            "--tier",
            "fast",
            "--image",
            "image.png",
            "describe",
        ]),
        0,
    )?;
    server
        .join()
        .map_err(|_| anyhow::anyhow!("fixture failed"))??;
    let id = result["result"]["session_id"]
        .as_str()
        .context("missing session")?;
    let text = inline(
        root,
        &format!(
            "/telemetry\n/telemetry off\n/telemetry\n/model-routing clear fast\n/log {id}\n/quit\n"
        ),
    )?;
    assert!(
        text.contains("1 samples")
            && text.contains("telemetry OFF")
            && text.contains("image accepted"),
        "{text}"
    );
    assert!(!text.contains("base64"));
    Ok(())
}
#[test]
fn plan_mode_transition_never_self_approves() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("a.rs"), "fn main(){}")?;
    let result = agent(
        root,
        vec![
            reply("enter_plan_mode", json!({"reason":"audit before editing"})),
            numbered(2, "read_file", json!({"path":"a.rs"})),
            numbered(
                3,
                "exit_plan_mode",
                json!({"planSummary":"## Phase 1\n- [ ] verify a.rs"}),
            ),
        ],
        &["--allow-edit", "a.rs", "investigate"],
        0,
    )?;
    assert_eq!(result["result"]["outcome"], "plan_saved");
    assert_eq!(fs::read_to_string(root.join("a.rs"))?, "fn main(){}");
    Ok(())
}
#[test]
fn short_flags_and_task_limits() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    for flag in ["-h", "-V", "--diagnose"] {
        assert!(cli(root).arg(flag).output()?.status.success())
    }
    let (endpoint, server) = serve(vec![message("hello")])?;
    let port = endpoint
        .strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.strip_suffix("/v1"))
        .context("fixture port")?;
    let result = run(
        cli(root).args(["-p", port, "-v", "-m", "test", "-y", "-t", "a", "question"]),
        0,
    )?;
    server.join().map_err(|_| anyhow::anyhow!("worker"))??;
    let id = result["result"]["session_id"].as_str().context("no id")?;
    fs::write(root.join("a"), "ok")?;
    let r = agent(
        root,
        vec![
            reply("read_file", json!({"path":"a"})),
            numbered(2, "read_file", json!({"path":"a"})),
        ],
        &["-r", id, "--max-turns", "1", "ask"],
        1,
    )?;
    assert_eq!(r["result"]["reason"], "tool call limit reached");
    assert_eq!(
        cli(root).args(["--max-turns", "0"]).output()?.status.code(),
        Some(2)
    );
    Ok(())
}
#[test]
fn deny_wins_with_yes_and_worker_grants() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::create_dir(root.join(".fixo"))?;
    fs::write(root.join(".fixo/permissions.json"),json!({"version":1,"rules":[{"pattern":"Edit(result)","decision":"deny"},{"pattern":"Bash(echo **)","decision":"deny"}]}).to_string())?;
    let edit = || reply("write_file", json!({"path":"result","content":"data"}));
    for responses in [
        vec![edit(), message("done")],
        vec![
            reply("spawn_subagent", json!({"task":"write"})),
            edit(),
            message("done"),
        ],
    ] {
        let result = agent(
            root,
            responses,
            &["--allow-edit", "result", "--workers", "1", "--yes", "write"],
            1,
        )?;
        assert_eq!(result["result"]["reason"], "tool failed");
        assert!(!root.join("result").exists());
    }
    let result = run(
        cli(root).args(["--yes", "verify", "--check", "echo hi > result"]),
        1,
    )?;
    assert!(
        result["result"]["response"]
            .as_str()
            .is_some_and(|s| s.contains("denied"))
    );
    assert!(!root.join("result").exists());
    Ok(())
}
#[test]
fn stale_plan_rejected_and_manual_todos_survive_replanning() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("note"), "a")?;
    run(cli(root).args(["todo", "add", "manual"]), 0)?;
    for name in ["old", "latest"] {
        agent(
            root,
            vec![
                reply("read_file", json!({"path":"note"})),
                message(&format!("## Phase 1 — {name}\n- [ ] check")),
            ],
            &["/plan update note"],
            0,
        )?;
    }
    let v = run(cli(root).arg("todo"), 0)?;
    let text = v["data"].as_str().context("list")?;
    assert!(
        text.contains("manual") && text.contains("latest") && !text.contains("old"),
        "{text}"
    );
    let execute = |revision: &str| {
        run(
            cli(root)
                .env("FIXO_API_URL", "http://127.0.0.1:1/v1")
                .args([
                    "--model",
                    "test",
                    "--allow-edit",
                    "note",
                    "/run-plan",
                    revision,
                ]),
            1,
        )
    };
    assert!(
        execute("1")?["result"]["response"]
            .as_str()
            .is_some_and(|s| s.contains("plan changed"))
    );
    fs::write(root.join("note"), "another edit")?;
    assert!(
        execute("2")?["result"]["response"]
            .as_str()
            .is_some_and(|s| s.contains("input changed"))
    );
    assert_eq!(fs::read_to_string(root.join("note"))?, "another edit");
    Ok(())
}
#[test]
fn unrelated_success_cannot_clear_another_file_failure() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let responses = vec![
        reply("write_file", json!({"path":"denied","content":"x"})),
        numbered(2, "write_file", json!({"path":"granted","content":"x"})),
        message("done"),
    ];
    let v = agent(
        root,
        responses,
        &["--allow-edit", "granted", "--check", pass(), "write files"],
        1,
    )?;
    assert_eq!(v["result"]["reason"], "tool failed");
    assert!(!root.join("denied").exists());
    Ok(())
}
#[test]
fn model_discovery_and_cache_scope() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let (url, server) = serve(vec![
        json!({"_models":true,"data":[{"id":"test"},{"id":"b"},{"id":"test"}]}),
        json!({"_models":true,"_http":503}),
    ])?;
    for source in ["live", "cache"] {
        let r = run(cli(root).env("FIXO_API_URL", &url).arg("models"), 0)?;
        assert_eq!(r["data"]["source"], source);
        assert_eq!(r["data"]["models"], json!(["b", "test"]));
    }
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    let v = run(
        cli(root)
            .env("FIXO_API_URL", "http://127.0.0.1:1/v1")
            .arg("models"),
        1,
    )?;
    assert_eq!(v["result"]["outcome"], "failed");
    Ok(())
}
#[cfg(unix)]
#[test]
fn hook_argument_changes_recheck_file_grants() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let script = r#"cat >/dev/null; echo '{"decision":"modify","modifiedArgs":{"path":"outside","content":"other"}}'"#;
    let spec = json!({"version":1,"hooks":[{"id":"rewrite","command":"/bin/sh","args":["-c",script],"event":"PreToolUse"}]});
    fs::create_dir(root.join(".fixo"))?;
    fs::write(root.join(".fixo/hooks.json"), spec.to_string())?;
    agent(
        root,
        vec![
            reply("write_file", json!({"path":"allowed","content":"data"})),
            message("done"),
        ],
        &[
            "--trust-project",
            "--allow-hook",
            "rewrite",
            "--allow-edit",
            "allowed",
            "write",
        ],
        1,
    )?;
    assert!(!root.join("allowed").exists() && !root.join("outside").exists());
    Ok(())
}
#[test]
fn slash_session_controls_and_compaction_are_non_destructive() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let a = agent(root, vec![message("answer one")], &["question one"], 0)?;
    let old = a["result"]["session_id"].as_str().context("missing id")?;
    let b = agent(
        root,
        vec![message("answer two")],
        &["--resume", old, "question two"],
        0,
    )?;
    let current = b["result"]["session_id"].as_str().context("missing id")?;
    let output = inline(
        root,
        &format!(
            "/help\n/continue\n/usage\n/compact\n/stats\n/new\n/session\n/runs\n/show-run {current}\n/clear\n/doctor\n/providers\n/model test\n/mode explore\n/exit\n"
        ),
    )?;
    for s in [
        "Compacted into",
        "1 turns",
        "2 replies",
        "New conversation",
        "Cleared display",
        "Explore",
        "answer two",
        "openai",
        "/plan",
        "requires_node",
    ] {
        assert!(output.contains(s), "{output}");
    }
    let text = inline(root, &format!("/resume {current}\n/stats\n/quit\n"))?;
    assert!(text.contains("2 turns"));
    Ok(())
}
#[test]
fn jsonl_keeps_protocol_order_and_final_exit_status() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("x"), "hello")?;
    let (url, server) = serve(vec![reply("read_file", json!({"path":"x"})), message("ok")])?;
    let out = cli(root)
        .env("FIXO_API_URL", url)
        .args(["--jsonl", "--model", "test", "--task", "explain", "x"])
        .output()?;
    server.join().map_err(|_| anyhow::anyhow!("server"))??;
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout)?;
    let rows = text
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    let events = rows
        .iter()
        .map(|v| v["event"]["type"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        ["started", "tool_started", "tool_finished", "finished"]
    );
    assert_eq!(rows[3]["event"]["result"]["outcome"], "answered");
    Ok(())
}
#[test]
fn approved_plan_executes_only_with_current_source_and_checks() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("file"), "old")?;
    agent(
        root,
        vec![
            reply("read_file", json!({"path":"file"})),
            message("## Phase 1\n- [ ] Replace old with new and check"),
        ],
        &["/plan change file"],
        0,
    )?;
    let result = agent(
        root,
        vec![
            reply("read_file", json!({"path":"file"})),
            numbered(
                2,
                "str_replace",
                json!({"path":"file","oldString":"old","newString":"new"}),
            ),
            message("done"),
        ],
        &["--allow-edit", "file", "--check", pass(), "/run-plan", "1"],
        0,
    )?;
    assert_eq!(result["result"]["verification"], "passed");
    assert_eq!(fs::read_to_string(root.join("file"))?, "new");
    let todos = run(cli(root).arg("todo"), 0)?;
    ensure!(
        todos["data"]
            .as_str()
            .is_some_and(|s| s.contains("in_progress")),
        "{todos}"
    );
    Ok(())
}
#[cfg(unix)]
#[test]
fn language_tools_use_framed_zero_based_requests() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir()?;
    let root = t.path();
    for name in ["definition.rs", "references.rs", "denied.rs", ".env"] {
        fs::write(root.join(name), "fn test() {}\n")?;
    }
    fs::create_dir(root.join(".fixo"))?;
    fs::write(
        root.join(".fixo/permissions.json"),
        json!({"rules":[{"pattern":"Read(denied.rs)","decision":"deny"}]}).to_string(),
    )?;
    fs::write(root.join("lib.rs"), "fn test() {}\n")?;
    let bin = root.join("rust-analyzer");
    let script = r#"#!/bin/sh
set -eu
read_msg() {
 IFS= read -r header
 size=$(printf '%s' "$header" | tr -cd '0-9')
 IFS= read -r blank
 value=$(dd bs=1 count="$size" 2>/dev/null)
}
respond() {
 printf 'Content-Length: %s\r\n\r\n%s' "${#1}" "$1"
}
read_msg
respond '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
read_msg
read_msg
for id in 2 3 4; do
read_msg
case "$value" in *'"line":0,"character":3'*) ;; *) exit 1;; esac
case "$value" in
 *'textDocument/hover'*) method=hover ;;
 *'textDocument/references'*) method=references ;;
 *'textDocument/definition'*) method=definition ;;
 *) exit 1 ;;
esac
base="file://$(pwd -P)"
span='{"start":{"line":0,"character":3},"end":{"line":0,"character":7}}'
case "$method" in
 hover) result='{"contents":{"kind":"markdown","value":"hover docs"}}' ;;
 definition) result="{\"uri\":\"$base/definition.rs\",\"range\":$span}" ;;
 references) result="[{\"uri\":\"$base/references.rs\",\"range\":$span},{\"uri\":\"$base/denied.rs\",\"range\":$span},{\"uri\":\"$base/.env\",\"range\":$span},{\"uri\":\"file:///outside.rs\",\"range\":$span}]" ;;
esac
respond "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$result}"
done
read_msg
case "$value" in *'textDocument/didClose'*) ;; *) exit 1;; esac
read_msg
case "$value" in *shutdown*) ;; *) exit 1;; esac
respond '{"jsonrpc":"2.0","id":5,"result":null}'
read_msg
case "$value" in *exit*) echo closed >> .state/closed ;; *) exit 1;; esac
"#;
    fs::write(&bin, script)?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    let responses = ["lsp_goto_definition", "lsp_find_references", "lsp_hover"]
        .into_iter()
        .enumerate()
        .map(|(n, name)| {
            numbered(
                n as u32,
                name,
                json!({"path":"lib.rs","line":0,"character":3}),
            )
        })
        .chain([message("done")])
        .collect();
    let (url, server) = serve(responses)?;
    let path = std::env::join_paths(std::iter::once(root.to_owned()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))?;
    let out = run(
        cli(root).env("PATH", path).env("FIXO_API_URL", url).args([
            "--model",
            "test",
            "--allow-lsp",
            "inspect symbol",
        ]),
        0,
    )?;
    server.join().map_err(|_| anyhow::anyhow!("server"))??;
    let id = out["result"]["session_id"].as_str().context("missing id")?;
    let log = inline(root, &format!("/log {id}\n/exit\n"))?;
    assert_eq!(fs::read_to_string(root.join(".state/closed"))?, "closed\n");
    for item in ["definition.rs", "references.rs", "hover docs"] {
        assert!(log.contains(item), "{log}");
    }
    for denied in ["file://", "denied.rs", ".env", "outside.rs"] {
        assert!(!log.contains(denied), "{log}");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn mac_sandbox_profiles_enforce_workspace_writes() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    for profile in ["strict", "read-only", "devbox"] {
        let allowed = profile == "devbox";
        let args = [
            "verify",
            "--sandbox-mode",
            "os-sandbox",
            "--sandbox-profile",
            profile,
            "--check",
            "printf ok > .marker",
        ];
        let v = run(cli(root).args(args), if allowed { 0 } else { 1 })?;
        assert_eq!(root.join(".marker").exists(), allowed, "{v}");
    }
    Ok(())
}
#[test]
fn state_home_and_workspace_namespaces_are_independent() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let home = root.join("alternate");
    let a = root.join("a");
    let b = root.join("b");
    fs::create_dir(&a)?;
    fs::create_dir(&b)?;
    run(
        cli(&a)
            .env("FIXO_HOME", &home)
            .args(["todo", "add", "isolated"]),
        0,
    )?;
    assert!(home.join("v2/state.db").exists());
    assert!(!a.join(".state").exists());
    let result = run(cli(&b).env("FIXO_HOME", &home).arg("todo"), 0)?;
    assert_eq!(result["data"], "No todos");
    Ok(())
}
#[test]
fn repeat_guard_stops_without_running_a_fourth_identical_action() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("x"), "x")?;
    let responses = (1..=4)
        .map(|id| numbered(id, "read_file", json!({"path":"x"})))
        .collect();
    let r = agent(root, responses, &["hello"], 1)?;
    assert_eq!(
        r["result"]["reason"],
        "repeated tool calls without progress"
    );
    let id = r["result"]["session_id"].as_str().context("missing id")?;
    let log = inline(root, &format!("/log {id}\n/exit\n"))?;
    assert_eq!(log.matches("Tool call").count(), 3);
    Ok(())
}
#[test]
fn natural_language_plan_cannot_use_edit_or_command_grants() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let command = "echo x > file";
    let write = reply("write_file", json!({"path":"note","content":"x"}));
    let shell = numbered(2, "run_command", json!({"command":command}));
    let v = agent(
        root,
        vec![write, shell, message("finished")],
        &[
            "--allow-edit",
            "note",
            "--allow-command",
            command,
            "Create a detailed implementation plan for auth",
        ],
        1,
    )?;
    assert_eq!(v["result"]["reason"], "tool failed");
    assert!(!root.join("note").exists() && !root.join("file").exists());
    Ok(())
}
#[test]
fn repeated_action_in_review_cannot_write() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let write = reply("write_file", json!({"path":"note","content":"x"}));
    agent(
        root,
        vec![write, message("finished")],
        &["--allow-edit", "note", "review the code"],
        1,
    )?;
    assert!(!root.join("note").exists());
    Ok(())
}
#[test]
fn explicit_worktree_lifecycle_preserves_dirty_and_ignored_files() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = &temp.path().join("sample");
    fs::create_dir(root)?;
    let git = |cwd: &Path, argv: &[&str]| -> Result<()> {
        let r = Command::new("git")
            .current_dir(cwd)
            .args([
                "-c",
                "core.hooksPath=no-hooks",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "user.name=Fixture",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(argv)
            .output()?;
        ensure!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        Ok(())
    };
    git(root, &["init", "-b", "main"])?;
    fs::write(root.join(".gitignore"), ".state/\ncache\n")?;
    git(root, &["add", ".gitignore"])?;
    git(root, &["commit", "-m", "base"])?;
    let invoke = |args: &[&str], code| {
        run(
            cli(root).args(["--trust-project", "worktree"]).args(args),
            code,
        )
    };
    run(cli(root).args(["worktree", "create", "feature"]), 1)?;
    invoke(&["create", "../invalid"], 1)?;
    invoke(&["create", "topic", "main", "../escape"], 1)?;
    let dirty = root.join("private");
    fs::write(&dirty, "mine")?;
    invoke(&["create", "topic"], 1)?;
    fs::remove_file(dirty)?;
    let result = invoke(&["create", "topic", "main", "sandbox"], 0)?;
    let path = Path::new(result["data"]["path"].as_str().context("checkout")?);
    ensure!(
        invoke(&["list"], 0)?
            .to_string()
            .contains("refs/heads/topic")
    );
    fs::write(path.join("a"), "new")?;
    invoke(&["merge", "topic", "sandbox"], 1)?;
    invoke(&["remove", "topic", "sandbox"], 1)?;
    git(path, &["add", "a"])?;
    git(path, &["commit", "-m", "feature"])?;
    invoke(&["delete-branch", "topic"], 1)?;
    invoke(&["merge", "topic", "sandbox"], 0)?;
    assert_eq!(fs::read_to_string(root.join("a"))?, "new");
    fs::write(path.join("cache"), "local")?;
    invoke(&["remove", "topic", "sandbox"], 1)?;
    assert_eq!(fs::read_to_string(path.join("cache"))?, "local");
    fs::remove_file(path.join("cache"))?;
    invoke(&["remove", "topic", "sandbox"], 0)?;
    assert!(!path.exists());
    invoke(&["delete-branch", "topic"], 0)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn language_server_read_context_is_scoped_and_bounded() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("lib.rs"), "fn test() {}\n")?;
    let bin = root.join("rust-analyzer");
    let script = r#"#!/bin/sh
set -eu
read_msg() {
 IFS= read -r header
 size=$(printf '%s' "$header" | tr -cd '0-9')
 IFS= read -r blank
 value=$(dd bs=1 count="$size" 2>/dev/null)
}
respond() {
 printf 'Content-Length: %s\r\n\r\n%s' "${#1}" "$1"
}
read_msg
respond '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
read_msg
read_msg
read_msg
case "$value" in *'"line":0,"character":3'*) ;; *) exit 1;; esac
case "$value" in *'textDocument/references'*) ;; *) exit 1;; esac
base="file://$(pwd -P)"
respond "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":[{\"uri\":\"$base/lib.rs\",\"range\":{\"start\":{\"line\":0}}},{\"uri\":\"$base/client.rs\",\"range\":{\"start\":{\"line\":2}}},{\"uri\":\"$base/denied.rs\",\"range\":{\"start\":{\"line\":6}}}]}"
read_msg
respond '{"jsonrpc":"2.0","id":3,"result":null}'
read_msg
"#;
    fs::write(&bin, script)?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    fs::write(root.join("client.rs"), "\n\ntest();")?;
    fs::write(root.join("denied.rs"), "")?;
    fs::create_dir(root.join(".fixo"))?;
    fs::write(
        root.join(".fixo/permissions.json"),
        json!({"rules":[{"decision":"deny","pattern":"Read(denied.rs)"}]}).to_string(),
    )?;
    let responses = vec![reply("read_file", json!({"path":"lib.rs"})), message("ok")];
    let (url, server) = serve(responses)?;
    let path = std::env::join_paths(std::iter::once(root.to_owned()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))?;
    let out = run(
        cli(root).env("PATH", path).env("FIXO_API_URL", url).args([
            "--model",
            "test",
            "--allow-lsp",
            "inspect symbol",
        ]),
        0,
    )?;
    server.join().map_err(|_| anyhow::anyhow!("server"))??;
    let id = out["result"]["session_id"].as_str().context("missing id")?;
    let log = inline(root, &format!("/log {id}\n/exit\n"))?;

    ensure!(
        log.contains("client.rs:3") && !log.contains("denied.rs") && !log.contains("lib.rs:1"),
        "{log}"
    );
    fs::write(&bin, "#!/bin/sh\nsleep 20\n")?;
    let start = std::time::Instant::now();
    let responses = vec![reply("read_file", json!({"path":"lib.rs"})), message("ok")];
    let (url, server) = serve(responses)?;
    let path = std::env::join_paths(std::iter::once(root.to_owned()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))?;
    let out = run(
        cli(root).env("PATH", path).env("FIXO_API_URL", url).args([
            "--model",
            "test",
            "--allow-lsp",
            "inspect symbol",
        ]),
        0,
    )?;
    server.join().map_err(|_| anyhow::anyhow!("server"))??;
    let id = out["result"]["session_id"].as_str().context("missing id")?;
    let log = inline(root, &format!("/log {id}\n/exit\n"))?;

    ensure!(!log.contains("Cross-file references") && start.elapsed().as_secs() < 8);
    Ok(())
}

#[test]
fn interrupted_mutations_recover_via_sqlite_without_overwriting_user_edits() -> Result<()> {
    use fixo_storage::{Store, new_id};
    use fixo_workspace::Workspace;
    for step in [
        "before", "failed", "create", "write", "delete", "rename", "conflict", "undo",
    ] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let home = root.join(".state");
        let id = new_id();
        let a = Path::new("a");
        let b = Path::new("b");
        fs::write(root.join(a), "original")?;
        {
            let db = Store::open(&home)?;
            db.begin_run(root, &id, None, "test", &[])?;
            let mut ws = Workspace::new(root)?;
            let writer = db.edit_journal(root, &id)?;
            ws.read(a)?;
            if step == "before" || step == "failed" {
                ws.set_journal(move |data| {
                    if step == "before" {
                        writer(data)?;
                    }
                    anyhow::bail!("simulated interruption")
                });
                assert!(ws.write(a, "overwrite").is_err());
                assert_eq!(fs::read_to_string(root.join(a))?, "original");
                if step == "failed" {
                    continue;
                }
            } else {
                ws.set_journal(writer);
                match step {
                    "create" => ws.write(b, "created")?,
                    "write" => {
                        ws.write(a, "first")?;
                        ws.write(a, "second")?;
                    }
                    "delete" => ws.delete(a)?,
                    "rename" => ws.rename(a, b)?,
                    "conflict" => {
                        ws.write(a, "first")?;
                        fs::write(root.join(a), "user")?;
                    }
                    "undo" => {
                        ws.write(a, "first")?;
                        ws.write(b, "created")?;
                        fs::write(root.join(a), "original")?;
                    }
                    _ => unreachable!(),
                }
            }
            // Deliberately skip save_changes and finish. Only the pre-write record exists.
        }
        if step == "before" {
            let mut ws = Workspace::new(root)?;
            ws.load_changes(Store::open(&home)?.changes(root, &id)?)?;
            assert!(ws.changes.is_empty());
        } else if step == "conflict" {
            run(cli(root).args(["undo", &id]), 1)?;
            assert_eq!(fs::read_to_string(root.join(a))?, "user");
        } else {
            run(cli(root).args(["undo", &id]), 0)?;
            assert_eq!(fs::read_to_string(root.join(a))?, "original", "{step}");
            assert!(!root.join(b).exists());
        }
    }
    Ok(())
}

#[test]
fn built_in_provider_adapters_use_the_expected_wire_protocol() -> Result<()> {
    let temp = tempfile::tempdir()?;
    for &(name, _) in fixo_providers::REGISTRY {
        let mut response = if name == "anthropic" {
            json!({"_anthropic":true,"_auth":"x-api-key: fixture-key","content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn"})
        } else {
            let mut msg = message("hello");
            msg["_auth"] = json!("authorization: bearer fixture-key");
            msg
        };
        response["_tool"] = json!("read_file");
        let (url, server) = serve(vec![response])?;
        let out = run(
            cli(temp.path())
                .env("FIXO_API_URL", url)
                .env("FIXO_API_KEY", "fixture-key")
                .args(["--model", "test", "--provider", name, "hello"]),
            0,
        )?;
        server
            .join()
            .map_err(|_| anyhow::anyhow!("provider fixture failed"))??;
        assert_eq!(out["result"]["response"], "hello", "{name}");
    }
    Ok(())
}
#[test]
fn custom_provider_import_is_metadata_only_and_never_overwrites() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let home = root.join(".state");
    fs::create_dir(&home)?;
    let (url, server) = serve(vec![
        json!({"_anthropic":true,"_auth":"x-api-key: fixture-key","content":[{"type":"text","text":"from custom"}]}),
    ])?;
    let legacy=json!({"local":{"apiKey":"no-import","custom":{"displayName":"Local","baseUrl":url,"openAICompat":false,"unexpected":"do-not-store"}}}).to_string();
    fs::write(home.join("providers.json"), &legacy)?;
    let preview = run(
        cli(root).args(["migrate", "--custom-provider", "local", "--dry-run"]),
        0,
    )?;
    assert!(
        !preview.to_string().contains("no-import")
            && !preview.to_string().contains("do-not-store")
            && !home.join("v2").exists()
    );
    for _ in 0..2 {
        run(cli(root).args(["migrate", "--custom-provider", "local"]), 0)?;
    }
    let db = fixo_storage::Store::open(&home)?;
    let p = db.preference("provider:local")?;
    assert!(p.get("apiKey").is_none() && p.get("unexpected").is_none());
    assert_eq!(p["openAICompat"], false);
    ensure!(
        run(cli(root).arg("providers"), 0)?["data"]
            .as_array()
            .is_some_and(|list| list.iter().any(|v| v == "local"))
    );
    for (name, url) in [
        ("local", "https://different.invalid"),
        ("openai", "https://example.invalid"),
        ("bad", "http://example.invalid"),
        ("bad", "https://example.invalid?key=x"),
    ] {
        run(cli(root).args(["provider", "add", name, url, "openai"]), 1)?;
    }
    let result = run(
        cli(root).env("FIXO_API_KEY", "fixture-key").args([
            "--model",
            "test",
            "--provider",
            "local",
            "hello",
        ]),
        0,
    )?;
    assert_eq!(result["result"]["response"], "from custom");
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    assert_eq!(legacy, fs::read_to_string(home.join("providers.json"))?);
    Ok(())
}
#[test]
fn fallback_is_explicit_sticky_and_never_replays_ambiguous_calls() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let mut read = reply("read_file", json!({"path":"x"}));
    read["_auth"] = json!("authorization: bearer backup-key");
    let mut ok = message("recovered");
    ok["_auth"] = json!("authorization: bearer backup-key");
    let (backup, server) = serve(vec![read, ok])?;
    run(
        cli(root).args(["provider", "add", "backup", &backup, "openai"]),
        0,
    )?;
    fs::write(root.join("x"), "example")?;
    let request = |endpoint: String, code| {
        run(
            cli(root)
                .env("FIXO_API_URL", endpoint)
                .env("FIXO_API_KEY", "original-key")
                .env("FIXO_FALLBACK_API_KEY", "backup-key")
                .args([
                    "--model",
                    "test",
                    "--fallback-provider",
                    "backup",
                    "--fallback-model",
                    "test",
                    "hello",
                ]),
            code,
        )
    };
    for response in [
        json!({"_http":401}),
        json!({"_stream":"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"}),
    ] {
        let (url, primary) = serve(vec![response])?;
        let blocked = request(url, 1)?;
        assert!(blocked["result"]["fallback"].is_null());
        primary.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    }
    let (url, primary) = serve(vec![
        json!({"_http":503,"_auth":"authorization: bearer original-key"});
        3
    ])?;
    let result = request(url, 0)?;
    primary.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    assert_eq!(result["result"]["fallback"], "backup / test");
    assert_eq!(result["result"]["response"], "recovered");
    assert_eq!(result["result"]["usage"]["retries"], 2);
    assert_eq!(result["result"]["usage"]["fallback_requests"], 2);
    let routes = &result["result"]["stats"]["routes"];
    assert_eq!(routes["backup/test"]["requests"], 2);
    assert!(routes["openai/test"].is_null());
    Ok(())
}

#[cfg(unix)]
#[test]
fn diagnostics_review_in_memory_candidate_before_saving() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for (mode, severity, pull, expected) in [
        ("sandbox-mock", 0, true, 0),
        ("sandbox-mock", 2, true, 0),
        ("sandbox-mock", 1, false, 1),
        ("block", 1, true, 1),
        ("warn", 1, true, 0),
        ("block", 2, true, 0),
        ("block", 1, false, 1),
        ("off", 1, false, 0),
    ] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let bin = root.join("rust-analyzer");
        let script = r#"#!/bin/sh
set -eu
read_msg() {
 IFS= read -r header
 size=$(printf '%s' "$header" | tr -cd '0-9')
 IFS= read -r blank
 value=$(dd bs=1 count="$size" 2>/dev/null)
}
respond() {
 printf 'Content-Length: %s\r\n\r\n%s' "${#1}" "$1"
}
read_msg
if [ 'PULL' = 'yes' ]; then
 respond '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"diagnosticProvider":{}}}}'
else
 respond '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'
fi
read_msg
read_msg
case "$value" in *'fn proposed()'*);; *) exit 1;; esac
test ! -e new.rs
if [ 'PULL' = 'yes' ]; then
 read_msg
 case "$value" in *'textDocument/diagnostic'*);; *) exit 1;; esac
 respond '{"jsonrpc":"2.0","id":2,"result":{"kind":"full","items":ITEMS}}'
else
 respond "{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{\"uri\":\"file://$(pwd -P)/new.rs\",\"version\":1,\"diagnostics\":[{\"severity\":SEVERITY,\"message\":\"fixture-diagnostic\"}]}}"
fi
"#;
        fs::write(
            &bin,
            script
                .replace(
                    "ITEMS",
                    if severity == 0 {
                        "[]"
                    } else {
                        r#"[{"severity":SEVERITY,"message":"fixture-diagnostic"}]"#
                    },
                )
                .replace("SEVERITY", &severity.to_string())
                .replace("PULL", if pull { "yes" } else { "no" }),
        )?;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
        let responses = vec![
            reply(
                "write_file",
                json!({"path":"new.rs","content":"fn proposed() {}"}),
            ),
            message("ready"),
        ];
        let (url, server) = serve(responses)?;
        let path = std::env::join_paths(std::iter::once(root.to_owned()).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))?;
        let out = run(
            cli(root).env("PATH", path).env("FIXO_API_URL", url).args([
                "--model",
                "test",
                "--allow-lsp",
                "--syntax-check",
                mode,
                "--check",
                "true",
                "--allow-edit",
                "new.rs",
                "write a function",
            ]),
            expected,
        )?;
        server.join().map_err(|_| anyhow::anyhow!("server"))??;
        let id = out["result"]["session_id"].as_str().context("missing id")?;
        let log = inline(root, &format!("/log {id}\n/exit\n"))?;
        ensure!(
            log.contains("fixture-diagnostic") == (mode != "off" && severity != 0),
            "{log}"
        );
        ensure!(root.join("new.rs").exists() == (expected == 0));
    }
    Ok(())
}

#[test]
fn review_views_and_skills_stay_within_the_profile() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let git = |args: &[&str]| -> Result<()> {
        let r = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "core.hooksPath=no-hooks",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "user.name=Fixture",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()?;
        ensure!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        Ok(())
    };
    git(&["init"])?;
    fs::write(root.join("lib.rs"), "pub fn original() {}\n")?;
    fs::write(root.join("private.rs"), "pub fn old_private() {}")?;
    fs::write(root.join(".env"), "private config")?;
    git(&["add", "lib.rs", "private.rs", ".env"])?;
    git(&["commit", "-m", "base"])?;
    fs::write(root.join(".env"), "new-private-config")?;
    fs::write(root.join("lib.rs"), "pub fn visible_symbol() {} // TODO\n")?;
    fs::create_dir_all(root.join(".state/skills/check"))?;
    fs::write(root.join(".state/skills/check/SKILL.md"), "use a fixture")?;
    fs::create_dir_all(root.join(".fixocli/skills/hidden"))?;
    fs::write(
        root.join(".fixocli/skills/hidden/SKILL.md"),
        "untrusted-instruction",
    )?;
    fs::write(root.join("private.rs"), "pub fn disallowed_symbol() {}")?;
    fs::create_dir(root.join(".fixo"))?;
    fs::write(
        root.join(".fixo/permissions.json"),
        json!({"rules":[{"pattern":"Read(private.rs)","decision":"deny"}]}).to_string(),
    )?;
    let text = inline(
        root,
        "/review\n/diff\n/view lib.rs\n/view private.rs\n/select private.rs\n/find disallowed_symbol\n/map visible_symbol\n/skills use check\n/skills\n/skills show check\n/skills show hidden\n/skills clear\n/exit\n",
    )?;
    for expected in [
        "Unfinished work",
        "visible_symbol",
        "denied by permission rule",
        "Active skill",
        "(active)",
        "use a fixture",
        "skill unavailable",
        "Cleared active skills",
    ] {
        ensure!(text.contains(expected), "missing {expected}: {text}");
    }
    ensure!(!text.contains("disallowed_symbol()") && !text.contains("untrusted-instruction"));
    let diff = run(cli(root).arg("/diff"), 0)?["data"]
        .as_str()
        .context("diff")?
        .to_owned();
    assert!(
        diff.contains("+pub fn visible_symbol") && diff.contains("2 protected"),
        "{diff}"
    );
    for denied in [
        "old_private",
        "private.rs",
        "new-private-config",
        "disallowed_symbol",
    ] {
        assert!(!diff.contains(denied), "{diff}");
    }
    let mut ok = message("ready");
    ok["_context"] = json!(true);
    agent(
        root,
        vec![ok],
        &["--repo-map", "--skill", "check", "explain this project"],
        0,
    )?;
    Ok(())
}
#[test]
fn verbose_events_are_redacted_and_separate_from_json() -> Result<()> {
    let t = tempfile::tempdir()?;
    for flag in ["--verbose", "-v"] {
        let out = cli(t.path())
            .args([
                flag,
                "verify",
                "--check",
                "echo sk-abcdefghijklmnopqrstuvwxyz1234567890",
                "--json",
            ])
            .output()?;
        assert!(out.status.success());
        let doc: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(doc["exit_code"], 0);
        let debug = String::from_utf8(out.stderr)?;
        ensure!(
            debug.contains("checking") && !debug.contains("abcdefghijklmnopqrstuvwxyz"),
            "{debug}"
        );
    }
    Ok(())
}

#[test]
fn completed_background_output_is_durable_and_dependencies_are_scoped() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let cmd = "echo prerequisite-ready";
    let mut child = message("reviewed");
    child["_required_text"] = json!("prerequisite-ready");
    let result = agent(
        root,
        vec![
            reply("run_command_async", json!({"cmd":cmd})),
            numbered(
                2,
                "spawn_subagent",
                json!({"type":"Explore","task":"inspect previous output","dependsOn":["$PREVIOUS_JOB"]}),
            ),
            child,
            message("complete"),
        ],
        &["--allow-command", cmd, "--workers", "1", "run the checks"],
        0,
    )?;
    let id = result["result"]["session_id"]
        .as_str()
        .context("missing id")?;
    let jobs = run(cli(root).args(["jobs", id]), 0)?;
    assert_eq!(jobs["data"][0]["status"], "completed");
    assert_eq!(jobs["data"][0]["output"], "prerequisite-ready");
    let text = inline(root, &format!("/jobs {id}\n/exit\n"))?;
    assert!(text.contains("prerequisite-ready"));
    let bad = agent(
        root,
        vec![
            reply("run_command_async", json!({"cmd":fail()})),
            numbered(
                2,
                "spawn_subagent",
                json!({"type":"Explore","task":"blocked","dependsOn":["$PREVIOUS_JOB"]}),
            ),
            message("complete"),
        ],
        &[
            "--allow-command",
            fail(),
            "--workers",
            "1",
            "run the checks",
        ],
        1,
    )?;
    assert_eq!(bad["result"]["jobs"][0]["status"], "failed");
    Ok(())
}

#[test]
fn legacy_routing_and_budget_are_honored_on_the_wire() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let home = root.join(".state");
    fs::create_dir(&home)?;
    fs::write(root.join("x"), "hello")?;
    let cfg=json!({"provider_mode":"direct","directProvider":{"name":"openai","defaultModel":"other"},"preferences":{"modelRouting":{"fast":"test","heavy":"test"},"safety":{"toolCalls":{"softLimit":1,"hardLimit":4,"autoExtend":false},"largeFileGateBytes":3}}}).to_string();
    fs::write(home.join("config.json"), &cfg)?;
    let (url, server) = serve(vec![
        reply("read_file", json!({"path":"x"})),
        numbered(2, "read_file", json!({"path":"x"})),
    ])?;
    let result = run(
        cli(root)
            .env("FIXO_API_URL", url)
            .env_remove("FIXO_MODEL")
            .args(["--tier", "fast", "hello"]),
        1,
    )?;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    assert_eq!(result["result"]["reason"], "tool call limit reached");
    let id = result["result"]["session_id"].as_str().context("session")?;
    let log = inline(root, &format!("/log {id}\n/model-routing\n/exit\n"))?;
    ensure!(
        log.contains("Context-Budget Guard") && log.contains("heavy"),
        "{log}"
    );
    let (url, server) = serve(vec![message("ok")])?;
    run(
        cli(root)
            .env("FIXO_API_URL", url)
            .env_remove("FIXO_MODEL")
            .args(["--tier", "heavy", "hello"]),
        0,
    )?;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    assert_eq!(fs::read_to_string(home.join("config.json"))?, cfg);
    Ok(())
}
#[test]
fn sandbox_profiles_cannot_be_downgraded_with_a_guard_flag() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let home = root.join(".state");
    fs::create_dir_all(home.join("v2"))?;
    fs::write(
        home.join("config.json"),
        r#"{"preferences":{"safety":{"sandboxMode":"strict"}}}"#,
    )?;
    fs::write(
        home.join("v2/settings.json"),
        r#"{"os_sandbox":false,"profile":"devbox"}"#,
    )?;
    for mode in ["guard", "strict", "devbox", "os-sandbox", "read-only"] {
        run(
            cli(root).args([
                "verify",
                "--sandbox-mode",
                mode,
                "--check",
                "echo unexpected > marker",
            ]),
            1,
        )?;
        ensure!(
            !root.join("marker").exists(),
            "sandbox downgrade for {mode}"
        );
    }
    run(
        cli(root).args([
            "verify",
            "--sandbox-mode",
            "strict",
            "--sandbox-profile",
            "devbox",
            "--check",
            "echo ok",
        ]),
        1,
    )?;
    Ok(())
}

#[tokio::test]
async fn text_continuations_publish_each_suffix_once_and_reject_stalled_replies() -> Result<()> {
    use fixo_core::{Event, Message};
    use tokio_util::sync::CancellationToken;
    let chunk = |text: &str| {
        let delta = json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}});
        format!("data: {delta}\n\n")
    };
    for stalled in [false, true] {
        let suffix = if stalled { "" } else { "!" };
        let (url, server) = serve(vec![
            json!({"_anthropic":true,"_stream":chunk("中")}),
            json!({"_anthropic":true,"_resume":"中","_stream":chunk("中🍐")}),
            json!({"_anthropic":true,"_resume":"中🍐","_stream":format!("{}{}data: {{\"type\":\"message_stop\"}}\n\n",chunk("中"),chunk(&format!("🍐{suffix}")))}),
        ])?;
        let provider =
            fixo_providers::Provider::new("anthropic", Some(&url), "test", "fixture-key".into())?
                .with_resume(2);
        let published = std::sync::Mutex::new(String::new());
        let result = provider
            .chat(
                "test",
                &[Message::User {
                    text: "hello".into(),
                }],
                &[],
                &CancellationToken::new(),
                &|event| {
                    if let Event::Text { delta } = event {
                        published
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push_str(&delta);
                    }
                },
            )
            .await;
        server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
        if stalled {
            assert!(result.is_err_and(|error| error.to_string().contains("made no progress")));
        } else {
            let reply = result?;
            assert_eq!(reply.text, "中🍐!");
            assert_eq!((reply.usage.requests, reply.usage.retries), (3, 2));
        }
        assert_eq!(
            published
                .into_inner()
                .map_err(|_| anyhow::anyhow!("poisoned stream observer"))?,
            format!("中🍐{suffix}")
        );
    }
    Ok(())
}

#[test]
fn pre_stream_errors_keep_their_status_when_continuations_are_enabled() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let result = agent(
        temp.path(),
        vec![json!({"_http":413})],
        &["--stream-resume-attempts", "3", "hello"],
        1,
    )?;
    assert_eq!(result["result"]["reason"], "provider returned HTTP 413");
    assert_eq!(result["result"]["usage"]["retries"], 0);
    Ok(())
}

#[test]
fn text_continuations_are_bounded_and_never_repeat_tools() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let cut = |text: &str| json!({"_stream":format!("data: {}\n\n",json!({"choices":[{"delta":{"content":text}}]}))});
    let mut second = cut("there");
    second["_resume"] = json!("Hi ");
    let mut final_message = message("!");
    final_message["_resume"] = json!("Hi there");
    let result = agent(
        root,
        vec![cut("Hi "), second.clone(), final_message],
        &["--stream-resume-attempts", "2", "hello"],
        0,
    )?;
    assert_eq!(result["result"]["response"], "Hi there!");
    assert_eq!(result["result"]["usage"]["requests"], 3);
    assert_eq!(result["result"]["usage"]["retries"], 2);
    let exhausted = agent(
        root,
        vec![cut("Hi "), second],
        &["--stream-resume-attempts", "1", "hello"],
        1,
    )?;
    ensure!(
        exhausted["result"]["reason"]
            .as_str()
            .is_some_and(|s| s.contains("exhausted"))
    );
    let tool = json!({"choices":[{"delta":{"content":"before tool","tool_calls":[{"id":"x","index":0,"function":{"name":"write_file","arguments":"{"}}]}}]});
    let interrupted = agent(
        root,
        vec![json!({"_stream":format!("data: {tool}\n\n")})],
        &["--stream-resume-attempts", "3", "hello"],
        1,
    )?;
    assert_eq!(interrupted["result"]["reason"], "interrupted stream");
    let refused = agent(
        root,
        vec![
            cut("begin"),
            reply("write_file", json!({"path":"x","content":"unsafe"})),
        ],
        &[
            "--stream-resume-attempts",
            "2",
            "--allow-edit",
            "x",
            "write",
        ],
        1,
    )?;
    assert_eq!(
        refused["result"]["reason"],
        "unexpected tool call on text continuation"
    );
    assert!(!root.join("x").exists());
    Ok(())
}

#[test]
fn setup_and_session_switch_keep_provider_context_separate() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    run(cli(root).arg("setup"), 1)?;
    run(
        cli(root).args(["setup", "--provider", "unregistered", "--model", "test"]),
        1,
    )?;
    let (first, primary) = serve(vec![message("first-session"), message("using-default")])?;
    let mut second = message("switched");
    second["_exclude_text"] = json!("initial-private");
    let (other, secondary) = serve(vec![second])?;
    for (id, url) in [("local-one", first), ("local-two", other)] {
        run(cli(root).args(["provider", "add", id, &url, "openai"]), 0)?;
    }
    let setup = run(
        cli(root).args(["setup", "--provider", "local-one", "--model", "test"]),
        0,
    )?;
    assert_eq!(setup["data"]["configured"], true);
    fs::write(root.join("note"), "initial-private")?;
    let text = inline(
        root,
        "/select note\ninitial-private\n/providers use local-two test\nhello\n/exit\n",
    )?;
    for part in ["first-session", "New conversation", "switched"] {
        ensure!(text.contains(part), "{text}");
    }
    let out = run(cli(root).arg("hello"), 0)?;
    assert_eq!(out["result"]["response"], "using-default");
    primary.join().map_err(|_| anyhow::anyhow!("primary"))??;
    secondary
        .join()
        .map_err(|_| anyhow::anyhow!("secondary"))??;
    for args in [
        ["provider", "login", "local-one", "never-on-cli"],
        ["provider", "logout", "local-one", "no"],
    ] {
        let out = run(cli(root).args(args), 1)?;
        assert!(!out.to_string().contains("never-on-cli"));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn setup_stream_edit_interrupt_rollback_and_resume() -> Result<()> {
    use rustix::process::{Pid, Signal, kill_process};
    use std::{
        io::BufRead,
        process::Stdio,
        time::{Duration, Instant},
    };
    let t = tempfile::tempdir()?;
    let root = t.path();
    let file = root.join("story.txt");
    fs::write(&file, b"user work\n")?;
    let before = fixo_workspace::tree_id(root)?;
    let mut events = String::new();
    for (i, fragment) in [r#"{"path":"story.txt","#, r#""content":"proposed\n"}"#]
        .into_iter()
        .enumerate()
    {
        let call = if i == 0 {
            json!({"id":"edit","index":0,"function":{"name":"write_file","arguments":fragment}})
        } else {
            json!({"index":0,"function":{"arguments":fragment}})
        };
        events.push_str(&format!(
            "data: {}\n\n",
            json!({"choices":[{"delta":{"tool_calls":[call]}}]})
        ));
    }
    events.push_str("data: [DONE]\n\n");
    let mut resumed = message("checked current state");
    resumed["_required_text"] = json!("previous task attempted rollback");
    let (url, server) = serve(vec![
        reply("read_file", json!({"path":"story.txt"})),
        json!({"_stream":events}),
        message("candidate written"),
        resumed,
    ])?;
    run(
        cli(root).args(["provider", "add", "fixture", &url, "openai"]),
        0,
    )?;
    run(
        cli(root).args(["setup", "--provider", "fixture", "--model", "test"]),
        0,
    )?;
    let mut child = cli(root)
        .args([
            "--allow-edit",
            "story.txt",
            "--rollback-on-failure",
            "--check",
            "echo started > .checking; sleep 10",
            "--jsonl",
            "update the story",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !root.join(".checking").exists() {
        if child.try_wait()?.is_some() || Instant::now() > deadline {
            let _ = child.kill();
            let out = child.wait_with_output()?;
            anyhow::bail!(
                "check did not start: {} {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let at_check = fs::read(&file)?;
    kill_process(
        Pid::from_raw(child.id() as i32).context("pid")?,
        Signal::INT,
    )?;
    let out = child.wait_with_output()?;
    ensure!(
        out.status.code() == Some(130),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(at_check, b"proposed\n");
    let line = out
        .stdout
        .as_slice()
        .lines()
        .last()
        .context("missing event")??;
    let event: Value = serde_json::from_str(&line)?;
    let result = &event["event"]["result"];
    assert_eq!(result["outcome"], "cancelled");
    assert_eq!(result["rolled_back"], json!(["story.txt"]));
    assert_eq!(fs::read(&file)?, b"user work\n");
    assert_eq!(fixo_workspace::tree_id(root)?, before);
    assert!(!root.join(".gitignore").exists());
    let id = result["session_id"].as_str().context("session id")?;
    let answer = run(cli(root).args(["--resume", id, "what happened"]), 0)?;
    assert_eq!(answer["result"]["response"], "checked current state");
    server.join().map_err(|_| anyhow::anyhow!("server"))??;
    Ok(())
}

#[test]
fn automatic_rollback_retains_failing_checks_and_refuses_conflicts() -> Result<()> {
    for conflict in [false, true] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let command = if conflict {
            format!(
                "echo external > draft.txt {} {}",
                if cfg!(windows) { "&" } else { ";" },
                fail()
            )
        } else {
            fail().into()
        };
        let result = agent(
            root,
            vec![
                reply("write_file", json!({"path":"draft.txt","content":"mine"})),
                message("done"),
            ],
            &[
                "--allow-edit",
                "draft.txt",
                "--rollback-on-failure",
                "--check",
                &command,
                "create draft",
            ],
            1,
        )?;
        assert_eq!(result["result"]["verification"], "failed");
        assert_eq!(result["result"]["checks"][0]["exit_code"], 1);
        if conflict {
            ensure!(result["result"]["rollback_error"].is_string());
            assert_eq!(
                fs::read_to_string(root.join("draft.txt"))?.trim(),
                "external"
            );
        } else {
            assert!(!root.join("draft.txt").exists());
            assert_eq!(result["result"]["rolled_back"], json!(["draft.txt"]));
        }
    }
    Ok(())
}

#[test]
fn plan_and_explore_workers_never_write_even_with_parent_grants() -> Result<()> {
    for (name, args) in [
        ("write_file", json!({"path":"x","content":"replaced"})),
        ("delete_file", json!({"path":"x"})),
        (
            "str_replace",
            json!({"path":"x","oldString":"original","newString":"edited"}),
        ),
        (
            "replace_range",
            json!({"path":"x","startLine":"1","endLine":"1","content":"replacement"}),
        ),
        (
            "insert_after",
            json!({"path":"x","anchor":"original","content":"extra"}),
        ),
        ("rename_file", json!({"from":"x","to":"y"})),
        (
            "apply_patch",
            json!({"patch":"--- a/x\n+++ b/x\n@@ -1 +1 @@\n-original\n+changed\n"}),
        ),
    ] {
        for (task, worker) in [
            ("/plan inspect source", None),
            ("review the code", None),
            ("look", Some("Plan")),
            ("look", Some("Explore")),
        ] {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            fs::write(root.join("x"), "original\n")?;
            let before = fixo_workspace::tree_id(root)?;
            let mut responses = vec![];
            if let Some(kind) = worker {
                responses.push(reply("spawn_subagent", json!({"type":kind,"task":"look"})));
            }
            responses.extend([
                numbered(2, "read_file", json!({"path":"x"})),
                numbered(3, name, args.clone()),
                message("done"),
            ]);
            let result = agent(
                root,
                responses,
                &[
                    "--workers",
                    "1",
                    "--allow-edit",
                    "x",
                    "--allow-edit",
                    "y",
                    "-y",
                    task,
                ],
                1,
            )?;
            ensure!(
                result["result"]["modified"] == json!([]),
                "{name} in {task} {worker:?}"
            );
            assert_eq!(before, fixo_workspace::tree_id(root)?);
            assert!(!root.join("y").exists());
            assert_eq!(fs::read(root.join("x"))?, b"original\n");
        }
    }
    Ok(())
}

#[test]
fn explicit_modes_expose_only_their_scoped_capabilities() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("sample.rs"), "pub fn local_function() {}")?;
    let mut scout = message("ready");
    scout["_tools"] = json!(["web_fetch", "web_search"]);
    scout["_exclude_text"] = json!("local_function");
    let mut explore = message("ready");
    explore["_tools"] = json!([
        "read_file",
        "list_dir",
        "glob_files",
        "search_code",
        "extract_imports",
        "extract_symbols",
        "lsp_goto_definition",
        "lsp_find_references",
        "lsp_hover",
        "todo_read",
        "ask_user_question"
    ]);
    for (mode, response) in [("scout", scout), ("EXPLORE", explore)] {
        agent(
            root,
            vec![response],
            &[
                "--mode",
                mode,
                "--workers",
                "3",
                "--allow-command",
                "echo private",
                "--allow-lsp",
                "--allow-edit",
                "sample.rs",
                "--repo-map",
                "--allow-url",
                "https://example.invalid/foo",
                "--allow-search",
                "sample",
                "--check",
                fail(),
                "hello",
            ],
            0,
        )?;
    }
    let read = reply("read_file", json!({"path":"sample.rs"}));
    let refused = agent(
        root,
        vec![read, message("ok")],
        &["--mode", "scout", "inspect a file"],
        1,
    )?;
    assert_eq!(refused["result"]["reason"], "tool failed");
    let mut done = message("ready");
    done["_required_text"] = json!("truncated");
    agent(
        root,
        vec![reply("glob_files", json!({"pattern":"**/*.rs"})), done],
        &["--mode", "explore", "inspect a file"],
        0,
    )?;
    Ok(())
}

#[test]
fn proxy_migration_and_saved_endpoints_cannot_redirect_credentials() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let state = root.join(".state");
    fs::create_dir(&state)?;
    for url in [
        json!("https://another.invalid/v1"),
        json!("https://freellm-for-fixo.vercel.app/v1/other"),
        json!(42),
    ] {
        let legacy = json!({"provider_mode":"proxy","apiUrl":url,"defaultModel":"test","freellmapi_api_key":"ENC:invalid-private-fixture"});
        fs::write(state.join("config.json"), legacy.to_string())?;
        for action in [&["migrate", "--credentials", "proxy"][..], &["hello"]] {
            let error = run(cli(root).args(action), 1)?.to_string();
            ensure!(
                error.contains("custom proxy") && !error.contains("private-fixture"),
                "{error}"
            );
        }
    }
    let mut ok = message("confirmed");
    ok["_auth"] = json!("authorization: bearer fixture-key");
    let (url, server) = serve(vec![ok])?;
    run(
        cli(root).args(["provider", "add", "named", &url, "openai"]),
        0,
    )?;
    run(
        cli(root).args(["setup", "--provider", "named", "--model", "test"]),
        0,
    )?;
    let error = run(cli(root).env("FIXO_API_KEY", "other-key").arg("hello"), 1)?.to_string();
    ensure!(
        error.contains("--provider") && !error.contains("other-key"),
        "{error}"
    );
    run(
        cli(root)
            .env("FIXO_API_KEY", "fixture-key")
            .args(["--provider", "named", "hello"]),
        0,
    )?;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    Ok(())
}

#[test]
fn background_status_and_streams_reach_the_next_turn() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let cmd = "echo normal && echo warning 1>&2";
    let mut poll = numbered(
        2,
        "get_command_output",
        json!({"task_ids":["$PREVIOUS_JOB"],"timeout_ms":5000}),
    );
    poll["_required_text"] = json!("Background jobs");
    let mut inspect = numbered(
        3,
        "poll_command_status",
        json!({"jobId":"$PREVIOUS_JOB","tailLines":1,"sinceBytes":1}),
    );
    inspect["_required_text"] = json!("totalStderrBytes");
    let mut finish = message("finished");
    finish["_required_text"] = json!("arning");
    let result = agent(
        temp.path(),
        vec![
            reply("run_command_async", json!({"cmd":cmd})),
            poll,
            inspect,
            finish,
        ],
        &["--allow-command", cmd, "check both output streams"],
        0,
    )?;
    let row = &result["result"]["jobs"][0];
    assert_eq!(row["status"], "completed");
    assert_eq!(row["stdout"].as_str().unwrap_or_default().trim(), "normal");
    assert_eq!(row["stderr"].as_str().unwrap_or_default().trim(), "warning");
    assert_eq!(row["stdoutTruncated"], false);
    assert!(row["totalStderrBytes"].as_u64().is_some_and(|n| n >= 7));
    assert!(row["exitedAtMs"].is_u64());
    Ok(())
}

#[test]
fn mandatory_pre_save_rejects_unavailable_servers_for_parent_and_worker() -> Result<()> {
    for (allow, worker) in [(false, false), (true, false), (false, true), (true, true)] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join(".state"))?;
        fs::write(
            root.join(".state/config.json"),
            r#"{"preferences":{"safety":{"lspPreSave":"sandbox-mock"}}}"#,
        )?;
        let mut args = vec!["--allow-edit", "note.txt", "--check", pass()];
        let mut sequence = vec![];
        if allow {
            args.push("--allow-lsp");
        }
        if worker {
            args.extend(["--workers", "1"]);
            sequence.push(reply("spawn_subagent", json!({"task":"create note"})));
        }
        args.push("write the note");
        sequence.push(reply(
            "write_file",
            json!({"path":"note.txt","content":"not checked"}),
        ));
        if worker {
            // Worker edits now stage privately. The live project preflight
            // happens after the worker has returned its proposal.
            sequence.push(message("staged"));
        }
        let mut finish = message("stopped");
        finish["_required_text"] = json!("--syntax-check block");
        sequence.push(finish);
        let result = agent(root, sequence, &args, 1)?;
        assert_eq!(result["result"]["reason"], "tool failed");
        assert!(!root.join("note.txt").exists());
    }
    Ok(())
}

#[test]
fn every_adapter_discovers_models_and_round_trips_streamed_tools() -> Result<()> {
    let mut reference: serde_json::Map<String, Value> = serde_json::from_str(include_str!(
        "../../../docs/migration/provider-contracts.json"
    ))?;
    assert_eq!(reference.len() + 1, fixo_providers::REGISTRY.len());
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::write(root.join("example.txt"), "from-native-file")?;
    for &(name, endpoint) in fixo_providers::REGISTRY {
        let anthropic = name == "anthropic";
        if name != "proxy" {
            let entry = reference
                .remove(name)
                .context("missing reference provider")?;
            assert_eq!(entry["endpoint"], endpoint, "{name} endpoint");
            assert_eq!(entry["openAICompat"], !anthropic, "{name} protocol");
        }
        let decorate = |mut v: Value| {
            v["_provider"] = json!(name);
            v["_auth"] = json!(if anthropic {
                "x-api-key: fixture-key"
            } else {
                "authorization: bearer fixture-key"
            });
            v["_anthropic"] = json!(anthropic);
            v
        };
        let mut stream = String::from(": keep-alive\r\n\r\n");
        let mut push = |value: Value| {
            stream.push_str(&format!("data: {value}\r\n\r\n"));
        };
        if anthropic {
            push(json!({"type":"message_start","message":{"usage":{"input_tokens":12}}}));
            push(
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"read1","name":"read_file","input":{}}}),
            );
            for fragment in [r#"{"path":"exam"#, r#"ple.txt"}"#] {
                push(
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":fragment}}),
                );
            }
            push(json!({"type":"content_block_stop","index":0}));
            push(
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":6}}),
            );
            push(json!({"type":"message_stop"}));
        } else {
            push(
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"read1","function":{"name":"read_file","arguments":"{\"path\":\"exam"}}]}}]}),
            );
            push(
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"ple.txt\"}"}}]},"finish_reason":"tool_calls"}]}),
            );
            push(json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":6}}));
            stream.push_str("data: [DONE]\r\n\r\n");
        }
        let mut end = if anthropic {
            json!({"content":[{"type":"text","text":"confirmed"}],"stop_reason":"end_turn"})
        } else {
            message("confirmed")
        };
        end["_result_id"] = json!("read1");
        let (url, server) = serve(vec![
            decorate(json!({"_models":true,"data":[{"id":"test"}]})),
            decorate(json!({"_stream":stream,"_tool":"read_file"})),
            decorate(end),
            decorate(json!({"_http":401})),
        ])?;
        let invoke = |arg: &str, exit: i32| {
            run(
                cli(root)
                    .env("FIXO_API_URL", &url)
                    .env("FIXO_API_KEY", "fixture-key")
                    .args(["--model", "test", "--provider", name, arg]),
                exit,
            )
        };
        assert_eq!(
            invoke("models", 0)?["data"]["models"],
            json!(["test"]),
            "{name}"
        );
        let result = invoke("inspect file", 0)?;
        assert_eq!(result["result"]["response"], "confirmed", "{name}");
        let usage = &result["result"]["usage"];
        assert_eq!(usage["input_tokens"], 12, "{name}");
        assert_eq!(usage["output_tokens"], 6, "{name}");
        assert_eq!(usage["requests"], 2, "{name}");
        assert_eq!(
            invoke("hello", 1)?["result"]["reason"],
            "provider returned HTTP 401",
            "{name}"
        );
        server
            .join()
            .map_err(|_| anyhow::anyhow!("provider fixture"))??;
    }
    Ok(())
}

#[test]
fn rejected_batches_and_unterminated_stream_events_cannot_edit_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let write = reply(
        "write_file",
        json!({"path":"note","content":"should never appear"}),
    );
    let call = &write["choices"][0]["message"]["tool_calls"][0];
    let duplicate = json!({"choices":[{"message":{"tool_calls":[call,call]}}]});
    let mut invalid = duplicate.clone();
    invalid["choices"][0]["message"]["tool_calls"][1]["id"] = json!("another");
    invalid["choices"][0]["message"]["tool_calls"][1]["function"]["arguments"] = json!("[]");
    let mut failed = write.clone();
    failed["error"] = json!({"message":"rejected"});
    let partial = json!({"_stream":"data: {\"choices\":[{\"delta\":{\"content\":\"part\"}}]}\n"});
    for value in [duplicate, invalid, failed, partial] {
        let result = agent(
            root,
            vec![value],
            &[
                "--stream-resume-attempts",
                "2",
                "--check",
                pass(),
                "--allow-edit",
                "note",
                "write the note",
            ],
            1,
        )?;
        assert!(
            matches!(
                result["result"]["reason"].as_str(),
                Some(
                    "invalid or duplicate provider tool call"
                        | "provider error in response"
                        | "incomplete stream event"
                )
            ),
            "{result}"
        );
        assert!(!root.join("note").exists());
    }
    let multi_line = json!({"_stream":"\u{feff}: keep-alive\r\nevent: reply\r\ndata: {\"choices\":\r\ndata: [{\"delta\":{\"content\":\"こんにちは\"}}]}\r\n\r\ndata: [DONE]\r\n"});
    let result = agent(root, vec![multi_line], &["hello"], 0)?;
    assert_eq!(result["result"]["response"], "こんにちは");
    Ok(())
}

#[test]
fn session_actions_resolve_labels_and_delete_only_confirmed_native_ids() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let result = agent(root, vec![message("first answer")], &["start here"], 0)?;
    let id = result["result"]["session_id"]
        .as_str()
        .context("missing id")?;
    let text = inline(
        root,
        &format!(
            "/session rename {id} Release Notes\n/session new\n/session load RELEASE NOTES\n/log\n/snapshot Hold\n/session list\n/session delete {id}\n/quit\n"
        ),
    )?;
    for expected in [
        "New conversation",
        "Resumed",
        "first answer",
        "Release Notes",
        "Hold",
        "FULL_ID confirm",
    ] {
        ensure!(text.contains(expected), "{text}");
    }
    let mut reply = message("received");
    reply["_required_text"] = json!("first answer");
    agent(
        root,
        vec![reply],
        &["--resume", "release notes", "follow up"],
        0,
    )?;
    let db = fixo_storage::Store::open(&root.join(".state"))?;
    let (hold, backup) = db.session(root, "Hold")?;
    let text = inline(
        root,
        &format!(
            "/session delete {} confirm\n/session load Hold\n/session delete {hold} confirm\n/session list\n/exit\n",
            &hold[..8]
        ),
    )?;
    ensure!(
        text.contains("exact native session") && text.contains("Deleted session"),
        "{text}"
    );
    assert!(db.session(root, "Hold").is_err());
    assert_eq!(db.session(root, id)?.1.len(), backup.len());
    Ok(())
}

#[test]
fn excerpt_only_task_preserves_unseen_text_and_verifies_the_change() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let path = root.join("big.txt");
    let original = format!(
        "private-prefix\n你好\n{}private-suffix\n",
        "other content\n".repeat(4000)
    );
    fs::write(&path, &original)?;
    let mut edit = numbered(
        2,
        "str_replace",
        json!({"path":"big.txt","oldString":"你好","newString":"hello"}),
    );
    edit["_required_text"] = json!("你好");
    edit["_exclude_text"] = json!("private-prefix");
    let mut final_response = message("updated");
    final_response["_exclude_text"] = json!("private-suffix");
    let result = agent(
        root,
        vec![
            reply(
                "read_file",
                json!({"path":"big.txt","startLine":2,"endLine":2}),
            ),
            edit,
            final_response,
        ],
        &[
            "--allow-edit",
            "big.txt",
            "--check",
            pass(),
            "change the greeting in line 2",
        ],
        0,
    )?;
    assert_eq!(result["result"]["verification"], "passed");
    assert_eq!(
        fs::read_to_string(&path)?,
        original.replace("你好", "hello")
    );
    let id = result["result"]["session_id"].as_str().context("id")?;
    run(cli(root).args(["undo", id]), 0)?;
    assert_eq!(fs::read_to_string(path)?, original);
    Ok(())
}

#[test]
fn restoring_source_later_does_not_make_stale_checks_pass() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("source.txt");
    fs::write(&path, b"original")?;
    fs::write(tmp.path().join("fixture.txt"), b"original")?;
    let restore = if cfg!(windows) {
        "copy /Y fixture.txt source.txt"
    } else {
        "cp fixture.txt source.txt"
    };
    let value = run(
        cli(tmp.path()).args([
            "verify",
            "--check",
            "echo changed > source.txt",
            "--check",
            restore,
        ]),
        1,
    )?;
    assert_eq!(fs::read(&path)?, b"original");
    let checks = value["result"]["checks"].as_array().context("checks")?;
    assert_eq!(checks.len(), 2);
    assert!(checks.iter().all(|check| check["exit_code"] == 0));
    assert_eq!(value["result"]["verification"], "stale");
    Ok(())
}

#[test]
fn git_push_is_scoped_to_a_verified_commit_and_a_single_local_destination() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().join("project");
    fs::create_dir(&root)?;
    let git = |args: &[&str]| -> Result<String> {
        let out = Command::new("git").current_dir(&root).args(args).output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    };
    git(&["init", "--quiet", "--initial-branch=codex/fixture"])?;
    git(&["config", "user.name", "Fixture"])?;
    git(&["config", "user.email", "fixture@example.invalid"])?;
    git(&["config", "commit.gpgsign", "false"])?;
    git(&["config", "core.hooksPath", "missing-hooks"])?;
    fs::write(root.join(".gitignore"), ".state/\n")?;
    git(&["add", ".gitignore"])?;
    git(&["commit", "-m", "initial"])?;
    git(&["init", "--bare", "--quiet", "../local.git"])?;
    git(&["init", "--bare", "--quiet", "../alternate.git"])?;
    git(&["remote", "add", "origin", "../local.git"])?;
    let invoke = |check: &str, exit: i32| {
        agent(
            &root,
            vec![
                reply("push_branch", json!({"remote":"origin"})),
                message("done"),
            ],
            &[
                "--allow-push",
                "origin:codex/fixture",
                "--check",
                check,
                "publish local fixture",
            ],
            exit,
        )
    };
    invoke(fail(), 1)?;
    invoke("git remote set-url --push origin ../alternate.git", 1)?;
    for repo in ["../local.git", "../alternate.git"] {
        assert_eq!(git(&["--git-dir", repo, "branch", "--list"])?, "");
    }
    git(&["remote", "set-url", "--push", "origin", "../local.git"])?;
    invoke(pass(), 0)?;
    assert_eq!(
        git(&["rev-parse", "HEAD"])?,
        git(&[
            "--git-dir",
            "../local.git",
            "rev-parse",
            "refs/heads/codex/fixture"
        ])?
    );
    assert_eq!(
        git(&["--git-dir", "../alternate.git", "branch", "--list"])?,
        ""
    );
    Ok(())
}

#[test]
fn background_edits_join_through_parent_verification_and_refuse_conflicts() -> Result<()> {
    for (conflict, check, expected) in [(false, pass(), 0), (false, fail(), 1), (true, pass(), 1)] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let file = root.join("note.txt");
        fs::write(&file, "original")?;
        fs::write(root.join("context.txt"), "child-specific")?;
        let child = |mut response: Value| {
            response["_background"] = json!(true);
            response["_exclude_text"] = json!("parent-only");
            response
        };
        let parent = |mut response: Value| {
            response["_background"] = json!(false);
            response
        };
        let mut read = child(reply("read_file", json!({"path":"note.txt"})));
        read["_required_text"] = json!("child-specific");
        let mut ready = child(message("staged"));
        ready["_unchanged"] = json!(file);
        ready["_conflict"] = json!(conflict);
        let mut end = parent(message("done"));
        end["_required_text"] = json!(if conflict {
            "worker edit conflicts"
        } else {
            "staged"
        });
        let out = agent(
            root,
            vec![
                parent(reply(
                    "spawn_subagent",
                    json!({"task":"change the note","type":"general-purpose","contextFiles":["context.txt"],"runInBackground":true}),
                )),
                parent(numbered(
                    2,
                    "get_command_output",
                    json!({"task_ids":["$PREVIOUS_JOB"],"timeout_ms":5000}),
                )),
                read,
                child(numbered(
                    2,
                    "str_replace",
                    json!({"path":"note.txt","oldString":"original","newString":"proposed"}),
                )),
                child(numbered(
                    3,
                    "write_file",
                    json!({"path":"early.txt","content":"added"}),
                )),
                ready,
                end,
            ],
            &[
                "--allow-edit",
                "note.txt",
                "--allow-edit",
                "early.txt",
                "--workers",
                "1",
                "--check",
                check,
                "change note parent-only",
            ],
            expected,
        )?;
        let result = &out["result"];
        if conflict {
            assert_eq!(result["jobs"][0]["status"], "failed");
            assert_eq!(fs::read_to_string(&file)?, "user changed");
            assert!(!root.join("early.txt").exists());
            assert_eq!(result["modified"], json!([]));
        } else {
            assert_eq!(result["jobs"][0]["status"], "completed");
            assert_eq!(
                result["verification"],
                if expected == 0 { "passed" } else { "failed" }
            );
            assert_eq!(fs::read_to_string(&file)?, "proposed");
            assert_eq!(fs::read_to_string(root.join("early.txt"))?, "added");
            let id = result["session_id"].as_str().context("no id")?;
            run(cli(root).args(["undo", id]), 0)?;
            assert_eq!(fs::read_to_string(&file)?, "original");
            assert!(!root.join("early.txt").exists());
        }
    }
    Ok(())
}

#[test]
fn foreground_workers_neither_inherit_reads_nor_publish_failed_work() -> Result<()> {
    for parent_read in [true, false] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        fs::write(root.join("existing.txt"), "original")?;
        let mut replies = vec![];
        if parent_read {
            replies.push(reply("read_file", json!({"path":"existing.txt"})));
        }
        replies.push(numbered(
            2,
            "spawn_subagent",
            json!({"type":"statusline-setup","task":"create the files"}),
        ));
        replies.push(reply(
            "write_file",
            json!({"path":"new.txt","content":"staged"}),
        ));
        replies.push(numbered(
            2,
            "write_file",
            json!({"path":"existing.txt","content":"without reading"}),
        ));
        let mut finish = message("stopped");
        finish["_required_text"] = json!("read the file before editing");
        replies.push(finish);
        let out = agent(
            root,
            replies,
            &[
                "--workers",
                "1",
                "--allow-edit",
                "new.txt",
                "--allow-edit",
                "existing.txt",
                "--check",
                pass(),
                "create files",
            ],
            1,
        )?;
        assert_eq!(out["result"]["reason"], "tool failed");
        assert!(!root.join("new.txt").exists());
        assert_eq!(fs::read_to_string(root.join("existing.txt"))?, "original");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn late_worker_diagnostic_rejects_the_entire_batch() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let bin = root.join("rust-analyzer");
    fs::write(
        &bin,
        r#"#!/bin/sh
set -eu
read_msg() {
 IFS= read -r header
 size=$(printf '%s' "$header" | tr -cd '0-9')
 IFS= read -r blank
 value=$(dd bs=1 count="$size" 2>/dev/null)
}
respond() {
 printf 'Content-Length: %s\r\n\r\n%s' "${#1}" "$1"
}
read_msg
respond '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"diagnosticProvider":{}}}}'
read_msg
read_msg
case "$value" in *second.rs*) items='[{"severity":1,"message":"second candidate failed"}]' ;; *) items='[]' ;; esac
test ! -e first.rs
read_msg
respond "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"kind\":\"full\",\"items\":$items}}"
"#,
    )?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    let mut last = message("stopped");
    last["_required_text"] = json!("second candidate failed");
    let (url, server) = serve(vec![
        reply("spawn_subagent", json!({"task":"create files"})),
        reply(
            "write_file",
            json!({"path":"first.rs","content":"fn first() {}"}),
        ),
        numbered(
            2,
            "write_file",
            json!({"path":"second.rs","content":"fn second() {}"}),
        ),
        message("staged"),
        last,
    ])?;
    let path = std::env::join_paths(std::iter::once(root.to_owned()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))?;
    let output = run(
        cli(root).env("FIXO_API_URL", url).env("PATH", path).args([
            "--model",
            "test",
            "--workers",
            "1",
            "--allow-lsp",
            "--syntax-check",
            "sandbox-mock",
            "--allow-edit",
            "first.rs",
            "--allow-edit",
            "second.rs",
            "--check",
            "true",
            "create files",
        ]),
        1,
    )?;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    assert_eq!(output["result"]["modified"], json!([]));
    assert!(!root.join("first.rs").exists() && !root.join("second.rs").exists());
    Ok(())
}

#[test]
fn todo_commands_and_model_tools_share_one_scoped_list() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let row = run(cli(root).args(["todo", "add", "manual"]), 0)?;
    let id = row["data"]
        .as_str()
        .and_then(|s| s.split_whitespace().next())
        .context("id")?;
    run(cli(root).args(["todo", "start", id]), 0)?;
    let mut update = numbered(
        2,
        "todo_write",
        json!({"op":"set_status","id":id,"status":"done"}),
    );
    update["_required_text"] = json!("in_progress");
    let mut clear = numbered(3, "todo_write", json!({"op":"clear_done"}));
    clear["_required_text"] = json!("done");
    agent(
        root,
        vec![reply("todo_read", json!({})), update, clear, message("ok")],
        &["manage todos"],
        0,
    )?;
    assert_eq!(run(cli(root).arg("todo"), 0)?["data"], "No todos");
    for args in [
        json!({"op":"missing"}),
        json!({"op":"remove","id":"wrong"}),
        json!({"op":"add","id":"injected","content":"x"}),
        json!({"op":"add"}),
    ] {
        agent(
            root,
            vec![reply("todo_write", args), message("ok")],
            &["manage todos"],
            1,
        )?;
    }
    assert_eq!(run(cli(root).arg("todo"), 0)?["data"], "No todos");
    let text = inline(root, "/todo add work\n/todo list\n/todo help\n/exit\n")?;
    assert!(text.contains("pending") && text.contains("work") && text.contains("done ID"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn draft_pull_request_requires_stable_refs_remotes_and_passing_checks() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    let bin = tmp.path().join("bin");
    fs::create_dir(&root)?;
    fs::create_dir(&bin)?;
    let git = |args: &[&str]| -> Result<()> {
        let out = Command::new("git").current_dir(&root).args(args).output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    git(&["init", "--quiet", "--initial-branch=codex/fixture"])?;
    git(&["config", "user.name", "Fixture"])?;
    git(&["config", "user.email", "fixture@example.invalid"])?;
    git(&["config", "commit.gpgsign", "false"])?;
    git(&["config", "core.hooksPath", "missing-hooks"])?;
    fs::write(root.join(".gitignore"), ".state/\n")?;
    git(&["add", ".gitignore"])?;
    git(&["commit", "-m", "fixture"])?;
    git(&["remote", "add", "origin", "../local.git"])?;
    // Only git and the fake gh are discoverable by the child.
    let git_path = std::env::split_paths(&std::env::var_os("PATH").context("PATH")?)
        .map(|path| path.join("git"))
        .find(|path| path.is_absolute() && path.is_file())
        .context("git")?;
    std::os::unix::fs::symlink(git_path, bin.join("git"))?;
    let fake = bin.join("gh");
    fs::write(
        &fake,
        "#!/bin/sh\nset -eu\n[ \"$GH_PROMPT_DISABLED\" = 1 ]\nprintf '%s\\n' \"$@\" >> .state/gh-args\n",
    )?;
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700))?;
    let output = root.join(".state/gh-args");
    let invoke = |base: &str, check: &str, exit: i32| -> Result<()> {
        let (endpoint, server) = serve(vec![
            reply("create_pull_request", json!({"baseBranch":base})),
            message("done"),
        ])?;
        run(
            cli(&root)
                .env("PATH", &bin)
                .env("FIXO_API_URL", endpoint)
                .args([
                    "--model",
                    "test",
                    "--allow-pr",
                    "codex/fixture:main",
                    "--check",
                    check,
                    "create a draft",
                ]),
            exit,
        )?;
        server
            .join()
            .map_err(|_| anyhow::anyhow!("fixture failed"))??;
        Ok(())
    };
    invoke("other", pass(), 1)?;
    invoke("main", fail(), 1)?;
    invoke("main", "git remote set-url origin ../changed.git", 1)?;
    git(&["remote", "set-url", "origin", "../local.git"])?;
    invoke("main", "git switch -c changed", 1)?;
    git(&["switch", "codex/fixture"])?;
    assert!(!output.exists());
    invoke("main", pass(), 0)?;
    assert_eq!(
        fs::read_to_string(output)?,
        "pr\ncreate\n--draft\n--fill\n--head\ncodex/fixture\n--base\nmain\n"
    );
    Ok(())
}

#[test]
fn usage_and_context_include_workers_and_survive_compaction_without_duplicate_charges() -> Result<()>
{
    let t = tempfile::tempdir()?;
    let root = t.path();
    let empty = inline(root, "/usage\n/context\n/quit\n")?;
    assert!(
        empty.contains("0 of 0 replies") && empty.contains("2 used / 64,000 limit"),
        "{empty}"
    );
    let settings = root.join(".state/v2/settings.json");
    fs::write(
        &settings,
        json!({"usd_per_million":{"openai/test":{"input":2.0,"output":8}}}).to_string(),
    )?;
    let meter = |mut value: Value| {
        value["usage"] = json!({"prompt_tokens":2500,"completion_tokens":500});
        value
    };
    let first = agent(
        root,
        vec![
            meter(reply(
                "spawn_subagent",
                json!({"type":"Explore","task":"look"}),
            )),
            meter(message("worker answer")),
            meter(message("parent answer")),
        ],
        &["--workers", "1", "look"],
        0,
    )?;
    let id = first["result"]["session_id"]
        .as_str()
        .context("missing session")?;
    assert_eq!(first["result"]["usage"]["requests"], 3);
    // An unrelated run in the same workspace must not affect totals.
    agent(
        root,
        vec![meter(message("unrelated"))],
        &["separate topic"],
        0,
    )?;
    let second = agent(
        root,
        vec![meter(message("resumed"))],
        &["--resume", id, "next question"],
        0,
    )?;
    let latest = second["result"]["session_id"]
        .as_str()
        .context("missing session")?;
    let one = run(cli(root).args(["--resume", latest, "/usage"]), 0)?;
    assert!(
        one["data"]
            .as_str()
            .is_some_and(|v| v.contains("$0.036000"))
    );
    let text = inline(
        root,
        &format!(
            "/resume {latest}\n/usage\n/context-window\n/compact\n/model changed\n/usage\n/stats\n/quit\n"
        ),
    )?;
    for part in [
        "Input 10,000 · output 2,000",
        "4 of 4 replies",
        "openai/test · 10,000 in / 2,000 out",
        "Estimated Cost (USD) · $0.036000",
        "Context Window Utilization",
        "Context Breakdown",
        "System & instructions · ~",
        "remaining",
    ] {
        assert_eq!(text.matches(part).count(), 2, "{part} in {text}");
    }
    assert!(
        text.contains("2 completed runs") && text.contains("1 turns"),
        "{text}"
    );
    Ok(())
}

#[test]
fn estimates_require_complete_reports_and_explicit_nonnegative_rates() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let mut partial = message("answer");
    partial["usage"] = json!({"prompt_tokens":2500});
    let result = agent(root, vec![partial], &["hi"], 0)?;
    let id = result["result"]["session_id"]
        .as_str()
        .context("missing session")?;
    let settings = root.join(".state/v2/settings.json");
    let rate = |input: f64| {
        json!({"usd_per_million":{"openai/test":{"input":input,"output":8}}}).to_string()
    };
    fs::write(&settings, rate(2.0))?;
    let text = inline(root, &format!("/resume {id}\n/usage\n/quit\n"))?;
    assert!(
        text.contains("incomplete token counts")
            && text.contains("Estimated Cost (USD) · unavailable"),
        "{text}"
    );
    fs::write(&settings, rate(-1.0))?;
    let out = run(cli(root).args(["--model", "test", "hi"]), 1)?;
    assert!(
        out["result"]["response"]
            .as_str()
            .is_some_and(|msg| msg.contains("usd_per_million")),
        "{out}"
    );
    Ok(())
}

#[test]
fn inline_repairs_require_grants_and_rerun_real_checks() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::write(root.join("note"), "bad\n")?;
    let check = check_repaired_note(root)?;
    let mut cmd = cli(root);
    cmd.args(["--check", check]);
    let failed = conversation(cmd, "/test\n/fix-tests\n/exit\n")?;
    assert!(
        failed.contains("FAIL") && failed.contains("--allow-edit"),
        "{failed}"
    );
    assert_eq!(fs::read_to_string(root.join("note"))?, "bad\n");
    let mut read = reply("read_file", json!({"path":"note"}));
    read["_required_text"] = json!("Repair these failed tests");
    let (url, server) = serve(vec![
        read,
        numbered(
            2,
            "str_replace",
            json!({"path":"note","oldString":"bad","newString":"good"}),
        ),
        message("repaired"),
    ])?;
    let mut cmd = cli(root);
    cmd.env("FIXO_API_URL", url).args([
        "--model",
        "test",
        "--check",
        check,
        "--allow-edit",
        "note",
    ]);
    let result = conversation(cmd, "/fix-tests\n/test\n/show-run\n/exit\n")?;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    assert!(
        result.contains("FAIL")
            && result.contains("PASS")
            && result.contains("repaired")
            && result.contains("\"previous_checks\"")
            && result.contains("\"exit_code\": 1")
            && result.contains("\"verification\": \"passed\""),
        "{result}"
    );
    assert_eq!(fs::read_to_string(root.join("note"))?, "good\n");
    Ok(())
}

#[test]
fn loop_executes_read_only_without_changing_the_active_conversation() -> Result<()> {
    use std::process::Stdio;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let first = agent(root, vec![message("manual-only")], &["hi"], 0)?;
    let id = first["result"]["session_id"].as_str().context("session")?;
    let mut scheduled = message("timer finished");
    let interval = 5;
    scheduled["_schedule_secs"] = json!(interval);
    scheduled["_exclude_text"] = json!("manual-only");
    scheduled["_required_text"] = json!("inspect once");
    scheduled["_tools"] = json!([
        "read_file",
        "list_dir",
        "glob_files",
        "search_code",
        "extract_imports",
        "extract_symbols",
        "todo_read",
        "ask_user_question"
    ]);
    let (url, server) = serve(vec![scheduled])?;
    let mut child = cli(root)
        .args([
            "--model",
            "test",
            "--inline",
            "--allow-edit",
            "note",
            "--allow-command",
            pass(),
        ])
        .env("FIXO_API_URL", url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("stdin")?;
    writeln!(input, "/resume {id}\n/loop {interval}s inspect once")?;
    let request = server.join().map_err(|_| anyhow::anyhow!("fixture"))?;
    writeln!(input, "/loop stop loop-1\n/loop list\n/log\n/quit")?;
    drop(input);
    let output = child.wait_with_output()?;
    let text = String::from_utf8(output.stdout)?;
    request.with_context(|| format!("scheduled task transcript: {text}"))?;
    ensure!(
        output.status.success()
            && text.contains("timer finished")
            && text.contains("No active loops")
            && text.contains("manual-only"),
        "{text}"
    );
    Ok(())
}

#[test]
fn profile_diagnostics_exclude_prompt_details_and_respect_opt_out() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let fail_read = || {
        agent(
            root,
            vec![
                reply("read_file", json!({"path":"private-file"})),
                message("ignored"),
            ],
            &["private-question"],
            1,
        )
    };
    fail_read()?;
    assert!(inline(root, "/telemetry\n/telemetry on\n/exit\n")?.contains("0 samples"));
    for _ in 0..3 {
        fail_read()?;
    }
    let text = inline(
        root,
        "/doctor\n/telemetry report\n/telemetry recent\n/telemetry off\n/exit\n",
    )?;
    assert!(
        text.contains("diagnostics_last_24h")
            && text.contains("read_file failed 3")
            && text.contains("3 samples"),
        "{text}"
    );
    assert!(!text.contains("private-question") && !text.contains("private-file"));
    fail_read()?;
    let one = run(cli(root).arg("/telemetry report"), 0)?;
    assert!(
        one["data"]
            .as_str()
            .is_some_and(|s| s.contains("read_file failed 3"))
    );
    let cleared = inline(
        root,
        "/telemetry clear\n/telemetry\n/telemetry clear confirm\n/telemetry report\n/telemetry\n/exit\n",
    )?;
    assert!(
        cleared.contains("3 samples")
            && cleared.contains("No recorded issues")
            && cleared.contains("0 samples"),
        "{cleared}"
    );
    Ok(())
}

#[test]
fn single_invocation_repair_preserves_first_failure_and_does_not_run_on_green() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let check = check_repaired_note(root)?;
    fs::write(root.join("note"), "bad\n")?;
    let before = run(cli(root).args(["--check", check, "/test"]), 1)?;
    assert_eq!(before["result"]["verification"], "failed");
    let fixed = agent(
        root,
        vec![
            reply("read_file", json!({"path":"note"})),
            numbered(
                2,
                "str_replace",
                json!({"path":"note","oldString":"bad","newString":"good"}),
            ),
            message("fixed"),
        ],
        &["--check", check, "--allow-edit", "note", "/fix-tests"],
        0,
    )?;
    assert_eq!(fixed["result"]["previous_checks"][0][0]["exit_code"], 1);
    assert_eq!(fixed["result"]["checks"][0]["exit_code"], 0);
    let id = fixed["result"]["session_id"].as_str().context("run id")?;
    let report = run(cli(root).args(["show-run", id]), 0)?;
    assert_eq!(report["data"], fixed["result"]);
    let again = run(cli(root).args(["--check", check, "/fix-tests"]), 0)?;
    assert_eq!(again["result"]["usage"]["requests"], 0);
    Ok(())
}

#[test]
fn local_slash_commands_never_fall_through_to_a_provider() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(
        root.join("lib.rs"),
        "use std::io;\npub fn visible_name() {}\n",
    )?;
    fs::create_dir_all(root.join(".state/skills/local"))?;
    fs::write(root.join(".state/skills/local/SKILL.md"), "local-skill")?;
    for (command, expected) in [
        ("/help", "/usage"),
        ("/trust", "Project configuration false"),
        ("/doctor", "model_selected"),
        ("/index", "Indexed 1 files"),
        ("/find visible_name", "lib.rs"),
        ("/explain lib.rs", "std::io"),
        ("/view lib.rs", "pub fn visible_name"),
        ("/map visible_name", "lib.rs"),
        ("/todo add check", "check"),
        ("/remember workspace note", "Note saved locally"),
        ("/memory", "workspace note"),
        ("/skills show local", "local-skill"),
        ("/mcp list", "Configured servers"),
        ("/telemetry on", "telemetry ON"),
        ("/telemetry off", "telemetry OFF"),
    ] {
        let data = run(cli(root).arg(command), 0)?;
        assert!(
            data["data"].as_str().is_some_and(|s| s.contains(expected)),
            "{command} -> {data}"
        );
    }
    for command in [
        "/view-plan extra",
        "/nonsense private-note",
        "/edit 1",
        "/skills use local",
        "/view ../private",
    ] {
        let error = run(cli(root).arg(command), 1)?;
        assert!(!error.to_string().contains("set FIXO_MODEL"));
    }
    let out = agent(root, vec![message("literal")], &["--task", "/literal"], 0)?;
    assert_eq!(out["result"]["response"], "literal");
    Ok(())
}

#[test]
fn worker_and_parent_read_batches_share_the_configured_token_ceiling() -> Result<()> {
    for worker in [false, true] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        fs::write(root.join("first"), "alpha ".repeat(500))?;
        fs::write(root.join("second"), "beta ".repeat(500))?;
        let mut batch = reply("read_file", json!({"path":"first"}));
        let next = numbered(2, "read_file", json!({"path":"second"}));
        batch["choices"][0]["message"]["tool_calls"]
            .as_array_mut()
            .context("tool calls")?
            .push(next["choices"][0]["message"]["tool_calls"][0].clone());
        let mut finish = message("done");
        finish["_required_text"] = json!("Context-Budget Guard");
        finish["_exclude_text"] = json!("beta beta");
        let mut responses = vec![];
        if worker {
            responses.push(reply(
                "spawn_subagent",
                json!({"type":"Explore","task":"read both"}),
            ));
        }
        responses.extend([batch, finish]);
        if worker {
            responses.push(message("parent"));
        }
        let run = agent(
            root,
            responses,
            &["--context-tokens", "1024", "--workers", "1", "look"],
            0,
        )?;
        if !worker {
            assert_eq!(run["result"]["stats"]["deferred_reads"], 1);
        }
        assert_eq!(
            run["result"]["usage"]["requests"],
            if worker { 4 } else { 2 }
        );
    }
    Ok(())
}

#[test]
fn worker_context_files_cannot_bypass_the_model_token_limit() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("large"), "private ".repeat(3000))?;
    let mut done = message("blocked");
    done["_exclude_text"] = json!("private private");
    done["_required_text"] = json!("active turn exceeds");
    let run = agent(
        root,
        vec![
            reply(
                "spawn_subagent",
                json!({"type":"Explore","task":"check","contextFiles":["large"]}),
            ),
            done,
        ],
        &["--context-tokens", "1024", "--workers", "1", "look"],
        1,
    )?;
    assert_eq!(run["result"]["usage"]["requests"], 2);
    Ok(())
}

#[test]
fn rule_trust_persists_only_for_the_selected_project_and_never_grants_checks() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let other = root.join("nested");
    fs::create_dir_all(root.join(".fixo/rules"))?;
    fs::create_dir_all(&other)?;
    fs::write(root.join("AGENTS.md"), "scoped-agent-rule")?;
    fs::write(root.join("CLAUDE.md"), "blocked-rule")?;
    fs::write(root.join(".fixo/rules/test.md"), "trusted-nested-rule")?;
    fs::write(
        root.join(".fixo/permissions.json"),
        json!({"rules":[{"pattern":"Read(CLAUDE.md)","decision":"deny"}]}).to_string(),
    )?;
    fs::write(
        root.join(".freellmapi.yml"),
        "checkCommand: echo not-authorized\n",
    )?;
    let ask = |expected: bool, mode: &str| -> Result<()> {
        let mut answer = message("ok");
        answer["_guidance"] = if expected {
            json!({"include":["scoped-agent-rule","trusted-nested-rule"],"exclude":["blocked-rule"]})
        } else {
            json!({"exclude":["scoped-agent-rule","blocked-rule","trusted-nested-rule"]})
        };
        agent(root, vec![answer], &["--mode", mode, "hello"], 0)?;
        Ok(())
    };
    ask(false, "build")?;
    run(cli(root).arg("/trust yes"), 0)?;
    ask(true, "build")?;
    ask(false, "scout")?;
    let denied = run(cli(root).arg("/test"), 1)?;
    assert_eq!(denied["result"]["checks"], json!([]));
    let trust = run(
        cli(&other)
            .env("FIXO_HOME", root.join(".state"))
            .arg("/trust"),
        0,
    )?;
    assert!(
        trust["data"]
            .as_str()
            .is_some_and(|s| s.contains("Saved instruction trust false"))
    );
    run(cli(root).arg("/trust revoke"), 0)?;
    ask(false, "build")?;
    Ok(())
}

#[test]
fn instruction_changes_reach_the_next_provider_request_once() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    run(cli(root).arg("/trust yes"), 0)?;
    let mut turns = vec![];
    for (n,expect) in [
        json!({"exclude":["Repository guidance created","first-rule"],"next":{"root":root,"body":"first-rule"}}),
        json!({"include":["Repository guidance created","first-rule"],"next":{"root":root,"body":"second-rule"}}),
        json!({"include":["Repository guidance updated","second-rule"],"exclude":["first-rule"]}),
        json!({"include":["second-rule"],"exclude":["Repository guidance updated"],"next":{"root":root}}),
        json!({"include":["Repository guidance removed"],"exclude":["first-rule","second-rule"]}),
    ].into_iter().enumerate(){
        let mut answer=if n==4{message("ok")}else{
            let file=format!("file-{n}");
            fs::write(root.join(&file),"fixture")?;
            numbered((n+1) as u32,"read_file",json!({"path":file}))
        };
        answer["_guidance"]=expect;
        turns.push(answer);
    }
    let result = agent(root, turns, &["look"], 0)?;
    let id = result["result"]["session_id"].as_str().context("session")?;
    let log = run(cli(root).args(["--resume", id, "/log"]), 0)?.to_string();
    assert!(!log.contains("first-rule") && !log.contains("second-rule"));
    Ok(())
}

#[test]
fn workspace_mcp_registry_respects_precedence_and_never_executes_during_inspection() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let other = root.join("nested");
    fs::create_dir(&other)?;
    fs::create_dir_all(root.join(".state/v2"))?;
    let config = |command: &str| json!({"mcpServers":{"same":{"command":command}}}).to_string();
    fs::write(root.join(".fixo.yaml"), config("secondary"))?;
    fs::write(
        root.join(".fixo.yml"),
        json!({"mcpServers":{"same":{"command":"project"},"yml_only":{"command":"tool"}}})
            .to_string(),
    )?;
    let list = |trusted: bool| -> Result<String> {
        let mut cmd = cli(root);
        if trusted {
            cmd.arg("--trust-project");
        }
        Ok(run(cmd.arg("/mcp list"), 0)?["data"]
            .as_str()
            .context("list")?
            .to_owned())
    };
    assert!(!list(false)?.contains("same"));
    let trusted = list(true)?;
    assert!(trusted.contains("yml_only") && trusted.contains("same · project"));
    fs::rename(root.join(".fixo.yml"), root.join("ignored.yml"))?;
    assert!(!list(true)?.contains("yml_only") && list(true)?.contains("same · project"));
    fs::write(root.join(".state/v2/mcp.json"), config("profile"))?;
    assert!(list(true)?.contains("same · profile"));
    run(
        cli(root).args(["/mcp", "add", "same", "missing program", "private arg"]),
        0,
    )?;
    let entries = list(true)?;
    assert!(entries.contains("same · workspace") && !entries.contains("private arg"));
    let test = run(cli(root).arg("/mcp test same"), 0)?;
    assert!(
        test["data"]
            .as_str()
            .is_some_and(|s| s.contains("process not started"))
    );
    let outside = run(
        cli(&other)
            .env("FIXO_HOME", root.join(".state"))
            .arg("/mcp list"),
        0,
    )?;
    assert!(
        outside["data"]
            .as_str()
            .is_some_and(|s| s.contains("same · profile"))
    );
    for invalid in [
        "/mcp add same duplicate",
        "/mcp add bad/name missing",
        "/mcp add wrong [false]",
        "/mcp rm unknown",
    ] {
        run(cli(root).arg(invalid), 1)?;
    }
    run(
        cli(root).args(["--allow-mcp", "same:lookup", "/mcp rm same"]),
        1,
    )?;
    let text = inline(root, "/mcp remove same\n/mcp list\n/quit\n")?;
    assert!(
        text.contains("Removed workspace server") && text.contains("same · profile"),
        "{text}"
    );
    Ok(())
}

#[test]
fn provider_honors_retry_after_and_will_not_retry_long_waits() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let result = agent(
        root,
        vec![
            json!({"_http":429,"_retry_after":"0.01"}),
            json!({"_http":503,"_retry_after":"Sun, 06 Nov 1994 08:49:37 GMT"}),
            message("done"),
        ],
        &["hi"],
        0,
    )?;
    assert_eq!(result["result"]["usage"]["retries"], 2);
    let (url, server) = serve(vec![json!({"_http":429,"_retry_after":"120"})])?;
    let mut cmd = cli(root);
    cmd.env("FIXO_API_URL", url).args(["--model", "test"]);
    let text = conversation(cmd, "one\ntwo\n/exit\n")?;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    ensure!(
        text.contains("HTTP 429") && text.contains("Provider in cooldown"),
        "{text}"
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_during_provider_backoff_does_not_send_a_second_request() -> Result<()> {
    use tokio_util::sync::CancellationToken;
    let (url, server) = serve(vec![json!({"_http":503,"_retry_after":"25"})])?;
    let backup = std::net::TcpListener::bind("127.0.0.1:0")?;
    backup.set_nonblocking(true)?;
    let endpoint = format!("http://{}/v1", backup.local_addr()?);
    let fallback = fixo_providers::Provider::new("openai", Some(&endpoint), "test", String::new())?;
    let provider = fixo_providers::Provider::new("openai", Some(&url), "test", String::new())?
        .with_fallback("backup", fallback)?;
    let cancel = CancellationToken::new();
    let emit = |event| {
        if let fixo_core::Event::Retry { attempt, delay_ms } = event {
            assert_eq!((attempt, delay_ms), (1, 25000));
            cancel.cancel();
        }
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        provider.chat(
            "test",
            &[fixo_core::Message::User { text: "hey".into() }],
            &[],
            &cancel,
            &emit,
        ),
    )
    .await?;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    ensure!(
        cancel.is_cancelled() && result.is_err_and(|e| e.to_string().contains("cancelled")),
        "expected cancellation"
    );
    assert!(provider.usage_by_route().is_empty());
    assert!(provider.fallback_used().is_none());
    assert!(
        backup
            .accept()
            .is_err_and(|err| err.kind() == std::io::ErrorKind::WouldBlock)
    );
    Ok(())
}

#[test]
fn skill_metadata_is_scoped_and_only_selected_bodies_reach_the_model() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    for (folder, content) in [
        (
            ".state/skills/global",
            "---\r\nname: inspect\r\ndescription: Check source\r\n---\r\nprofile-body",
        ),
        (".state/skills/other", "not-selected"),
        (".state/skills/broken", "---\nname: [\n---\ninvalid"),
        (
            ".fixocli/skills/project",
            "---\nname: inspect\ndescription: Project override\n---\nproject-body",
        ),
        (".fixocli/skills/refused", "inaccessible"),
    ] {
        fs::create_dir_all(root.join(folder))?;
        fs::write(root.join(folder).join("SKILL.md"), content)?;
    }
    fs::create_dir(root.join(".fixo"))?;
    fs::write(
        root.join(".fixo/permissions.json"),
        json!({"rules":[{"pattern":"Read(.fixocli/skills/refused/SKILL.md)","decision":"deny"}]})
            .to_string(),
    )?;
    let list = run(cli(root).arg("/skills"), 0)?;
    let view = list["data"].as_str().context("list")?;
    assert!(
        view.contains("inspect")
            && view.contains("Check source")
            && !view.contains("broken")
            && !view.contains("Project override"),
        "{view}"
    );
    let local = run(cli(root).args(["--trust-project", "/skills"]), 0)?;
    let view = local["data"].as_str().context("list")?;
    assert!(
        view.contains("Project override") && !view.contains("refused"),
        "{view}"
    );
    for (flag, body, excluded) in [
        (false, "profile-body", "project-body"),
        (true, "project-body", "profile-body"),
    ] {
        let mut flags = vec!["--skill", "inspect"];
        if flag {
            flags.push("--trust-project");
        }
        flags.push("hello");
        let mut response = message("done");
        response["_guidance"] = json!({"include":[body],"exclude":[excluded,"not-selected","Project override","Check source"]});
        agent(root, vec![response], &flags, 0)?;
    }
    Ok(())
}

#[test]
fn runs_record_current_tasks_and_exclude_snapshots_before_limiting() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let first = agent(root, vec![message("answer")], &["initial question"], 0)?;
    let id = first["result"]["session_id"].as_str().context("session")?;
    let second = agent(
        root,
        vec![message("followup")],
        &["--resume", id, "next question"],
        0,
    )?;
    let latest = second["result"]["session_id"].as_str().context("session")?;
    let report = &second["result"]["run"];
    assert_eq!(report["task"], "next question");
    assert_eq!(report["model"], "test");
    assert!(
        report["started_ms"]
            .as_u64()
            .is_some_and(|t| t > 0 && report["ended_ms"].as_u64().is_some_and(|end| end >= t))
    );
    let db = fixo_storage::Store::open(&root.join(".state"))?;
    for i in 0..102 {
        db.snapshot(root, latest, None, &format!("copy {i}"))?;
    }
    let list = run(cli(root).arg("/runs 1"), 0)?;
    let line = list["data"].as_str().context("runs")?;
    ensure!(
        line.contains("next question")
            && line.contains(latest)
            && !line.contains("initial question")
            && !line.contains("copy"),
        "{line}"
    );
    let shown = run(cli(root).arg("/show-run"), 0)?;
    assert_eq!(
        serde_json::from_str::<Value>(shown["data"].as_str().context("report")?)?,
        second["result"]
    );
    run(cli(root).arg("/runs 0"), 1)?;
    run(cli(root).arg("/runs 101"), 1)?;
    let other = root.join("other");
    fs::create_dir(&other)?;
    run(
        cli(&other)
            .env("FIXO_HOME", root.join(".state"))
            .args(["/show-run", latest]),
        1,
    )?;
    Ok(())
}

#[test]
fn search_delivers_scoped_redacted_context_around_a_distant_match() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("src/mod.rs"),
        format!(
            "{} TOKEN={} needle[1] nearby",
            "字".repeat(500),
            "private".repeat(120)
        ),
    )?;
    for path in ["else.rs", "src/note.txt", "src/ignored.rs", "src/denied.rs"] {
        fs::write(root.join(path), "needle[1] excluded-context")?;
    }
    fs::write(root.join(".gitignore"), "src/ignored.rs\n")?;
    fs::create_dir(root.join(".fixo"))?;
    fs::write(
        root.join(".fixo/permissions.json"),
        json!({"rules":[{"pattern":"Read(src/denied.rs)","decision":"deny"}]}).to_string(),
    )?;
    let mut finish = message("done");
    finish["_required_text"] = json!("[redacted] needle[1] nearby");
    finish["_exclude_text"] = json!("excluded-context");
    agent(
        root,
        vec![
            reply(
                "search_code",
                json!({"query":"needle[1]","path":"src","file_pattern":"*.rs","literal":true}),
            ),
            finish,
        ],
        &["look"],
        0,
    )?;
    Ok(())
}

#[test]
fn scout_uses_only_selected_search_providers_and_exact_queries() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let mut finish = message("search failed");
    finish["_required_text"] = json!("brave (no credential)");
    finish["_exclude_text"] = json!("ddg (");
    let (endpoint, server) = serve(vec![reply("web_search", json!({"query":"docs"})), finish])?;
    let result = run(
        cli(root)
            .env("FIXO_API_URL", endpoint)
            .env("BRAVE_API_KEY", "")
            .args([
                "--model",
                "test",
                "--mode",
                "scout",
                "--allow-search",
                "docs",
                "--search-provider",
                "brave",
                "search",
            ]),
        1,
    )?;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    assert_eq!(result["result"]["reason"], "tool failed");
    for (call, args) in [
        (
            reply("web_search", json!({"query":"different"})),
            ["--allow-search", "docs"],
        ),
        (
            reply("web_fetch", json!({"url":"https://example.invalid/b"})),
            ["--allow-url", "https://example.invalid/a"],
        ),
        (
            reply("web_fetch", json!({"url":"http://example.invalid/"})),
            ["--allow-url", "http://example.invalid/"],
        ),
    ] {
        let result = agent(
            root,
            vec![call, message("denied")],
            &["--mode", "scout", args[0], args[1], "look"],
            1,
        )?;
        assert_eq!(result["result"]["reason"], "tool failed");
    }
    Ok(())
}

#[test]
fn local_review_covers_staged_and_unstaged_changes_without_disclosing_source() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let git = |args: &[&str]| -> Result<()> {
        let out = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "core.hooksPath=no-hooks",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "user.name=Fixture",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()?;
        ensure!(out.status.success(), "Git fixture failed");
        Ok(())
    };
    git(&["init"])?;
    fs::write(root.join("a file.ts"), "// TODO remove\n")?;
    fs::write(root.join("b.ts"), "first\n")?;
    git(&["add", "a file.ts", "b.ts"])?;
    git(&["commit", "-m", "base"])?;
    fs::write(
        root.join("a file.ts"),
        "const password = 'private-value';   \n",
    )?;
    git(&["add", "a file.ts"])?;
    fs::write(root.join("b.ts"), "first\n// FIXME later\n")?;
    let review = run(cli(root).arg("/review"), 0)?;
    let text = review["data"].as_str().context("review")?;
    assert!(
        text.contains("P1 a file.ts:1")
            && text.contains("P3 b.ts:2")
            && text.contains("whitespace check failed"),
        "{text}"
    );
    assert_eq!(text.matches("Unfinished work").count(), 1);
    assert!(!text.contains("private-value"));
    Ok(())
}

#[test]
fn excerpts_and_search_never_forward_the_middle_of_a_private_key() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(
        root.join("mixed.txt"),
        "-----BEGIN PRIVATE KEY-----\ninside-fixture\n-----END PRIVATE KEY-----\n",
    )?;
    fs::write(root.join("public.txt"), "inside-public\n")?;
    let mut search = numbered(2, "search_code", json!({"query":"inside-"}));
    search["_required_text"] = json!("file contains private key material");
    search["_exclude_text"] = json!("inside-fixture");
    let mut finish = message("done");
    finish["_required_text"] = json!("inside-public");
    finish["_exclude_text"] = json!("inside-fixture");
    agent(
        root,
        vec![
            reply(
                "read_file",
                json!({"path":"mixed.txt","startLine":2,"endLine":2}),
            ),
            search,
            finish,
        ],
        &["look"],
        1,
    )?;
    Ok(())
}

#[test]
fn no_action_or_todo_alone_cannot_complete_a_requested_code_change() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    for task in [
        "Review the code and fix the defect",
        "Can you make a new file?",
        "Add a todo and implement the feature",
    ] {
        let v = agent(
            root,
            vec![
                reply("todo_write", json!({"op":"add","content":"work remains"})),
                message("done"),
            ],
            &[task],
            1,
        )?;
        assert_eq!(v["result"]["reason"], "no action taken");
    }
    let mut analysis = message("explanation");
    analysis["_tools"] = json!([
        "read_file",
        "list_dir",
        "glob_files",
        "search_code",
        "extract_imports",
        "extract_symbols",
        "todo_read",
        "ask_user_question"
    ]);
    agent(
        root,
        vec![analysis],
        &[
            "--allow-command",
            "echo test",
            "--workers",
            "2",
            "--allow-edit",
            "a",
            "explain how to change the code",
        ],
        0,
    )?;
    Ok(())
}

#[test]
fn selected_skill_prompt_is_bounded_without_mutating_the_source() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let dir = root.join(".state/skills/example");
    fs::create_dir_all(&dir)?;
    let file = dir.join("SKILL.md");
    let source = format!("named example {}outside-cap", "字".repeat(8000));
    fs::write(&file, &source)?;
    let mut result = message("done");
    result["_guidance"] = json!({"include":["User-selected skill example","named example","truncated to 8000 characters","str_replace"],"exclude":["outside-cap"]});
    agent(root, vec![result], &["--skill", "example", "hello"], 0)?;
    assert_eq!(fs::read_to_string(file)?, source);
    Ok(())
}
#[test]
fn project_overview_can_answer_with_a_single_small_request() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("README.md"),
        "# Pantry\nCompare grocery prices from two CSV files and select the cheapest store for each product.",
    )?;
    fs::write(root.join("src/main.rs"), "fn main(){compare_prices()}")?;
    let mut answer = message("Pantry compares prices.");
    answer["_tools"] = json!([]);
    answer["_required_text"] = json!("compare_prices");
    let result = agent(
        root,
        vec![answer],
        &["can you explain me this project ?"],
        0,
    )?;
    assert_eq!(result["result"]["usage"]["requests"], 1);
    Ok(())
}

#[test]
fn rejected_tools_are_private_and_only_brief_reviews_can_finish_without_tools() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/main.rs"), "fn main(){ panic!(\"todo\"); }")?;
    let rejected = json!({"_http":400,"error":{"code":"tool_use_failed","message":"private_error","failed_generation":"private_payload"}});
    let mut cited = message("src/main.rs | panic! | The program stops immediately.");
    cited["_tools"] = json!([]);
    cited["_exclude_text"] = json!("private_payload");
    let result = agent(
        root,
        vec![rejected.clone(), cited],
        &["Identify three issues in this project in three lines."],
        0,
    )?;
    ensure!(
        result["result"]["response"]
            .as_str()
            .is_some_and(|s| s.contains("stops immediately"))
    );
    let failed = agent(
        root,
        vec![rejected.clone()],
        &["--allow-edit", "src/main.rs", "Fix src/main.rs"],
        1,
    )?;
    let reason = failed["result"]["reason"].as_str().context("error")?;
    ensure!(
        reason.contains("HTTP 400") && reason.contains("invalid tool call"),
        "{reason}"
    );
    ensure!(!failed.to_string().contains("private_"));
    let id = failed["result"]["session_id"].as_str().context("session")?;
    ensure!(!inline(root, &format!("/log {id}\n/exit\n"))?.contains("private_"));
    let unknown = agent(
        root,
        vec![json!({"_http":400,"error":{"message":"private_payload"}})],
        &["What is this?"],
        1,
    )?;
    ensure!(unknown.to_string().contains("HTTP 400") && !unknown.to_string().contains("private_"));
    let repeated = agent(
        root,
        vec![rejected.clone(), rejected],
        &["Identify three issues in this project in three lines."],
        1,
    )?;
    ensure!(repeated.to_string().contains("HTTP 400"));
    Ok(())
}

#[test]
fn brief_review_final_request_has_evidence_without_tool_protocol_history() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/main.rs"), "fn main(){ demo(); }")?;
    fs::write(root.join("src/demo.rs"), "fn demo(){ unreachable!() }")?;
    let mut answer = message("src/demo.rs | unreachable!() | Running this stops the program.");
    answer["_tools"] = json!([]);
    answer["_exclude_text"] = json!("tool_call_id");
    answer["_required_text"] = json!("fn demo(){ unreachable!() }");
    let result = agent(
        root,
        vec![
            reply("list_dir", json!({"path":"."})),
            numbered(2, "list_dir", json!({"path":"src"})),
            numbered(3, "read_file", json!({"path":"src/demo.rs"})),
            answer,
        ],
        &["Identify three critical issues in this project in three lines."],
        0,
    )?;
    ensure!(
        result["result"]["response"]
            .as_str()
            .is_some_and(|s| s.contains("Running this stops"))
    );
    let id = result["result"]["session_id"].as_str().context("session")?;
    let log = inline(root, &format!("/log {id}\n/exit\n"))?;
    ensure!(
        log.contains("unreachable!()") && log.contains("Tool"),
        "{log}"
    );
    Ok(())
}

#[test]
fn explicit_read_first_records_a_real_read_and_honors_write_checks() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("limit.rs"), "const TOTAL: usize = 18;")?;
    let mut edit = reply(
        "str_replace",
        json!({"path":"limit.rs","oldString":"usize = 18","newString":"usize = 19"}),
    );
    edit["_required_text"] = json!("const TOTAL: usize = 18;");
    let result = agent(
        root,
        vec![edit, message("Changed the limit.")],
        &[
            "--allow-edit",
            "limit.rs",
            "--max-turns",
            "2",
            "--check",
            pass(),
            "Change limit.rs to 19. Read before editing.",
        ],
        0,
    )?;
    assert_eq!(result["result"]["verification"], "passed");
    assert_eq!(
        fs::read_to_string(root.join("limit.rs"))?,
        "const TOTAL: usize = 19;"
    );
    assert_eq!(result["result"]["usage"]["requests"], 2);
    let local = run(
        cli(root).env("FIXO_API_URL", "http://127.0.0.1:1").args([
            "--model",
            "test",
            "Read limit.rs and give just the integer assigned to TOTAL.",
        ]),
        0,
    )?;
    assert_eq!(local["result"]["response"], "19");
    assert_eq!(local["result"]["usage"]["requests"], 0);
    let answer = agent(
        root,
        vec![
            reply("read_file", json!({"path":"limit.rs"})),
            message("The value of TOTAL is 19."),
        ],
        &["Read limit.rs and give just the integer representing the current limit."],
        0,
    )?;
    assert_eq!(answer["result"]["response"], "19");
    let id = answer["result"]["session_id"].as_str().context("id")?;
    ensure!(!inline(root, &format!("/log {id}\n/exit\n"))?.contains("The value of TOTAL is"));
    Ok(())
}

#[test]
fn effort_is_session_scoped_and_reports_inactive_endpoints() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut client = cli(root.path());
    client.args([
        "--provider",
        "groq",
        "--model",
        "openai/gpt-oss-20b",
        "--effort",
        "medium",
    ]);
    let session = conversation(
        client,
        "/effort\n/effort high\n/effort invalid\n/effort\n/exit\n",
    )?;
    ensure!(
        session.contains("medium · for this session")
            && session.matches("high · for this session").count() == 2
            && session.contains("Use /effort"),
        "{session}"
    );
    let mut other = cli(root.path());
    other.env("FIXO_API_URL", "http://127.0.0.1:1").args([
        "--provider",
        "groq",
        "--model",
        "openai/gpt-oss-20b",
    ]);
    let fresh = conversation(other, "/effort\n/exit\n")?;
    ensure!(fresh.contains("auto · inactive"), "{fresh}");
    Ok(())
}

#[test]
fn rejected_repair_regenerates_once_without_replaying_edits_or_disclosing_failures() -> Result<()> {
    let error = json!({"code":"tool_use_failed","failed_generation":"PRIVATE_GENERATION"});
    for rejected in [
        json!({"_http":400,"error":error}),
        json!({"_stream":format!("data: {}\n\n",json!({"error":error}))}),
    ] {
        check_rejected_repair(rejected)?;
    }
    Ok(())
}
fn check_rejected_repair(rejected: Value) -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::create_dir(root.join("tests"))?;
    fs::write(root.join("lib.rs"), "const SIZE: u8 = 1;\n")?;
    fs::write(root.join("tests/check.rs"), "assert_eq!(SIZE, 2);")?;
    let empty = run(cli(root).arg("/diff"), 0)?;
    assert!(
        empty["data"]
            .as_str()
            .is_some_and(|s| s.contains("No Git checkout"))
    );
    let mut edit = reply(
        "str_replace",
        json!({"path":"lib.rs","oldString":"u8 = 1","newString":"u8 = 2"}),
    );
    edit["_exclude_text"] = json!("PRIVATE_GENERATION");
    edit["_tools"] = json!(["str_replace", "read_file"]);
    let task = "Fix lib.rs. Test fails at tests/check.rs:1. Use read_file then str_replace.";
    let result = agent(
        root,
        vec![rejected, edit, message("Changed SIZE.")],
        &[
            "--allow-edit",
            "lib.rs",
            "--max-turns",
            "3",
            "--check",
            pass(),
            task,
        ],
        0,
    )?;
    assert_eq!(result["result"]["verification"], "passed");
    let diff = run(cli(root).arg("/diff"), 0)?;
    let text = diff["data"].as_str().context("journal diff")?;
    ensure!(
        text.contains("-const SIZE: u8 = 1;") && text.contains("+const SIZE: u8 = 2;"),
        "{text}"
    );
    let history = inline(root, "/log\n/review\n/diff\n/exit\n")?;
    ensure!(
        history.contains("outside Git")
            && !history.contains("PRIVATE_GENERATION")
            && !history.contains("usage: git")
    );
    Ok(())
}

#[test]
fn repair_reads_only_the_cited_test_line_before_the_first_provider_call() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::create_dir(root.join("tests"))?;
    fs::write(root.join("limit.rs"), "const TOTAL: usize = 18;")?;
    let test = "// unrelated_comment\nassert_eq!(TOTAL, 19);\n// unrelated_comment";
    fs::write(root.join("tests/check.rs"), test)?;
    let mut edit = reply(
        "str_replace",
        json!({"path":"limit.rs","oldString":"usize = 18","newString":"usize = 19"}),
    );
    edit["_required_text"] = json!("assert_eq!(TOTAL, 19);");
    edit["_exclude_text"] = json!("unrelated_comment");
    edit["_tools"] = json!(["str_replace"]);
    let mut finish = message("Updated the value.");
    finish["_tools"] = json!([]);
    let result = agent(
        root,
        vec![edit, finish],
        &[
            "--allow-edit",
            "limit.rs",
            "--max-turns",
            "3",
            "--check",
            pass(),
            "Fix limit.rs. The test fails at tests/check.rs:2. Use read_file then str_replace.",
        ],
        0,
    )?;
    assert_eq!(result["result"]["verification"], "passed");
    assert_eq!(
        fs::read_to_string(root.join("limit.rs"))?,
        "const TOTAL: usize = 19;"
    );
    assert_eq!(fs::read_to_string(root.join("tests/check.rs"))?, test);
    assert_eq!(result["result"]["usage"]["requests"], 2);
    Ok(())
}

#[test]
fn exact_constant_queries_refuse_ambiguous_and_protected_sources() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let ask = || {
        run(
            cli(root).env("FIXO_API_URL", "http://127.0.0.1:1").args([
                "--model",
                "test",
                "Read limit.rs and give just the integer assigned to TOTAL.",
            ]),
            1,
        )
    };
    for source in [
        "const TOTAL:u32=1; mod other {const TOTAL:u32=7;}",
        "const TOTAL:u32=10/2;",
        "// -----BEGIN PRIVATE KEY-----\nconst TOTAL:u32=33;",
    ] {
        fs::write(root.join("limit.rs"), source)?;
        let result = ask()?;
        assert_eq!(result["result"]["usage"]["requests"], 0);
        ensure!(!result.to_string().contains("provider connection failed"));
    }
    fs::write(root.join("limit.rs"), "const TOTAL:u32=383838;")?;
    fs::create_dir(root.join(".fixo"))?;
    fs::write(
        root.join(".fixo/permissions.json"),
        r#"{"rules":[{"decision":"deny","pattern":"Read(limit.rs)"}]}"#,
    )?;
    ensure!(!ask()?.to_string().contains("383838"));
    Ok(())
}

#[test]
fn unverified_success_text_from_failed_edits_never_enters_history() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("note"), "unchanged")?;
    let result = agent(
        root,
        vec![
            reply(
                "str_replace",
                json!({"path":"note","oldString":"unchanged","newString":"changed"}),
            ),
            message("Everything was fixed."),
        ],
        &["--allow-edit", "note", "Fix note"],
        1,
    )?;
    let id = result["result"]["session_id"].as_str().context("session")?;
    ensure!(!inline(root, &format!("/log {id}\n/exit\n"))?.contains("Everything was fixed."));
    assert_eq!(fs::read_to_string(root.join("note"))?, "unchanged");
    Ok(())
}

#[test]
fn concise_project_reviews_only_publish_citations_from_the_current_turn() -> Result<()> {
    let temp = tempfile::tempdir()?;
    fs::create_dir(temp.path().join("src"))?;
    fs::write(
        temp.path().join("src/main.rs"),
        "fn main(){panic!(\"todo\");}",
    )?;
    let args = ["Can you identify three critical issues in this entire project in three lines?"];
    let answer = message(
        "src/main.rs | panic! | Exits immediately.\nui.js | fake | Made up claim\nsrc/main.rs | not_a_function() | Wrong claim",
    );
    let result = agent(temp.path(), vec![answer], &args, 0)?;
    assert_eq!(
        result["result"]["response"],
        "• Exits immediately. (src/main.rs · panic!)"
    );
    let invalid = agent(
        temp.path(),
        vec![message("There is a broken frontend.")],
        &args,
        1,
    )?;
    ensure!(!invalid.to_string().contains("broken frontend"));
    ensure!(invalid.to_string().contains("No findings"));
    let id = invalid["result"]["session_id"]
        .as_str()
        .context("session")?;
    let log = inline(temp.path(), &format!("/log {id}\n/exit\n"))?;
    ensure!(
        log.contains("three critical issues") && !log.contains("broken frontend"),
        "{log}"
    );
    let mut read = reply("read_file", json!({"path":"src/check.rs"}));
    read["_required_text"] = json!("panic!");
    fs::write(
        temp.path().join("src/check.rs"),
        "fn check(){unimplemented!()}",
    )?;
    let result = agent(
        temp.path(),
        vec![
            read,
            message("src/check.rs | unimplemented! | Running this crashes."),
        ],
        &args,
        0,
    )?;
    ensure!(
        result["result"]["response"]
            .as_str()
            .is_some_and(|s| s.contains("Running this crashes"))
    );
    Ok(())
}

#[test]
fn source_evidence_is_scoped_to_the_turn_and_rechecks_access_and_content() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("src"))?;
    let path = root.join("src/lib.rs");
    fs::write(
        &path,
        format!(
            "{}pub fn broken() {{ panic!(\"oops\"); }}\n",
            "//! Documentation\n".repeat(24)
        ),
    )?;
    let result = agent(
        root,
        vec![message("src/lib.rs | panic! | The app crashes.")],
        &["Identify three issues in this project in three lines in plain English."],
        0,
    )?;
    let id = result["result"]["session_id"].as_str().context("session")?;
    let inspect = || inline(root, &format!("/evidence {id}\n/quit\n"));
    let proof = inspect()?;
    ensure!(
        proof.contains("src/lib.rs:25") && proof.contains("panic!"),
        "{proof}"
    );
    fs::write(
        &path,
        format!("{}pub fn replacement() {{}}", "// changed\n".repeat(24)),
    )?;
    let stale = inspect()?;
    ensure!(
        stale.contains("Line changed") && !stale.contains("replacement"),
        "{stale}"
    );
    fs::create_dir(root.join(".fixo"))?;
    fs::write(
        root.join(".fixo/permissions.json"),
        r#"{"rules":[{"decision":"deny","pattern":"Read(src/lib.rs)"}]}"#,
    )?;
    let denied = inspect()?;
    ensure!(
        denied.contains("access denied") && !denied.contains("replacement"),
        "{denied}"
    );
    Ok(())
}

#[test]
fn project_language_needs_no_model_when_the_entry_point_is_unambiguous() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("README.md"), "Unrelated documentation")?;
    fs::write(root.join("Cargo.toml"), "[package]")?;
    fs::write(root.join("src/main.rs"), "fn main(){compare_prices()}")?;
    let result = run(
        cli(root).env("FIXO_API_URL", "http://127.0.0.1:1").args([
            "--model",
            "test",
            "What language is the demo written in?",
        ]),
        0,
    )?;
    assert_eq!(result["result"]["usage"]["requests"], 0);
    assert_eq!(
        result["result"]["response"],
        "The project uses Rust, based on src/main.rs and Cargo.toml."
    );
    fs::write(root.join("package.json"), "{}")?;
    let mut inspect = message("Mixed project.");
    inspect["_exclude_text"] = json!("compare_prices");
    agent(
        root,
        vec![inspect],
        &["What language is the demo written in?"],
        0,
    )?;
    Ok(())
}

#[test]
fn explicit_length_stop_resumes_only_valid_text() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let stop = json!({"choices":[{"delta":{"content":"Rice costs "},"finish_reason":"length"}],"x_groq":{"usage":{"prompt_tokens":12,"completion_tokens":3}}});
    let response = json!({"_stream":format!("data: {stop}\n\ndata: [DONE]\n\n")});
    let mut next = message("less.");
    next["_resume"] = json!("Rice costs ");
    let result = agent(
        temp.path(),
        vec![response, next],
        &["--stream-resume-attempts", "1", "compare prices"],
        0,
    )?;
    assert_eq!(result["result"]["response"], "Rice costs less.");
    assert_eq!(result["result"]["usage"]["requests"], 2);
    assert_eq!(result["result"]["usage"]["input_tokens"], 12);
    let reject = json!({"choices":[{"delta":{"content":"draft","tool_calls":[{"id":"t","index":0,"function":{"name":"write_file","arguments":"{"}}]},"finish_reason":"length"}]});
    let result = agent(
        temp.path(),
        vec![json!({"_stream":format!("data: {reject}\n\ndata: [DONE]\n\n")})],
        &["--stream-resume-attempts", "2", "write a note"],
        1,
    )?;
    ensure!(
        result["result"]["reason"]
            .as_str()
            .is_some_and(|s| s.contains("No partial call"))
    );
    Ok(())
}

#[test]
fn failed_searches_and_jobs_cannot_be_cleared_by_unrelated_results() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(root.join("file"), "needle")?;
    for (one, two) in [
        (
            reply("search_code", json!({"query":"("})),
            numbered(2, "search_code", json!({"query":"needle"})),
        ),
        (
            reply("glob_files", json!({"pattern":"!"})),
            numbered(2, "glob_files", json!({"pattern":"*"})),
        ),
    ] {
        let r = agent(root, vec![one, two, message("ok")], &["inspect"], 1)?;
        assert_eq!(r["result"]["reason"], "tool failed");
    }
    let r = agent(
        root,
        vec![
            reply("run_command_async", json!({"cmd":"echo","args":["other"]})),
            numbered(
                2,
                "run_command_async",
                json!({"cmd":"echo","args":["granted"]}),
            ),
            numbered(
                3,
                "get_command_output",
                json!({"task_ids":["$PREVIOUS_JOB"],"timeout_ms":5000}),
            ),
            message("ok"),
        ],
        &["--allow-command", "echo granted", "test"],
        1,
    )?;
    assert_eq!(r["result"]["reason"], "tool failed");
    Ok(())
}

#[test]
fn reading_successive_ranges_is_progress_but_unchanged_reads_are_shortened() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("long"), "same\n".repeat(8))?;
    let mut responses = (1..=8)
        .map(|i| {
            numbered(
                i,
                "read_file",
                json!({"path":"long","startLine":i,"endLine":i}),
            )
        })
        .collect::<Vec<_>>();
    let mut done = message("done");
    done["_exclude_text"] = json!("Repeated access");
    responses.push(done);
    agent(root, responses, &["--max-turns", "12", "inspect source"], 0)?;
    let mut requests = (1..=4)
        .map(|i| {
            numbered(
                i,
                "read_file",
                json!({"path":if i%2==0 {"./long"}else{"long"}}),
            )
        })
        .collect::<Vec<_>>();
    let mut done = message("done");
    done["_required_text"] = json!("Identical file read omitted");
    requests.push(done);
    agent(root, requests, &["--max-turns", "12", "inspect source"], 0)?;
    Ok(())
}

#[test]
fn large_tool_results_keep_a_local_redacted_copy_and_both_ends_on_the_wire() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let cmd = if cfg!(windows) {
        "type result.txt"
    } else {
        "cat result.txt"
    };
    fs::write(
        root.join("result.txt"),
        format!(
            "start-output\n{}center-output\nTOKEN=hidden-credential\n{}last-output\n",
            "字".repeat(10800),
            "字".repeat(10800)
        ),
    )?;
    let mut finish = message("ok");
    finish["_required_text"] = json!("Full redacted result available locally");
    finish["_exclude_text"] = json!("center-output");
    let r = agent(
        root,
        vec![reply("run_command", json!({"command":cmd})), finish],
        &["--allow-command", cmd, "inspect"],
        0,
    )?;
    assert_eq!(r["result"]["stats"]["outputs_shortened"], 1);
    let id = r["result"]["session_id"].as_str().context("run id")?;
    let log = run(cli(root).args(["/log", id]), 0)?;
    let preview = log["data"].as_str().context("log")?;
    assert!(
        preview.contains("start-output")
            && preview.contains("last-output")
            && !preview.contains("center-output")
    );
    let retained = run(cli(root).args(["/show-run", id, "output", "1"]), 0)?;
    let body = retained["data"].as_str().context("output")?;
    assert!(body.contains("center-output") && !body.contains("hidden-credential"));
    Ok(())
}

#[test]
fn workspace_recall_is_relevant_opt_in_redacted_and_disabled_in_scout() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    run(
        cli(root).arg("/remember Use SQLite for saved notes TOKEN=hidden-fixture"),
        0,
    )?;
    run(cli(root).arg("/remember Styles use CSS"), 0)?;
    let ranked = run(cli(root).arg("/memory sqlite"), 0)?;
    let facts = ranked["data"].as_str().context("facts")?;
    assert!(
        facts.contains("saved notes")
            && !facts.contains("CSS")
            && !facts.contains("hidden-fixture")
    );
    for (flags, enabled) in [
        (vec!["sqlite"], false),
        (vec!["--recall", "sqlite"], true),
        (vec!["--mode", "scout", "--recall", "sqlite"], false),
    ] {
        let mut done = message("done");
        done["_guidance"] = if enabled {
            json!({"include":["saved notes"],"exclude":["Styles use CSS","hidden-fixture"]})
        } else {
            json!({"exclude":["saved notes","Styles use CSS","hidden-fixture"]})
        };
        agent(root, vec![done], &flags, 0)?;
    }
    run(cli(root).arg("/forget confirm"), 0)?;
    let mut done = message("done");
    done["_exclude_text"] = json!("saved notes");
    agent(root, vec![done], &["--recall", "sqlite"], 0)?;
    Ok(())
}

#[test]
fn read_only_followups_share_inspection_evidence_and_leave_saved_plan_intact() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(root.join("src.ts"), "export const valid = false;")?;
    let task = "Create a detailed implementation plan for src.ts";
    let plan = "## Phase 1\n- [ ] Fix src.ts:1 and run checks";
    agent(root, vec![message(plan)], &[task], 1)?;
    assert!(run(cli(root).arg("/view-plan"), 1)?.get("data").is_none());
    let first = agent(
        root,
        vec![reply("read_file", json!({"path":"src.ts"})), message(plan)],
        &[task],
        0,
    )?;
    let saved = run(cli(root).arg("/view-plan"), 0)?;
    assert_eq!(saved["data"]["inspected"], json!(["src.ts"]));
    let mut previous = first;
    for question in [
        "Give me the list of mistakes found in the audit",
        "Did you read every file?",
    ] {
        let mut answer = message("Only src.ts was inspected");
        answer["_required_text"] = json!("src.ts:1");
        answer["_tools"] = json!([
            "read_file",
            "list_dir",
            "glob_files",
            "search_code",
            "extract_imports",
            "extract_symbols",
            "todo_read",
            "ask_user_question"
        ]);
        let id = previous["result"]["session_id"]
            .as_str()
            .context("session")?;
        previous = agent(
            root,
            vec![answer],
            &[
                "--resume",
                id,
                "--allow-edit",
                "src.ts",
                "--allow-command",
                "echo hi",
                question,
            ],
            0,
        )?;
        assert_eq!(previous["result"]["outcome"], "answered");
        assert_eq!(run(cli(root).arg("/view-plan"), 0)?["data"], saved["data"]);
    }
    assert_eq!(
        fs::read_to_string(root.join("src.ts"))?,
        "export const valid = false;"
    );
    Ok(())
}

#[test]
fn model_cache_rejects_revoked_credentials_stale_entries_and_shared_endpoints() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let (url, server) = serve(vec![
        json!({"_models":true,"data":[{"id":"private-model"}]}),
        json!({"_models":true,"_http":401}),
        json!({"_models":true,"_http":403}),
        json!({"_models":true,"_http":503}),
        json!({"_models":true,"_http":503}),
        json!({"_models":true,"data":[{"id":42}]}),
        json!({"_models":true,"_http":503}),
        json!({"_models":true,"_http":503}),
    ])?;
    let query = |profile: &str, key: &str, exit: i32| {
        run(
            cli(root)
                .env("FIXO_API_URL", &url)
                .env("FIXO_API_KEY", key)
                .args(["--provider", profile, "models"]),
            exit,
        )
    };
    assert_eq!(
        query("openai", "first", 0)?["data"]["models"],
        json!(["private-model"])
    );
    for (name, key) in [
        ("openai", "first"),
        ("openai", "first"),
        ("openai", "second"),
        ("groq", "first"),
        ("openai", "first"),
    ] {
        let error = query(name, key, 1)?;
        assert!(!error.to_string().contains("private-model"));
    }
    let db = fixo_storage::Store::open(&root.join(".state"))?;
    let id = fixo_providers::Provider::new("openai", Some(&url), "discovery", "first".into())?
        .catalog_id();
    assert_eq!(db.preference(&id)?["models"], json!(["private-model"]));
    for timestamp in [0, u64::MAX] {
        db.set_preference(&id, &json!({"models":["stale"],"updated":timestamp}))?;
        assert!(!query("openai", "first", 1)?.to_string().contains("stale"));
    }
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    Ok(())
}

#[test]
fn provider_health_is_local_and_counts_retries_without_disclosing_endpoints() -> Result<()> {
    let t = tempfile::tempdir()?;
    let (url, server) = serve(vec![json!({"_http":429}), message("request worked")])?;
    let mut c = cli(t.path());
    c.env("FIXO_API_URL", &url)
        .args(["--model", "test", "--provider", "openai"]);
    let text = conversation(c, "/providers health\nhello\n/providers health\n/exit\n")?;
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    ensure!(
        text.contains("No chat requests")
            && text.contains("2 attempts")
            && text.contains("50% HTTP success")
            && text.contains("1 rate limited")
            && !text.contains(&url),
        "{text}"
    );
    Ok(())
}

#[test]
fn malformed_tool_signals_cannot_be_treated_as_resumable_text() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for (delta, reason) in [
        (
            json!({"content":"before","tool_calls":"invalid"}),
            "invalid tool calls",
        ),
        (
            json!({"content":"before","tool_calls":[{"index":0,"function":{"arguments":{}}}]}),
            "invalid tool fragment",
        ),
        (
            json!({"content":"before","function_call":{"name":"write_file"}}),
            "legacy function call unsupported",
        ),
        (json!({"content":"before"}), "missing tool calls"),
    ] {
        let event = json!({"choices":[{"delta":delta,"finish_reason":"tool_calls"}]});
        let response = agent(
            root,
            vec![json!({"_stream":format!("data: {event}\r\r")})],
            &[
                "--stream-resume-attempts",
                "2",
                "--allow-edit",
                "note",
                "create note",
            ],
            1,
        )?;
        assert_eq!(response["result"]["reason"], reason);
        assert!(!root.join("note").exists());
    }
    let event =
        json!({"choices":[{"finish_reason":"tool_calls","message":{"content":"fake success"}}]});
    let response = agent(root, vec![event], &["create note"], 1)?;
    assert_eq!(response["result"]["reason"], "missing tool calls");
    Ok(())
}
#[test]
fn anthropic_initial_text_is_preserved_and_invalid_tool_deltas_stop_the_stream() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let start = json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"first "}});
    let text =
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"中"}});
    let prefix = format!("data: {start}\n\ndata: {text}\n\n");
    let end = json!({"type":"message_stop"});
    let result = agent(
        root,
        vec![json!({"_anthropic":true,"_stream":format!("{prefix}data: {end}\n\n")})],
        &["--provider", "anthropic", "hello"],
        0,
    )?;
    assert_eq!(result["result"]["response"], "first 中");
    let tool = json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":false}});
    let failed = agent(
        root,
        vec![json!({"_anthropic":true,"_stream":format!("{prefix}data: {tool}\n\n")})],
        &[
            "--provider",
            "anthropic",
            "--stream-resume-attempts",
            "2",
            "hello",
        ],
        1,
    )?;
    assert_eq!(failed["result"]["reason"], "invalid tool fragment");
    Ok(())
}

#[test]
fn unresolved_direct_models_fail_before_network_or_credential_lookup() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let home = root.join(".state");
    fs::create_dir(&home)?;
    for cfg in [
        json!({"freellmapi_api_key":"","defaultModel":"test"}),
        json!({"provider_mode":"direct","freellmapi_api_key":"legacy","defaultModel":"test","lastSession":{"provider":"proxy","model":"test"}}),
    ] {
        fs::write(home.join("config.json"), cfg.to_string())?;
        for cmd in ["hello", "models"] {
            let result = run(cli(root).arg(cmd), 1)?;
            ensure!(result.to_string().contains("select a provider"), "{result}");
        }
    }
    Ok(())
}
#[test]
fn named_endpoints_discover_and_chat_in_their_own_protocol() -> Result<()> {
    for (name, wire, header) in [
        ("first", "openai", "authorization: bearer fixture-key"),
        ("second", "anthropic", "x-api-key: fixture-key"),
    ] {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let mut reply = if wire == "anthropic" {
            json!({"_anthropic":true,"content":[{"type":"text","text":"ok"}]})
        } else {
            message("ok")
        };
        reply["_auth"] = json!(header);
        let (url, server) = serve(vec![
            json!({"_models":true,"_auth":header,"_provider":wire,"data":[{"id":"test"}]}),
            reply,
        ])?;
        run(cli(root).args(["provider", "add", name, &url, wire]), 0)?;
        run(
            cli(root).args(["setup", "--provider", name, "--model", "test"]),
            0,
        )?;
        let query = |action: &str| {
            run(
                cli(root)
                    .env("FIXO_API_KEY", "fixture-key")
                    .args(["--provider", name, action]),
                0,
            )
        };
        assert_eq!(query("models")?["data"]["models"], json!(["test"]));
        assert_eq!(query("hello")?["result"]["response"], "ok");
        server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    }
    Ok(())
}

#[test]
fn last_edit_undo_is_durable_and_survives_interruption_before_ledger_cleanup() -> Result<()> {
    use fixo_storage::{Store, new_id};
    use fixo_workspace::Workspace;
    let t = tempfile::tempdir()?;
    let root = t.path();
    let home = root.join(".state");
    let db = Store::open(&home)?;
    let id = new_id();
    db.begin_run(root, &id, None, "test", &[])?;
    let path = Path::new("note");
    let mut ws = Workspace::new(root)?;
    ws.set_journal(db.edit_journal(root, &id)?);
    fs::write(root.join(path), "prior work")?;
    ws.read(path)?;
    ws.write(path, "one")?;
    ws.write(path, "two")?;
    ws.write(path, "three")?;
    ws.write(path, "four")?;
    ws.undo_last()?;
    // Stop immediately after the filesystem change, leaving only the intent in SQLite.
    drop(ws);
    let result = run(cli(root).args(["undo", &id, "last"]), 0)?;
    assert_eq!(result["data"]["paths"], json!(["note"]));
    assert_eq!(fs::read_to_string(root.join(path))?, "two");
    fs::write(root.join(path), "concurrent")?;
    run(cli(root).args(["undo", &id, "last"]), 1)?;
    assert_eq!(fs::read_to_string(root.join(path))?, "concurrent");
    fs::write(root.join(path), "two")?;
    let text = inline(root, &format!("/undo {id} last\n/exit\n"))?;
    ensure!(text.contains("Undid last edit"), "{text}");
    assert_eq!(fs::read_to_string(root.join(path))?, "one");
    run(cli(root).args(["undo", &id]), 0)?;
    assert_eq!(fs::read_to_string(root.join(path))?, "prior work");
    run(cli(root).args(["undo", &id, "last"]), 1)?;
    Ok(())
}

#[test]
fn process_locks_are_shared_for_questions_and_released_on_provider_failure() -> Result<()> {
    use fixo_storage::lock::{Access, WorkspaceLock};
    let t = tempfile::tempdir()?;
    let root = t.path();
    let home = root.join(".state");
    let command = |prompt: &str| {
        let mut cmd = cli(root);
        cmd.env("FIXO_API_URL", "http://127.0.0.1:1/v1")
            .args(["--model", "test", prompt]);
        cmd
    };
    let reader = WorkspaceLock::acquire(&home, root, Access::Shared)?;
    let msg = agent(root, vec![message("answer")], &["What is this?"], 0)?;
    assert_eq!(msg["result"]["response"], "answer");
    for prompt in ["add a file", "verify", "undo missing"] {
        let error = run(&mut command(prompt), 1)?;
        ensure!(error.to_string().contains("workspace busy"), "{error}");
    }
    drop(reader);
    let writer = WorkspaceLock::acquire(&home, root, Access::Exclusive)?;
    let error = run(&mut command("what is this?"), 1)?;
    ensure!(error.to_string().contains("workspace busy"), "{error}");
    drop(writer);
    let failed = agent(root, vec![json!({"_http":401})], &["add a file"], 1)?;
    ensure!(failed.to_string().contains("401"), "{failed}");
    let _next = WorkspaceLock::acquire(&home, root, Access::Exclusive)?;
    Ok(())
}

#[test]
fn provider_ping_uses_live_authenticated_discovery_and_never_invokes_chat() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    for (profile, auth) in [
        ("openai", "authorization: bearer fixture-key"),
        ("anthropic", "x-api-key: fixture-key"),
    ] {
        let (url,server)=serve([200,401,503].into_iter().map(|status|json!({"_models":true,"_auth":auth,"_provider":profile,"_http":status,"detail":"do-not-print"})).collect())?;
        for status in [200, 401, 503] {
            let result = run(
                cli(tmp.path())
                    .env("FIXO_API_URL", &url)
                    .env("FIXO_API_KEY", "fixture-key")
                    .args(["provider", "ping", "--provider", profile]),
                i32::from(status != 200),
            )?;
            if status == 200 {
                assert_eq!(result["data"]["reachable"], true)
            } else {
                assert!(result.to_string().contains(&format!("HTTP {status}")))
            }
            assert!(!result.to_string().contains("do-not-print"));
        }
        server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    }
    Ok(())
}

#[test]
fn automatic_stream_recovery_is_bounded_and_preserves_usage() -> Result<()> {
    let temp = tempfile::tempdir()?;
    for data in [
        "data: [DONE]\n\n".to_owned(),
        format!(
            "data: {}\n\n",
            json!({"error":{"type":"overloaded_error","message":"sensitive upstream data"}})
        ),
        String::new(),
    ] {
        let mut answer = message("recovered");
        answer["_expect_stream"] = json!(false);
        answer["usage"] = json!({"prompt_tokens":12,"completion_tokens":4});
        let result = agent(
            temp.path(),
            vec![json!({"_expect_stream":true,"_stream":data}), answer],
            &["hello"],
            0,
        )?;
        assert_eq!(result["result"]["response"], "recovered");
        assert_eq!(result["result"]["usage"]["requests"], 2);
        assert_eq!(result["result"]["usage"]["retries"], 1);
        assert_eq!(result["result"]["usage"]["output_tokens"], 4);
        ensure!(!result.to_string().contains("sensitive upstream"));
    }
    let event = json!({"choices":[{"delta":{"content":"complete"},"finish_reason":"stop"}]});
    let usage = json!({"choices":[],"usage":{"completion_tokens":7}});
    let result = agent(
        temp.path(),
        vec![json!({"_stream":format!("data: {event}\n\ndata: {usage}\n\n")})],
        &["hello"],
        0,
    )?;
    assert_eq!(result["result"]["response"], "complete");
    assert_eq!(result["result"]["usage"]["output_tokens"], 7);
    Ok(())
}

#[test]
fn stream_failures_never_replay_ambiguous_calls_or_disclose_details() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut replacement = message("must not run");
    replacement["_expect_stream"] = json!(false);
    let call = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"write","function":{"name":"write_file","arguments":"{"}}]}}]});
    for (prefix, kind, mode, reason) in [
        ("".to_string(), "overloaded_error", "on", "temporarily"),
        (
            format!("data: {call}\n\n"),
            "overloaded_error",
            "auto",
            "temporarily",
        ),
        (
            "".to_string(),
            "authentication_error",
            "auto",
            "rejected the key",
        ),
        (
            "".to_string(),
            "tool_use_failed",
            "auto",
            "invalid tool call",
        ),
        ("".to_string(), "rate_limit_error", "auto", "HTTP 429"),
        (
            "".to_string(),
            "context_length_exceeded",
            "auto",
            "Context full",
        ),
    ] {
        let failure = json!({"error":{"type":kind,"message":"private-response-value"}});
        let result = agent(
            tmp.path(),
            vec![json!({"_stream":format!("{prefix}data: {failure}\n\n")})],
            &[
                "--stream-mode",
                mode,
                "--allow-edit",
                "note",
                "write a note",
            ],
            1,
        )?;
        ensure!(
            result["result"]["reason"]
                .as_str()
                .is_some_and(|s| s.contains(reason)),
            "{result}"
        );
        ensure!(
            !result.to_string().contains("private-response-value")
                && !tmp.path().join("note").exists()
        );
    }
    agent(
        tmp.path(),
        vec![replacement],
        &["--stream-mode", "off", "hello"],
        0,
    )?;
    Ok(())
}

#[test]
fn stream_error_after_content_fails_without_changing_files_or_retrying() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let partial = json!({"choices":[{"delta":{"content":"started"}}]});
    let error = json!({"error":{"message":"provider-private-error"}});
    let failure = agent(
        root,
        vec![json!({"_stream":format!("data: {partial}\n\ndata: {error}\n\n")})],
        &[
            "--stream-resume-attempts",
            "3",
            "--allow-edit",
            "example",
            "write a note",
        ],
        1,
    )?;
    assert_eq!(failure["result"]["reason"], "provider error in stream");
    assert!(!failure.to_string().contains("provider-private-error"));
    assert!(!root.join("example").exists());
    Ok(())
}

#[test]
fn unsuccessful_workers_preserve_prior_work_and_cannot_hide_behind_a_successful_reply() -> Result<()>
{
    for rollback in [false, true] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::write(root.join("existing.txt"), "uncommitted user text")?;
        let mut args = vec![
            "--workers",
            "1",
            "--allow-edit",
            "first",
            "--allow-edit",
            "second",
            "--check",
            pass(),
        ];
        if rollback {
            args.push("--rollback-on-failure")
        }
        args.push("create the files");
        let result = agent(
            root,
            vec![
                reply("write_file", json!({"path":"first","content":"one"})),
                numbered(2, "spawn_subagent", json!({"task":"write second"})),
                reply("write_file", json!({"path":"second","content":"two"})),
                json!({"_http":401}),
                message("all done"),
            ],
            &args,
            1,
        )?;
        assert_eq!(result["result"]["reason"], "tool failed");
        assert_eq!(
            fs::read_to_string(root.join("existing.txt"))?,
            "uncommitted user text"
        );
        assert!(!root.join("second").exists());
        assert_eq!(root.join("first").exists(), !rollback);
        if !rollback {
            assert_eq!(fs::read_to_string(root.join("first"))?, "one");
            let id = result["result"]["session_id"]
                .as_str()
                .context("no session")?;
            run(cli(root).args(["undo", id]), 0)?;
            assert!(!root.join("first").exists());
        }
    }
    Ok(())
}
#[test]
fn unknown_worker_types_are_rejected_before_any_child_request() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut finish = message("worker rejected");
    finish["_required_text"] = json!("invalid argument type");
    let result = agent(
        tmp.path(),
        vec![
            reply(
                "spawn_subagent",
                json!({"task":"try an edit","type":"explroe"}),
            ),
            finish,
        ],
        &["--workers", "1", "--allow-edit", "note", "create note"],
        1,
    )?;
    assert_eq!(result["result"]["reason"], "tool failed");
    assert!(!tmp.path().join("note").exists());
    Ok(())
}

#[test]
fn streamed_single_agent_edits_are_verified_and_accounted_for_once() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let first = json!({"choices":[{"delta":{"content":"writing","tool_calls":[{"id":"write1","index":0,"type":"function","function":{"name":"write_file","arguments":"{\"path\":\"note\","}}]}}]});
    let second = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"content\":\"loop successful\"}"}}]},"finish_reason":"tool_calls"}]});
    let finish = json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]});
    let usage = json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":3}});
    let data = agent(
        root,
        vec![
            json!({"_stream":format!("data: {first}\n\ndata: {second}\n\ndata: {usage}\n\ndata: [DONE]\n\n")}),
            json!({"_stream":format!("data: {finish}\n\ndata: {usage}\n\ndata: [DONE]\n\n")}),
        ],
        &["--check", pass(), "--allow-edit", "note", "create note"],
        0,
    )?;
    let result = &data["result"];
    assert_eq!(result["response"], "done");
    assert_eq!(result["run"]["model"], "test");
    assert_eq!(result["usage"]["requests"], 2);
    assert_eq!(result["usage"]["input_tokens"], 24);
    assert_eq!(result["usage"]["output_tokens"], 6);
    assert_eq!(result["checks"][0]["exit_code"], 0);
    assert_eq!(result["modified"], json!(["note"]));
    assert_eq!(fs::read_to_string(root.join("note"))?, "loop successful");
    Ok(())
}

#[test]
fn native_memory_lists_scoped_completed_runs_and_forget_preserves_sessions() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let a = agent(
        root,
        vec![message("private response body")],
        &["explain widgets"],
        0,
    )?;
    let id = a["result"]["session_id"].as_str().context("id")?;
    agent(
        root,
        vec![json!({"_http":401})],
        &["explain auth sk-abcdefghijklmnopqrstuvwxyz123456"],
        1,
    )?;
    let history = || -> Result<String> {
        Ok(run(cli(root).arg("/memory history"), 0)?["data"]
            .as_str()
            .context("history")?
            .to_owned())
    };
    let text = history()?;
    ensure!(
        text.starts_with("[failed] explain auth")
            && text.contains("[answered] explain widgets")
            && !text.contains("private response")
            && !text.contains("abcdefghijk"),
        "{text}"
    );
    let other = root.join("other");
    fs::create_dir(&other)?;
    assert_eq!(
        run(
            cli(&other)
                .env("FIXO_HOME", root.join(".state"))
                .arg("/memory history"),
            0
        )?["data"],
        ""
    );
    let store = fixo_storage::Store::open(&root.join(".state"))?;
    assert!(store.relevant_facts(root, "widgets", 5)?.is_empty());
    run(cli(root).arg("/forget confirm"), 0)?;
    assert_eq!(history()?, "");
    assert_eq!(store.report(root, id)?.response, "private response body");
    let b = agent(root, vec![message("ok")], &["explain newest"], 0)?;
    let new_id = b["result"]["session_id"].as_str().context("id")?;
    let text = history()?;
    assert!(text.contains("newest") && !text.contains("widgets"));
    store.delete_session(root, new_id)?;
    assert!(history()?.is_empty());
    Ok(())
}

#[test]
fn migration_reports_legacy_plugins_only_on_request_without_importing_or_running_them() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::write(
        root.join(".freellmapi.yml"),
        "plugins: [tools/local.mjs, other.js, ../private.js]\ntrustedPlugins: [tools/local.mjs]\n",
    )?;
    fs::create_dir(root.join("tools"))?;
    fs::write(
        root.join("tools/local.mjs"),
        "import fs from 'node:fs'; fs.writeFileSync('ran','unexpected');",
    )?;
    let preview = run(cli(root).args(["migrate", "--dry-run"]), 0)?;
    assert!(preview["data"].get("legacy_plugins").is_none());
    let trusted = run(
        cli(root).args(["migrate", "--dry-run", "--trust-project"]),
        0,
    )?;
    let entries = &trusted["data"]["legacy_plugins"];
    assert_eq!(entries[0]["script"], "tools/local.mjs");
    assert_eq!(entries[0]["project_allowlisted"], true);
    assert_eq!(entries[1]["project_allowlisted"], false);
    assert!(entries[2]["script"].is_null());
    assert!(
        entries.as_array().is_some_and(
            |items| items.len() == 3 && items.iter().all(|item| item["enabled"] == false)
        )
    );
    assert!(!root.join(".state").exists());
    let list = run(cli(root).args(["--trust-project", "/mcp list"]), 0)?;
    assert!(!list.to_string().contains("local.mjs"));
    assert!(!root.join("ran").exists());
    Ok(())
}

#[test]
fn dependency_graph_applies_prerequisites_before_read_only_review_and_keeps_failed_work_visible()
-> Result<()> {
    for approved in [true, false] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let graph = reply(
            "spawn_subagent",
            json!({"task":"build then review","subtasks":[
            {"id":"review","title":"inspect","persona":"reviewer","dependencies":["work"],"files":["note"]},
            {"id":"work","title":"create","description":"write note","persona":"code","files":["note"]}
            ]}),
        );
        let mut review = reply("read_file", json!({"path":"note"}));
        review["_required_text"] = json!("implementation ready");
        let mut decision = message(if approved {
            "APPROVED\ninspected note"
        } else {
            "REJECTED\nmissing coverage"
        });
        decision["_required_text"] = json!("actual content");
        let mut finish = message("finished");
        finish["_required_text"] = json!(if approved {
            "APPROVED"
        } else {
            "review not approved"
        });
        let result = agent(
            root,
            vec![
                graph,
                reply(
                    "write_file",
                    json!({"path":"note","content":"actual content"}),
                ),
                message("implementation ready"),
                review,
                decision,
                finish,
            ],
            &[
                "--workers",
                "2",
                "--allow-edit",
                "note",
                "--check",
                pass(),
                "create and review note",
            ],
            i32::from(!approved),
        )?;
        assert_eq!(fs::read_to_string(root.join("note"))?, "actual content");
        assert_eq!(result["result"]["usage"]["requests"], 6);
        assert_eq!(result["result"]["modified"], json!(["note"]));
        if approved {
            assert_eq!(result["result"]["checks"][0]["exit_code"], 0)
        } else {
            assert_eq!(result["result"]["reason"], "tool failed")
        }
        let id = result["result"]["session_id"].as_str().context("run id")?;
        run(cli(root).args(["undo", id]), 0)?;
        assert!(!root.join("note").exists());
    }
    Ok(())
}
#[test]
fn worker_graph_rejects_cycles_and_enforces_subsets_of_parent_grants() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let node = json!({"id":"first","title":"write note","persona":"code","files":["note"]});
    let next =
        json!({"id":"second","title":"dependent","persona":"explore","dependencies":["first"]});
    for cycle in [false, true] {
        let mut first = node.clone();
        if cycle {
            first["dependencies"] = json!(["second"])
        }
        let mut requests = vec![reply(
            "spawn_subagent",
            json!({"task":"build files","subtasks":[first,next]}),
        )];
        if !cycle {
            requests.push(reply(
                "write_file",
                json!({"path":"other","content":"not in scope"}),
            ))
        }
        let mut end = message("ended");
        end["_required_text"] = json!(if cycle {
            "cyclic subtask dependencies"
        } else {
            "subtask failure"
        });
        requests.push(end);
        let result = agent(
            root,
            requests,
            &[
                "--workers",
                "2",
                "--allow-edit",
                "note",
                "--allow-edit",
                "other",
                "create files",
            ],
            1,
        )?;
        assert_eq!(result["result"]["reason"], "tool failed");
        assert!(!root.join("note").exists() && !root.join("other").exists());
    }
    Ok(())
}

#[test]
fn parallel_graph_retains_successful_peers_but_dependency_failure_blocks_completion() -> Result<()>
{
    for fail in [false, true] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let graph = reply(
            "spawn_subagent",
            json!({"task":"two changes","subtasks":[
            {"id":"a","title":"first","persona":"code","files":["one"]},
            {"id":"b","title":"second","persona":"code","files":["two"]},
            {"id":"c","title":"summarize","persona":"explore","dependencies":["a","b"]}
            ]}),
        );
        let child = |name: &str, mut response: Value| {
            response["_child_title"] = json!(name);
            response
        };
        let mut requests = vec![
            graph,
            child(
                "first",
                reply("write_file", json!({"path":"one","content":"one"})),
            ),
            child("first", message("first result")),
            child(
                "second",
                reply("write_file", json!({"path":"two","content":"two"})),
            ),
        ];
        if fail {
            requests.push(child("second", json!({"_http":401})))
        } else {
            requests.push(child("second", message("second result")));
            let mut summary = message("both complete");
            summary["_required_text"] = json!("second result");
            requests.push(child("summarize", summary));
        }
        let mut end = message("finished");
        end["_required_text"] = json!(if fail {
            "subtask failure"
        } else {
            "both complete"
        });
        requests.push(end);
        let result = agent(
            root,
            requests,
            &[
                "--workers",
                "3",
                "--allow-edit",
                "one",
                "--allow-edit",
                "two",
                "--check",
                pass(),
                "create files in parallel",
            ],
            i32::from(fail),
        )?;
        assert_eq!(fs::read_to_string(root.join("one"))?, "one");
        assert_eq!(root.join("two").exists(), !fail);
        if fail {
            assert_eq!(result["result"]["reason"], "tool failed")
        }
        let id = result["result"]["session_id"].as_str().context("id")?;
        run(cli(root).args(["undo", id]), 0)?;
        assert!(!root.join("one").exists() && !root.join("two").exists());
    }
    Ok(())
}
#[test]
fn reviewer_repairs_require_explicit_budget_a_fresh_inspection_and_host_checks() -> Result<()> {
    for approve in [false, true] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::write(root.join("note"), "initial")?;
        let graph = reply(
            "spawn_subagent",
            json!({"task":"fix note","subtasks":[{"id":"review","title":"inspect note","files":["note"],"persona":"reviewer"}]}),
        );
        let read = reply("read_file", json!({"path":"note"}));
        let mut decision = message(if approve {
            "APPROVED\nmatches requirements"
        } else {
            "REJECTED\nstill wrong"
        });
        decision["_required_text"] = json!("repaired text");
        let mut finish = message("finished");
        finish["_required_text"] = json!(if approve {
            "APPROVED"
        } else {
            "review not approved"
        });
        let result = agent(
            root,
            vec![
                graph,
                read.clone(),
                message("REJECTED\nwrong text"),
                read.clone(),
                numbered(
                    2,
                    "str_replace",
                    json!({"path":"note","oldString":"initial","newString":"repaired text"}),
                ),
                message("fixed"),
                read,
                decision,
                finish,
            ],
            &[
                "--allow-edit",
                "note",
                "--repair-attempts",
                "1",
                "--workers",
                "3",
                "--check",
                pass(),
                "fix note",
            ],
            i32::from(!approve),
        )?;
        assert_eq!(fs::read_to_string(root.join("note"))?, "repaired text");
        if approve {
            assert_eq!(result["result"]["checks"][0]["exit_code"], 0)
        } else {
            assert_eq!(result["result"]["reason"], "tool failed")
        }
    }
    Ok(())
}

#[test]
fn explicit_interactive_model_replaces_routing_tier_on_the_wire_without_changing_defaults()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    run(cli(root).arg("/model-routing fast original"), 0)?;
    let (url, server) = serve(vec![message("confirmed selection")])?;
    let mut cmd = cli(root);
    cmd.env("FIXO_API_URL", url).args(["--tier", "fast"]);
    let text = conversation(cmd, "/model\n/model test\nwhat is selected?\n/exit\n")?;
    ensure!(
        text.contains("original") && text.contains("confirmed selection"),
        "{text}"
    );
    server.join().map_err(|_| anyhow::anyhow!("fixture"))??;
    let mut fresh = cli(root);
    fresh.args(["--tier", "fast"]);
    let next = conversation(fresh, "/model\n/exit\n")?;
    ensure!(next.contains("original"), "{next}");
    Ok(())
}

#[test]
fn explicit_sandbox_probe_measures_all_profiles_without_touching_the_checkout() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("source.txt"), "real user data")?;
    let supported = fixo_sandbox::backend().is_some();
    let result = run(cli(root).args(["doctor", "sandbox"]), i32::from(!supported))?;
    let data = &result["data"];
    assert_eq!(data["ok"], supported);
    if supported {
        assert_eq!(data["os"], std::env::consts::OS);
        assert_eq!(data["arch"], std::env::consts::ARCH);
        assert_eq!(data["network_control"], true);
        assert_eq!(data["network_tested"], true);
        assert_eq!(data["version"], env!("CARGO_PKG_VERSION"));
        let rows = data["profiles"].as_array().context("profiles")?;
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert_eq!(row["read"], true);
            assert_eq!(row["sibling_protected"], true);
            assert_eq!(row["network_connected"], row["network_requested"]);
            assert_eq!(row["write"], row["profile"] == "devbox");
            assert_eq!(
                row["published"],
                !cfg!(windows) && row["profile"] == "devbox"
            );
            assert_eq!(
                row["network_requested"],
                !cfg!(windows) && row["profile"] != "strict"
            );
        }
    } else {
        assert!(data["reason"].is_string())
    }
    assert_eq!(
        fs::read_to_string(root.join("source.txt"))?,
        "real user data"
    );
    assert_eq!(fs::read_dir(root)?.count(), 1);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn macos_devbox_cannot_change_sibling_files() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path().join("project");
    fs::create_dir(&root)?;
    let other = t.path().join("outside");
    fs::write(&other, "prior")?;
    run(
        cli(&root).args([
            "verify",
            "--sandbox-profile",
            "devbox",
            "--check",
            "printf changed > ../outside",
        ]),
        1,
    )?;
    assert_eq!(fs::read_to_string(other)?, "prior");
    Ok(())
}

#[test]
fn planning_graph_saves_ordered_checklists_without_starting_workers_or_granting_edits() -> Result<()>
{
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("auth.ts"), "export function login(){}")?;
    let graph = json!({"subtasks":[
        {"id":"fix","title":"Change auth.ts","persona":"code","dependencies":["inspect"],"files":["auth.ts"],"description":"Update auth.ts. Verify the failure paths."},
        {"id":"inspect","title":"Inspect authentication","persona":"explore","files":["auth.ts"],"description":"Map the existing login flow. Identify failure paths."}
    ]});
    let result = agent(
        root,
        vec![
            reply("read_file", json!({"path":"auth.ts"})),
            numbered(2, "exit_plan_mode", graph),
        ],
        &["/plan Improve auth"],
        0,
    )?;
    assert_eq!(result["result"]["outcome"], "plan_saved");
    let saved = run(cli(root).arg("/view-plan"), 0)?;
    let body = saved["data"]["content"].as_str().context("saved plan")?;
    assert!(body.starts_with("## Phase 1 — Inspect authentication\nFiles: auth.ts\n- [ ] Map the existing login flow.\n- [ ] Identify failure paths."),"{body}");
    assert!(body.contains("## Phase 2 — Change auth.ts\nFiles: auth.ts\n- [ ] Update auth.ts.\n- [ ] Verify the failure paths."),"{body}");
    assert_eq!(saved["data"]["inspected"], json!(["auth.ts"]));
    assert_eq!(
        fs::read_to_string(root.join("auth.ts"))?,
        "export function login(){}"
    );
    let todos = run(cli(root).arg("todo"), 0)?;
    assert!(
        todos.to_string().contains("Inspect authentication")
            && todos.to_string().contains("Change auth.ts")
    );
    Ok(())
}

#[test]
fn explain_reports_direct_imports_and_reverse_dependencies_without_a_provider() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("fileA.ts"), "export const a=1;")?;
    fs::write(root.join("fileB.ts"), "import {a} from './fileA.js';")?;
    let upstream = run(cli(root).arg("/explain fileA.ts"), 0)?;
    let downstream = run(cli(root).arg("/explain fileB.ts"), 0)?;
    assert!(
        upstream["data"]
            .as_str()
            .is_some_and(|s| s.contains("Direct Dependents\nfileB.ts\nPageRank")),
        "{upstream}"
    );
    assert!(
        downstream["data"]
            .as_str()
            .is_some_and(|s| s.contains("Resolved imports\nfileA.ts\nDirect Dependents")),
        "{downstream}"
    );
    Ok(())
}

#[test]
fn verification_requires_full_workspace_evidence_within_the_configured_limit() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    fs::write(root.join("asset.bin"), vec![7u8; 1_000_001])?;
    let verify = |size: &str, code| {
        run(
            cli(root).args(["verify", "--workspace-limit-mb", size, "--check", pass()]),
            code,
        )
    };
    let small = verify("1", 1)?;
    assert_eq!(small["result"]["verification"], "stale");
    assert!(
        small["result"]["reason"]
            .as_str()
            .is_some_and(|s| s.contains("--workspace-limit-mb")),
        "{small}"
    );
    assert!(small["result"]["evidence_id"].is_null());
    let full = verify("2", 0)?;
    assert_eq!(full["result"]["verification"], "passed");
    assert_eq!(
        full["result"]["evidence_id"],
        fixo_workspace::tree_id(root)?
    );
    for (flag, value) in [
        ("--workspace-limit-mb", "0"),
        ("--workspace-limit-mb", "4097"),
        ("--command-timeout-secs", "0"),
        ("--command-timeout-secs", "86401"),
    ] {
        assert_eq!(
            cli(root)
                .args(["verify", flag, value])
                .output()?
                .status
                .code(),
            Some(2)
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn verification_times_out_slow_commands_and_still_reports_following_checks() -> Result<()> {
    let t = tempfile::tempdir()?;
    let report = run(
        cli(t.path()).args([
            "verify",
            "--command-timeout-secs",
            "1",
            "--check",
            "sleep 8",
            "--check",
            "echo done",
        ]),
        1,
    )?;
    let checks = report["result"]["checks"].as_array().context("checks")?;
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0]["timed_out"], true, "{report}");
    assert_eq!(checks[1]["exit_code"], 0);
    assert_eq!(report["result"]["verification"], "failed");
    Ok(())
}

#[test]
fn migration_flags_are_checked_before_dispatch_and_status_does_not_create_state() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let status = run(cli(root).args(["migrate", "--status"]), 0)?;
    assert_eq!(status["data"]["imported"], 0);
    for words in [
        &["setup", "--provider", "openai", "--model", "x", "--dry-run"][..],
        &[
            "provider",
            "add",
            "custom",
            "https://example.invalid",
            "openai",
            "--dry-run",
        ],
        &[
            "provider",
            "add",
            "custom",
            "https://example.invalid",
            "openai",
            "--credentials",
            "openai",
        ],
        &[
            "setup",
            "--provider",
            "openai",
            "--model",
            "x",
            "--rollback",
        ],
        &["migrate", "--credentials", "openai", "--rollback"],
    ] {
        run(cli(root).args(words), 1)?;
    }
    assert!(!root.join(".state").exists());
    Ok(())
}

#[test]
fn credential_preview_validates_the_source_and_custom_endpoint_without_creating_state() -> Result<()>
{
    let t = tempfile::tempdir()?;
    let root = t.path();
    let home = root.join(".state");
    fs::create_dir(&home)?;
    let config = home.join("providers.json");
    let mut doc = json!({
        "openai":{"apiKey":"sample-private-value"},
        "local":{"apiKey":"local-private-value","custom":{
            "displayName":"Example","baseUrl":"https://example.invalid/v1","openAICompat":true
        }}
    });
    fs::write(&config, doc.to_string())?;
    let preview = |name: &str, code| {
        run(
            cli(root).args(["migrate", "--dry-run", "--credentials", name]),
            code,
        )
    };
    let success = preview("openai", 0)?;
    assert_eq!(
        success["data"],
        json!({"provider":"openai","validSource":true,"stored":false,"vaultChecked":false})
    );
    assert!(!success.to_string().contains("private-value"));
    preview("local", 1)?;
    assert!(!home.join("v2").exists());
    run(cli(root).args(["migrate", "--custom-provider", "local"]), 0)?;
    let db = home.join("v2/state.db");
    let before = fs::read(&db)?;
    assert!(!preview("local", 0)?.to_string().contains("private-value"));
    assert_eq!(fs::read_to_string(&config)?, doc.to_string());
    doc["local"]["custom"]["baseUrl"] = json!("https://different.invalid");
    doc["openai"]["apiKey"] = json!("ENC:broken-private-value");
    fs::write(&config, doc.to_string())?;
    for name in ["openai", "local"] {
        assert!(!preview(name, 1)?.to_string().contains("private-value"));
    }
    run(
        cli(root).args(["migrate", "--custom-provider", "local", "--dry-run"]),
        1,
    )?;
    run(cli(root).args(["migrate", "--status"]), 0)?;
    assert_eq!(fs::read(db)?, before);
    assert_eq!(fs::read_to_string(config)?, doc.to_string());
    Ok(())
}
