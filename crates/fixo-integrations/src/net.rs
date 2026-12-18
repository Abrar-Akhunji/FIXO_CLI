use super::external::Grants;
use anyhow::{Context, Result, ensure};
use fixo_core::ToolCall;
use futures_util::StreamExt;
use reqwest::{Client, Url, redirect};
fn target(grants: &Grants, call: &ToolCall) -> Result<Url> {
    ensure!(call.name == "web_fetch", "expected web_fetch");
    let raw = call.args["url"].as_str().context("missing URL")?;
    ensure!(grants.urls.iter().any(|s| s == raw), "URL not approved");
    let mut url = Url::parse(raw)?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "use HTTPS without URL credentials"
    );
    url.set_fragment(None);
    Ok(url)
}
fn web_client() -> Result<Client> {
    Ok(Client::builder()
        .redirect(redirect::Policy::none())
        .user_agent(concat!("FIXO/", env!("CARGO_PKG_VERSION")))
        .build()?)
}
pub(super) async fn execute(grants: &Grants, call: &ToolCall) -> Result<String> {
    let client = web_client()?;
    if call.name == "web_search" {
        let query = call.args["query"].as_str().context("missing query")?;
        ensure!(
            grants.searches.iter().any(|s| s == query),
            "query not approved"
        );
        return grants.search_plan.search(&client, query).await;
    }
    let url = target(grants, call)?;
    let (content_type, text) = receive(&client, client.get(url.clone()).build()?).await?;
    render_response(&url, &content_type, text)
}
pub(super) async fn receive(
    client: &Client,
    request: reqwest::Request,
) -> Result<(String, String)> {
    let result = client
        .execute(request)
        .await
        .map_err(|_| anyhow::anyhow!("web request failed"))?;
    ensure!(
        result.status().is_success(),
        "web returned HTTP {}",
        result.status().as_u16()
    );
    let content_type = result
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut chunks = result.bytes_stream();
    let mut body = vec![];
    while let Some(chunk) = chunks.next().await {
        let bytes = chunk.map_err(|_| anyhow::anyhow!("failed while reading page"))?;
        ensure!(body.len() + bytes.len() <= 2_000_000, "page exceeds 2 MB");
        body.extend_from_slice(&bytes);
    }
    let text = String::from_utf8(body).context("expected UTF-8 response")?;
    ensure!(!text.contains('\0'), "binary response");
    Ok((content_type, text))
}
fn render_response(url: &Url, content_type: &str, text: String) -> Result<String> {
    let html = content_type.contains("html")
        || text
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("<!doctype html");
    if html {
        markdown(url, &text)
    } else {
        Ok(bounded(text))
    }
}
use scraper::{ElementRef, Html, Selector};
pub(super) fn bounded(mut text: String) -> String {
    if text.len() > 60_000 {
        text.truncate(text.floor_char_boundary(60_000));
        text.push_str("\n[truncated]");
    }
    text
}
fn link(base: &Url, href: &str) -> Option<Url> {
    let url = base.join(href).ok()?;
    safe_link(&url).then_some(url)
}
pub(super) fn safe_link(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() < 4096
}
pub(super) fn format_result(title: &str, url: &Url, desc: &str) -> String {
    let clip = |s: &str, n| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(n)
            .collect::<String>()
    };
    format!("### [{}](<{}>)\n{}", clip(title, 240), url, clip(desc, 800))
}
fn block(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}
fn write_node(node: ElementRef<'_>, base: &Url, out: &mut String, depth: usize) {
    if depth >= 64 || out.len() >= 60000 {
        return;
    }
    let tag = node.value().name();
    if matches!(
        tag,
        "head"
            | "script"
            | "noscript"
            | "style"
            | "template"
            | "svg"
            | "nav"
            | "footer"
            | "iframe"
            | "form"
            | "canvas"
    ) || node.attr("hidden").is_some()
        || node.attr("aria-hidden") == Some("true")
    {
        return;
    }
    let line = matches!(
        tag,
        "p" | "br"
            | "div"
            | "ul"
            | "ol"
            | "li"
            | "tr"
            | "blockquote"
            | "section"
            | "article"
            | "pre"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    );
    if line {
        block(out)
    }
    if tag == "pre" {
        let code = node.text().collect::<String>();
        let fence = if code.contains("```") { "~~~~" } else { "```" };
        out.push_str(fence);
        out.push('\n');
        out.push_str(&code);
        block(out);
        out.push_str(fence);
        block(out);
        return;
    }
    let prefix = match tag {
        "h1" => "# ",
        "h2" => "## ",
        "h3" => "### ",
        "h4" | "h5" | "h6" => "#### ",
        "li" => "- ",
        "blockquote" => "> ",
        "td" | "th" => "| ",
        _ => "",
    };
    out.push_str(prefix);
    let url = if tag == "a" {
        node.attr("href").and_then(|href| link(base, href))
    } else {
        None
    };
    let marker = match tag {
        "strong" | "b" => "**",
        "em" | "i" => "*",
        "code" => "`",
        _ => "",
    };
    if url.is_some() {
        out.push('[');
    }
    out.push_str(marker);
    for child in node.children() {
        if out.len() >= 60000 {
            break;
        }
        if let Some(text) = child.value().as_text() {
            for c in text.chars() {
                if c.is_whitespace() {
                    if !out.is_empty() && !out.ends_with([' ', '\n']) {
                        out.push(' ')
                    }
                } else {
                    out.push(c);
                }
            }
        } else if let Some(element) = ElementRef::wrap(child) {
            write_node(element, base, out, depth + 1)
        }
    }
    out.push_str(marker);
    if let Some(url) = url {
        out.push_str("](<");
        out.push_str(url.as_str());
        out.push_str(">)");
    }
    if line {
        block(out)
    }
}
fn render(base: &Url, root: ElementRef<'_>) -> String {
    let mut out = String::new();
    write_node(root, base, &mut out, 0);
    bounded(out.trim().to_owned())
}
fn selector(css: &str) -> Result<Selector> {
    Selector::parse(css).map_err(|_| anyhow::anyhow!("invalid selector"))
}
fn markdown(base: &Url, source: &str) -> Result<String> {
    let page = Html::parse_document(source);
    let main = page
        .select(&selector("main, [role=main]")?)
        .next()
        .unwrap_or_else(|| page.root_element());
    let text = render(base, main);
    ensure!(!text.is_empty(), "no readable content");
    Ok(text)
}
pub(super) fn search_results(base: &Url, source: &str) -> Result<String> {
    let page = Html::parse_document(source);
    let title = selector("a.result__a")?;
    let snippet = selector(".result__snippet")?;
    let mut seen = std::collections::BTreeSet::new();
    let mut rows = vec![];
    for result in page.select(&selector(".result")?).take(100) {
        let Some(a) = result.select(&title).next() else {
            continue;
        };
        let Some(mut url) = a.attr("href").and_then(|href| link(base, href)) else {
            continue;
        };
        if url
            .host_str()
            .is_some_and(|host| host == "duckduckgo.com" || host.ends_with(".duckduckgo.com"))
            && url.path().starts_with("/l/")
        {
            let Some(target) = url
                .query_pairs()
                .find(|(k, _)| k == "uddg")
                .and_then(|(_, value)| Url::parse(&value).ok())
                .and_then(|url| link(base, url.as_str()))
            else {
                continue;
            };
            url = target;
        }
        let title = a.text().collect::<String>();
        if title.trim().is_empty() || !seen.insert(url.clone()) {
            continue;
        }
        let desc = result
            .select(&snippet)
            .next()
            .map(|e| e.text().collect::<String>())
            .unwrap_or_default();
        rows.push(format_result(&title, &url, &desc));
        if rows.len() == 10 {
            break;
        }
    }
    ensure!(
        !rows.is_empty(),
        "no readable search results, the search service may have blocked the request"
    );
    Ok(bounded(rows.join("\n\n")))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn documents_have_headings_links_and_literal_code_without_scripts() -> Result<()> {
        let base = Url::parse("https://example.org/doc/")?;
        let text = markdown(
            &base,
            r#"<nav>ads</nav><main><h1>A &amp; B</h1><p>Read <a href="../hello">this</a>.</p><pre><code>fn x() {
    foo()
}</code></pre><script>unexpected()</script><span hidden>hidden</span><a href="javascript:x">unsafe</a></main>"#,
        )?;
        assert!(
            text.contains("# A & B")
                && text.contains("[this](<https://example.org/hello>)")
                && text.contains("\n    foo()"),
            "{text}"
        );
        assert!(
            !text.contains("unexpected")
                && !text.contains("hidden")
                && !text.contains("javascript:")
        );
        assert!(bounded("界".repeat(50000)).len() < 60_100);
        Ok(())
    }
    #[test]
    fn search_decodes_and_deduplicates_result_destinations() -> Result<()> {
        let base = Url::parse("https://html.duckduckgo.com/html/")?;
        let html = r#"<div class="result"><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdocs">A &amp; B</a><a class="result__snippet">some <b>useful</b> text</a></div>"#;
        let text = search_results(&base, &html.repeat(3))?;
        assert_eq!(
            text,
            "### [A & B](<https://example.com/docs>)\nsome useful text"
        );
        assert!(search_results(&base, "challenge").is_err());
        Ok(())
    }
    #[tokio::test]
    async fn web_transport_refuses_redirects_binary_and_oversize_responses() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let client = web_client()?;
        for (status, body, ok) in [
            (
                "200 OK",
                b"<main><h1>Response</h1><script>excluded</script></main>".to_vec(),
                true,
            ),
            ("302 Found", b"<h1>redirect</h1>".to_vec(), false),
            ("404 Not Found", b"not here".to_vec(), false),
            ("200 OK", vec![0xff], false),
            ("200 OK", vec![0], false),
            ("200 OK", vec![b'x'; 2_000_001], false),
        ] {
            let socket = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
            let url = Url::parse(&format!("http://{}/fixture", socket.local_addr()?))?;
            let request = client
                .get(url.clone())
                .timeout(std::time::Duration::from_secs(3))
                .build()?;
            let serve = async {
                let (mut stream, _) = socket.accept().await?;
                let mut bytes = [0; 1024];
                let n = stream.read(&mut bytes).await?;
                ensure!(n > 0, "missing request");
                stream.write_all(format!("HTTP/1.1 {status}\r\nLocation: /other\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).as_bytes()).await?;
                stream.write_all(&body).await?;
                Ok::<_, anyhow::Error>(())
            };
            let (served, received) = tokio::join!(serve, receive(&client, request));
            served?;
            if ok {
                let (mime, source) = received?;
                let text = render_response(&url, &mime, source)?;
                assert!(text.contains("# Response") && !text.contains("excluded"));
            } else {
                assert!(received.is_err());
            }
        }
        let long = render_response(
            &Url::parse("https://example.org/")?,
            "text/plain",
            "界".repeat(30_000),
        )?;
        assert!(long.ends_with("[truncated]") && long.len() < 61_000);
        Ok(())
    }
    #[tokio::test]
    async fn exact_grants_and_query_encoding() -> Result<()> {
        let grants = Grants {
            urls: vec!["https://example.com/".into(), "http://example.org/".into()],
            searches: vec!["a & b".into()],
            ..Default::default()
        };
        let mut call = ToolCall {
            id: "1".into(),
            name: "web_fetch".into(),
            args: serde_json::json!({"url":"https://example.com/"}),
        };
        assert!(target(&grants, &call).is_ok());
        for s in ["http://example.org/", "https://example.com/?q=a"] {
            call.args["url"] = s.into();
            assert!(target(&grants, &call).is_err());
        }
        call.name = "web_search".into();
        call.args = serde_json::json!({"query":"a & b"});
        assert!(target(&grants, &call).is_err());
        call.args["query"] = serde_json::json!("a & b extra");
        assert!(execute(&grants, &call).await.is_err());
        Ok(())
    }
}
