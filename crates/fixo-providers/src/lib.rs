//! Normalized messages and provider framing. Never retry an ambiguous tool call.
mod images;
mod retry;
mod sse;
mod stream_error;
use anyhow::{Context, Result, bail, ensure};
use fixo_core::{Event, Message, Publish, Reply, ToolCall, Usage};
use futures_util::StreamExt;
pub use images::Attachment;
use retry::check_cooldown;
pub use retry::{ProviderHealth, health};
use stream_error::{Delivery, EmptyStream};

/// A previous model catalog may only be used when discovery is temporarily unavailable.
#[derive(Debug)]
pub struct DiscoveryUnavailable(String);
impl std::fmt::Display for DiscoveryUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for DiscoveryUnavailable {}

fn discovery_error(e: reqwest::Error) -> anyhow::Error {
    if e.is_connect() || e.is_timeout() || e.is_body() || e.is_request() {
        DiscoveryUnavailable("model discovery request failed".into()).into()
    } else {
        anyhow::anyhow!("model discovery request failed")
    }
}

use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;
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
    ("proxy", fixo_core::PROXY_URL),
];
pub fn validate_endpoint(base: &str) -> Result<bool> {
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
    Ok(local)
}
/// Only transport failures before a response, explicit temporary HTTP
/// failures, and rate limits are eligible for an opt-in fallback. No
/// decoding, protocol, authentication, or partial response error qualifies.
#[derive(Debug)]
struct Temporary {
    reason: String,
    retries: u8,
}
impl std::fmt::Display for Temporary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}
impl std::error::Error for Temporary {}
#[derive(Clone)]
struct Fallback {
    name: String,
    client: Box<Provider>,
    active: Arc<AtomicBool>,
}
#[derive(Clone)]
pub struct Provider {
    profile: String,
    route: String,
    usage: Arc<Mutex<Usage>>,
    resume_attempts: u8,
    delivery: Delivery,
    effort: Option<&'static str>,
    fallback: Option<Fallback>,
    models_url: String,
    images: Vec<Attachment>,
    client: reqwest::Client,
    url: String,
    anthropic: bool,
    model: String,
    key: Arc<zeroize::Zeroizing<String>>,
    name: String,
}
impl Provider {
    pub fn new(name: &str, endpoint: Option<&str>, model: &str, key: String) -> Result<Self> {
        Self::with_key(name, endpoint, model, zeroize::Zeroizing::new(key))
    }
    pub fn with_key(
        name: &str,
        endpoint: Option<&str>,
        model: &str,
        key: zeroize::Zeroizing<String>,
    ) -> Result<Self> {
        let anthropic = name == "anthropic";
        let base = endpoint
            .or_else(|| REGISTRY.iter().find(|e| e.0 == name).map(|e| e.1))
            .context("unknown provider, set FIXO_API_URL")?;
        let local = validate_endpoint(base)?;
        ensure!(
            !key.trim().is_empty() || local,
            "No API key. Use /connect to enter one or set FIXO_API_KEY."
        );
        ensure!(
            !model.trim().is_empty()
                && model.len() <= 512
                && !model.chars().any(char::is_control)
                && model != "auto",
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
            profile: name.to_owned(),
            route: format!("{name}/{model}"),
            usage: Default::default(),
            resume_attempts: 0,
            delivery: Delivery::Auto,
            effort: None,
            fallback: None,
            models_url: format!("{}/models", base.trim_end_matches('/')),
            images: vec![],
            client,
            url: format!("{}/{route}", base.trim_end_matches('/')),
            anthropic,
            model: model.into(),
            key: Arc::new(key),
            name: name.to_owned(),
        })
    }
    /// A custom adapter can speak the OpenAI protocol at a different rate.
    pub fn with_profile(mut self, profile: &str) -> Self {
        self.profile = profile.to_owned();
        self.route = format!("{profile}/{}", self.model);
        self
    }

    /// Workers share counters with their parent. Independent runs must not
    /// inherit either usage or the previous run's fallback state.
    pub fn for_run(&self) -> Self {
        let mut run = self.clone();
        run.usage = Default::default();
        if let Some(other) = &mut run.fallback {
            other.client.usage = Default::default();
            other.active = Arc::new(AtomicBool::new(false));
        }
        run
    }
    pub fn usage_by_route(&self) -> BTreeMap<String, Usage> {
        let mut result = BTreeMap::<String, Usage>::new();
        for client in std::iter::once(self).chain(self.fallback.iter().map(|f| f.client.as_ref())) {
            let usage = *client.usage.lock().unwrap_or_else(|e| e.into_inner());
            if usage.requests > 0 {
                result.entry(client.route.clone()).or_default().add(usage);
            }
        }
        result
    }

    pub fn check_ready(&self) -> Result<()> {
        if self.fallback.is_some() {
            return Ok(());
        }
        check_cooldown(&self.url)
    }
    /// Only built-in Groq GPT-OSS requests receive this parameter.
    /// A fallback or a custom compatible endpoint has its own contract.
    pub fn with_effort(mut self, choice: &str) -> Result<Self> {
        self.effort = match choice {
            "auto" => None,
            "low" => Some("low"),
            "medium" => Some("medium"),
            "high" => Some("high"),
            _ => bail!("Use auto, low, medium or high for reasoning effort"),
        };
        Ok(self)
    }
    pub fn supports_effort(name: &str, model: &str) -> bool {
        name == "groq" && matches!(model, "openai/gpt-oss-20b" | "openai/gpt-oss-120b")
    }
    fn request_effort(&self, has_tools: bool) -> Option<&'static str> {
        if self.url != "https://api.groq.com/openai/v1/chat/completions"
            || self.profile != self.name
            || !Self::supports_effort(&self.name, &self.model)
        {
            return None;
        }
        self.effort.or_else(|| (!has_tools).then_some("low"))
    }
    pub fn with_stream_mode(mut self, mode: &str) -> Result<Self> {
        self.delivery = match mode {
            "auto" => Delivery::Auto,
            "on" => Delivery::Stream,
            "off" => Delivery::Buffered,
            _ => bail!("Use auto, on, or off for response delivery"),
        };
        if let Some(other) = &mut self.fallback {
            other.client.delivery = self.delivery;
        }
        Ok(self)
    }
    pub fn with_resume(mut self, attempts: u8) -> Self {
        self.resume_attempts = attempts.min(3);
        if let Some(other) = &mut self.fallback {
            other.client.resume_attempts = self.resume_attempts;
        }
        self
    }
    pub fn image_count(&self) -> usize {
        self.images.len()
    }
    pub fn with_images(mut self, images: Vec<Attachment>) -> Self {
        if let Some(f) = &mut self.fallback {
            f.client.images = images.clone();
        }
        self.images = images;
        self
    }
    pub fn with_fallback(mut self, name: &str, mut client: Provider) -> Result<Self> {
        ensure!(
            self.url != client.url || self.model != client.model,
            "choose a distinct fallback model or endpoint"
        );
        ensure!(client.fallback.is_none(), "only one fallback is supported");
        client.resume_attempts = self.resume_attempts;
        client.delivery = self.delivery;
        client.images = self.images.clone();
        self.fallback = Some(Fallback {
            name: name.to_owned(),
            client: Box::new(client),
            active: Arc::new(AtomicBool::new(false)),
        });
        Ok(self)
    }
    pub fn fallback_used(&self) -> Option<String> {
        self.fallback
            .as_ref()
            .filter(|f| f.active.load(Ordering::Acquire))
            .map(|f| format!("{} / {}", f.name, f.client.model))
    }
    fn authenticate(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let req = match self.name.as_str() {
            "openrouter" | "zen" | "nvidia" => {
                let branded = req
                    .header("HTTP-Referer", "https://github.com/Abrar-Akhunji/FIXO_CLI")
                    .header("X-Title", "FIXO CLI");
                if self.name == "nvidia" {
                    branded.header("X-BILLING-INVOKE-ORIGIN", "FIXO CLI")
                } else {
                    branded
                }
            }
            "cerebras" => req.header("X-Cerebras-3rd-Party-Integration", "fixo-cli"),
            _ => req,
        };
        if self.anthropic {
            req.header("x-api-key", self.key.as_str())
                .header("anthropic-version", "2023-06-01")
        } else if !self.key.is_empty() {
            req.bearer_auth(self.key.as_str())
        } else {
            req
        }
    }
    pub fn models_url(&self) -> &str {
        &self.models_url
    }
    pub fn catalog_id(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        for field in [
            "fixo:models:v2",
            &self.models_url,
            &self.name,
            &self.profile,
            self.key.as_str(),
        ] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
        format!("models-{:x}", digest.finalize())
    }
    pub fn uses_key_probe(&self) -> bool {
        self.name == "openrouter" && self.models_url == "https://openrouter.ai/api/v1/models"
    }
    /// Probe authentication without running a chat, consulting the cache or reading a response body.
    pub async fn ping(&self, cancel: &CancellationToken) -> Result<()> {
        // OpenRouter's catalog is public. Keep all custom endpoints on their original origin.
        let url = if self.uses_key_probe() {
            "https://openrouter.ai/api/v1/key"
        } else {
            &self.models_url
        };
        let work = self
            .authenticate(self.client.get(url))
            .timeout(Duration::from_secs(4))
            .send();
        let response = tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),resp=work=>resp.map_err(|_|anyhow::anyhow!("provider ping failed"))?};
        match response.status().as_u16() {
            401 => bail!("Key rejected (HTTP 401). Check the provider and key."),
            403 => bail!("Access denied (HTTP 403). Check account permissions."),
            429 => bail!("Rate limited (HTTP 429). Wait before trying again."),
            _ => {}
        }
        ensure!(
            response.status().is_success(),
            "provider ping returned HTTP {}",
            response.status().as_u16()
        );
        Ok(())
    }
    pub async fn models(&self, cancel: &CancellationToken) -> Result<Vec<String>> {
        let work = async {
            let response = self
                .authenticate(self.client.get(&self.models_url))
                .timeout(Duration::from_secs(12))
                .send()
                .await
                .map_err(discovery_error)?;
            let status = response.status().as_u16();
            if retry::transient(status) {
                return Err(
                    DiscoveryUnavailable(format!("model list returned HTTP {status}")).into(),
                );
            }
            ensure!(
                response.status().is_success(),
                "model list returned HTTP {}",
                response.status().as_u16()
            );
            let mut stream = response.bytes_stream();
            let mut bytes = Vec::new();
            while let Some(part) = stream.next().await {
                let part = part.map_err(discovery_error)?;
                ensure!(
                    bytes.len() + part.len() <= 8 * 1024 * 1024,
                    "model list too large"
                );
                bytes.extend_from_slice(&part);
            }
            let data: Value = serde_json::from_slice(&bytes)?;
            let rows = data["data"]
                .as_array()
                .or_else(|| data["models"].as_array())
                .or_else(|| data.as_array())
                .context("invalid model list")?;
            let mut models = std::collections::BTreeSet::new();
            for item in rows {
                if let Some(id) = item["id"]
                    .as_str()
                    .or_else(|| item["name"].as_str())
                    .or_else(|| item.as_str())
                    && !id.trim().is_empty()
                    && id.len() <= 256
                    && !id.chars().any(char::is_control)
                {
                    models.insert(id.to_string());
                }
            }
            ensure!(!models.is_empty(), "provider returned no model IDs");
            Ok(models.into_iter().collect())
        };
        tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),r=work=>r}
    }
    pub async fn chat(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[Value],
        cancel: &CancellationToken,
        emit: &Publish<'_>,
    ) -> Result<Reply> {
        let reply = self
            .route_chat(system, messages, tools, cancel, emit)
            .await?;
        let target = if reply.usage.fallback_requests > 0 {
            self.fallback
                .as_ref()
                .context("missing fallback")?
                .client
                .as_ref()
        } else {
            self
        };
        target
            .usage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add(reply.usage);
        Ok(reply)
    }

    async fn route_chat(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[Value],
        cancel: &CancellationToken,
        emit: &Publish<'_>,
    ) -> Result<Reply> {
        let Some(other) = &self.fallback else {
            return self.single(system, messages, tools, cancel, emit).await;
        };
        let mut retries = 0;
        if !other.active.load(Ordering::Acquire) {
            match self.single(system, messages, tools, cancel, emit).await {
                Ok(r) => return Ok(r),
                Err(e) => {
                    let Some(error) = e.downcast_ref::<Temporary>() else {
                        return Err(e);
                    };
                    ensure!(!cancel.is_cancelled(), "cancelled");
                    retries = error.retries;
                    if !other.active.swap(true, Ordering::AcqRel) {
                        emit(Event::Fallback {
                            provider: other.name.clone(),
                            model: other.client.model.clone(),
                        });
                    }
                }
            }
        }
        let mut reply = other
            .client
            .single(system, messages, tools, cancel, emit)
            .await?;
        reply.usage.retries += u64::from(retries);
        reply.usage.fallback_requests = reply.usage.requests;
        Ok(reply)
    }
    /// Recover only a text-only interruption at a complete event boundary.
    /// Never cross providers or offer tools on a continuation.
    async fn single(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[Value],
        cancel: &CancellationToken,
        emit: &Publish<'_>,
    ) -> Result<Reply> {
        let mut prefix = String::new();
        let mut used = Usage::default();
        let mut response = self.exchange(system, messages, tools, cancel, emit).await;
        for attempt in 0..=self.resume_attempts {
            match response {
                Ok(mut r) => {
                    if attempt > 0 {
                        ensure!(
                            r.calls.is_empty(),
                            "unexpected tool call on text continuation"
                        );
                        let delta = r.text.strip_prefix(&prefix).unwrap_or(&r.text);
                        ensure!(!delta.is_empty(), "text continuation made no progress");
                        emit(Event::Text {
                            delta: delta.to_owned(),
                        });
                        if !r.text.starts_with(&prefix) {
                            r.text.insert_str(0, &prefix);
                        }
                        r.usage.add(used);
                    }
                    return Ok(r);
                }
                Err(error) => {
                    let Some(cut) = error.downcast_ref::<TextCut>() else {
                        if attempt == 0 {
                            return Err(error);
                        }
                        bail!("text continuation failed: {error}")
                    };
                    if self.resume_attempts == 0 {
                        if cut.limited {
                            bail!(
                                "Provider hit its output limit. Ask for a shorter answer or enable --stream-resume-attempts 1."
                            )
                        }
                        bail!("interrupted stream")
                    }
                    ensure!(
                        attempt < self.resume_attempts,
                        "text continuation attempts exhausted"
                    );
                    ensure!(!cancel.is_cancelled(), "cancelled");
                    let previous_len = prefix.len();
                    if cut.text.starts_with(&prefix) {
                        prefix.clone_from(&cut.text);
                    } else {
                        prefix.push_str(&cut.text);
                    }
                    ensure!(
                        prefix.len() <= 64_000,
                        "interrupted response exceeds continuation limit"
                    );
                    if attempt > 0 && prefix.len() > previous_len {
                        emit(Event::Text {
                            delta: prefix[previous_len..].to_owned(),
                        });
                    }
                    used.add(cut.usage);
                    used.retries += 1;
                    let mut next = messages.to_vec();
                    next.push(Message::Assistant {
                        reply: Reply {
                            text: prefix.clone(),
                            ..Default::default()
                        },
                    });
                    next.push(Message::User{text:"Your text was interrupted. Continue from the exact end of the previous message. Do not repeat it or call tools.".into()});
                    emit(Event::Retry {
                        attempt: attempt + 1,
                        delay_ms: 0,
                    });
                    // A continuation may replay the entire prefix across several chunks.
                    // Publish new text only after checking the reply and any tool calls.
                    response = self
                        .exchange(system, &next, &[], cancel, &|event| {
                            if !matches!(event, Event::Text { .. }) {
                                emit(event);
                            }
                        })
                        .await;
                }
            }
        }
        bail!("text continuation attempts exhausted")
    }
    async fn exchange(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[Value],
        cancel: &CancellationToken,
        emit: &Publish<'_>,
    ) -> Result<Reply> {
        let first = self
            .exchange_once(system, messages, tools, cancel, emit, 2)
            .await;
        let Err(ref error) = first else { return first };
        let Some(empty) = error.downcast_ref::<EmptyStream>() else {
            return first;
        };
        if self.delivery != Delivery::Auto || empty.usage.retries >= 2 {
            return first;
        }
        let mut previous = empty.usage;
        previous.requests = 1;
        previous.retries += 1;
        let mut buffered = self.clone();
        buffered.delivery = Delivery::Buffered;
        emit(Event::Retry {
            attempt: previous.retries as u8,
            delay_ms: 250,
        });
        tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),_=tokio::time::sleep(Duration::from_millis(250))=>{}}
        // Do not switch providers if the replacement request fails.
        let mut reply = buffered
            .exchange_once(system, messages, tools, cancel, emit, 0)
            .await
            .map_err(|e| anyhow::anyhow!("Buffered recovery failed: {e}"))?;
        reply.usage.add(previous);
        Ok(reply)
    }
    async fn exchange_once(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[Value],
        cancel: &CancellationToken,
        emit: &Publish<'_>,
        retry_limit: u8,
    ) -> Result<Reply> {
        let work = async {
            let started = Instant::now();
            check_cooldown(&self.url).map_err(|e| Temporary {
                reason: e.to_string(),
                retries: 0,
            })?;
            let mut body = request(&self.model, system, messages, tools, self.anthropic);
            if let Some(effort) = self.request_effort(!tools.is_empty()) {
                body["reasoning_effort"] = json!(effort);
            }
            if self.delivery == Delivery::Buffered {
                body["stream"] = json!(false);
            }
            images::attach(&mut body, &self.images, self.anthropic)?;
            let req = self.authenticate(self.client.post(&self.url).json(&body));
            let mut retries = 0u8;
            let response = loop {
                let r = req
                    .try_clone()
                    .context("cannot rebuild provider request")?
                    .send()
                    .await;
                retry::record(
                    &self.url,
                    &self.profile,
                    r.as_ref().map_or(0, |resp| resp.status().as_u16()),
                );
                let delay = match &r {
                    Ok(resp) if retry::transient(resp.status().as_u16()) => {
                        retry::wait(retries, retry::after(resp))
                    }
                    Err(e) if e.is_connect() => retry::wait(retries, None),
                    _ => None,
                };
                if retries < retry_limit
                    && let Some(delay) = delay
                {
                    retries += 1;
                    emit(Event::Retry {
                        attempt: retries,
                        delay_ms: delay.as_millis() as u64,
                    });
                    tokio::time::sleep(delay).await;
                    continue;
                }
                if r.as_ref().is_err_and(|e| e.is_connect()) {
                    retry::failed(&self.url, 0, None);
                    return Err(Temporary {
                        reason: "provider connection failed".into(),
                        retries,
                    }
                    .into());
                }
                break r.context("provider request failed")?;
            };
            let status = response.status().as_u16();
            if retry::transient(status) {
                retry::failed(&self.url, status, retry::after(&response));
                return Err(Temporary {
                    reason: if status == 429 {
                        format!(
                            "Rate limit reached (HTTP 429). {}. Wait or switch providers.",
                            check_cooldown(&self.url)
                                .err()
                                .map(|e| e.to_string())
                                .unwrap_or_default()
                        )
                    } else {
                        format!("provider returned HTTP {status}")
                    },
                    retries,
                }
                .into());
            }
            if status == 400 {
                return Err(bad_request(response).await);
            }
            ensure!(
                response.status().is_success(),
                "provider returned HTTP {status}"
            );
            let sse = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(';').next())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"));
            let mut stream = response.bytes_stream();
            let mut buf = Vec::new();
            let mut total = 0;
            let mut state = StreamState::default();
            state.usage.retries = retries.into();
            let mut decoder = sse::Decoder::default();
            while let Some(chunk) = stream.next().await {
                let chunk = match chunk {
                    Err(_)
                        if sse
                            && !state.finished
                            && !state.text.is_empty()
                            && state.parts.is_empty()
                            && decoder.at_boundary() =>
                    {
                        break;
                    }
                    Err(_) if sse && state.can_restart() && decoder.at_boundary() => {
                        return Err(state.empty_error());
                    }
                    Err(_) => bail!(
                        "Connection lost during the provider response. No partial call was run."
                    ),
                    Ok(bytes) => bytes,
                };
                total += chunk.len();
                ensure!(total <= 8 * 1024 * 1024, "response over 8 MiB");
                if sse {
                    if let Err(e) = decoder.push(&chunk, &mut state, self.anthropic, emit) {
                        if e.to_string().contains("HTTP 429") {
                            retry::failed(&self.url, 429, None);
                        }
                        return Err(e);
                    }
                } else {
                    buf.extend_from_slice(&chunk)
                }
            }
            let mut reply = if !sse {
                parse_json(&serde_json::from_slice(&buf)?, self.anthropic)?
            } else {
                decoder.finish(&mut state, self.anthropic, emit)?;
                if state.explicit_stop && state.parts.is_empty() && !state.text.trim().is_empty() {
                    state.finished = true;
                }
                if state.can_restart() && (total == 0 || state.finished) {
                    return Err(state.empty_error());
                }
                if state.limited {
                    ensure!(
                        state.parts.is_empty(),
                        "Provider hit its output limit during a tool call. No partial call was run."
                    );
                    ensure!(
                        !state.text.trim().is_empty(),
                        "Provider reached its output limit before answering. Ask a narrower question or switch models."
                    );
                }
                if (!state.finished || state.limited)
                    && state.parts.is_empty()
                    && !state.text.is_empty()
                {
                    state.usage.requests = 1;
                    state.usage.retries = retries.into();
                    return Err(TextCut {
                        text: state.text,
                        limited: state.limited,
                        usage: state.usage,
                    }
                    .into());
                }
                state.complete()?
            };
            let mut ids = std::collections::HashSet::new();
            for call in &reply.calls {
                ensure!(
                    !call.id.trim().is_empty()
                        && call.id.len() <= 512
                        && !call.id.chars().any(char::is_control)
                        && ids.insert(&call.id)
                        && !call.name.trim().is_empty()
                        && call.args.is_object(),
                    "invalid or duplicate provider tool call"
                );
            }
            reply.usage.requests = 1;
            reply.usage.retries = retries.into();
            retry::succeeded(&self.url, started);
            Ok(reply)
        };
        tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),result=work=>result}
    }
}
/// The provider rejected a generated call before returning a usable reply.
/// Never execute or display the provider's failed generation.
#[derive(Debug)]
pub struct RejectedTool {
    http_400: bool,
}
impl std::fmt::Display for RejectedTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let status = if self.http_400 { " (HTTP 400)" } else { "" };
        write!(
            f,
            "The model produced an invalid tool call{status}. That call was not run. Try a smaller task or switch models."
        )
    }
}
impl std::error::Error for RejectedTool {}

