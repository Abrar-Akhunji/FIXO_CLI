//! Cross-check only artifacts from the current trusted CI run. These unsigned
//! diagnostics are evidence for review, not a signature or permission to publish.
use super::*;

const HOSTS: &[(&str, &str, &str)] = &[
    ("ubuntu-24.04", "linux", "x86_64"),
    ("ubuntu-24.04-arm", "linux", "aarch64"),
    ("macos-15", "macos", "aarch64"),
    ("macos-15-intel", "macos", "x86_64"),
    ("windows-2025", "windows", "x86_64"),
    ("windows-11-arm", "windows", "aarch64"),
];

fn validate(report: &Value, os: &str, arch: &str) -> Result<()> {
    ensure!(
        report["schema"] == 1 && report["type"] == "info",
        "unexpected report schema"
    );
    let data = &report["data"];
    let backend = match os {
        "linux" => "/usr/bin/bwrap",
        "macos" => "/usr/bin/sandbox-exec",
        "windows" => "AppContainer",
        _ => bail!("unknown platform"),
    };
    ensure!(
        data["os"] == os
            && data["arch"] == arch
            && data["backend"] == backend
            && data["version"] == env!("CARGO_PKG_VERSION"),
        "unexpected platform, backend or version"
    );
    ensure!(
        data["ok"] == true && data["network_control"] == true && data["network_tested"] == true,
        "incomplete host or loopback test"
    );
    let profiles = data["profiles"].as_array().context("missing profiles")?;
    ensure!(profiles.len() == 3, "expected exactly three profiles");
    for name in ["strict", "read-only", "devbox"] {
        let row = profiles
            .iter()
            .find(|row| row["profile"] == name)
            .with_context(|| format!("missing {name}"))?;
        let write = name == "devbox";
        let network = os != "windows" && name != "strict";
        ensure!(
            row["ok"] == true
                && row["reason"].is_null()
                && row["read"] == true
                && row["sibling_protected"] == true
                && row["write"] == write
                && row["published"] == (write && os != "windows")
                && row["network_requested"] == network
                && row["network_connected"] == network,
            "unexpected {name} results on {os}-{arch}"
        );
    }
    Ok(())
}

fn check_reports(dir: &Path, revision: &str) -> Result<()> {
    for &(runner, os, arch) in HOSTS {
        let folder = dir.join(format!("sandbox-{runner}"));
        let path = folder.join(format!("{revision}.json"));
        let check = || -> Result<()> {
            ensure!(
                folder.symlink_metadata()?.is_dir(),
                "invalid report directory"
            );
            let meta = path.symlink_metadata()?;
            ensure!(meta.is_file() && meta.len() <= 65536, "invalid report file");
            validate(&serde_json::from_slice(&fs::read(&path)?)?, os, arch)
        };
        check().with_context(|| format!("sandbox report {}", path.display()))?;
    }
    Ok(())
}

pub fn verify(dir: &Path) -> Result<()> {
    let head = Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .output()?;
    ensure!(head.status.success(), "could not identify revision");
    let revision = std::str::from_utf8(&head.stdout)?.trim();
    check_reports(dir, revision)?;
    println!(
        "Verified {} native sandbox reports for {revision}",
        HOSTS.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(os: &str, arch: &str) -> Value {
        let backend = match os {
            "windows" => "AppContainer",
            "linux" => "/usr/bin/bwrap",
            _ => "/usr/bin/sandbox-exec",
        };
        let profiles = ["strict", "read-only", "devbox"].map(|name| {
            let network = name != "strict" && os != "windows";
            json!({"profile":name,"read":true,"write":name=="devbox",
                "published":name=="devbox" && os!="windows","network_connected":network,
                "network_requested":network,"ok":true,"sibling_protected":true,"reason":null})
        });
        json!({"schema":1,"type":"info","data":{"version":env!("CARGO_PKG_VERSION"),"os":os,"arch":arch,
            "backend":backend,"network_tested":true,"network_control":true,"profiles":profiles,"ok":true}})
    }

    #[test]
    fn every_host_must_supply_evidence_for_the_same_revision() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for &(runner, os, arch) in HOSTS {
            assert!(check_reports(dir.path(), "current").is_err());
            let folder = dir.path().join(format!("sandbox-{runner}"));
            fs::create_dir(&folder)?;
            fs::write(folder.join("current.json"), fixture(os, arch).to_string())?;
        }
        check_reports(dir.path(), "current")?;
        assert!(check_reports(dir.path(), "new").is_err());
        Ok(())
    }

    #[test]
    fn successful_summary_cannot_mask_missing_or_contradictory_measurements() -> Result<()> {
        for &(runner, os, arch) in HOSTS {
            for (path, value) in [
                ("/data/arch", json!("other")),
                ("/data/version", json!("old")),
                ("/data/network_control", json!(false)),
                ("/data/network_tested", json!(false)),
                ("/data/profiles/0/network_connected", json!(true)),
                ("/data/profiles/0/write", json!(true)),
                ("/data/profiles/1/profile", json!("strict")),
                ("/data/profiles/1/sibling_protected", json!(false)),
                ("/data/profiles/2/published", json!(os == "windows")),
                ("/data/profiles/2/network_requested", Value::Null),
            ] {
                let mut report = fixture(os, arch);
                *report.pointer_mut(path).context("fixture")? = value;
                assert!(validate(&report, os, arch).is_err(), "{runner}: {path}");
            }
        }
        Ok(())
    }
}
