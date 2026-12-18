//! Search destinations are host-selected. A tool invocation supplies only the approved query.
use super::net::{self, bounded, search_results};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    Client, Request, Url,
    header::{ACCEPT, HeaderValue},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};
use zeroize::Zeroizing;

#[derive(Clone)]
pub struct SearchPlan {
    sources: Vec<String>,
    key: fn(&str) -> Option<Zeroizing<String>>,
}
impl Default for SearchPlan {
    fn default() -> Self {
        Self {
            sources: vec!["ddg".into()],
            key: |_| None,
        }
    }
}
impl SearchPlan {
    pub fn new(sources: &[String], key: fn(&str) -> Option<Zeroizing<String>>) -> Result<Self> {
        if sources.is_empty() {
            return Ok(Self::default());
        }
        let mut seen = BTreeSet::new();
        for name in sources {
            ensure!(
                matches!(name.as_str(), "brave" | "tavily" | "ddg") && seen.insert(name),
                "choose each search provider at most once from brave, tavily, ddg"
            );
        }
        Ok(Self {
            sources: sources.to_vec(),
            key,
        })
    }
    pub(super) async fn search(&self, client: &Client, query: &str) -> Result<String> {
        self.run(client, query, |req| async {
            let (_, text) = net::receive(client, req).await?;
            Ok(text)
        })
        .await
    }
    async fn run<F: Future<Output = Result<String>>>(
        &self,
        client: &Client,
        query: &str,
        mut send: impl FnMut(Request) -> F,
    ) -> Result<String> {
        ensure!(
            !query.trim().is_empty() && query.len() <= 4096,
            "expected a search query up to 4096 bytes"
        );
        let mut attempts = Vec::new();
        for name in &self.sources {
            let key = if name == "ddg" {
                None
            } else {
                let lookup = self.key;
                let id = name.clone();
                let value = tokio::task::spawn_blocking(move || lookup(&id))
                    .await
                    .ok()
                    .flatten();
                let Some(value) = value.filter(|s| !s.trim().is_empty()) else {
                    attempts.push(format!("{name} (no credential)"));
                    continue;
                };
                Some(value)
            };
            let secret = key.as_ref().map(|v| v.as_str());
            let Ok(req) = request(client, name, query, secret) else {
                attempts.push(format!("{name} (configuration)"));
                continue;
            };
            let url = req.url().clone();
            // Reserve time inside the extension deadline for subsequent providers.
            let Ok(Ok(body)) = tokio::time::timeout(Duration::from_secs(8), send(req)).await else {
                attempts.push(format!("{name} (request failed)"));
                continue;
            };
            let result = if name == "ddg" {
                search_results(&url, &body)
            } else {
                api_results(name, &body)
            };
            if let Ok(text) = result {
                let safe = if let Some(key) = secret {
                    text.replace(key, "[redacted]")
                } else {
                    text
                };
                return Ok(bounded(format!("_via {name}_\n\n{safe}")));
            }
            attempts.push(format!("{name} (no usable results)"));
        }
        bail!("No search results. Tried {}", attempts.join(", "))
    }
}

fn request(client: &Client, name: &str, query: &str, key: Option<&str>) -> Result<Request> {
    let request = match name {
        "ddg" => client
            .get("https://html.duckduckgo.com/html/")
            .query(&[("q", query)]),
        "brave" => {
            let mut auth = HeaderValue::from_str(key.context("no Brave credential")?)?;
            auth.set_sensitive(true);
            client
                .get("https://api.search.brave.com/res/v1/web/search")
                .query(&[("q", query), ("count", "10")])
                .header(ACCEPT, "application/json")
                .header("X-Subscription-Token", auth)
        }
        "tavily" => client.post("https://api.tavily.com/search").json(&json!({
            "api_key":key.context("no Tavily credential")?, "query":query,"max_results":10,
            "include_answer":false,"search_depth":"basic"
        })),
        _ => bail!("unknown search provider"),
    };
    Ok(request.build()?)
}

