//! Discover installed extensions without importing or executing untrusted project code.
mod external;
pub mod hooks;
mod net;
mod rpc;
use anyhow::{Result, ensure};
pub use external::{Diagnostics, Extensions, Grants, pre_save};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path};

pub fn skills(home: &Path, cwd: &Path, trusted: bool) -> Result<BTreeMap<String, String>> {
    let mut roots = vec![home.join("skills")];
    if trusted {
        roots.push(cwd.join(".fixocli/skills"))
    }
    let mut list = BTreeMap::new();
    for root in roots {
        if !root.is_dir() || root.is_symlink() {
            continue;
        }
        if root.starts_with(cwd) && !root.canonicalize()?.starts_with(cwd.canonicalize()?) {
            continue;
        }
        for entry in fs::read_dir(root)?.take(512) {
            let dir = entry?;
            let path = dir.path().join("SKILL.md");
            if dir.file_type()?.is_dir()
                && path.is_file()
                && !path.is_symlink()
                && path.metadata()?.len() <= 128 * 1024
            {
                list.insert(
                    dir.file_name().to_string_lossy().into_owned(),
                    fs::read_to_string(path)?,
                );
            }
        }
    }
    Ok(list)
}
pub fn merge_servers(
    global: &Value,
    project: &Value,
    local: &Value,
    trusted: bool,
) -> Result<BTreeMap<String, Value>> {
    let mut result = BTreeMap::new();
    for value in [global, if trusted { project } else { &Value::Null }, local] {
        if let Some(servers) = value.get("mcpServers") {
            let map = servers
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("mcpServers must be an object"))?;
            for (key, entry) in map {
                ensure!(entry.is_object(), "invalid server");
                result.insert(key.to_owned(), entry.clone());
            }
        }
    }
    Ok(result)
}
#[test]
fn trust_and_precedence() -> Result<()> {
    let g = serde_json::json!({"mcpServers":{"a":{"command":"global"}}});
    let p = serde_json::json!({"mcpServers":{"a":{"command":"project"}}});
    assert_eq!(
        merge_servers(&g, &p, &Value::Null, false)?["a"]["command"],
        "global"
    );
    assert_eq!(
        merge_servers(&g, &p, &Value::Null, true)?["a"]["command"],
        "project"
    );
    assert_eq!(merge_servers(&g, &p, &g, true)?["a"]["command"], "global");
    Ok(())
}
