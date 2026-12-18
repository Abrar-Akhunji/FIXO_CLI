//! MCP uses newline-delimited JSON. LSP uses byte-counted frames. Limit
//! headers, bodies, outstanding work and unsolicited server messages.
use anyhow::{Context, Result, bail, ensure};
use fixo_sandbox::Server;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
};
const LIMIT: usize = 4 * 1024 * 1024;
pub(super) struct Rpc {
    server: Server,
    writer: ChildStdin,
    reader: BufReader<ChildStdout>,
    lsp: bool,
    id: u64,
}
impl Rpc {
    pub fn new(mut server: Server, lsp: bool) -> Result<Self> {
        let (writer, reader) = server.take_io()?;
        Ok(Self {
            server,
            writer,
            reader: BufReader::new(reader),
            lsp,
            id: 0,
        })
    }
    async fn send(&mut self, message: Value) -> Result<()> {
        let bytes = serde_json::to_vec(&message)?;
        ensure!(bytes.len() <= LIMIT, "request too large");
        if self.lsp {
            self.writer
                .write_all(format!("Content-Length: {}\r\n\r\n", bytes.len()).as_bytes())
                .await?;
        }
        self.writer.write_all(&bytes).await?;
        if !self.lsp {
            self.writer.write_all(b"\n").await?;
        }
        self.writer.flush().await?;
        Ok(())
    }
    pub async fn wait(&mut self) -> Result<()> {
        self.server.wait().await
    }
    pub async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params}))
            .await
    }
    async fn unsolicited(&mut self, value: &Value) -> Result<()> {
        if let Some(id) = value.get("id") {
            if value["method"] == "workspace/configuration" {
                let n = value["params"]["items"]
                    .as_array()
                    .map_or(0, Vec::len)
                    .min(128);
                self.send(json!({"jsonrpc":"2.0","id":id,"result":vec![Value::Null;n]}))
                    .await?;
            } else if matches!(
                value["method"].as_str(),
                Some("ping" | "client/registerCapability" | "window/workDoneProgress/create")
            ) {
                self.send(json!({"jsonrpc":"2.0","id":id,"result":{}}))
                    .await?;
            } else {
                self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method unavailable"}})).await?;
            }
        }

        Ok(())
    }
    pub async fn diagnostics(&mut self, uri: &str) -> Result<Value> {
        for _ in 0..256 {
            let value = frame(&mut self.reader, true).await?;
            ensure!(value["jsonrpc"] == "2.0", "invalid JSON-RPC version");
            let params = &value["params"];
            if value["method"] == "textDocument/publishDiagnostics"
                && params["uri"] == uri
                && params.get("version").is_none_or(|n| n.is_null() || n == 1)
            {
                ensure!(params["diagnostics"].is_array(), "invalid diagnostics");
                return Ok(params["diagnostics"].clone());
            }
            self.unsolicited(&value).await?;
        }
        bail!("too many notifications during preflight")
    }
    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))
            .await?;
        for _ in 0..256 {
            let value = frame(&mut self.reader, self.lsp).await?;
            ensure!(value["jsonrpc"] == "2.0", "invalid JSON-RPC version");
            if value.get("method").is_some() {
                self.unsolicited(&value).await?;
                continue;
            }
            ensure!(value["id"] == self.id, "mismatched response id");
            ensure!(
                value.get("error").is_none(),
                "RPC {method} failed: {}",
                value["error"]["message"]
            );
            return value.get("result").cloned().context("missing result");
        }
        bail!("too many server notifications")
    }
}
async fn frame<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R, lsp: bool) -> Result<Value> {
    let mut bytes = Vec::new();
    if lsp {
        let mut size = None;
        let mut header = 0;
        loop {
            let mut line = String::new();
            let n = (&mut *r).take(8193).read_line(&mut line).await?;
            header += n;
            ensure!(
                n > 0 && header <= 8192 && line.ends_with('\n'),
                "invalid header"
            );
            if line.trim().is_empty() {
                break;
            }
            let (k, v) = line.split_once(':').context("malformed header")?;
            if k.eq_ignore_ascii_case("Content-Length") {
                ensure!(size.is_none(), "duplicate frame length");
                size = Some(v.trim().parse::<usize>()?);
            }
        }
        let n = size.context("missing frame length")?;
        ensure!(n <= LIMIT, "frame too large");
        bytes.resize(n, 0);
        r.read_exact(&mut bytes).await?;
    } else {
        let n = r
            .take((LIMIT + 1) as u64)
            .read_until(b'\n', &mut bytes)
            .await?;
        ensure!(
            n > 0 && n <= LIMIT && bytes.ends_with(b"\n"),
            "invalid MCP frame"
        );
    }
    Ok(serde_json::from_slice(&bytes)?)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn framing_is_bounded_and_utf8_safe() -> Result<()> {
        let data = json!({"x":"中"}).to_string();
        let text = format!("Content-Length: {}\r\n\r\n{data}{data}\n", data.len());
        let mut input = text.as_bytes();
        assert_eq!(frame(&mut input, true).await?["x"], "中");
        assert_eq!(frame(&mut input, false).await?["x"], "中");
        for s in [
            "Content-Length: 4194305\r\n\r\n",
            "Content-Length: 2\r\nContent-Length: 1\r\n\r\n{}",
            "Content-Length: 10\r\n\r\n{}",
        ] {
            assert!(frame(&mut s.as_bytes(), true).await.is_err());
        }
        Ok(())
    }
}
