//! v2 state is separate from every v1 file, even during a preview.
mod instructions;
use anyhow::{Context, Result, ensure};
use fixo_core::Profile;
pub use instructions::guidance;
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

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
}

#[derive(Default, Serialize, Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub usd_per_million: std::collections::BTreeMap<String, Rates>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub endpoint: Option<String>,
    #[serde(skip)]
    pub legacy_custom_proxy: bool,
    pub profile: Profile,
    pub os_sandbox: bool,
    pub max_turns: Option<u32>,
    pub checks: Vec<String>,
    pub syntax_check: Option<String>,
    pub stream_resume_attempts: u8,
    pub tool_calls: fixo_core::ToolBudget,
    pub read_limits: fixo_core::ReadLimits,
    pub model_routing: std::collections::BTreeMap<String, String>,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Project {
    model: Option<String>,
    check_command: Option<String>,
}

/// Read only the v1 plugin declarations. Never resolve, open, import or execute a plugin.
pub fn legacy_plugins(cwd: &Path) -> Result<Vec<(String, bool)>> {
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Declarations {
        plugins: Vec<String>,
        trusted_plugins: Vec<String>,
    }
    for name in [".freellmapi.yml", ".freellmapi.yaml"] {
        let file = cwd.join(name);
        if !file.try_exists()? {
            continue;
        }
        let info = file.symlink_metadata()?;
        ensure!(
            info.is_file() && info.len() <= 1024 * 1024,
            "invalid project plugin manifest"
        );
        let entries: Declarations = yaml_serde::from_slice(&fs::read(file)?)
            .map_err(|_| anyhow::anyhow!("invalid project plugin manifest"))?;
        ensure!(
            entries.plugins.len() <= 256 && entries.trusted_plugins.len() <= 256,
            "too many legacy plugin entries"
        );
        let trusted: std::collections::BTreeSet<_> = entries.trusted_plugins.into_iter().collect();
        return Ok(entries
            .plugins
            .into_iter()
            .map(|path| {
                let listed = trusted.contains(&path)
                    || cwd
                        .join(&path)
                        .to_str()
                        .is_some_and(|s| trusted.contains(s));
                (path, listed)
            })
            .collect());
    }
    Ok(vec![])
}

