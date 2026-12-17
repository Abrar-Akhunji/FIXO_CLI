//! Normalized messages and provider framing. Never retry an ambiguous tool call.
use anyhow::{Context, Result, bail, ensure};
use fixo_core::{Event, Message, Publish, Reply, ToolCall};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use tokio_util::sync::CancellationToken;
pub const REGISTRY: &[(&str, &str)] = &[
    ("openai", "https://api.openai.com/v1"),
    ("anthropic", "https://api.anthropic.com/v1"),
    (
        "google",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    ),
    ("groq", "https://api.groq.com/openai/v1"),
    ("mistral", "https://api.mistral.ai/v1"),
    ("cohere", "https://api.cohere.ai/compatibility/v1"),
    ("openrouter", "https://openrouter.ai/api/v1"),
    ("nvidia", "https://integrate.api.nvidia.com/v1"),
    ("cerebras", "https://api.cerebras.ai/v1"),
    ("sambanova", "https://api.sambanova.ai/v1"),
    ("github", "https://models.github.ai/inference"),
    ("xai", "https://api.x.ai/v1"),
    ("zen", "https://opencode.ai/zen/v1"),
    ("proxy", "https://freellm-for-fixo.vercel.app/v1"),
];
pub struct Provider {
    client: reqwest::Client,
    url: String,
    anthropic: bool,
    model: String,
    key: String,
}
impl Provider {
    pub fn new(name: &str, endpoint: Option<&str>, model: &str, key: String) -> Result<Self> {
        let anthropic = name == "anthropic";
        let base = endpoint
            .or_else(|| REGISTRY.iter().find(|e| e.0 == name).map(|e| e.1))
            .context("unknown provider, set FIXO_API_URL")?;
        let parsed = reqwest::Url::parse(base)?;
        ensure!(
            parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none(),
            "invalid provider endpoint"
        );
        let local = matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
        ensure!(
            parsed.scheme() == "https" || (parsed.scheme() == "http" && local),
            "provider requires HTTPS or loopback"
        );
        ensure!(
            !key.trim().is_empty() || local,
            "set FIXO_API_KEY for the selected provider"
        );
        ensure!(
            !model.trim().is_empty() && model != "auto",
            "select an explicit model with --model"
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(180))
            .build()?;
        let route = if anthropic {
            "messages"
        } else {
            "chat/completions"
        };
        Ok(Self {
            client,
            url: format!("{}/{route}", base.trim_end_matches('/')),
            anthropic,
            model: model.into(),
            key,
        })
    }
    pub async fn chat(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[Value],
        cancel: &CancellationToken,
        emit: &Publish<'_>,
    ) -> Result<Reply> {
        let work = async {
            let body = request(&self.model, system, messages, tools, self.anthropic);
            let mut req = self.client.post(&self.url).json(&body);
            if self.anthropic {
                req = req
                    .header("x-api-key", &self.key)
                    .header("anthropic-version", "2023-06-01")
            } else if !self.key.is_empty() {
                req = req.bearer_auth(&self.key)
            }
            let response = req.send().await.context("provider request failed")?;
            ensure!(
                response.status().is_success(),
                "provider returned HTTP {}",
                response.status().as_u16()
            );
            let sse = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("text/event-stream"));
            let mut stream = response.bytes_stream();
            let mut buf = Vec::new();
            let mut total = 0;
            let mut state = StreamState::default();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk?;
                total += chunk.len();
                ensure!(total <= 8 * 1024 * 1024, "response over 8 MiB");
                buf.extend_from_slice(&chunk);
                if sse {
                    let mut consumed = 0;
                    for (i, b) in buf.iter().enumerate() {
                        if *b == b'\n' {
                            state.line(std::str::from_utf8(&buf[consumed..i])?, emit)?;
                            consumed = i + 1
                        }
                    }
                    buf.drain(..consumed);
                }
            }
            if !sse {
                return parse_json(&serde_json::from_slice(&buf)?, self.anthropic);
            }
            if !buf.is_empty() {
                state.line(std::str::from_utf8(&buf)?, emit)?
            }
            state.complete()
        };
        tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),result=work=>result}
    }
}
fn request(
    model: &str,
    system: &str,
    messages: &[Message],
    tools: &[Value],
    anthropic: bool,
) -> Value {
    let mut rows = vec![];
    if !anthropic {
        rows.push(json!({"role":"system","content":system}));
    }
    for message in messages {
        match message {
            Message::User { text } => rows.push(json!({"role":"user","content":text})),
            Message::Assistant { reply } if anthropic => {
                let mut blocks = vec![];
                if !reply.text.is_empty() {
                    blocks.push(json!({"type":"text","text":reply.text}));
                }
                for c in &reply.calls {
                    blocks.push(json!({"type":"tool_use","id":c.id,"name":c.name,"input":c.args}));
                }
                rows.push(json!({"role":"assistant","content":blocks}));
            }
            Message::Assistant { reply } => {
                let mut row = json!({"role":"assistant","content":reply.text});
                if !reply.calls.is_empty() {
                    row["tool_calls"]=Value::Array(reply.calls.iter().map(|c|json!({"id":c.id,"type":"function","function":{"name":c.name,"arguments":c.args.to_string()}})).collect());
                }
                rows.push(row);
            }
            Message::Tool { id, text } if anthropic => {
                let block = json!({"type":"tool_result","tool_use_id":id,"content":text});
                if let Some(row) = rows.last_mut()
                    && row["role"] == "user"
                    && let Some(a) = row["content"].as_array_mut()
                {
                    a.push(block)
                } else {
                    rows.push(json!({"role":"user","content":[block]}));
                }
            }
            Message::Tool { id, text } => {
                rows.push(json!({"role":"tool","tool_call_id":id,"content":text}))
            }
        }
    }
    let mut body = json!({"model":model,"messages":rows,"stream":true});
    if anthropic {
        body["system"] = json!(system);
        body["max_tokens"] = json!(4096);
    }
    if !tools.is_empty() {
        body["tools"] = if anthropic {
            Value::Array(tools.iter().map(|t|json!({"name":t["function"]["name"],"description":t["function"]["description"],"input_schema":t["function"]["parameters"]})).collect())
        } else {
            json!(tools)
        };
    }
    body
}
fn field(v: &Value, key: &str) -> Result<String> {
    Ok(v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing response field")?
        .to_owned())
}
fn parse_json(data: &Value, anthropic: bool) -> Result<Reply> {
    let mut r = Reply::default();
    if anthropic {
        ensure!(
            data["stop_reason"] != "max_tokens",
            "provider output truncated"
        );
        for b in data["content"]
            .as_array()
            .context("invalid Anthropic response")?
        {
            if b["type"] == "text" {
                r.text.push_str(&field(b, "text")?)
            }
            if b["type"] == "tool_use" {
                r.calls.push(ToolCall {
                    id: field(b, "id")?,
                    name: field(b, "name")?,
                    args: b["input"].clone(),
                })
            }
        }
    } else {
        let first = &data["choices"][0];
        ensure!(
            !matches!(
                first["finish_reason"].as_str(),
                Some("length" | "content_filter")
            ),
            "provider output truncated"
        );
        let m = &first["message"];
        r.text = m["content"].as_str().unwrap_or_default().into();
        if let Some(calls) = m["tool_calls"].as_array() {
            for c in calls {
                r.calls.push(ToolCall {
                    id: field(c, "id")?,
                    name: field(&c["function"], "name")?,
                    args: serde_json::from_str(&field(&c["function"], "arguments")?)?,
                })
            }
        }
    }
    ensure!(
        !r.text.trim().is_empty() || !r.calls.is_empty(),
        "empty response"
    );
    Ok(r)
}
#[derive(Default)]
struct StreamState {
    text: String,
    parts: BTreeMap<u64, (String, String, String)>,
    finished: bool,
}
impl StreamState {
    fn line(&mut self, line: &str, emit: &Publish<'_>) -> Result<()> {
        let Some(payload) = line.trim().strip_prefix("data:").map(str::trim) else {
            return Ok(());
        };
        if payload == "[DONE]" {
            self.finished = true;
            return Ok(());
        }
        let v: Value = serde_json::from_str(payload)?;
        ensure!(v.get("error").is_none(), "provider error in stream");
        let first = &v["choices"][0];
        let stop = first["finish_reason"]
            .as_str()
            .or_else(|| v["delta"]["stop_reason"].as_str());
        ensure!(
            !matches!(stop, Some("length" | "content_filter" | "max_tokens")),
            "truncated stream"
        );
        let text = first["delta"]["content"]
            .as_str()
            .or_else(|| v["delta"]["text"].as_str());
        if let Some(s) = text {
            self.text.push_str(s);
            emit(Event::Text { delta: s.into() });
        }
        if let Some(calls) = first["delta"]["tool_calls"].as_array() {
            for call in calls {
                let part = self
                    .parts
                    .entry(call["index"].as_u64().context("missing call index")?)
                    .or_default();
                part.0.push_str(call["id"].as_str().unwrap_or_default());
                part.1
                    .push_str(call["function"]["name"].as_str().unwrap_or_default());
                part.2
                    .push_str(call["function"]["arguments"].as_str().unwrap_or_default());
            }
        }
        if v["content_block"]["type"] == "tool_use" {
            let b = &v["content_block"];
            self.parts.insert(
                v["index"].as_u64().context("missing block index")?,
                (field(b, "id")?, field(b, "name")?, String::new()),
            );
        }
        if let Some(s) = v["delta"]["partial_json"].as_str() {
            self.parts
                .get_mut(&v["index"].as_u64().context("missing block index")?)
                .context("missing block")?
                .2
                .push_str(s);
        }
        if v["type"] == "message_stop" {
            self.finished = true
        }
        Ok(())
    }
    fn complete(self) -> Result<Reply> {
        ensure!(self.finished, "interrupted stream");
        let mut calls = vec![];
        for (id, name, raw) in self.parts.into_values() {
            ensure!(!id.is_empty() && !name.is_empty(), "invalid tool call");
            calls.push(ToolCall {
                id,
                name,
                args: if raw.is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&raw)?
                },
            });
        }
        ensure!(
            !calls.is_empty() || !self.text.trim().is_empty(),
            "empty stream"
        );
        Ok(Reply {
            text: self.text,
            calls,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_calls_are_never_executed() -> Result<()> {
        let mut s = StreamState::default();
        s.line(r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"x","function":{"name":"read_file","arguments":"{"}}]}}]}"#,&|_|{})?;
        assert!(s.complete().is_err());
        Ok(())
    }
    #[test]
    fn groups_parallel_anthropic_results() {
        let msgs = ["a", "b"].map(|id| Message::Tool {
            id: id.into(),
            text: "ok".into(),
        });
        let req = request("m", "", &msgs, &[], true);
        assert_eq!(req["messages"][0]["content"][1]["tool_use_id"], "b");
    }
    #[test]
    fn catalog_has_every_builtin() {
        assert_eq!(REGISTRY.len(), 14);
    }
}
