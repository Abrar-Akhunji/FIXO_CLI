//! Reproducible v1 surface inventory and release audit. Read-only by default.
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
fn audit(release: bool) -> Result<()> {
    let matrix: Value = serde_json::from_slice(&fs::read(MANIFEST)?)?;
    let expected = inventory()?;
    let map = matrix.as_object().context("invalid parity matrix")?;
    let mut pending = 0;
    for (key, spec) in expected.as_object().context("invalid inventory")? {
        let row = &matrix[key];
        ensure!(
            row["owner"] == spec["owner"],
            "missing or changed owner for {key}"
        );
        match row["state"].as_str() {
            Some("pending" | "partial") => pending += 1,
            Some("preserved" | "corrected" | "replaced") => {
                let test = row["test"].as_str().context("missing test path")?;
                ensure!(Path::new(test).is_file(), "missing test for {key}");
            }
            _ => bail!("invalid state for {key}"),
        }
    }
    println!("{} entries, {pending} pending or partial", map.len());
    ensure!(
        !release || pending == 0,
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
        Some("inventory") => println!("{}", serde_json::to_string_pretty(&inventory()?)?),
        Some("parity") => audit(false)?,
        Some("release-gate") => audit(true)?,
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
        _ => bail!("expected inventory, parity, release-gate or startup <binary>"),
    }
    Ok(())
}
