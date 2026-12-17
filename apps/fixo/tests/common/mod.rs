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
        for response in responses {
            let deadline = Instant::now() + Duration::from_secs(8);
            let (mut client, _) = loop {
                match server.accept() {
                    Ok(pair) => break pair,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5))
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
            } else {
                ensure!(
                    line.starts_with("POST /v1/chat/completions "),
                    "unexpected request"
                );
            }
            loop {
                line.clear();
                ensure!(reader.read_line(&mut line)? > 0, "unexpected eof");
                if line.trim().is_empty() {
                    break;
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
            let data = response.to_string();
            write!(
                client,
                "HTTP/1.1 {status} Test\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                data.len(),
                data
            )?;
        }
        Ok(())
    });
    Ok((format!("http://{addr}/v1"), worker))
}