impl Settings {
    pub fn load(home: &Path, cwd: &Path, trust: bool) -> Result<Self> {
        Self::load_with_selection(home, cwd, trust, None)
    }
    pub fn load_with_selection(
        home: &Path,
        cwd: &Path,
        trust: bool,
        preferred: Option<(&str, &str)>,
    ) -> Result<Self> {
        let dir = home.join("v2");
        let path = dir.join("settings.json");
        let mut config: Self = if path.try_exists()? {
            serde_json::from_slice(&fs::read(&path)?).context("invalid v2 settings")?
        } else {
            Self::default()
        };
        let old = home.join("config.json");
        if old.try_exists()? {
            ensure!(
                old.symlink_metadata()?.is_file() && old.metadata()?.len() <= 1024 * 1024,
                "invalid v1 config"
            );
            let cfg: serde_json::Value =
                serde_json::from_slice(&fs::read(old)?).context("invalid v1 config")?;
            let safety = &cfg["preferences"]["safety"];
            let legacy_mode = safety["sandboxMode"].as_str();
            let legacy_profile = match legacy_mode {
                Some(mode @ ("strict" | "devbox" | "read-only")) => Some(mode),
                Some("guard" | "os-sandbox") | None => safety["sandboxProfile"].as_str(),
                _ => anyhow::bail!("unknown v1 sandbox mode"),
            };
            if matches!(
                legacy_mode,
                Some("os-sandbox" | "strict" | "read-only" | "devbox")
            ) {
                config.os_sandbox = true;
                config.profile = match legacy_profile {
                    Some("strict") => Profile::Strict,
                    Some("read-only") if config.profile != Profile::Strict => Profile::ReadOnly,
                    Some("read-only" | "devbox") | None => config.profile,
                    _ => anyhow::bail!("unknown v1 sandbox profile"),
                };
            }
            if !path.exists() {
                let (provider, model) = legacy_selection(&cfg)?;
                config.legacy_custom_proxy =
                    provider == Some("proxy") && !fixo_core::uses_default_proxy(&cfg);
                config.provider = provider.map(str::to_owned);
                config.model = model.map(str::to_owned);
                let resilience = &cfg["preferences"]["resilience"];
                if resilience["streamResume"] == "auto" {
                    config.stream_resume_attempts =
                        resilience["maxResumeAttempts"].as_u64().unwrap_or(3).min(3) as u8;
                }
                if !safety.is_null() {
                    config.read_limits =
                        serde_json::from_value(safety.clone()).context("invalid v1 read limits")?;
                    if let Some(calls) = safety.get("toolCalls").filter(|v| !v.is_null()) {
                        config.tool_calls = serde_json::from_value(calls.clone())
                            .context("invalid v1 tool limits")?;
                    }
                    config.syntax_check = match safety["lspPreSave"].as_str() {
                        Some(s @ ("off" | "warn" | "block" | "sandbox-mock")) => Some(s.to_owned()),
                        _ => None,
                    };
                }
                if let Some(routes) = cfg["preferences"]
                    .get("modelRouting")
                    .and_then(|v| v.as_object())
                {
                    for tier in ["fast", "default", "heavy"] {
                        if let Some(name) = routes
                            .get(tier)
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                        {
                            config.model_routing.insert(tier.into(), name.to_owned());
                        }
                    }
                }
            }
        }
        if let Some((name, model)) = preferred
            && (!path.exists()
                || (config.provider.is_none()
                    && config.model.is_none()
                    && config.endpoint.is_none()))
        {
            config.legacy_custom_proxy = false;
            config.provider = Some(name.to_owned());
            config.model = Some(model.to_owned());
        }
        if trust {
            for name in [".freellmapi.yml", ".freellmapi.yaml"] {
                let file = cwd.join(name);
                if !file.try_exists()? {
                    continue;
                }
                ensure!(
                    file.symlink_metadata()?.is_file()
                        && file.canonicalize()?.starts_with(cwd.canonicalize()?)
                        && file.metadata()?.len() <= 1024 * 1024,
                    "invalid project settings path or size"
                );
                let project: Project =
                    yaml_serde::from_slice(&fs::read(file)?).context("invalid project settings")?;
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
        ensure!(
            config.stream_resume_attempts <= 3,
            "at most three text continuations"
        );
        let b = &config.tool_calls;
        let l = &config.read_limits;
        ensure!(
            config.max_turns.is_none_or(|n| (1..=1000).contains(&n)),
            "max_turns must be between 1 and 1000"
        );
        ensure!(
            (1..=1000).contains(&b.hard_limit)
                && (1..=1000).contains(&b.soft_limit)
                && (1..=10).contains(&b.investigation_multiplier),
            "invalid tool limits"
        );
        ensure!(
            l.large_file_gate_bytes > 0
                && l.large_file_gate_lines > 0
                && l.predictive_budget_pct > 0.0
                && l.predictive_budget_pct <= 1.0,
            "invalid read limits"
        );
        ensure!(
            matches!(
                config.syntax_check.as_deref(),
                None | Some("off" | "warn" | "block" | "sandbox-mock")
            ),
            "invalid syntax check setting"
        );
        for (route, rates) in &config.usd_per_million {
            ensure!(
                route
                    .split_once('/')
                    .is_some_and(|(p, m)| !p.trim().is_empty() && !m.trim().is_empty())
                    && [rates.input, rates.output]
                        .iter()
                        .all(|rate| rate.is_finite() && *rate >= 0.0),
                "invalid usd_per_million rate, use provider/model and nonnegative input/output values"
            );
        }
        Ok(config)
    }
}

fn legacy_selection(cfg: &serde_json::Value) -> Result<(Option<&str>, Option<&str>)> {
    let nonempty = |v: &serde_json::Value| !v.as_str().unwrap_or_default().trim().is_empty();
    let proxy = match cfg["provider_mode"].as_str() {
        Some("proxy") => true,
        Some("direct") => false,
        None if cfg["provider_mode"].is_null() => nonempty(&cfg["freellmapi_api_key"]),
        _ => anyhow::bail!("invalid legacy provider mode"),
    };
    let last = &cfg["lastSession"];
    let fallback = cfg["defaultModel"]
        .as_str()
        .filter(|s| !s.trim().is_empty());
    let last_model = last["model"].as_str().filter(|s| !s.trim().is_empty());
    if proxy {
        return Ok((
            Some("proxy"),
            if last["provider"] == "proxy" {
                last_model.or(fallback)
            } else {
                fallback.or(last_model)
            },
        ));
    }
    let direct = &cfg["directProvider"];
    let provider = direct["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && *s != "proxy");
    let default = direct["defaultModel"]
        .as_str()
        .filter(|s| !s.trim().is_empty());
    if let Some(previous) = last["provider"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && *s != "proxy")
        && let Some(model) = last_model
    {
        return Ok((Some(previous), Some(model)));
    }
    Ok((provider, default.or(fallback)))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_and_proxy_selection_preserve_matching_model_pairs() -> Result<()> {
        use serde_json::json;
        assert_eq!(legacy_selection(&json!({}))?, (None, None));
        for key in ["", "   "] {
            assert_eq!(
                legacy_selection(&json!({"freellmapi_api_key":key,"defaultModel":"test"}))?,
                (None, Some("test"))
            );
        }
        let mut cfg = json!({"freellmapi_api_key":"legacy","defaultModel":"remote","directProvider":{"name":"openai","defaultModel":"local"},"lastSession":{"provider":"anthropic","model":"other"}});
        assert_eq!(legacy_selection(&cfg)?, (Some("proxy"), Some("remote")));
        cfg["provider_mode"] = json!("direct");
        assert_eq!(legacy_selection(&cfg)?, (Some("anthropic"), Some("other")));
        cfg["lastSession"]["provider"] = json!("proxy");
        assert_eq!(legacy_selection(&cfg)?, (Some("openai"), Some("local")));
        cfg["freellmapi_api_key"] = json!("");
        cfg["provider_mode"] = json!("proxy");
        assert_eq!(legacy_selection(&cfg)?, (Some("proxy"), Some("other")));
        cfg["provider_mode"] = json!("other");
        assert!(legacy_selection(&cfg).is_err());
        Ok(())
    }
    #[test]
    fn legacy_preferences_merge_with_defaults_and_preserve_isolation() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let load = || Settings::load(root, root, false);
        let defaults = load()?;
        assert_eq!(
            defaults.tool_calls,
            fixo_core::ToolBudget {
                soft_limit: 50,
                hard_limit: 100,
                auto_extend: true,
                investigation_multiplier: 3
            }
        );
        fs::write(
            root.join("config.json"),
            r#"{"preferences":{"modelRouting":{"fast":"quick"},"safety":{"sandboxMode":"strict","toolCalls":{"softLimit":9},"largeFileGateBytes":5000,"predictiveBudgetPct":0.6,"lspPreSave":"block"}}}"#,
        )?;
        let old = load()?;
        assert!(old.os_sandbox && old.profile == Profile::Strict);
        assert_eq!(old.tool_calls.soft_limit, 9);
        assert_eq!(old.tool_calls.hard_limit, 100);
        assert_eq!(old.read_limits.large_file_gate_lines, 350);
        assert_eq!(old.read_limits.large_file_gate_bytes, 5000);
        assert_eq!(old.model_routing["fast"], "quick");
        assert_eq!(old.syntax_check.as_deref(), Some("block"));
        fs::create_dir(root.join("v2"))?;
        fs::write(
            root.join("v2/settings.json"),
            r#"{"max_turns":5,"os_sandbox":false}"#,
        )?;
        let native = load()?;
        assert!(native.os_sandbox && native.profile == Profile::Strict);
        assert_eq!(native.max_turns, Some(5));
        fs::write(
            root.join("v2/settings.json"),
            r#"{"tool_calls":{"softLimit":0}}"#,
        )?;
        assert!(load().is_err());
        Ok(())
    }
    #[test]
    fn yaml_project_check_preserves_quoted_shell_text_and_rejects_ambiguous_definitions()
    -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let config = root.join(".freellmapi.yaml");
        fs::write(&config, "checkCommand: 'echo a: b # literal'\n")?;
        assert_eq!(
            Settings::load(root, root, true)?.checks,
            ["echo a: b # literal"]
        );
        for invalid in [
            "checkCommand: one\ncheckCommand: two\n",
            "checkCommand: [one, two]\n",
            "checkCommand: one\n---\ncheckCommand: two\n",
        ] {
            fs::write(&config, invalid)?;
            assert!(Settings::load(root, root, true).is_err(), "{invalid}");
            assert!(Settings::load(root, root, false)?.checks.is_empty());
        }
        #[cfg(unix)]
        {
            let linked = root.join("checks.yaml");
            fs::rename(&config, &linked)?;
            fs::write(&linked, "checkCommand: hidden")?;
            std::os::unix::fs::symlink(&linked, &config)?;
            assert!(Settings::load(root, root, true).is_err());
        }
        Ok(())
    }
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
    guidance(home, cwd, trusted, |_| true)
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
