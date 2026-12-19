//! Opt-in, networked smoke benchmark. Keep provider responses, credentials,
//! and user projects out of benchmark results. Never execute generated code.
use super::*;
use std::path::PathBuf;

struct Case {
    id: &'static str,
    before: &'static str,
    expected: &'static str,
    task: &'static str,
}
const CASES: &[Case] = &[
    Case {
        id: "rust-sum",
        before: "pub fn sum(a:i32,b:i32)->i32 { a - b }\n",
        expected: "pub fn sum(a:i32,b:i32)->i32 { a + b }\n",
        task: "Fix sum in sample.rs by changing just the minus operator to plus.",
    },
    Case {
        id: "rust-inclusive",
        before: "pub fn allowed(age:u8)->bool { age > 18 }\n",
        expected: "pub fn allowed(age:u8)->bool { age >= 18 }\n",
        task: "In sample.rs allow age 18 by replacing only > with >=.",
    },
    Case {
        id: "rust-rename",
        before: "pub const LIMT: u8 = 4;\n",
        expected: "pub const LIMIT: u8 = 4;\n",
        task: "Correct the spelling of LIMT to LIMIT in sample.rs.",
    },
    Case {
        id: "no-edit",
        before: "pub const SIZE: usize = 37;\n",
        expected: "pub const SIZE: usize = 37;\n",
        task: "Read sample.rs and answer with just the decimal integer assigned to SIZE. Do not edit anything.",
    },
];

fn cli(binary: &Path, project: &Path, profile: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.env_clear().current_dir(project).arg("--json");
    for key in [
        "SystemRoot",
        "PATH",
        "TMPDIR",
        "TEMP",
        "TMP",
        "FIXO_API_URL",
        "FIXO_API_KEY",
        "FIXO_PROVIDER",
        "FIXO_MODEL",
    ] {
        if let Some(v) = env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd.env("HOME", profile)
        .env("USERPROFILE", profile)
        .env("FIXO_HOME", profile)
        .env("NO_PROXY", "127.0.0.1,localhost,::1");
    cmd
}
fn verified(result: &Value, edit: bool) -> bool {
    if edit {
        result["verification"] == "passed"
            && result["checks"]
                .as_array()
                .is_some_and(|checks| checks.len() == 1 && checks[0]["exit_code"] == 0)
    } else {
        result["response"]
            .as_str()
            .is_some_and(|s| s.trim() == "37")
            && result["modified"] == json!([])
    }
}
#[test]
fn success_requires_evidence_for_the_requested_task() {
    let mut row = json!({"verification":"passed","checks":[{"exit_code":1}],"response":"37","modified":["sample.rs"]});
    assert!(!verified(&row, true));
    assert!(!verified(&row, false));
    row["checks"][0]["exit_code"] = json!(0);
    assert!(verified(&row, true));
    row["verification"] = json!("failed");
    assert!(!verified(&row, true));
    row["modified"] = json!([]);
    assert!(verified(&row, false));
    row["response"] = json!("The value is 37.");
    assert!(!verified(&row, false));
}
// Stop the suite on quota or authentication failures even when a recovery
// step wraps the original diagnostic. Never save the provider message.
fn provider_status(reason: &str) -> Option<u16> {
    let (_, tail) = reason.split_once("HTTP ")?;
    let digits = tail.split(|c: char| !c.is_ascii_digit()).next()?;
    if digits.len() != 3 {
        return None;
    }
    digits.parse().ok()
}

#[test]
fn benchmark_stops_on_both_rate_limit_diagnostics() {
    for msg in [
        "provider returned HTTP 429",
        "Rate limit reached (HTTP 429). Provider in cooldown for 36s.",
        "Buffered recovery failed: Provider rate limit reached (HTTP 429).",
    ] {
        assert_eq!(provider_status(msg), Some(429));
    }
    assert_eq!(provider_status("provider returned HTTP 401"), Some(401));
    assert_eq!(provider_status("connection timeout"), None);
    assert_eq!(provider_status("HTTP 4290"), None);
}

fn one(binary: &Path, case: &Case) -> Result<Value> {
    let dir = tempfile::tempdir()?;
    let project = dir.path().join("workspace");
    let profile = dir.path().join("profile");
    fs::create_dir(&project)?;
    fs::create_dir(&profile)?;
    let sample = project.join("sample.rs");
    fs::write(&sample, case.before)?;
    fs::write(project.join("keep.txt"), "preserve\n")?;
    fs::write(dir.path().join("expected"), case.expected)?;
    let edit = case.expected != case.before;
    let mut cmd = cli(binary, &project, &profile);
    cmd.args(["--max-turns", "4", "--command-timeout-secs", "10"]);
    if edit {
        let check = if cfg!(windows) {
            r"fc.exe /B sample.rs ..\expected"
        } else {
            "/usr/bin/cmp sample.rs ../expected"
        };
        cmd.args(["--allow-edit", "sample.rs", "--check", check]);
        cmd.arg(format!(
            "{} Use read_file then str_replace. Preserve whitespace. No other changes.",
            case.task
        ));
    } else {
        cmd.arg(case.task);
    }
    let now = Instant::now();
    let out = cmd.output()?;
    let ms = now.elapsed().as_millis();
    let response: Value =
        serde_json::from_slice(&out.stdout).context("benchmark expected JSON from FIXO")?;
    let result = &response["result"];
    let exact = fs::read(&sample).is_ok_and(|s| s == case.expected.as_bytes());
    let preserved = fs::read(project.join("keep.txt")).is_ok_and(|s| s == b"preserve\n")
        && fs::read_dir(&project)?.count() == 2;
    let verified = verified(result, edit);
    let ok = out.status.success() && exact && preserved && verified;
    let status = result["reason"].as_str().and_then(provider_status);
    Ok(
        json!({"case":case.id,"ok":ok,"elapsed_ms":ms,"exact_file":exact,"preserved":preserved,"verified":verified,"exit_code":out.status.code(),"provider_status":status,"tool_failures":result["stats"]["tool_failures"],"requests":result["usage"]["requests"],"retries":result["usage"]["retries"]}),
    )
}
pub fn run() -> Result<()> {
    ensure!(env::args().count() == 3, "usage: live-bench BINARY");
    let binary = PathBuf::from(env::args_os().nth(2).context("missing binary")?).canonicalize()?;
    let provider = env::var("FIXO_PROVIDER").context("select a provider explicitly")?;
    let model = env::var("FIXO_MODEL").context("select a model explicitly")?;
    ensure!(
        !model.trim().is_empty() && !provider.trim().is_empty(),
        "model and provider required"
    );
    ensure!(
        env::var_os("FIXO_API_URL").is_some() || env::var_os("FIXO_API_KEY").is_some(),
        "set an explicit endpoint or benchmark credential"
    );
    let mut rows = Vec::new();
    for case in CASES {
        let row = one(&binary, case)?;
        eprintln!("{} passed={} {} ms", case.id, row["ok"], row["elapsed_ms"]);
        let stop = matches!(row["provider_status"].as_u64(), Some(401 | 402 | 403 | 429));
        rows.push(row);
        if stop {
            break;
        }
    }
    let passed = rows.iter().filter(|r| r["ok"] == true).count();
    println!(
        "{}",
        json!({"suite":"fixo-live-v1","provider":provider,"model":model,"passed":passed,"total":CASES.len(),"attempted":rows.len(),"cases":rows})
    );
    ensure!(
        passed == CASES.len(),
        "live benchmark failed {passed}/{} passed",
        CASES.len()
    );
    Ok(())
}
