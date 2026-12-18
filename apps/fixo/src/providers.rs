//! Named endpoint metadata is stored separately from OS credentials.
//! An endpoint override must never borrow a provider's saved credential.
use super::*;
use fixo_storage::credentials;
/// Owned by one CLI client. Only approved OS reads enter this map. The key
/// for a custom profile already covers its endpoint and wire protocol.
#[derive(Default)]
pub(super) struct OsKeys(
    tokio::sync::Mutex<std::collections::BTreeMap<String, credentials::Secret>>,
);
impl OsKeys {
    pub fn clear(&mut self) -> bool {
        let keys = self.0.get_mut();
        let any = !keys.is_empty();
        keys.clear();
        any
    }
    pub fn retain(&mut self, selected: Option<&str>) {
        self.0
            .get_mut()
            .retain(|id, _| Some(id.as_str()) == selected)
    }
    pub fn contains(&self, account: &str) -> bool {
        self.0.try_lock().is_ok_and(|map| map.contains_key(account))
    }
    pub(super) async fn unlock(&self, id: &str, cancel: &CancellationToken) -> Result<()> {
        self.load(id, cancel, credentials::unlock_key)
            .await?
            .context("No saved credential. Use /connect to add a key.")?;
        Ok(())
    }
    async fn read(
        &self,
        id: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<credentials::Secret>> {
        self.load(id, cancel, |id| {
            credentials::with_key(id, |key| Ok(credentials::Secret::new(key.to_owned())))
        })
        .await
    }
    async fn load(
        &self,
        id: &str,
        cancel: &CancellationToken,
        lookup: impl FnOnce(&str) -> Result<Option<credentials::Secret>> + Send + 'static,
    ) -> Result<Option<credentials::Secret>> {
        // Serialize the first read so concurrent consumers share one OS dialog.
        let mut keys = tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),keys=self.0.lock()=>keys};
        if let Some(key) = keys.get(id) {
            return Ok(Some(key.clone()));
        }
        let account = id.to_owned();
        let (send, receive) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("provider-access".into())
            .spawn(move || {
                let _ = send.send(lookup(&account));
            })?;
        let value = tokio::select! {biased;_=cancel.cancelled()=>bail!("cancelled"),result=receive=>result.context("Credential lookup stopped")??};
        if let Some(key) = &value {
            credentials::validate_secret(key)?;
            ensure!(!cancel.is_cancelled(), "cancelled");
            keys.insert(id.to_owned(), key.clone());
        }
        Ok(value)
    }
}

fn validate(name: &str, profile: &Value) -> Result<()> {
    ensure!(
        !REGISTRY.iter().any(|r| r.0 == name) && !matches!(name, "search-brave" | "search-tavily"),
        "cannot shadow a built-in provider"
    );
    ensure!(
        (1..=48).contains(&name.len())
            && name.as_bytes()[0].is_ascii_alphanumeric()
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c)),
        "invalid provider ID"
    );
    let display = profile["displayName"]
        .as_str()
        .context("missing display name")?;
    ensure!(
        !display.trim().is_empty()
            && display.chars().count() <= 64
            && !display.chars().any(char::is_control),
        "invalid display name"
    );
    let url = profile["baseUrl"].as_str().context("missing endpoint")?;
    ensure!(
        url.len() <= 2048 && !url.chars().any(char::is_whitespace),
        "invalid endpoint"
    );
    ensure!(profile["openAICompat"].is_boolean(), "unsupported protocol");
    fixo_providers::validate_endpoint(url)?;
    Ok(())
}
fn account(name: &str, profile: &Value) -> String {
    let data = json!([name, profile["baseUrl"], profile["openAICompat"]]);
    format!(
        "custom-{}",
        fixo_workspace::digest(data.to_string().as_bytes())
    )
}
pub fn names(home: &Path) -> Result<Vec<String>> {
    let mut names = REGISTRY.iter().map(|v| v.0.to_owned()).collect::<Vec<_>>();
    if home.join("v2/state.db").try_exists()? {
        names.extend(Store::open(home)?.profile_names()?);
    }
    Ok(names)
}
pub fn migrate(home: &Path, name: &str, dry_run: bool) -> Result<Value> {
    let profile = credentials::legacy_profile(home, name)?;
    validate(name, &profile)?;
    if dry_run {
        if let Some(db) = Store::open_read_only(home)? {
            let current = db.preference(&format!("provider:{name}"))?;
            ensure!(
                current.is_null() || current == profile,
                "a different provider is already registered with this ID"
            );
        }
    } else {
        Store::open(home)?.add_profile(name, &profile)?;
    }
    Ok(json!({"provider":name,"profile":profile,"stored":!dry_run,"includesKey":false}))
}
pub fn register(home: &Path, args: &[String]) -> Result<Value> {
    let [_, command, name, url, protocol] = args else {
        bail!("provider add ID URL openai|anthropic")
    };
    ensure!(
        command == "add" && matches!(protocol.as_str(), "openai" | "anthropic"),
        "provider add ID URL openai|anthropic"
    );
    let profile = json!({"displayName":name,"baseUrl":url,"openAICompat":protocol=="openai"});
    validate(name, &profile)?;
    Store::open(home)?.add_profile(name, &profile)?;
    Ok(json!({"provider":name,"profile":profile}))
}
pub fn preview_key(home: &Path, name: &str) -> Result<Value> {
    let custom = if REGISTRY.iter().any(|r| r.0 == name) {
        None
    } else {
        let db = Store::open_read_only(home)?.context("migrate --custom-provider NAME first")?;
        let profile = db.preference(&format!("provider:{name}"))?;
        ensure!(!profile.is_null(), "migrate --custom-provider NAME first");
        validate(name, &profile)?;
        Some(profile)
    };
    credentials::validate_import(home, name, custom.as_ref())?;
    Ok(json!({"provider":name,"validSource":true,"stored":false,"vaultChecked":false}))
}
pub fn import_key(home: &Path, name: &str) -> Result<()> {
    if REGISTRY.iter().any(|r| r.0 == name) {
        return credentials::import(home, name);
    }
    let db = Store::open(home)?;
    let profile = db.preference(&format!("provider:{name}"))?;
    ensure!(!profile.is_null(), "migrate --custom-provider NAME first");
    validate(name, &profile)?;
    let id = account(name, &profile);
    credentials::import_custom(home, name, &profile, &id)?;
    db.set_preference(&id, &json!(true))
}

