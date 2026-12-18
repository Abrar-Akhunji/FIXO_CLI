//! Reproducible v1 surface inventory and release audit. Read-only by default.
mod bench;
mod dist;
mod platforms;
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{env, fs, path::Path, process::Command, time::Instant};
const MANIFEST: &str = "docs/migration/parity.json";
fn collect(path: &str, re: &str) -> Result<Vec<String>> {
    let text = fs::read_to_string(path)?;
    Ok(Regex::new(re)?
        .captures_iter(&text)
        .map(|c| c[1].to_owned())
        .collect())
}
fn inventory() -> Result<Value> {
    let tools = collect(
        "src/agent/tool-definitions.ts",
        r#"(?m)^      name: "([^"]+)""#,
    )?;
    let mut slash = collect("src/ui/commands/index.ts", r#"(?m)^  "(/[^"]+)":"#)?;
    slash.extend(collect("src/ui/prompt.ts", r#"case "(/[^"]+)":"#)?);
    let flags = collect("src/index.ts", r#"case "(-[^"]+)":"#)?;
    let providers = collect(
        "src/agent/providers-manager.ts",
        r#"(?m)^    name: "([^"]+)""#,
    )?;
    let git = Command::new("git")
        .args(["ls-files", "src/__tests__/*.test.ts"])
        .output()?;
    ensure!(git.status.success(), "cannot query v1 test inventory");
    let files = String::from_utf8(git.stdout)?
        .lines()
        .map(String::from)
        .collect::<Vec<_>>();
    ensure!(
        tools.len() == 33 && slash.len() == 54 && providers.len() == 13 && files.len() == 95,
        "v1 reference changed, review migration matrix"
    );
    let mut result = json!({});
    for (category, items, owner) in [
        ("tool", tools, "fixo-tools"),
        ("command", slash, "fixo-tui"),
        ("flag", flags, "fixo"),
        ("provider", providers, "fixo-providers"),
        ("test", files, "parity"),
    ] {
        for name in items {
            result[format!("{category}:{name}")] =
                json!({"owner":owner,"state":"pending","test":null})
        }
    }
    Ok(result)
}
/// Capture the argument names and required fields from the frozen v1
/// registry. This is a migration fixture, never part of the CLI build.
fn contracts() -> Result<Value> {
    let source = fs::read_to_string("src/agent/tool-definitions.ts")?;
    let properties = Regex::new(r#"(?m)^          (\w+): \{\s*type: "(\w+)""#)?;
    let keys = Regex::new(r"(?m)^          (\w+): \{")?;
    let required = Regex::new(r"(?m)^        required: (\[[^\]]*\])")?;
    let mut fixture = json!({});
    for block in source.split("      name: \"").skip(1) {
        let name = block.split_once('"').context("tool name")?.0;
        let mut fields = json!({});
        for entry in properties.captures_iter(block) {
            fields[&entry[1]] = json!(&entry[2]);
        }
        ensure!(
            fields.as_object().map(|m| m.len()) == Some(keys.find_iter(block).count()),
            "unparsed field on {name}"
        );
        let list = required
            .captures(block)
            .with_context(|| format!("required fields for {name}"))?;
        let required: Vec<String> = serde_json::from_str(&list[1])?;
        ensure!(
            required.iter().all(|k| !fields[k].is_null()),
            "missing field on {name}"
        );
        fixture[name] = json!({"properties":fields,"required":required});
    }
    ensure!(
        fixture.as_object().is_some_and(|o| o.len() == 33),
        "v1 registry changed"
    );
    Ok(fixture)
}
fn provider_contracts() -> Result<Value> {
    let source = fs::read_to_string("src/agent/providers-manager.ts")?;
    let entry = Regex::new(
        r#"(?m)^    name: "([^"]+)",\r?\n[^\n]*\n    baseUrl: "([^"]+)",\r?\n    openAICompat: (true|false),"#,
    )?;
    let mut entries = serde_json::Map::new();
    for row in entry.captures_iter(&source) {
        let contract = json!({"endpoint": &row[2], "openAICompat": &row[3]=="true"});
        ensure!(
            entries.insert(row[1].to_owned(), contract).is_none(),
            "duplicate provider"
        );
    }
    ensure!(entries.len() == 13, "expected 13 v1 provider definitions");
    Ok(Value::Object(entries))
}

fn native_evidence(key: &str, row: &Value) -> Result<()> {
    let test = row["test"]
        .as_str()
        .with_context(|| format!("missing test path for {key}"))?;
    ensure!(
        test.ends_with(".rs") && Path::new(test).is_file(),
        "missing native test for {key}"
    );
    let case = row["case"]
        .as_str()
        .with_context(|| format!("missing test case for {key}"))?;
    let re = Regex::new(&format!(
        r"#\[(?:tokio::)?test\]\s*(?:async\s+)?fn\s+{}\s*\(",
        regex::escape(case)
    ))?;
    ensure!(
        re.is_match(&fs::read_to_string(test)?),
        "test {case} not found for {key}"
    );
    Ok(())
}

fn audit_cases(key: &str, row: &Value) -> Result<usize> {
    let Some(path) = key.strip_prefix("test:") else {
        return Ok(0);
    };
    if !matches!(
        path,
        "src/__tests__/runtime.test.ts"
            | "src/__tests__/background-awareness.test.ts"
            | "src/__tests__/background-jobs.test.ts"
            | "src/__tests__/integration-stream-recovery.test.ts"
            | "src/__tests__/sandbox-mode.test.ts"
            | "src/__tests__/os-sandbox.test.ts"
            | "src/__tests__/sandbox-profiles.test.ts"
    ) && row.get("cases").is_none()
    {
        return Ok(0);
    }
    let cases = row["cases"]
        .as_object()
        .with_context(|| format!("missing case evidence for {key}"))?;
    let mut titles = collect(path, r#"(?m)^test\(\s*"([^"]+)""#)?;
    titles.extend(collect(path, r"(?m)^test\(\s*'([^']+)'")?);
    ensure!(
        !titles.is_empty() && titles.len() == cases.len(),
        "case inventory changed for {key}"
    );
    for title in &titles {
        native_evidence(title, &row["cases"][title])?;
    }
    Ok(titles.len())
}

fn audit(release: bool) -> Result<()> {
    let providers: Value =
        serde_json::from_slice(&fs::read("docs/migration/provider-contracts.json")?)?;
    ensure!(
        providers == provider_contracts()?,
        "v1 provider definitions changed, review the frozen contract"
    );
    let frozen: Value = serde_json::from_slice(&fs::read("docs/migration/tool-contracts.json")?)?;
    ensure!(
        frozen == contracts()?,
        "v1 tool schema drift, review the frozen contract"
    );
    let matrix: Value = serde_json::from_slice(&fs::read(MANIFEST)?)?;
    let expected = inventory()?;
    let map = matrix.as_object().context("invalid parity matrix")?;
    ensure!(
        expected
            .as_object()
            .is_some_and(|expected| expected.len() == map.len()),
        "unexpected parity entries"
    );
    let mut case_count = 0;
    let mut pending = 0;
    let mut partial = 0;
    for (key, spec) in expected.as_object().context("invalid inventory")? {
        let row = &matrix[key];
        ensure!(
            row["owner"] == spec["owner"],
            "missing or changed owner for {key}"
        );
        if release && matches!(row["state"].as_str(), Some("pending" | "partial")) {
            eprintln!("{}  {key}", row["state"].as_str().unwrap_or_default());
        }
        match row["state"].as_str() {
            Some("pending") => pending += 1,
            Some(state @ ("partial" | "preserved" | "corrected" | "replaced")) => {
                if state == "partial" {
                    partial += 1;
                }
                native_evidence(key, row)?;
                case_count += audit_cases(key, row)?;
            }
            _ => bail!("invalid state for {key}"),
        }
    }
    println!(
        "{} entries, {} accepted, {partial} partial, {pending} pending, {case_count} individual cases mapped",
        map.len(),
        map.len() - pending - partial
    );
    ensure!(
        !release || pending + partial == 0,
        "release blocked by incomplete parity"
    );
    Ok(())
}
fn main() -> Result<()> {
    env::set_current_dir(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .context("workspace")?,
    )?;
    match env::args().nth(1).as_deref() {
        Some("contracts") => println!("{}", serde_json::to_string_pretty(&contracts()?)?),
        Some("provider-contracts") => {
            println!("{}", serde_json::to_string_pretty(&provider_contracts()?)?)
        }
        Some("inventory") => println!("{}", serde_json::to_string_pretty(&inventory()?)?),
        Some("parity") => audit(false)?,
        Some("release-gate") => audit(true)?,
        Some("verify-sandboxes") => {
            let dir = env::args()
                .nth(2)
                .context("supply a directory of sandbox-* artifacts")?;
            platforms::verify(Path::new(&dir))?;
        }
        Some("package-preview") => dist::build()?,
        Some("verify-preview") => dist::verify()?,
        Some("archive-preview") => dist::archive()?,
        Some("live-bench") => bench::run()?,
        Some("startup") => {
            let binary = env::args().nth(2).context("supply binary path")?;
            for arg in ["--version", "--help", "doctor"] {
                let mut ms = Vec::new();
                for n in 0..21 {
                    let start = Instant::now();
                    let out = Command::new(&binary).arg(arg).output()?;
                    ensure!(out.status.success(), "startup failed");
                    if n > 0 {
                        ms.push(start.elapsed().as_secs_f64() * 1000.)
                    }
                }
                ms.sort_by(f64::total_cmp);
                println!(
                    "{arg}: median {:.2} ms  p95 {:.2} ms",
                    (ms[9] + ms[10]) / 2.,
                    ms[18]
                );
            }
        }
        _ => bail!(
            "expected inventory, contracts, provider-contracts, parity, release-gate, verify-sandboxes <directory>, package-preview, verify-preview, archive-preview, live-bench <binary> or startup <binary>"
        ),
    }
    Ok(())
}
