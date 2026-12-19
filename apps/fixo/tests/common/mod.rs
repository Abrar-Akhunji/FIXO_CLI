use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
pub fn reply(name: &str, args: Value) -> Value {
    json!({"choices":[{"message":{"content":"","tool_calls":[{"id":"call1","type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]})
}
pub fn message(text: &str) -> Value {
    json!({"choices":[{"message":{"content":text}}]})
}
pub fn serve(responses: Vec<Value>) -> Result<(String, thread::JoinHandle<Result<()>>)> {
    let server = TcpListener::bind("127.0.0.1:0")?;
    server.set_nonblocking(true)?;
    let addr = server.local_addr()?;
    let worker = thread::spawn(move || {
        let mut queued = responses;
        while !queued.is_empty() {
            let response = &queued[0];
            // Encrypted connector tests derive keys between requests on slower CI hosts.
            let wait_secs = if response["_slow_unlock"] == true {
                35
            } else {
                // Scheduled tasks wait for their first interval after process startup.
                8 + response["_schedule_secs"].as_u64().unwrap_or_default()
            };
            let deadline = Instant::now() + Duration::from_secs(wait_secs);
            let (mut client, _) = loop {
                match server.accept() {
                    Ok(pair) => break pair,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        anyhow::bail!("no fixture request arrived within {wait_secs}s")
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            client.set_nonblocking(false)?;
            client.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = BufReader::new(&client);
            let mut line = String::new();
            let mut len = 0;
            reader.read_line(&mut line)?;
            if response["_models"] == true {
                ensure!(
                    line.starts_with("GET /v1/models "),
                    "expected models request"
                );
            } else if response["_anthropic"] == true {
                ensure!(
                    line.starts_with("POST /v1/messages "),
                    "expected Anthropic request"
                );
            } else {
                ensure!(
                    line.starts_with("POST /v1/chat/completions "),
                    "unexpected request"
                );
            }
            let mut auth = vec![];
            let mut headers = vec![];
            loop {
                line.clear();
                ensure!(reader.read_line(&mut line)? > 0, "unexpected eof");
                if line.trim().is_empty() {
                    break;
                }
                headers.push(line.trim().to_ascii_lowercase());
                if line.to_ascii_lowercase().starts_with("authorization:")
                    || line.to_ascii_lowercase().starts_with("x-api-key:")
                {
                    auth.push(line.trim().to_ascii_lowercase());
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse::<usize>()?
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body)?;
            let req: Value = if response["_models"] == true {
                Value::Null
            } else {
                let req: Value = serde_json::from_slice(&body)?;
                ensure!(req["model"] == "test", "wrong model");
                req
            };
            // A delegated task and the parent may call the same local server
            // concurrently. Match the next response for that conversation.
            let index = if queued.iter().any(|v| v["_child_title"].is_string())
                && req["messages"][0]["content"]
                    .as_str()
                    .is_some_and(|s| s.contains("You are a worker."))
            {
                let task = req["messages"][1]["content"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing worker prompt"))?;
                queued
                    .iter()
                    .position(|v| {
                        v["_child_title"]
                            .as_str()
                            .is_some_and(|title| task.contains(&format!("Your subtask: {title}\n")))
                    })
                    .ok_or_else(|| anyhow::anyhow!("wrong child request"))?
            } else if queued.iter().any(|v| v["_background"].is_boolean()) {
                let child = req["messages"][0]["content"]
                    .as_str()
                    .is_some_and(|s| s.contains("You are a worker."));
                queued
                    .iter()
                    .position(|v| v["_background"].as_bool() == Some(child))
                    .ok_or_else(|| anyhow::anyhow!("unexpected worker or parent request"))?
            } else {
                0
            };
            let response = queued.remove(index);
            if let Some(stream) = response["_expect_stream"].as_bool() {
                ensure!(req["stream"] == stream, "wrong response delivery mode");
            }
            if let Some(fixture) = response["_guidance"].as_object() {
                let system = req["messages"][0]["content"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("system"))?;
                for (name, value) in fixture {
                    match name.as_str() {
                        "include" | "exclude" => {
                            for word in value
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                            {
                                ensure!(
                                    system.contains(word) == (name == "include"),
                                    "instruction mismatch {name} {word}"
                                );
                            }
                        }
                        "next" => {
                            let dir = value["root"]
                                .as_str()
                                .ok_or_else(|| anyhow::anyhow!("missing workspace"))?;
                            let file = std::path::Path::new(dir).join("FIXO.md");
                            if let Some(body) = value["body"].as_str() {
                                std::fs::write(file, body)?;
                            } else {
                                std::fs::rename(
                                    file,
                                    std::path::Path::new(dir).join("retired-guidance.txt"),
                                )?;
                            }
                        }
                        _ => anyhow::bail!("invalid guidance fixture"),
                    }
                }
            }
            if let Some(path) = response["_unchanged"].as_str() {
                ensure!(
                    std::fs::read_to_string(path)? == "original",
                    "worker wrote to live checkout before collection"
                );
                if response["_conflict"] == true {
                    std::fs::write(path, "user changed")?;
                }
            }
            if let Some(expected) = response["_auth"].as_str() {
                ensure!(auth == [expected], "unexpected credential");
            }
            if let Some(name) = response["_provider"].as_str() {
                let has = |s: &str| headers.iter().any(|item| item == s);
                ensure!(
                    has("anthropic-version: 2023-06-01") == (name == "anthropic"),
                    "wrong protocol version for {name}"
                );
                let branded = matches!(name, "zen" | "openrouter" | "nvidia");
                ensure!(
                    has("x-title: fixo cli") == branded
                        && has("http-referer: https://github.com/abrar-akhunji/fixo_cli")
                            == branded,
                    "incorrect client identity"
                );
                ensure!(
                    has("x-billing-invoke-origin: fixo cli") == (name == "nvidia"),
                    "incorrect provider origin"
                );
                ensure!(
                    has("x-cerebras-3rd-party-integration: fixo-cli") == (name == "cerebras"),
                    "incorrect integration header"
                );
            }
            if let Some(id) = response["_result_id"].as_str() {
                let last = req["messages"]
                    .as_array()
                    .and_then(|rows| rows.last())
                    .ok_or_else(|| anyhow::anyhow!("no tool results"))?;
                let text = if response["_anthropic"] == true {
                    let block = &last["content"][0];
                    ensure!(
                        last["role"] == "user"
                            && block["type"] == "tool_result"
                            && block["tool_use_id"] == id,
                        "invalid messages tool result"
                    );
                    &block["content"]
                } else {
                    ensure!(
                        last["role"] == "tool" && last["tool_call_id"] == id,
                        "invalid chat tool result"
                    );
                    &last["content"]
                };
                ensure!(
                    text.as_str()
                        .is_some_and(|s| s.contains("from-native-file")),
                    "tool did not return file content"
                );
            }
            if let Some(expected) = response["_tool"].as_str() {
                if response["_anthropic"] == true {
                    ensure!(
                        req["system"].is_string()
                            && req["tools"].as_array().is_some_and(|ts| ts
                                .iter()
                                .any(|x| x["name"] == expected && x.get("input_schema").is_some())),
                        "invalid anthropic tool request"
                    );
                } else {
                    ensure!(
                        req["messages"][0]["role"] == "system"
                            && req["tools"].as_array().is_some_and(|ts| ts
                                .iter()
                                .any(|x| x["function"]["name"] == expected)),
                        "invalid chat request"
                    );
                }
            }
            if let Some(prefix) = response["_resume"].as_str() {
                let rows = req["messages"]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("no messages"))?;
                ensure!(
                    rows.len() >= 3
                        && rows[rows.len() - 2]["role"] == "assistant"
                        && rows[rows.len() - 2]["content"]
                            == if response["_anthropic"] == true {
                                json!([{"type":"text","text":prefix}])
                            } else {
                                json!(prefix)
                            }
                        && req.get("tools").is_none(),
                    "invalid continuation request"
                );
            }
            if response["_context"] == true {
                let sys = req["messages"][0]["content"].as_str().unwrap_or_default();
                ensure!(
                    sys.contains("use a fixture")
                        && sys.contains("visible_symbol")
                        && !sys.contains("disallowed_symbol")
                        && !sys.contains("untrusted-instruction"),
                    "incorrect context"
                );
            }
            let status = response["_http"].as_u64().unwrap_or(200);
            if response["_image"] == true {
                let input = &req["messages"][1]["content"];
                ensure!(
                    input[1]["image_url"]["url"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("data:image/png;base64,")),
                    "missing image"
                );
            }
            if let Some(s) = response["_stream"].as_str() {
                write!(
                    client,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    s.len()
                )?;
                for part in s.as_bytes().chunks(7) {
                    client.write_all(part)?;
                }
                continue;
            }
            if let Some(names) = response["_tools"].as_array() {
                let mut got = req["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|tool| tool["function"]["name"].as_str())
                    .collect::<Vec<_>>();
                let mut expected = names.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                got.sort_unstable();
                expected.sort_unstable();
                ensure!(
                    got == expected,
                    "incorrect tool list: {got:?} vs {expected:?}"
                );
            }
            if let Some(unwanted) = response["_exclude_text"].as_str() {
                ensure!(
                    !req["messages"].to_string().contains(unwanted),
                    "context leaked across provider switch"
                );
            }
            if let Some(expected) = response["_required_text"].as_str() {
                ensure!(
                    req["messages"].to_string().contains(expected),
                    "missing prerequisite output"
                );
            }
            let mut data = response.to_string();
            if data.contains("$PREVIOUS_JOB") {
                let last = req["messages"]
                    .as_array()
                    .and_then(|rows| rows.last())
                    .and_then(|row| row["content"].as_str())
                    .unwrap_or_default();
                let job: Value = serde_json::from_str(last)?;
                let id = job["jobId"]
                    .as_str()
                    .or_else(|| job.get(0)?.get("jobId")?.as_str())
                    .unwrap_or_default();
                ensure!(!id.is_empty(), "missing job ID");
                data = data.replace("$PREVIOUS_JOB", id);
            }
            let retry = response["_retry_after"].as_str().unwrap_or("0");
            ensure!(!retry.contains(['\r', '\n']), "unexpected header");
            write!(
                client,
                "HTTP/1.1 {status} Test\r\nRetry-After: {retry}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                data.len(),
                data
            )?;
        }
        Ok(())
    });
    Ok((format!("http://{addr}/v1"), worker))
}
