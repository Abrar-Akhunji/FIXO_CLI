//! Discover installed extensions without importing or executing untrusted project code.
mod external;
pub mod hooks;
mod locations;
mod net;
mod web_search;
pub use web_search::SearchPlan;
mod rpc;
use anyhow::{Result, ensure};
pub use external::{Diagnostics, Extensions, Grants, pre_save, stdio_config};
use serde_json::Value;
use std::collections::BTreeMap;

mod skills;
pub use skills::{Skill, skills};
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
