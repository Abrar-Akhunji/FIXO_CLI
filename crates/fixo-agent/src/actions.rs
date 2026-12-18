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
            "Submit a plan for user review. The host requires explicit approval to execute.",
            json!({"plan":{"type":"string"},"planSummary":{"type":"string"}}),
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
pub(crate) fn question(a: &Value) -> Result<String> {
    let q = a["question"].as_str().context("no question")?.trim();
    let choices = a["options"].as_array().context("no choices")?;
    ensure!(
        !q.is_empty() && (1..=16).contains(&choices.len()),
        "supply a question and 1 to 16 options"
    );
    let mut prompt = q.to_owned();
    for (i, v) in choices.iter().enumerate() {
        let s = v.as_str().context("invalid choice")?.trim();
        ensure!(!s.is_empty(), "empty choice");
        prompt.push_str(&format!("\n{}. {s}", i + 1));
    }
    Ok(display_text(&prompt))
}
