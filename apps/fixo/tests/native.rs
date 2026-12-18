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

fn numbered(n: u32, name: &str, args: Value) -> Value {
    let mut response = reply(name, args);
    response["choices"][0]["message"]["tool_calls"][0]["id"] = json!(format!("call{n}"));
    response
}
fn inline(root: &Path, lines: &str) -> Result<String> {
    use std::process::Stdio;
    let mut child = cli(root)
        .arg("--inline")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("stdin")?
        .write_all(lines.as_bytes())?;
    let result = child.wait_with_output()?;
    ensure!(result.status.success(), "terminal failed");
    Ok(String::from_utf8(result.stdout)?)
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
#[test]
fn bounded_repair_rechecks_and_preserves_first_failure() -> Result<()> {
    let check = if cfg!(windows) {
        "findstr /x good note"
    } else {
        "grep -qx good note"
    };
    for fixed in [true, false] {
        let t = tempfile::tempdir()?;
        let root = t.path();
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
case "$value" in
 *'textDocument/hover'*) method=hover ;;
 *'textDocument/references'*) method=references ;;
 *'textDocument/definition'*) method=definition ;;
 *) exit 1 ;;
esac
respond "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"fixture\":\"$method\"}}"
read_msg
respond '{"jsonrpc":"2.0","id":3,"result":null}'
read_msg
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
    for item in ["definition", "references", "hover"] {
        assert!(log.contains(&format!(r#""fixture":"{item}""#)), "{log}");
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
    Ok(())
}

#[cfg(unix)]
#[test]
fn diagnostics_review_in_memory_candidate_before_saving() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for (mode, severity, pull, expected) in [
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
 respond '{"jsonrpc":"2.0","id":2,"result":{"kind":"full","items":[{"severity":SEVERITY,"message":"fixture-diagnostic"}]}}'
else
 respond "{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{\"uri\":\"file://$(pwd -P)/new.rs\",\"version\":1,\"diagnostics\":[{\"severity\":SEVERITY,\"message\":\"fixture-diagnostic\"}]}}"
fi
"#;
        fs::write(
            &bin,
            script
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
            log.contains("fixture-diagnostic") == (mode != "off"),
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
    git(&["add", "lib.rs"])?;
    git(&["commit", "-m", "base"])?;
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
        "/review\n/view lib.rs\n/view private.rs\n/select private.rs\n/find disallowed_symbol\n/map visible_symbol\n/skills use check\n/skills\n/skills show check\n/skills show hidden\n/skills clear\n/exit\n",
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
        finish["_required_text"] = json!("sandbox-mock");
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