fn api_results(name: &str, body: &str) -> Result<String> {
    let data: Value = serde_json::from_str(body)?;
    let (rows, snippet) = if name == "brave" {
        (&data["web"]["results"], "description")
    } else {
        (&data["results"], "content")
    };
    let mut seen = BTreeSet::new();
    let mut output = Vec::new();
    for item in rows.as_array().context("missing results")?.iter().take(100) {
        let Some(url) = item["url"]
            .as_str()
            .and_then(|s| Url::parse(s).ok())
            .filter(net::safe_link)
        else {
            continue;
        };
        let title = item["title"].as_str().unwrap_or_default();
        if title.trim().is_empty() || !seen.insert(url.clone()) {
            continue;
        }
        let text = item[snippet].as_str().unwrap_or_default();
        output.push(net::format_result(title, &url, text));
        if output.len() == 10 {
            break;
        }
    }
    ensure!(!output.is_empty(), "no results");
    Ok(output.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn configured(name: &str) -> Option<Zeroizing<String>> {
        match name {
            "brave" => Some(Zeroizing::new("brave-fixture".into())),
            "tavily" => Some(Zeroizing::new("tavily-fixture".into())),
            _ => None,
        }
    }
    fn names() -> Vec<String> {
        vec!["brave".into(), "tavily".into(), "ddg".into()]
    }
    #[tokio::test]
    async fn scoped_search_stops_at_first_usable_results_and_separates_credentials() -> Result<()> {
        let client = Client::new();
        let plan = SearchPlan::new(&names(), configured)?;
        let mut calls = Vec::new();
        let result=plan.run(&client,"a & b",|r|{
            calls.push(r.url().host_str().unwrap_or_default().to_owned());
            std::future::ready((||->Result<String>{
                match r.url().host_str().context("host")? {
                    "api.search.brave.com"=>{
                        assert_eq!(r.method(),reqwest::Method::GET);
                        assert_eq!(r.url().query(),Some("q=a+%26+b&count=10"));
                        assert_eq!(r.headers()["x-subscription-token"],"brave-fixture");
                        assert!(r.headers()["x-subscription-token"].is_sensitive());
                        Ok(json!({"web":{"results":[]}}).to_string())
                    }
                    "api.tavily.com"=>{
                        assert_eq!(r.method(),reqwest::Method::POST);
                        assert!(r.headers().get("x-subscription-token").is_none() && r.url().query().is_none());
                        let payload:Value=serde_json::from_slice(r.body().and_then(|b|b.as_bytes()).context("json")?)?;
                        assert_eq!(payload["api_key"],"tavily-fixture");
                        assert_eq!(payload["query"],"a & b");
                        assert_eq!(payload["max_results"],10);
                        Ok(json!({"results":[
                            {"title":"bad","url":"javascript:x"},
                            {"title":"bad","url":"https://example:password@example.org/"},
                            {"title":"Result","url":"https://example.com/","content":"first tavily-fixture"},
                            {"title":"duplicate","url":"https://example.com/"}]}).to_string())
                    }
                    _=>bail!("unexpected destination"),
                }
            })())
        }).await?;
        assert_eq!(calls, ["api.search.brave.com", "api.tavily.com"]);
        assert_eq!(
            result,
            "_via tavily_\n\n### [Result](<https://example.com/>)\nfirst [redacted]"
        );
        let brave = api_results(
            "brave",
            r#"{"web":{"results":[{"title":"docs","description":"here","url":"https://example.com"}]}}"#,
        )?;
        assert_eq!(brave, "### [docs](<https://example.com/>)\nhere");
        Ok(())
    }
    #[tokio::test]
    async fn search_skips_unavailable_services_and_reports_only_safe_failure_details() -> Result<()>
    {
        let client = Client::new();
        let mut calls = Vec::new();
        let plan = SearchPlan::new(&names(), |name| {
            if name == "tavily" {
                None
            } else {
                configured(name)
            }
        })?;
        let value=plan.run(&client,"a & b",|request|{
            let host=request.url().host_str().unwrap_or_default().to_owned();
            calls.push(host.clone());
            std::future::ready(if host=="html.duckduckgo.com"{
                assert_eq!(request.url().query(),Some("q=a+%26+b"));
                assert!(request.headers().get("x-subscription-token").is_none()&&request.body().is_none());
                Ok(r#"<div class="result"><a class="result__a" href="https://example.com">Docs</a></div>"#.into())
            }else{Err(anyhow::anyhow!("sensitive error"))})
        }).await?;
        assert_eq!(calls, ["api.search.brave.com", "html.duckduckgo.com"]);
        assert!(value.starts_with("_via ddg_"));
        let plan = SearchPlan::new(&names()[..2], configured)?;
        let error = plan
            .run(&client, "private query", |_| {
                std::future::ready(Err(anyhow::anyhow!("sensitive error")))
            })
            .await
            .err()
            .context("expected exhaustion")?
            .to_string();
        assert!(error.contains("brave") && error.contains("tavily"));
        for excluded in ["ddg", "private query", "sensitive", "fixture"] {
            assert!(!error.contains(excluded));
        }
        assert!(SearchPlan::new(&["ddg".into(), "ddg".into()], configured).is_err());
        assert!(SearchPlan::new(&["custom".into()], configured).is_err());
        Ok(())
    }
}
