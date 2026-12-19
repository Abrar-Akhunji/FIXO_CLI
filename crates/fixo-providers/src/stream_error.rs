//! Never include provider error bodies, failed generations or credentials in diagnostics.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    Auto,
    Stream,
    Buffered,
}

#[derive(Debug)]
pub(super) struct EmptyStream {
    pub usage: Usage,
    pub reason: &'static str,
}
impl std::fmt::Display for EmptyStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason)
    }
}
impl std::error::Error for EmptyStream {}

/// A provider can reject a generated call in a 400, a successful JSON
/// response or an SSE error event. Never regenerate after partial output.
pub(super) fn clean_rejection(v: &Value, state: Option<&StreamState>) -> bool {
    let error = &v["error"];
    matches!(
        error["code"].as_str().or_else(|| error["type"].as_str()),
        Some("tool_use_failed" | "invalid_tool_call")
    ) && state.is_none_or(StreamState::can_restart)
        && v.get("choices").is_none_or(|choices| {
            choices.is_null() || choices.as_array().is_some_and(Vec::is_empty)
        })
        && [
            "delta",
            "content_block",
            "content",
            "tool_calls",
            "function_call",
            "message",
        ]
        .iter()
        .all(|key| v[*key].is_null())
}
pub(super) fn classify(v: &Value, state: Option<&StreamState>) -> anyhow::Error {
    if clean_rejection(v, state) {
        return RejectedTool { http_400: false }.into();
    }
    let e = &v["error"];
    let code = e["code"]
        .as_str()
        .or_else(|| e["type"].as_str())
        .unwrap_or_default();
    let status = e["code"]
        .as_u64()
        .or_else(|| v["status"].as_u64())
        .unwrap_or_default();
    let reason = match code {
        "invalid_api_key" | "authentication_error" | "unauthorized" => {
            "Provider rejected the key. Check /connect status and reconnect."
        }
        "permission_error" | "model_not_found" | "model_decommissioned" => {
            "Model unavailable for this account. Choose another with /models."
        }
        "context_length_exceeded" | "context_window_exceeded" => {
            "Context full. Use /compact or /new."
        }
        "tool_use_failed" | "invalid_tool_call" => {
            "The model generated an invalid tool call. That call was not run. Try a smaller task or change models."
        }
        "insufficient_quota" | "billing_error" => {
            "Provider quota exhausted. Check your account or switch providers."
        }
        "rate_limit_exceeded" | "rate_limit_error" | "rate_limit" | "429" => {
            "Provider rate limit reached (HTTP 429)."
        }
        "content_filter" | "refusal" => "Provider declined this request.",
        "invalid_request_error" | "invalid_request" => {
            "Provider rejected this request. Check model and tool support in /models."
        }
        _ if status == 429 => "Provider rate limit reached (HTTP 429).",
        _ if matches!(
            code,
            "overloaded_error"
                | "internal_server_error"
                | "server_error"
                | "service_unavailable"
                | "api_error"
                | "stream_error"
                | "streaming_not_supported"
                | "timeout"
        ) || matches!(status, 500 | 502 | 503 | 504 | 529) =>
        {
            let reason = "Provider temporarily unavailable. Try /stream off or retry later.";
            if let Some(s) = state
                && s.can_restart()
                && v.get("choices").is_none()
                && v.get("delta").is_none()
                && v.get("content_block").is_none()
                && e.get("failed_generation").is_none()
            {
                return EmptyStream {
                    usage: s.usage,
                    reason,
                }
                .into();
            }
            reason
        }
        _ if state.is_some() => "provider error in stream",
        _ => "provider error in response",
    };
    anyhow::anyhow!(reason)
}

#[test]
fn stream_rejection_requires_no_partial_text_or_tool_output() -> Result<()> {
    let rejection = json!({"error":{"type":"tool_use_failed","failed_generation":"private_text"}});
    let mut state = StreamState::default();
    let err = state
        .event(&rejection.to_string(), false, &|_| {})
        .err()
        .context("expected rejection")?;
    assert!(err.is::<RejectedTool>());
    assert!(!err.to_string().contains("400") && !err.to_string().contains("private_text"));
    for delta in [
        json!({"content":"partial"}),
        json!({"tool_calls":[{"index":0,"id":"x","function":{"name":"str_replace","arguments":"{"}}]}),
    ] {
        let mut state = StreamState::default();
        state.event(
            &json!({"choices":[{"delta":delta}]}).to_string(),
            false,
            &|_| {},
        )?;
        assert!(
            !state
                .event(&rejection.to_string(), false, &|_| {})
                .err()
                .context("expected rejection after partial output")?
                .is::<RejectedTool>()
        );
        let mut mixed = rejection.clone();
        mixed["choices"] = json!([{"delta":delta}]);
        assert!(!classify(&mixed, None).is::<RejectedTool>());
    }
    Ok(())
}
