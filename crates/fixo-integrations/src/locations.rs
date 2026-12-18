//! Normalize server results before exposing them to a model. A language
//! server may include references from sibling checkouts and dependency trees.
use anyhow::{Context, Result, ensure};
use fixo_workspace::Workspace;
use reqwest::Url;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) fn valid_position(text: &str, line: u64, column: u64) -> bool {
    let Ok(index) = usize::try_from(line) else {
        return false;
    };
    let Some(row) = text.split('\n').nth(index) else {
        return false;
    };
    let mut remaining = column;
    for ch in row.trim_end_matches('\r').chars() {
        if remaining == 0 {
            return true;
        }
        let Some(next) = remaining.checked_sub(ch.len_utf16() as u64) else {
            return false;
        };
        remaining = next;
    }
    remaining == 0
}

pub(super) fn relative(ws: &Workspace, value: &Value) -> Option<PathBuf> {
    let uri = Url::parse(value.as_str()?).ok()?;
    if uri.scheme() != "file"
        || uri.host_str().is_some()
        || uri.query().is_some()
        || uri.fragment().is_some()
    {
        return None;
    }
    // Windows file URIs do not preserve the verbatim prefix. Normalize the
    // canonical root with the same conversion before checking membership.
    let root = Url::from_directory_path(ws.root())
        .and_then(|v| v.to_file_path())
        .ok()?;
    let absolute = uri.to_file_path().ok()?;
    let path = absolute.strip_prefix(root).ok()?;
    let resolved = ws.resolve(path).ok()?;
    resolved.is_file().then(|| path.to_owned())
}

fn position(value: &Value) -> Option<(u32, u32)> {
    Some((
        value["line"].as_u64()?.try_into().ok()?,
        value["character"].as_u64()?.try_into().ok()?,
    ))
}

pub(super) fn present(
    ws: &Workspace,
    method: &str,
    result: &Value,
    allowed: impl Fn(&Path) -> bool,
) -> Result<String> {
    if method == "textDocument/hover" {
        if result.is_null() {
            return Ok("No hover information".into());
        }
        let content = result.get("contents").context("missing hover contents")?;
        let rows = content
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(content));
        let mut text = String::new();
        for row in rows.iter().take(64) {
            let part = row
                .as_str()
                .or_else(|| row["value"].as_str())
                .context("invalid hover result")?;
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(part);
        }
        if text.len() > 16000 {
            text.truncate(text.floor_char_boundary(16000));
            text.push_str("\n[hover truncated]");
        }
        return Ok(text);
    }
    let rows = match result {
        Value::Null => &[][..],
        Value::Array(array) => array.as_slice(),
        Value::Object(_) if method == "textDocument/definition" => std::slice::from_ref(result),
        _ => anyhow::bail!("invalid language server result"),
    };
    let mut visible = Vec::new();
    let mut bytes = 0;
    let mut truncated = false;
    for row in rows.iter().take(512) {
        let (uri, range) = if row.get("targetUri").is_some() {
            (
                &row["targetUri"],
                row.get("targetSelectionRange")
                    .unwrap_or(&row["targetRange"]),
            )
        } else {
            (&row["uri"], &row["range"])
        };
        ensure!(uri.is_string(), "invalid language server location");
        let Some(path) = relative(ws, uri).filter(|path| allowed(path)) else {
            continue;
        };
        let Some(path) = path.to_str() else {
            continue;
        };
        let start = position(&range["start"]).context("invalid location start")?;
        let end = position(&range["end"]).context("invalid location end")?;
        ensure!(end >= start, "reversed language server range");
        let location = json!({"path":path,"range":{"start":{"line":start.0,"character":start.1},"end":{"line":end.0,"character":end.1}}});
        bytes += location.to_string().len() + 1;
        if visible.len() == 128 || bytes > 30000 {
            truncated = true;
            break;
        }
        visible.push(location);
    }
    Ok(json!({"locations":visible,"truncated":truncated || rows.len()>512}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_utf16_boundaries_exclude_the_middle_of_a_surrogate_pair() {
        let text = "λ🚀x\r\nnext";
        for n in [0, 1, 3, 4] {
            assert!(valid_position(text, 0, n));
        }
        for n in [2, 5, u64::MAX] {
            assert!(!valid_position(text, 0, n));
        }
        assert!(!valid_position(text, 8, 0));
        assert!(valid_position(text, 1, 4));
    }

    #[test]
    fn links_references_and_hover_expose_only_intended_fields() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let ws = Workspace::new(temp.path())?;
        let file = ws.root().join("a b.rs");
        std::fs::write(&file, "rust")?;
        let uri = Url::from_file_path(file).map_err(|_| anyhow::anyhow!("URI"))?;
        let range = json!({"start":{"line":0,"character":0},"end":{"line":0,"character":2}});
        let link =
            json!({"targetUri":uri.as_str(),"targetSelectionRange":range,"secret":"omitted"});
        let data = present(&ws, "textDocument/definition", &link, |_| true)?;
        assert!(data.contains("a b.rs") && !data.contains("omitted") && !data.contains("file:"));
        let denied = present(&ws, "textDocument/definition", &link, |_| false)?;
        assert!(!denied.contains("a b.rs"));
        let normal = json!({"uri":uri.as_str(),"range":range});
        let data: Value = serde_json::from_str(&present(
            &ws,
            "textDocument/references",
            &Value::Array(vec![normal; 150]),
            |_| true,
        )?)?;
        assert_eq!(data["truncated"], true);
        assert_eq!(data["locations"].as_array().map(Vec::len), Some(128));
        assert!(present(&ws, "textDocument/references", &json!([{}]), |_| true).is_err());
        let hover =
            json!({"contents":["first",{"kind":"markdown","value":"🚀"}],"diagnostic":"ignored"});
        assert_eq!(
            present(&ws, "textDocument/hover", &hover, |_| true)?,
            "first\n🚀"
        );
        Ok(())
    }
}