pub(super) fn identity(home: &Path, name: &str) -> Result<String> {
    if REGISTRY.iter().any(|r| r.0 == name) {
        return Ok(name.to_owned());
    }
    let db = Store::open(home)?;
    let profile = db.preference(&format!("provider:{name}"))?;
    ensure!(!profile.is_null(), "provider not registered");
    validate(name, &profile)?;
    Ok(account(name, &profile))
}
pub(super) fn selection(home: &Path, name: &str, model: &str) -> Result<Value> {
    ensure!(
        !model.trim().is_empty()
            && model != "auto"
            && model.len() <= 512
            && !model.chars().any(|c| c.is_control() || c.is_whitespace())
            && display_text(model) == model
            && !model.starts_with("sk-"),
        "select an explicit model ID"
    );
    let id = identity(home, name)?;
    Ok(json!({"provider":name,"model":model,"account":id}))
}
pub fn saved(home: &Path) -> Result<Value> {
    if !home.join("v2/state.db").try_exists()? {
        return Ok(Value::Null);
    }
    let saved = Store::open(home)?.preference("default_provider")?;
    if saved.is_null() {
        return Ok(saved);
    }
    let name = saved["provider"]
        .as_str()
        .context("invalid default provider")?;
    let model = saved["model"].as_str().context("invalid default model")?;
    ensure!(
        selection(home, name, model)? == saved,
        "provider configuration changed, run setup again"
    );
    Ok(saved)
}
pub fn setup(home: &Path, args: &Args) -> Result<Value> {
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal() && !args.machine();
    let (name, model) = match (&args.provider, &args.model) {
        (Some(id), Some(model)) => (id.clone(), model.clone()),
        _ if interactive => {
            let mut screen = fixo_tui::Screen::open(false)?;
            let id = if let Some(name) = &args.provider {
                name.clone()
            } else {
                let choices = names(home)?;
                let at = screen
                    .choose("Provider", &choices)?
                    .context("setup cancelled")?;
                choices[at].clone()
            };
            let model = if let Some(model) = &args.model {
                model.clone()
            } else {
                screen
                    .push("Enter the model ID. Use provider login to save an API key separately.");
                let fixo_tui::Input::Line(line) =
                    screen.read(&fixo_tui::Header::setup(&id), None, "", |_| vec![])?
                else {
                    bail!("setup cancelled")
                };
                line.trim().to_owned()
            };
            (id, model)
        }
        _ => bail!("use setup --provider ID --model MODEL"),
    };
    let saved = selection(home, &name, &model)?;
    Store::open(home)?.set_preference("default_provider", &saved)?;
    Ok(
        json!({"provider":name,"model":model,"configured":true,"credential":"Use provider login ID or set an environment key"}),
    )
}
pub fn search_key(source: &str) -> Option<credentials::Secret> {
    let (env_name, account) = match source {
        "brave" => ("BRAVE_API_KEY", "search-brave"),
        "tavily" => ("TAVILY_API_KEY", "search-tavily"),
        _ => return None,
    };
    env::var(env_name)
        .ok()
        .map(credentials::Secret::new)
        .or_else(|| {
            credentials::with_key(account, |key| Ok(credentials::Secret::new(key.to_owned())))
                .ok()
                .flatten()
        })
}
pub fn credential(home: &Path, args: &Args) -> Result<Value> {
    let [_, action, name, rest @ ..] = args.words.as_slice() else {
        bail!("provider login ID | provider logout ID confirm")
    };
    let id = if matches!(name.as_str(), "search-brave" | "search-tavily") {
        name.clone()
    } else {
        identity(home, name)?
    };
    let encrypted = Store::open_read_only(home)?
        .map(|s| s.has_protected(&id))
        .transpose()?
        .unwrap_or(false);
    if action == "forget-local" && rest == ["confirm"] {
        Store::open(home)?.remove_protected(&id)?;
        return Ok(json!({"provider":name,"removed":"encrypted","os_store":"unchanged"}));
    }
    if encrypted {
        if action == "status" && rest.is_empty() {
            return Ok(json!({"provider":name,"stored":true,"storage":"encrypted","locked":true}));
        }
        bail!(
            "Encrypted key present. Use /unlock or provider forget-local {name} confirm to remove only the encrypted key."
        )
    }
    match action.as_str() {
        "status" if rest.is_empty() => {
            let stored = credentials::with_key(&id, |_| Ok(()))?.is_some();
            return Ok(json!({"provider":name,"stored":stored}));
        }
        "login" => {
            ensure!(rest.is_empty(), "never include a key in the command line");
            credentials::login(&id, |secret| {
                if io::stdin().is_terminal() {
                    ensure!(
                        io::stdout().is_terminal() && !args.machine(),
                        "pipe a single API key on stdin for noninteractive use"
                    );
                    fixo_tui::Screen::open(false)?.secret(name, secret)
                } else {
                    use std::io::Read;
                    io::stdin()
                        .lock()
                        .take(8194)
                        .read_to_string(secret)
                        .context("reading API key")?;
                    ensure!(secret.len() < 8194, "credential too long");
                    Ok(())
                }
            })?;
        }
        "logout" if rest == ["confirm"] => credentials::logout(&id)?,
        _ => bail!("use provider status ID, provider login ID or provider logout ID confirm"),
    }
    let stored = action == "login";
    if id != *name {
        Store::open(home)?.set_preference(&id, &json!(stored))?
    }
    Ok(json!({"provider":name,"stored":stored}))
}
impl Client<'_> {
    pub(super) fn check_provider_switch(&self) -> Result<()> {
        ensure!(
            self.settings.endpoint.is_none() && env::var_os("FIXO_API_KEY").is_none(),
            "remove endpoint and generic API key overrides before switching providers"
        );
        ensure!(
            self.args.tier.is_none() && self.args.fallback_provider.is_none(),
            "restart without routing or fallback flags to switch providers"
        );
        Ok(())
    }

    pub(super) fn switch_provider(&mut self, arg: &str) -> Result<String> {
        let (name, model) = arg
            .strip_prefix("use ")
            .and_then(|s| s.split_once(' '))
            .context("use /providers use ID MODEL")?;
        self.check_provider_switch()?;
        let selected = selection(self.home, name, model)?;
        self.os_keys.retain(selected["account"].as_str());
        self.session_key = None;
        self.settings.legacy_custom_proxy = false;
        self.settings.provider = Some(name.into());
        self.settings.model = Some(model.into());
        self.selected.clear();
        self.images.clear();
        self.active_skills.clear();
        Ok(format!("New conversation   {name} / {model}"))
    }

    pub(super) async fn connection_with(
        &self,
        name: &str,
        model: &str,
        endpoint: Option<&str>,
        fallback: bool,
        active: Option<&(String, credentials::Secret)>,
        cancel: &CancellationToken,
    ) -> Result<Provider> {
        ensure!(!cancel.is_cancelled(), "cancelled");
        let session = |id: &str| {
            active
                .filter(|(account, _)| !fallback && endpoint.is_none() && account == id)
                .map(|(_, key)| key.clone())
        };
        let env_key = env::var(if fallback {
            "FIXO_FALLBACK_API_KEY"
        } else {
            "FIXO_API_KEY"
        })
        .ok()
        .map(credentials::Secret::new);
        let custom = !REGISTRY.iter().any(|r| r.0 == name);
        let explicit = fallback
            || self.args.provider.as_deref() == Some(name)
            || env::var("FIXO_PROVIDER").as_deref() == Ok(name);
        ensure!(
            name != "proxy" || !self.settings.legacy_custom_proxy || endpoint.is_some() || explicit,
            "legacy custom proxy detected, register that endpoint or select a provider explicitly"
        );
        if custom && endpoint.is_none() {
            ensure!(
                env_key.is_none() || explicit,
                "select the custom provider explicitly with --provider before using FIXO_API_KEY"
            );
            let profile = self.store.preference(&format!("provider:{name}"))?;
            ensure!(
                !profile.is_null(),
                "unknown provider, use provider add or set FIXO_API_URL"
            );
            validate(name, &profile)?;
            let id = account(name, &profile);
            let key = match env_key.or_else(|| session(&id)) {
                None if self.store.has_protected(&id)? => {
                    bail!("Encrypted key locked. Use /unlock in fixo-rs -i.")
                }
                Some(k) => k,
                None if self.store.preference(&id)? == true => self
                    .os_keys
                    .read(&id, cancel)
                    .await?
                    .context("custom key unavailable")?,
                None => credentials::Secret::default(),
            };
            let protocol = if profile["openAICompat"] == true {
                "openai"
            } else {
                "anthropic"
            };
            return Ok(
                Provider::with_key(protocol, profile["baseUrl"].as_str(), model, key)?
                    .with_profile(name),
            );
        }
        let key = if let Some(key) = env_key {
            key
        } else if endpoint.is_some() {
            credentials::Secret::default()
        } else if let Some(key) = session(name) {
            key
        } else if let Ok(key) = env::var(format!("{}_API_KEY", name.to_ascii_uppercase())) {
            credentials::Secret::new(key)
        } else {
            ensure!(
                !self.store.has_protected(name)?,
                "Encrypted key locked. Use /unlock in fixo-rs -i."
            );
            self.os_keys.read(name, cancel).await?.unwrap_or_default()
        };
        Provider::with_key(name, endpoint, model, key)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn repeated_provider_actions_prompt_once_until_lock_or_switch() -> Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let lookup = || {
            let n = calls.clone();
            move |_: &str| {
                n.fetch_add(1, Ordering::SeqCst);
                Ok(Some(credentials::Secret::new("test-only".into())))
            }
        };
        let mut keys = OsKeys::default();
        let cancel = CancellationToken::new();
        let (one, two) = tokio::join!(
            keys.load("groq", &cancel, lookup()),
            keys.load("groq", &cancel, lookup())
        );
        assert!(one?.is_some() && two?.is_some());
        for _ in 0..5 {
            assert!(keys.load("groq", &cancel, lookup()).await?.is_some());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(keys.clear());
        keys.load("groq", &cancel, lookup()).await?;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        keys.retain(Some("other"));
        assert!(!keys.contains("groq"));
        keys.load("other", &cancel, lookup()).await?;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        Ok(())
    }
    #[tokio::test]
    async fn denied_missing_and_cancelled_reads_are_never_cached() -> Result<()> {
        let keys = OsKeys::default();
        let c = CancellationToken::new();
        assert!(keys.load("a", &c, |_| bail!("denied")).await.is_err());
        assert!(keys.load("a", &c, |_| Ok(None)).await?.is_none());
        let token = c.clone();
        assert!(
            keys.load("a", &c, move |_| {
                token.cancel();
                Ok(Some(credentials::Secret::new("late".into())))
            })
            .await
            .is_err()
        );
        assert!(!keys.contains("a"));
        Ok(())
    }
    #[test]
    fn custom_key_is_bound_to_endpoint_and_protocol() {
        let mut p = json!({"baseUrl":"https://one.invalid","openAICompat":true});
        let first = account("a", &p);
        assert_ne!(first, account("b", &p));
        p["baseUrl"] = json!("https://two.invalid");
        assert_ne!(first, account("a", &p));
        p["baseUrl"] = json!("https://one.invalid");
        p["openAICompat"] = json!(false);
        assert_ne!(first, account("a", &p));
    }
}
