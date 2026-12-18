//! Explicit user grants control startup and tool discovery. Untrusted project
//! configuration may neither override a global executable nor enable a tool.
use super::rpc::Rpc;
use anyhow::{Context, Result, bail, ensure};
use fixo_core::ToolCall;
use fixo_sandbox::Policy;
use fixo_workspace::Workspace;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Default, Clone)]
pub struct Grants {
    pub home: PathBuf,
    pub trusted: bool,
    pub mcp: Vec<String>,
    pub workspace_servers: BTreeMap<String, Value>,
    pub hooks: Vec<String>,
    pub lsp: bool,
    pub urls: Vec<String>,
    pub searches: Vec<String>,
    pub search_plan: super::SearchPlan,
}
impl Grants {
    pub fn launches_process(&self) -> bool {
        self.lsp || !self.mcp.is_empty() || !self.hooks.is_empty()
    }
    pub fn servers(&self, root: &Path) -> Result<BTreeMap<String, Value>> {
        Ok(self
            .server_sources(root)?
            .into_iter()
            .map(|(key, (_, value))| (key, value))
            .collect())
    }
    pub fn server_sources(&self, root: &Path) -> Result<BTreeMap<String, (&'static str, Value)>> {
        fn load(path: &Path) -> Result<Value> {
            if !path.try_exists()? {
                return Ok(Value::Null);
            }
            ensure!(
                !path.parent().is_some_and(Path::is_symlink)
                    && path.symlink_metadata()?.is_file()
                    && path.metadata()?.len() <= 1024 * 1024,
                "invalid server config"
            );
            let bytes = fs::read(path)?;
            if path.extension().is_some_and(|s| s == "json") {
                Ok(serde_json::from_slice(&bytes)?)
            } else {
                Ok(serde_yaml_ng::from_slice(&bytes)?)
            }
        }
        let global = if std::env::var_os("FIXO_HOME").is_none()
            && let Some(dir) = dirs::home_dir()
        {
            load(&dir.join(".freellmapi/mcp.json"))?
        } else {
            Value::Null
        };
        let mut project = Value::Null;
        if self.trusted {
            for name in [".fixo.yml", ".fixo.yaml"] {
                if root.join(name).exists() {
                    project = load(&root.join(name))?;
                    break;
                }
            }
        }
        let profile = load(&self.home.join("v2/mcp.json"))?;
        let mut sources = BTreeMap::new();
        for (label, data) in [
            ("global", &global),
            ("project", &project),
            ("profile", &profile),
        ] {
            for (name, entry) in super::merge_servers(data, &Value::Null, &Value::Null, false)? {
                ensure!(name_ok(&name), "invalid MCP server name");
                sources.insert(name, (label, entry));
            }
        }
        for (name, entry) in &self.workspace_servers {
            ensure!(name_ok(name), "invalid MCP server name");
            sources.insert(name.clone(), ("workspace", entry.clone()));
        }
        Ok(sources)
    }
}

/// Validation is shared by /mcp test and actual dispatch. No process is
/// started until the caller explicitly grants a server tool.
pub fn stdio_config(name: &str, config: &Value) -> Result<(String, Vec<String>)> {
    ensure!(name_ok(name) && name.len() <= 64, "invalid MCP server name");
    ensure!(
        config.get("type").is_none_or(|t| t == "stdio") && config.get("url").is_none(),
        "only stdio MCP servers supported"
    );
    ensure!(
        config
            .get("env")
            .is_none_or(|env| env.as_object().is_some_and(|m| m.is_empty())),
        "server environment overrides are disabled"
    );
    let command = config["command"].as_str().context("missing MCP command")?;
    let args: Vec<String> = config
        .get("args")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()?
        .unwrap_or_default();
    ensure!(
        !command.trim().is_empty()
            && !command.chars().any(char::is_control)
            && args.len() <= 256
            && args.iter().all(|s| !s.contains('\0'))
            && config.to_string().len() <= 64 * 1024,
        "invalid MCP command or arguments"
    );
    Ok((command.to_owned(), args))
}

