use super::external::Grants;
use anyhow::{Context, Result, ensure};
use fixo_core::ToolCall;
use futures_util::StreamExt;
use reqwest::{Client, Url, redirect};
pub(super) fn target(grants: &Grants, call: &ToolCall) -> Result<Url> {
    let mut url = if call.name == "web_fetch" {
        let raw = call.args["url"].as_str().context("missing URL")?;
        ensure!(grants.urls.iter().any(|s| s == raw), "URL not approved");
        Url::parse(raw)?
    } else {
        let query = call.args["query"].as_str().context("missing query")?;
        ensure!(
            grants.searches.iter().any(|s| s == query),
            "query not approved"
        );
        let mut url = Url::parse("https://html.duckduckgo.com/html/")?;
        url.query_pairs_mut().append_pair("q", query);
        url
    };
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "use HTTPS without URL credentials"
    );
    url.set_fragment(None);
    Ok(url)
}
pub(super) async fn execute(grants: &Grants, call: &ToolCall) -> Result<String> {
    let url = target(grants, call)?;
    let client = Client::builder()
        .redirect(redirect::Policy::none())
        .user_agent(concat!("FIXO/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let result = client
        .get(url.clone())
        .send()
        .await
        .context("web request failed")?;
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
        let bytes = chunk?;
        ensure!(body.len() + bytes.len() <= 2_000_000, "page exceeds 2 MB");
        body.extend_from_slice(&bytes);
    }
    let text = String::from_utf8(body).context("expected UTF-8 response")?;
    ensure!(!text.contains('\0'), "binary response");
    let html = content_type.contains("html")
        || text
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("<!doctype html");
    if call.name == "web_search" {
        search_results(&url, &text)
    } else if html {
        markdown(&url, &text)
    } else {
        Ok(bounded(text))
    }
}
use scraper::{ElementRef, Html, Selector};
fn bounded(mut text: String) -> String {
    if text.len() > 60_000 {
        text.truncate(text.floor_char_boundary(60_000));
        text.push_str("\n[truncated]");
    }
    text
}
fn link(base: &Url, href: &str) -> Option<Url> {
    let url = base.join(href).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() < 4096)
        .then_some(url)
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
fn search_results(base: &Url, source: &str) -> Result<String> {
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
        if !seen.insert(url.clone()) {
            continue;
        }
        let title = a
            .text()
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if title.is_empty() {
            continue;
        }
        let desc = result
            .select(&snippet)
            .next()
            .map(|e| e.text().collect::<String>())
            .unwrap_or_default();
        let desc = desc.split_whitespace().collect::<Vec<_>>().join(" ");
        rows.push(format!(
            "### [{}](<{}>)\n{}",
            title.chars().take(240).collect::<String>(),
            url,
            desc.chars().take(800).collect::<String>()
        ));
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
    #[test]
    fn exact_grants_and_query_encoding() -> Result<()> {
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
        assert_eq!(target(&grants, &call)?.query(), Some("q=a+%26+b"));
        Ok(())
    }
}