async fn bad_request(mut response: reqwest::Response) -> anyhow::Error {
    // Bound both bytes and time. Only known error codes may affect diagnostics.
    let read = async {
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > 64 * 1024 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Value>(&bytes).ok()
    };
    if let Ok(Some(body)) = tokio::time::timeout(Duration::from_secs(2), read).await
        && body["error"].is_object()
    {
        if stream_error::clean_rejection(&body, None) {
            return RejectedTool { http_400: true }.into();
        }
        return anyhow::anyhow!("{} (HTTP 400)", stream_error::classify(&body, None));
    }
    anyhow::anyhow!(
        "Provider rejected this request (HTTP 400). Check model and tool support in /models."
    )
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
fn record_usage(usage: &mut Usage, v: &Value) {
    let data = if v["usage"].is_object() {
        &v["usage"]
    } else if v["x_groq"]["usage"].is_object() {
        &v["x_groq"]["usage"]
    } else {
        &v["message"]["usage"]
    };
    if let Some(n) = data["input_tokens"]
        .as_u64()
        .or_else(|| data["prompt_tokens"].as_u64())
    {
        usage.input_reports = 1;
        usage.input_tokens = n;
        usage.reported_requests = 1;
    }
    if let Some(n) = data["output_tokens"]
        .as_u64()
        .or_else(|| data["completion_tokens"].as_u64())
    {
        usage.output_reports = 1;
        usage.output_tokens = n;
        usage.reported_requests = 1;
    }
}
fn validate_tool_fields(message: &Value) -> Result<()> {
    ensure!(
        message["function_call"].is_null(),
        "legacy function call unsupported"
    );
    if !message["tool_calls"].is_null() {
        let calls = message["tool_calls"]
            .as_array()
            .context("invalid tool calls")?;
        ensure!(calls.len() <= 256, "too many tool calls");
        for call in calls {
            ensure!(
                call.is_object()
                    && (call["type"].is_null() || call["type"] == "function")
                    && (call["function"].is_object() || call["function"].is_null()),
                "invalid tool call"
            );
            for field in [
                &call["id"],
                &call["function"]["name"],
                &call["function"]["arguments"],
            ] {
                ensure!(
                    field.is_null() || field.is_string(),
                    "invalid tool fragment"
                );
            }
        }
    }
    Ok(())
}
fn output_limited(reason: Option<&str>) -> Result<bool> {
    match reason {
        Some("length" | "max_tokens") => Ok(true),
        Some("refusal" | "content_filter") => bail!("Provider declined this request."),
        Some("pause_turn") => bail!("Provider paused the turn. No partial call was run."),
        Some("model_context_window_exceeded") => {
            bail!("Context full. Use /compact or /new before trying again.")
        }
        Some("function_call") => {
            bail!("Provider returned a legacy function call. Choose a model supporting tool calls.")
        }
        _ => Ok(false),
    }
}
fn parse_json(data: &Value, anthropic: bool) -> Result<Reply> {
    if !data["error"].is_null() || data["type"] == "error" {
        return Err(stream_error::classify(data, None));
    }
    let mut r = Reply::default();
    record_usage(&mut r.usage, data);
    if anthropic {
        ensure!(
            !output_limited(data["stop_reason"].as_str())?,
            "Provider hit its output limit. Ask for a shorter answer."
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
            !output_limited(first["finish_reason"].as_str())?,
            "Provider hit its output limit. Ask for a shorter answer."
        );
        let m = &first["message"];
        validate_tool_fields(m)?;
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
    let expects_tools =
        data["stop_reason"] == "tool_use" || data["choices"][0]["finish_reason"] == "tool_calls";
    ensure!(!expects_tools || !r.calls.is_empty(), "missing tool calls");
    Ok(r)
}
struct TextCut {
    limited: bool,
    text: String,
    usage: Usage,
}
impl std::fmt::Display for TextCut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("interrupted stream")
    }
}
impl std::fmt::Debug for TextCut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}
impl std::error::Error for TextCut {}
#[derive(Default)]
struct StreamState {
    usage: Usage,
    text: String,
    parts: BTreeMap<u64, (String, String, String)>,
    finished: bool,
    explicit_stop: bool,
    limited: bool,
}
impl StreamState {
    fn can_restart(&self) -> bool {
        self.text.is_empty() && self.parts.is_empty() && !self.limited && !self.explicit_stop
    }
    fn empty_error(&self) -> anyhow::Error {
        EmptyStream {
            usage: self.usage,
            reason: "Stream ended without an answer. Try /stream off.",
        }
        .into()
    }
    fn event(&mut self, payload: &str, anthropic: bool, emit: &Publish<'_>) -> Result<()> {
        let payload = payload.trim();
        ensure!(!self.finished, "data after stream completion");
        if payload == "[DONE]" {
            ensure!(!anthropic, "invalid Anthropic completion");
            self.finished = true;
            return Ok(());
        }
        let v: Value = serde_json::from_str(payload)?;
        ensure!(
            v.is_object()
                && (if anthropic {
                    v["choices"].is_null()
                } else {
                    v["content_block"].is_null()
                        && v["delta"].is_null()
                        && v["type"] != "message_stop"
                }),
            "unexpected provider stream format"
        );
        record_usage(&mut self.usage, &v);
        if !v["error"].is_null() || v["type"] == "error" {
            return Err(stream_error::classify(&v, Some(self)));
        }
        let first = &v["choices"][0];
        let stop = first["finish_reason"]
            .as_str()
            .or_else(|| v["delta"]["stop_reason"].as_str());
        self.limited |= output_limited(stop)?;
        if !anthropic {
            ensure!(
                !self.explicit_stop || first.is_null(),
                "unexpected content after stop"
            );
            self.explicit_stop = self.explicit_stop || stop == Some("stop");
        }
        if !anthropic {
            validate_tool_fields(&first["delta"])?;
            ensure!(
                first["delta"]["refusal"].as_str().is_none_or(str::is_empty),
                "provider refused request"
            );
        } else {
            ensure!(
                v["delta"]["partial_json"].is_null() || v["delta"]["partial_json"].is_string(),
                "invalid tool fragment"
            );
            if v["delta"]["type"] == "input_json_delta" {
                ensure!(
                    v["delta"]["partial_json"].is_string(),
                    "missing tool fragment"
                )
            }
        }
        let text = first["delta"]["content"]
            .as_str()
            .or_else(|| v["delta"]["text"].as_str())
            .or_else(|| {
                (v["content_block"]["type"] == "text")
                    .then(|| v["content_block"]["text"].as_str())
                    .flatten()
            });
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
            let index = v["index"].as_u64().context("missing block index")?;
            ensure!(!self.parts.contains_key(&index), "duplicate tool block");
            let initial = match b.get("input") {
                Some(Value::Object(fields)) if !fields.is_empty() => b["input"].to_string(),
                None | Some(Value::Object(_)) => String::new(),
                _ => bail!("invalid tool input"),
            };
            self.parts
                .insert(index, (field(b, "id")?, field(b, "name")?, initial));
        }
        if let Some(s) = v["delta"]["partial_json"].as_str() {
            self.parts
                .get_mut(&v["index"].as_u64().context("missing block index")?)
                .context("missing block")?
                .2
                .push_str(s);
        }
        ensure!(self.parts.len() <= 256, "too many tool calls");
        ensure!(
            !matches!(stop, Some("tool_calls" | "tool_use" | "function_call"))
                || !self.parts.is_empty(),
            "missing tool calls"
        );
        if v["type"] == "message_stop" {
            self.finished = true
        }
        Ok(())
    }
    fn complete(self) -> Result<Reply> {
        ensure!(self.finished && !self.limited, "interrupted stream");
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
            usage: self.usage,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limit_and_refusal_cannot_turn_into_complete_answers() -> Result<()> {
        let mut s = StreamState::default();
        s.event(r#"{"choices":[{"delta":{"content":"partial"},"finish_reason":"length"}],"x_groq":{"usage":{"prompt_tokens":40,"completion_tokens":9}}}"#,false,&|_|{})?;
        s.event("[DONE]", false, &|_| {})?;
        assert_eq!(s.usage.input_tokens, 40);
        assert_eq!(s.usage.output_tokens, 9);
        assert!(s.limited && s.complete().is_err());
        for reason in [
            "content_filter",
            "refusal",
            "pause_turn",
            "function_call",
            "model_context_window_exceeded",
        ] {
            assert!(output_limited(Some(reason)).is_err());
        }
        Ok(())
    }
    #[test]
    fn interrupted_calls_are_never_executed() -> Result<()> {
        let mut s = StreamState::default();
        s.event(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"x","function":{"name":"read_file","arguments":"{"}}]}}]}"#,false,&|_|{})?;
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
#[cfg(test)]
mod usage_tests {
    use super::*;
    #[test]
    fn usage_from_both_protocols() -> Result<()> {
        let data = json!({"choices":[{"message":{"content":"x"}}],"usage":{"prompt_tokens":9,"completion_tokens":3}});
        let r = parse_json(&data, false)?;
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (9, 3));
        let mut s = StreamState::default();
        for event in [
            json!({"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":1}}}),
            json!({"type":"content_block_delta","delta":{"text":"hello"}}),
            json!({"type":"message_delta","usage":{"output_tokens":8}}),
            json!({"type":"message_stop"}),
        ] {
            s.event(&event.to_string(), true, &|_| {})?;
        }
        let usage = s.complete()?.usage;
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.reported_requests
            ),
            (5, 8, 1)
        );
        Ok(())
    }
}
#[cfg(test)]
#[test]
fn cooldown_is_endpoint_scoped() {
    let name = "https://provider.invalid/route";
    assert!(check_cooldown(name).is_ok());
    retry::failed(name, 429, Some(Duration::from_secs(134)));
    retry::failed(name, 429, Some(Duration::from_secs(1)));
    let text = check_cooldown(name)
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    assert!(text.contains("2m 14s"), "{text}");
    assert!(check_cooldown("https://different.invalid/route").is_ok());
}
#[test]
fn effort_defaults_and_overrides_are_scoped_to_groq_gpt_oss() -> Result<()> {
    for model in ["openai/gpt-oss-20b", "openai/gpt-oss-120b"] {
        let groq = Provider::new("groq", None, model, "synthetic".into())?;
        assert_eq!(groq.request_effort(true), None);
        assert_eq!(groq.request_effort(false), Some("low"));
        assert!(groq.clone().with_effort("max").is_err());
        for level in ["low", "medium", "high"] {
            let client = groq.clone().with_effort(level)?;
            assert_eq!(client.request_effort(true), Some(level));
            assert_eq!(client.request_effort(false), Some(level));
            assert_eq!(client.with_effort("auto")?.request_effort(true), None);
        }
        let custom = Provider::new(
            "groq",
            Some("https://example.invalid/v1"),
            model,
            "synthetic".into(),
        )?;
        for other in [
            custom,
            groq.with_profile("alias"),
            Provider::new("openai", None, model, "synthetic".into())?,
            Provider::new("groq", None, "other", "synthetic".into())?,
        ] {
            let client = other.with_effort("high")?;
            assert_eq!(client.request_effort(true), None);
            assert_eq!(client.request_effort(false), None);
        }
    }
    Ok(())
}
#[cfg(test)]
#[test]
fn catalog_and_endpoint_validation() {
    assert_eq!(
        REGISTRY
            .iter()
            .find(|(n, _)| *n == "proxy")
            .map(|(_, url)| *url),
        Some("https://freellm-for-fixo.vercel.app/v1")
    );
    for (name, url) in REGISTRY {
        assert!(url.starts_with("https://"));
        assert!(Provider::new(name, None, "test", "synthetic".into()).is_ok());
    }
    for bad in [
        "http://example.org",
        "https://user:pass@example.org",
        "https://example.org/?key=secret",
        "file:///tmp/x",
    ] {
        assert!(Provider::new("test", Some(bad), "test", "synthetic".into()).is_err());
    }
}