#[derive(Default)]
pub struct Extensions {
    servers: BTreeMap<String, Rpc>,
    document: Option<Document>,
    tools: BTreeMap<String, (String, String, Value)>,
    grants: Grants,
}
fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn definition(name: &str, description: &str, params: Value) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,"parameters":params}})
}
async fn bounded<T>(cancel: &CancellationToken, f: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),r=tokio::time::timeout(Duration::from_secs(30),f)=>r.context("extension timed out")?}
}
impl Extensions {
    pub async fn open(
        root: &Path,
        policy: Policy,
        grants: &Grants,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        if policy.isolate {
            ensure!(
                !grants.launches_process() && grants.urls.is_empty() && grants.searches.is_empty(),
                "external integrations unavailable in isolation"
            )
        }
        let mut host = Self {
            grants: grants.clone(),
            ..Default::default()
        };
        if !grants.mcp.is_empty() {
            bounded(cancel, host.connect(root, policy)).await?;
        }
        Ok(host)
    }
    async fn connect(&mut self, root: &Path, policy: Policy) -> Result<()> {
        let configs = self.grants.servers(root)?;
        ensure!(self.grants.mcp.len() <= 32, "too many MCP grants");
        let mut wanted = BTreeMap::<&str, Vec<&str>>::new();
        for grant in &self.grants.mcp {
            let (server, tool) = grant
                .split_once(':')
                .context("use --allow-mcp SERVER:TOOL")?;
            ensure!(
                name_ok(server) && name_ok(tool),
                "invalid server or tool name"
            );
            wanted.entry(server).or_default().push(tool);
        }
        for (server, names) in wanted {
            let config = configs.get(server).context("unknown MCP server")?;
            let (command, args) = stdio_config(server, config)?;
            let mut client = Rpc::new(policy.server(root, &command, &args)?, false)?;
            let init=client.request("initialize",json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"fixo","version":env!("CARGO_PKG_VERSION")}})).await?;
            ensure!(
                init["capabilities"]["tools"].is_object(),
                "MCP server has no tools"
            );
            client
                .notify("notifications/initialized", json!({}))
                .await?;
            let mut cursor = json!({});
            let mut found = vec![];
            for _ in 0..16 {
                let result = client.request("tools/list", cursor).await?;
                for tool in result["tools"].as_array().context("invalid tool list")? {
                    let name = tool["name"].as_str().context("missing tool name")?;
                    if !names.contains(&name) {
                        continue;
                    }
                    let alias = format!("mcp_local_{server}_{name}");
                    ensure!(
                        alias.len() <= 64 && !self.tools.contains_key(&alias),
                        "invalid or duplicate MCP alias"
                    );
                    let schema = tool["inputSchema"].clone();
                    ensure!(
                        schema["type"] == "object" && schema.to_string().len() <= 16_384,
                        "unsupported MCP schema"
                    );
                    let desc = tool["description"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(1000)
                        .collect::<String>();
                    self.tools.insert(
                        alias.clone(),
                        (
                            server.into(),
                            name.into(),
                            definition(&alias, &desc, schema),
                        ),
                    );
                    found.push(name.to_owned());
                }
                if let Some(next) = result["nextCursor"].as_str() {
                    cursor = json!({"cursor":next});
                } else {
                    break;
                }
            }
            ensure!(
                names.iter().all(|s| found.iter().any(|v| v == s)),
                "MCP grant refers to an unavailable tool"
            );
            self.servers.insert(server.into(), client);
        }
        Ok(())
    }
    pub fn extend(&self, defs: &mut Vec<Value>) {
        defs.extend(self.tools.values().map(|(_, _, d)| d.clone()));
        if self.grants.lsp {
            for name in ["lsp_goto_definition", "lsp_find_references", "lsp_hover"] {
                defs.push(definition(name,"Query the project's language server with zero-based line and UTF-16 character.",json!({"type":"object","properties":{"path":{"type":"string"},"line":{"type":"integer"},"character":{"type":"integer"}},"required":["path","line","character"],"additionalProperties":false})));
            }
        }
        for (name, key, allowed, desc) in [
            (
                "web_fetch",
                "url",
                &self.grants.urls,
                "Fetch an approved HTTPS URL.",
            ),
            (
                "web_search",
                "query",
                &self.grants.searches,
                "Search for an approved query.",
            ),
        ] {
            if !allowed.is_empty() {
                defs.push(definition(name,desc,json!({"type":"object","properties":{(key):{"type":"string","enum":allowed}},"required":[key],"additionalProperties":false})))
            }
        }
    }
    pub async fn query_language(
        &mut self,
        root: &Path,
        policy: Policy,
        call: &ToolCall,
        cancel: &CancellationToken,
        allowed: impl Fn(&Path) -> bool,
    ) -> Result<String> {
        ensure!(
            self.grants.lsp && !policy.isolate,
            "language server unavailable"
        );
        bounded(cancel, lsp(&mut self.document, root, policy, call, allowed)).await
    }
    pub async fn close_language(&mut self) {
        if let Some(doc) = self.document.take() {
            doc.close().await;
        }
    }

    pub async fn execute(
        &mut self,
        policy: Policy,
        call: &ToolCall,
        cancel: &CancellationToken,
    ) -> Result<String> {
        bounded(cancel, async {
            ensure!(
                !policy.isolate,
                "external integration unavailable under isolation"
            );
            ensure!(call.args.is_object(), "expected tool arguments");
            if let Some((server, original, _)) = self.tools.get(&call.name) {
                let client = self
                    .servers
                    .get_mut(server)
                    .context("MCP server unavailable")?;
                let result = client
                    .request("tools/call", json!({"name":original,"arguments":call.args}))
                    .await?;
                ensure!(result["isError"] != true, "MCP tool returned an error");
                return Ok(result.to_string());
            }
            match call.name.as_str() {
                "web_fetch" | "web_search" => super::net::execute(&self.grants, call).await,
                _ => bail!("extension not granted"),
            }
        })
        .await
    }
}
// Keep only the currently queried document for the duration of a task.
// Candidate preflight and optional read enrichment use separate processes.
struct Document {
    rpc: Rpc,
    uri: reqwest::Url,
    version: u32,
    hash: String,
    end: Value,
    sync: u64,
    root: PathBuf,
}
fn end_position(text: &str) -> Value {
    let line = text.bytes().filter(|&b| b == b'\n').count();
    let tail = text.rsplit('\n').next().unwrap_or_default();
    json!({"line":line,"character":tail.encode_utf16().count()})
}
impl Document {
    async fn sync(&mut self, text: &str) -> Result<()> {
        let hash = fixo_workspace::digest(text.as_bytes());
        if self.hash == hash {
            return Ok(());
        }
        self.version = self
            .version
            .checked_add(1)
            .context("document version exceeded")?;
        let mut change = json!({"text":text});
        if self.sync == 2 {
            change["range"] = json!({"start":{"line":0,"character":0},"end":self.end});
        }
        self.rpc
            .notify(
                "textDocument/didChange",
                json!({
                    "textDocument":{"uri":self.uri.as_str(),"version":self.version},
                    "contentChanges":[change]
                }),
            )
            .await?;
        self.hash = hash;
        self.end = end_position(text);
        Ok(())
    }
    async fn close(mut self) {
        let _ = tokio::time::timeout(Duration::from_millis(300), async {
            self.rpc
                .notify(
                    "textDocument/didClose",
                    json!({"textDocument":{"uri":self.uri.as_str()}}),
                )
                .await?;
            self.rpc.request("shutdown", Value::Null).await?;
            self.rpc.notify("exit", Value::Null).await?;
            self.rpc.wait().await
        })
        .await;
    }
}
async fn lsp(
    document: &mut Option<Document>,
    root: &Path,
    policy: Policy,
    call: &ToolCall,
    allowed: impl Fn(&Path) -> bool,
) -> Result<String> {
    let args = &call.args;
    let ws = Workspace::new(root)?;
    let path = Path::new(args["path"].as_str().context("missing path")?);
    ensure!(allowed(path), "language server path denied");
    let content = ws.inspect(path)?;
    let line = args["line"].as_u64().context("missing line")?;
    let character = args["character"].as_u64().context("missing character")?;
    ensure!(
        super::locations::valid_position(&content, line, character),
        "position outside file or invalid UTF-16 boundary"
    );
    let uri = reqwest::Url::from_file_path(ws.resolve(path)?)
        .map_err(|_| anyhow::anyhow!("invalid file URI"))?;
    // Remove the client before awaiting I/O. A timed-out or malformed response
    // must not be consumed as the reply to the next query.
    let mut current = document.take();
    if current.as_ref().is_some_and(|d| {
        d.uri != uri
            || d.root != ws.root()
            || !matches!(d.sync, 1 | 2) && d.hash != fixo_workspace::digest(content.as_bytes())
    }) && let Some(old) = current.take()
    {
        old.close().await;
    }
    let mut active = if let Some(mut active) = current {
        active.sync(&content).await?;
        active
    } else {
        let (rpc, uri, _, sync) = open_document(&ws, policy, path, &content).await?;
        Document {
            rpc,
            uri,
            version: 1,
            hash: fixo_workspace::digest(content.as_bytes()),
            end: end_position(&content),
            sync,
            root: ws.root().to_owned(),
        }
    };
    let mut params =
        json!({"textDocument":{"uri":uri.as_str()},"position":{"line":line,"character":character}});
    let method = match call.name.as_str() {
        "lsp_goto_definition" => "textDocument/definition",
        "lsp_find_references" => {
            params["context"] = json!({"includeDeclaration":true});
            "textDocument/references"
        }
        "lsp_hover" => "textDocument/hover",
        _ => bail!("unsupported language query"),
    };
    let result = active.rpc.request(method, params).await?;
    *document = Some(active);
    super::locations::present(&ws, method, &result, allowed)
}
async fn open_document(
    ws: &Workspace,
    policy: Policy,
    path: &Path,
    content: &str,
) -> Result<(Rpc, reqwest::Url, bool, u64)> {
    let root = ws.root();
    let (lang, cmd, stdio) = match path.extension().and_then(|e| e.to_str()) {
        Some("tsx") => ("typescriptreact", "typescript-language-server", true),
        Some("ts" | "mts" | "cts") => ("typescript", "typescript-language-server", true),
        Some("jsx") => ("javascriptreact", "typescript-language-server", true),
        Some("js" | "mjs" | "cjs") => ("javascript", "typescript-language-server", true),
        Some("py") => ("python", "pyright-langserver", true),
        Some("go") => ("go", "gopls", false),
        Some("rs") => ("rust", "rust-analyzer", false),
        _ => bail!("unsupported language"),
    };
    let root_uri = reqwest::Url::from_directory_path(ws.root())
        .map_err(|_| anyhow::anyhow!("invalid root URI"))?;
    let uri = reqwest::Url::from_file_path(ws.resolve(path)?)
        .map_err(|_| anyhow::anyhow!("invalid file URI"))?;
    let argv = if stdio {
        vec!["--stdio".to_string()]
    } else {
        vec![]
    };
    let mut client = Rpc::new(policy.server(root, cmd, &argv)?, true)?;
    let init=client.request("initialize",json!({"processId":std::process::id(),"rootUri":root_uri.as_str(),"capabilities":{"textDocument":{"diagnostic":{},"publishDiagnostics":{"versionSupport":true}}},"workspaceFolders":[{"uri":root_uri.as_str(),"name":"workspace"}]})).await?;
    ensure!(
        init["capabilities"]
            .get("positionEncoding")
            .is_none_or(|p| p == "utf-16"),
        "language server requires unsupported position encoding"
    );
    let sync = &init["capabilities"]["textDocumentSync"];
    let sync = sync
        .as_u64()
        .or_else(|| sync["change"].as_u64())
        .unwrap_or(0);
    client.notify("initialized", json!({})).await?;
    client.notify("textDocument/didOpen",json!({"textDocument":{"uri":uri.as_str(),"languageId":lang,"version":1,"text":content}})).await?;

    Ok((
        client,
        uri,
        init["capabilities"]["diagnosticProvider"].is_object(),
        sync,
    ))
}

