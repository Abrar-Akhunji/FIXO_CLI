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

pub(super) fn classify(v: &Value, state: Option<&StreamState>) -> anyhow::Error {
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
