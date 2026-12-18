//! Stateful tools are exposed by the run, never by a repository file.
use super::*;
use fixo_core::ToolCall;
use serde_json::{Value, json};
pub(crate) fn definition(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}})
}
pub(crate) fn extend(defs: &mut Vec<Value>, mode: AgentMode) {
    if mode == AgentMode::Scout {
        return;
    }
    defs.push(definition(
        "todo_read",
        "Read the project todo list.",
        json!({}),
        &[],
    ));
    if mode == AgentMode::Build {
        defs.push(definition(
            "todo_write",
            "Add content, update status by id, remove by id or clear completed items.",
            json!({
 "op":{"type":"string","enum":["add","set_status","remove","clear_done"]},
 "content":{"type":"string"},"blockedBy":{"type":"string"},"id":{"type":"string"},
 "status":{"type":"string","enum":["pending","in_progress","done","cancelled"]}}),
            &["op"],
        ));
        defs.push(definition(
            "enter_plan_mode",
            "Switch to read-only planning for this turn.",
            json!({"reason":{"type":"string"}}),
            &[],
        ));
    }
    if mode == AgentMode::Plan {
        defs.push(definition(
            "exit_plan_mode",
            "Submit a checklist in plan or a dependency graph in subtasks for user review. Never combine them. Execution needs separate approval.",
            json!({"plan":{"type":"string"},"planSummary":{"type":"string"},"subtasks":super::pool::schema()}),
            &[],
        ));
    }
    defs.push(definition(
        "ask_user_question",
        "Pause and ask for a decision with one or more options.",
        json!({"question":{"type":"string"},"options":{"type":"array","items":{"type":"string"}}}),
        &["question", "options"],
    ));
}
pub(crate) fn validate(defs: &[Value], call: &ToolCall) -> Result<()> {
    let def = defs
        .iter()
        .find(|d| d["function"]["name"] == call.name)
        .context("unsupported tool in this mode")?;
    let params = &def["function"]["parameters"];
    let args = call.args.as_object().context("expected argument object")?;
    for name in params["required"].as_array().into_iter().flatten() {
        ensure!(
            args.contains_key(name.as_str().unwrap_or_default()),
            "missing argument {name}"
        );
    }
    for (k, v) in args {
        let spec = &params["properties"][k];
        let ok = match spec["type"].as_str() {
            Some("string") => v.is_string(),
            Some("integer") => v.is_u64(),
            Some("boolean") => v.is_boolean(),
            Some("array")
                if matches!(call.name.as_str(), "spawn_subagent" | "exit_plan_mode")
                    && k == "subtasks" =>
            {
                v.as_array().is_some_and(|items| {
                    !items.is_empty() && items.len() <= 3 && items.iter().all(Value::is_object)
                })
            }
            Some("array") => v
                .as_array()
                .is_some_and(|arr| arr.iter().all(Value::is_string)),
            _ => false,
        };
        ensure!(
            ok && spec["enum"]
                .as_array()
                .is_none_or(|values| values.contains(v)),
            "invalid argument {k}"
        );
    }
    Ok(())
}
pub(crate) fn question(a: &Value) -> Result<(String, Vec<String>)> {
    let q = a["question"].as_str().context("no question")?.trim();
    let choices = a["options"].as_array().context("no choices")?;
    ensure!(
        !q.is_empty() && (1..=16).contains(&choices.len()),
        "supply a question and 1 to 16 options"
    );
    let line = |s: &str| -> Result<String> {
        let cleaned = display_text(s)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        ensure!(
            !cleaned.is_empty() && cleaned.chars().count() <= 500,
            "use a short, nonempty question and options"
        );
        Ok(cleaned)
    };
    let mut options = Vec::new();
    for v in choices {
        let label = line(v.as_str().context("invalid choice")?)?;
        ensure!(!options.contains(&label), "indistinguishable options");
        options.push(label);
    }
    Ok((line(q)?, options))
}

#[cfg(test)]
#[test]
fn choices_are_bounded_distinguishable_and_never_raw_credentials() -> Result<()> {
    for bad in [
        json!({"question":"?","options":[]}),
        json!({"question":"?","options":["a"," a "]}),
        json!({"question":"?","options":["x".repeat(501)]}),
        json!({"question":"?","options":["sk-abcdefghijkl","sk-mnopqrstuvwxyz"]}),
    ] {
        assert!(question(&bad).is_err());
    }
    let (title, options) =
        question(&json!({"question":"Choose\none","options":["plain","token=secret"]}))?;
    assert_eq!(title, "Choose one");
    assert_eq!(options, ["plain", "[redacted]"]);
    Ok(())
}