#[derive(Debug, Default)]
pub struct Diagnostics {
    pub malformed: bool,
    pub errors: usize,
    pub summaries: Vec<String>,
}
fn normalize(diagnostics: &Value) -> Result<Diagnostics> {
    let items = diagnostics
        .as_array()
        .context("invalid diagnostic response")?;
    let mut report = Diagnostics::default();
    for item in items {
        let Some(message) = item["message"].as_str().filter(|m| !m.is_empty()) else {
            report.malformed = true;
            continue;
        };
        let code = item["severity"].as_u64().unwrap_or(1);
        let label = match code {
            1 => "error",
            2 => "warning",
            3 => "information",
            4 => "hint",
            _ => {
                report.malformed = true;
                continue;
            }
        };
        report.errors += usize::from(code == 1);
        if report.summaries.len() < 12 {
            let line = item["range"]["start"]["line"]
                .as_u64()
                .unwrap_or_default()
                .saturating_add(1);
            let source = item["source"].as_str().unwrap_or("LSP");
            report.summaries.push(format!(
                "{} line {line} {label} {} {}",
                source.chars().take(64).collect::<String>(),
                item.get("code")
                    .map(|v| v.to_string().chars().take(64).collect::<String>())
                    .unwrap_or_default(),
                message.chars().take(300).collect::<String>()
            ));
        }
    }
    Ok(report)
}
/// Send the in-memory candidate only, never a temporary project file.
pub async fn pre_save(
    root: &Path,
    policy: Policy,
    path: &Path,
    text: &str,
    cancel: &CancellationToken,
) -> Result<Diagnostics> {
    let work = async {
        let ws = Workspace::new(root)?;
        let (mut rpc, uri, pull, _) = open_document(&ws, policy, path, text).await?;
        let data = if pull {
            let report = rpc
                .request(
                    "textDocument/diagnostic",
                    json!({"textDocument":{"uri":uri.as_str()}}),
                )
                .await?;
            report["items"].clone()
        } else {
            rpc.diagnostics(uri.as_str()).await?
        };
        normalize(&data)
    };
    tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),r=tokio::time::timeout(Duration::from_secs(2),work)=>r.context("diagnostics timed out")?}
}
fn locations(ws: &Workspace, path: &Path, result: &Value) -> Vec<(PathBuf, u32)> {
    let Some(rows) = result.as_array() else {
        return vec![];
    };
    let Ok(origin) = ws.resolve(path) else {
        return vec![];
    };
    rows.iter()
        .take(128)
        .filter_map(|loc| {
            let relative = super::locations::relative(ws, &loc["uri"])?;
            if ws.resolve(&relative).ok()? == origin {
                return None;
            }
            let line = u32::try_from(loc["range"]["start"]["line"].as_u64()?)
                .ok()?
                .checked_add(1)?;
            Some((relative, line))
        })
        .take(12)
        .collect()
}
impl Extensions {
    /// Optional context has a separate total deadline. Missing servers, cold
    /// starts and unsupported languages must never break a successful file read.
    pub async fn references(
        &self,
        root: &Path,
        policy: Policy,
        path: &Path,
        targets: &[(String, u32, u32)],
        cancel: &CancellationToken,
    ) -> Vec<(String, PathBuf, u32)> {
        if !self.grants.lsp || targets.is_empty() || policy.isolate || cancel.is_cancelled() {
            return vec![];
        }
        let mut rows = std::collections::BTreeSet::new();
        let work = async {
            let ws = Workspace::new(root)?;
            let content = ws.inspect(path)?;
            let (mut client, uri, _, _) = open_document(&ws, policy, path, &content).await?;
            for (symbol, line, character) in targets.iter().take(4) {
                let params = json!({"textDocument":{"uri":uri.as_str()},"position":{"line":line,"character":character},"context":{"includeDeclaration":false}});
                let result = client.request("textDocument/references", params).await?;
                for (p, n) in locations(&ws, path, &result) {
                    rows.insert((symbol.clone(), p, n));
                }
            }
            let _ = client.request("shutdown", Value::Null).await;
            let _ = client.notify("exit", Value::Null).await;
            Ok::<(), anyhow::Error>(())
        };
        tokio::select! {biased;_=cancel.cancelled()=>return vec![],_=tokio::time::timeout(Duration::from_millis(1500),work)=>{}}
        rows.into_iter().take(12).collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[tokio::test]
    async fn full_and_incremental_servers_receive_exactly_one_update_per_new_snapshot() -> Result<()>
    {
        for sync in [1, 2] {
            let temp = tempfile::tempdir()?;
            let root = temp.path();
            let path = root.join("file.rs");
            let uri = reqwest::Url::from_file_path(&path)
                .map_err(|_| anyhow::anyhow!("invalid fixture URI"))?;
            let script = r#"set -eu
IFS= read -r header
size=$(printf '%s' "$header" | tr -cd '0-9')
IFS= read -r blank
dd bs=1 count="$size" 2>/dev/null > event.json
"#;
            let server =
                Policy::default().server(root, "/bin/sh", &["-c".to_owned(), script.to_owned()])?;
            let original = "fn x() {}\n// 😀";
            let mut doc = Document {
                rpc: Rpc::new(server, true)?,
                uri,
                version: 1,
                hash: fixo_workspace::digest(original.as_bytes()),
                end: end_position(original),
                sync,
                root: root.to_owned(),
            };
            doc.sync(original).await?;
            let changed = "fn updated() {}\n";
            doc.sync(changed).await?;
            doc.sync(changed).await?;
            tokio::time::timeout(Duration::from_secs(3), doc.rpc.wait()).await??;
            let data: Value = serde_json::from_slice(&fs::read(root.join("event.json"))?)?;
            assert_eq!(data["method"], "textDocument/didChange");
            assert_eq!(data["params"]["textDocument"]["version"], 2);
            assert_eq!(doc.version, 2);
            let change = &data["params"]["contentChanges"][0];
            assert_eq!(change["text"], changed);
            if sync == 2 {
                assert_eq!(
                    change["range"],
                    json!({"start":{"line":0,"character":0},"end":{"line":1,"character":5}})
                );
            } else {
                assert!(change.get("range").is_none());
            }
        }
        Ok(())
    }
    #[test]
    fn language_edits_use_utf16_end_positions() {
        assert_eq!(
            end_position("first\r\n😀字"),
            json!({"line":1,"character":3})
        );
        assert_eq!(end_position("a\n"), json!({"line":1,"character":0}));
    }
    #[test]
    fn preflight_severity_and_location_are_normalized() -> Result<()> {
        let r = normalize(
            &json!([null,{},{"severity":1,"message":"wrong type","source":"rustc","code":"E001","range":{"start":{"line":2}}},{"severity":2,"message":"unused"},{"severity":4,"message":"hint"}]),
        )?;
        assert!(r.malformed);
        assert_eq!(r.errors, 1);
        assert_eq!(r.summaries.len(), 3);
        assert!(r.summaries[0].contains("rustc line 3 error"));
        assert!(r.summaries[0].contains("E001"));
        Ok(())
    }
    #[test]
    fn references_exclude_origin_protected_and_unrelated_uris() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("repo");
        fs::create_dir(&root)?;
        let ws = Workspace::new(&root)?;
        let mut rows = vec![];
        for path in ["src.rs", "user.rs", ".env", "../outside.rs"] {
            let absolute = ws.root().join(path);
            fs::write(&absolute, "")?;
            let url =
                reqwest::Url::from_file_path(&absolute).map_err(|_| anyhow::anyhow!("file URI"))?;
            rows.push(json!({"uri":url.as_str(),"range":{"start":{"line":1}}}));
        }
        rows.push(json!({"uri":"https://example.invalid","range":{"start":{"line":0}}}));
        assert_eq!(
            locations(&ws, Path::new("src.rs"), &json!(rows)),
            [(PathBuf::from("user.rs"), 2)]
        );
        Ok(())
    }
    #[tokio::test]
    async fn unavailable_context_is_optional() -> Result<()> {
        let t = tempfile::tempdir()?;
        let p = Path::new("absent.rs");
        let token = CancellationToken::new();
        let mut host = Extensions::default();
        for enabled in [false, true] {
            host.grants.lsp = enabled;
            for targets in [vec![], vec![("f".into(), 0, 3)]] {
                assert!(
                    host.references(t.path(), Policy::default(), p, &targets, &token)
                        .await
                        .is_empty()
                );
            }
        }
        Ok(())
    }
}
