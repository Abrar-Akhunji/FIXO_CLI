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
    let result = client.get(url).send().await.context("web request failed")?;
    ensure!(
        result.status().is_success(),
        "web returned HTTP {}",
        result.status().as_u16()
    );
    let mut chunks = result.bytes_stream();
    let mut body = vec![];
    while let Some(chunk) = chunks.next().await {
        let bytes = chunk?;
        ensure!(body.len() + bytes.len() <= 2_000_000, "page exceeds 2 MB");
        body.extend_from_slice(&bytes);
    }
    let text = String::from_utf8(body).context("expected UTF-8 response")?;
    ensure!(!text.contains('\0'), "binary response");
    Ok(text)
}
#[cfg(test)]
mod tests {
    use super::*;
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
