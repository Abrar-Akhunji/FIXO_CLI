//! v2 state is separate from every v1 file, even during a preview.
use anyhow::{Context, Result, ensure};
use fixo_core::Profile;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub fn state_root() -> Result<PathBuf> {
    if let Some(root) = env::var_os("FIXO_HOME").filter(|p| !p.is_empty()) {
        return Ok(std::path::absolute(root)?);
    }
    if cfg!(target_os = "windows")
        && let Some(dir) = dirs::data_dir()
    {
        return Ok(dir.join("FixO CLI"));
    }
    let home = dirs::home_dir().context("Set FIXO_HOME to a private directory")?;
    if cfg!(target_os = "macos") {
        return Ok(home.join("Library/Application Support/FixO CLI"));
    }
    if let Some(dir) = env::var_os("XDG_DATA_HOME").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(dir).join("fixo-cli"));
    }
    Ok(home.join(".fixocli"))
}

#[derive(Default, Serialize, Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub endpoint: Option<String>,
    pub profile: Profile,
    pub os_sandbox: bool,
    pub max_turns: Option<u32>,
    pub checks: Vec<String>,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Project {
    model: Option<String>,
    check_command: Option<String>,
}

impl Settings {
    pub fn load(home: &Path, cwd: &Path, trust: bool) -> Result<Self> {
        let dir = home.join("v2");
        let path = dir.join("settings.json");
        let mut config: Self = if path.try_exists()? {
            serde_json::from_slice(&fs::read(&path)?).context("invalid v2 settings")?
        } else {
            Self::default()
        };
        if !path.exists() {
            let old = home.join("config.json");
            if old.try_exists()? {
                ensure!(
                    old.symlink_metadata()?.is_file() && old.metadata()?.len() <= 1024 * 1024,
                    "invalid v1 config"
                );
                let cfg: serde_json::Value =
                    serde_json::from_slice(&fs::read(old)?).context("invalid v1 config")?;
                let proxy = cfg["provider_mode"] == "proxy"
                    || (cfg.get("provider_mode").is_none()
                        && cfg["freellmapi_api_key"].is_string());
                let last = &cfg["lastSession"];
                config.provider = if proxy {
                    Some("proxy".into())
                } else {
                    last["provider"]
                        .as_str()
                        .or(cfg["directProvider"]["name"].as_str())
                        .map(str::to_owned)
                };
                config.model = last["model"]
                    .as_str()
                    .or(cfg["defaultModel"].as_str())
                    .or(cfg["directProvider"]["defaultModel"].as_str())
                    .map(str::to_owned);
                let safety = &cfg["preferences"]["safety"];
                config.os_sandbox = safety["sandboxMode"] == "os-sandbox";
                config.profile = match safety["sandboxProfile"].as_str() {
                    Some("strict") => Profile::Strict,
                    Some("read-only") => Profile::ReadOnly,
                    _ => Profile::Devbox,
                };
            }
        }
        if trust {
            for name in [".freellmapi.yml", ".freellmapi.yaml"] {
                let file = cwd.join(name);
                if !file.try_exists()? {
                    continue;
                }
                ensure!(
                    file.canonicalize()?.starts_with(cwd.canonicalize()?)
                        && file.metadata()?.len() <= 1024 * 1024,
                    "invalid project settings path or size"
                );
                let project: Project = serde_yaml_ng::from_slice(&fs::read(file)?)
                    .context("invalid project settings")?;
                if project.model.is_some() {
                    config.model = project.model
                }
                if let Some(cmd) = project.check_command.filter(|s| !s.trim().is_empty())
                    && !config.checks.contains(&cmd)
                {
                    config.checks.push(cmd)
                }
                break;
            }
        }
        if let Ok(m) = env::var("FIXO_MODEL") {
            config.model = Some(m)
        }
        if let Ok(p) = env::var("FIXO_PROVIDER") {
            config.provider = Some(p)
        }
        if let Ok(u) = env::var("FIXO_API_URL") {
            config.endpoint = Some(u)
        }
        ensure!(config.max_turns != Some(0), "max_turns must be positive");
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_cannot_drop_global_checks_or_security() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir(root.join("v2"))?;
        fs::write(
            root.join("v2/settings.json"),
            r#"{"checks":["lint"],"os_sandbox":true}"#,
        )?;
        fs::write(
            root.join(".freellmapi.yml"),
            "checkCommand: test\nos_sandbox: false",
        )?;
        assert_eq!(Settings::load(root, root, false)?.checks, ["lint"]);
        let s = Settings::load(root, root, true)?;
        assert!(s.os_sandbox);
        assert_eq!(s.checks, ["lint", "test"]);
        Ok(())
    }
}
/// Project-supplied instructions participate only after explicit trust. Re-read
/// each turn so edits and deletions take effect without a background watcher.
pub fn project_instructions(home: &Path, cwd: &Path, trusted: bool) -> String {
    let mut paths = vec![];
    if trusted {
        let hidden = cwd.join(".fixo");
        if !hidden.is_symlink() {
            paths.push((hidden.join("FIXO.md"), "project-fixo"));
        }
        paths.push((cwd.join("FIXO.md"), "project-cwd"));
    }
    paths.push((home.join("FIXO.md"), "user"));
    for (p, source) in paths {
        if p.symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 64 * 1024)
            && let Ok(s) = fs::read_to_string(&p)
            && !s.trim().is_empty()
        {
            return format!(
                "<project-instructions source=\"{source}\">\n{s}\n</project-instructions>"
            );
        }
    }
    String::new()
}
#[cfg(test)]
#[test]
fn instructions_reload_trust_and_priority() -> Result<()> {
    let t = tempfile::tempdir()?;
    let home = t.path();
    let cwd = home.join("work");
    fs::create_dir_all(cwd.join(".fixo"))?;
    assert!(project_instructions(home, &cwd, true).is_empty());
    fs::write(home.join("FIXO.md"), "user only")?;
    fs::write(cwd.join("FIXO.md"), "repo")?;
    fs::write(cwd.join(".fixo/FIXO.md"), "specific")?;
    assert!(project_instructions(home, &cwd, false).contains("user only"));
    assert!(project_instructions(home, &cwd, true).contains("specific"));
    fs::remove_file(cwd.join(".fixo/FIXO.md"))?;
    assert!(project_instructions(home, &cwd, true).contains("repo"));
    Ok(())
}
