//! Terminal-only provider onboarding. No credentials or catalog requests at startup.
use super::*;
use fixo_storage::credentials::{self, Secret};
use fixo_tui::{Header, Screen};

pub(super) struct Choice {
    pub provider: String,
    pub model: String,
    pub save: bool,
    pub selection: Value,
    pub key: Option<(String, Secret)>,
    pub notice: String,
}

pub(super) fn pick_model(
    screen: &mut Screen,
    data: &Value,
    current: Option<&str>,
) -> Result<Option<String>> {
    let mut models: Vec<String> = serde_json::from_value(data["models"].clone())?;
    models.retain(|s| {
        !s.trim().is_empty() && s != "auto" && s.len() <= 512 && !s.chars().any(char::is_control)
    });
    ensure!(
        !models.is_empty(),
        "No models available. Use /model ID to enter one manually."
    );
    models.sort_by_key(|m| Some(m.as_str()) != current);
    let labels = models
        .iter()
        .map(|m| {
            if Some(m.as_str()) == current {
                format!("● {m}   (current)")
            } else {
                format!("  {m}")
            }
        })
        .collect::<Vec<_>>();
    let title = if data["source"] == "cache" {
        "Select model · cached list, provider unavailable"
    } else {
        "Select model · live catalog"
    };
    Ok(screen.choose(title, &labels)?.map(|i| models[i].clone()))
}

pub(super) async fn check_access(
    provider: Provider,
    token: &CancellationToken,
) -> Result<&'static str> {
    provider.ping(token).await?;
    Ok(if provider.uses_key_probe() {
        "OpenRouter accepted the key. Model access was not tested."
    } else {
        "Provider reachable. This check does not verify model access or billing."
    })
}

fn enter_key(screen: &mut Screen, name: &str, id: &str) -> Result<(String, Secret)> {
    let mut value = Secret::default();
    screen.secret(name, &mut value)?;
    credentials::validate_secret(&value)?;
    Ok((id.to_owned(), value))
}

enum Access {
    Existing,
    Session,
    System,
    Encrypted,
    Unlocked,
}

fn add_provider(home: &Path, screen: &mut Screen) -> Result<Option<String>> {
    let Some(name) = screen.setup_field(
        " Custom provider",
        " Provider ID ",
        "Use lowercase letters, digits, - or _.",
    )?
    else {
        return Ok(None);
    };
    let Some(url) = screen.setup_field(
        " Custom provider",
        " Base URL ",
        "HTTPS or local loopback. Include /v1 if required. No keys.",
    )?
    else {
        return Ok(None);
    };
    let protocols = ["OpenAI compatible", "Anthropic messages"].map(String::from);
    let Some(i) = screen.choose("API protocol", &protocols)? else {
        return Ok(None);
    };
    let choices = ["Register this provider and continue", "Cancel"].map(String::from);
    if screen.choose(
        &format!("Save profile · {name} · {url} · {}", protocols[i]),
        &choices,
    )? != Some(0)
    {
        return Ok(None);
    }
    providers::register(
        home,
        &[
            "provider".into(),
            "add".into(),
            name.clone(),
            url,
            ["openai", "anthropic"][i].into(),
        ],
    )?;
    screen.push("Provider profile registered. Key and model setup are separate.");
    Ok(Some(name))
}

impl Client<'_> {
    pub(super) fn connection_status(&self, provider: &str, model: &str) -> Result<String> {
        let source = if self.settings.endpoint.is_some() {
            "Endpoint override"
        } else if env::var_os("FIXO_API_KEY").is_some() {
            "Environment override"
        } else if self.settings.provider.is_none() {
            "Use /connect"
        } else {
            let id = providers::identity(self.home, provider)?;
            if self
                .session_key
                .as_ref()
                .is_some_and(|(account, _)| account == &id)
            {
                if self.store.has_protected(&id)? {
                    "Key in memory · encrypted key also on file"
                } else {
                    "Key in memory"
                }
            } else if provider == id
                && env::var_os(format!("{}_API_KEY", provider.to_ascii_uppercase())).is_some()
            {
                "Provider environment key"
            } else if self.store.has_protected(&id)? {
                "Encrypted key locked · /unlock"
            } else if id != provider && self.store.preference(&id)? != true {
                "No saved key"
            } else {
                match fixo_storage::credentials::with_key(&id, |_| Ok(())) {
                    Ok(Some(())) => "OS credential store",
                    Ok(None) => "No saved key",
                    Err(_) => "OS store unavailable · use /connect",
                }
            }
        };
        let saved = self.store.preference("default_provider")?;
        let defaults = if saved["provider"] == provider && saved["model"] == model {
            "Saved defaults"
        } else {
            "Current selection"
        };
        Ok(format!(
            "{defaults} · {provider} / {model}\n{source}\nUse /connect test to check access"
        ))
    }
    pub(super) fn read_unlock(
        &self,
        screen: &mut Screen,
        name: &str,
        account: &str,
    ) -> Result<Secret> {
        ensure!(
            self.store.has_protected(account)?,
            "No encrypted key. Use /connect."
        );
        let mut phrase = Secret::default();
        screen.passphrase(&format!("Unlock {name} · Passphrase"), &mut phrase)?;
        self.store.unlock(account, &phrase)
    }
    pub(super) fn saved_notice(&self, name: &str, model: &str) -> Result<&'static str> {
        let next = Settings::load_with_selection(
            self.home,
            self.root,
            self.args.trust_project,
            Some((name, model)),
        )?;
        Ok(
            if next.provider.as_deref() != Some(name)
                || next.model.as_deref() != Some(model)
                || next.endpoint.is_some()
            {
                "Defaults saved. Settings or environment overrides take precedence on restart."
            } else {
                "Defaults saved"
            },
        )
    }
    fn encrypt_key(&self, screen: &mut Screen, id: &str, key: &str) -> Result<()> {
        let mut label = "Create passphrase · 12+ characters · cannot be recovered";
        loop {
            let mut first = Secret::default();
            screen.passphrase(label, &mut first)?;
            if first.chars().count() < 12 || first.as_str() == key || first.trim().is_empty() {
                label = "Choose a separate passphrase · 12+ characters";
                continue;
            }
            let mut again = Secret::default();
            screen.passphrase("Confirm passphrase", &mut again)?;
            if first != again {
                label = "Mismatch · create passphrase again";
                continue;
            }
            return self.store.protect(id, key, &first);
        }
    }
    fn finish_access(
        &self,
        screen: &mut Screen,
        name: &str,
        id: &str,
        mut access: Access,
        key: Option<&Secret>,
    ) -> Result<Option<String>> {
        let Some(key) = key else {
            return Ok(Some("No new key saved".into()));
        };
        loop {
            let result = match access {
                Access::Existing | Access::Unlocked => {
                    return Ok(Some("Using existing key".into()));
                }
                Access::Session => return Ok(Some("Key in memory only · expires on exit".into())),
                Access::System => credentials::save(id, key).and_then(|()| {
                    if name != id {
                        self.store.set_preference(id, &json!(true))?;
                    }
                    Ok("Key saved to OS credential store")
                }),
                Access::Encrypted => self
                    .encrypt_key(screen, id, key)
                    .map(|()| "Key encrypted locally · unlock after restart"),
            };
            match result {
                Ok(message) => return Ok(Some(message.into())),
                Err(e) if matches!(access, Access::System) => {
                    let choices = [
                        "Use this key for this session only",
                        "Encrypt locally with a passphrase",
                        "Retry OS store",
                        "Cancel",
                    ]
                    .map(String::from);
                    let reason = if e.to_string().contains("different credential") {
                        "A different OS key exists. It was not replaced."
                    } else {
                        "OS save could not be confirmed. Choose another option."
                    };
                    access = match screen.choose(reason, &choices)? {
                        Some(0) => Access::Session,
                        Some(1) => Access::Encrypted,
                        Some(2) => Access::System,
                        _ => return Ok(None),
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
    pub(super) async fn onboarding(
        &self,
        screen: &mut Screen,
        requested: &str,
    ) -> Result<Option<Choice>> {
        self.check_provider_switch()?;
        let mut providers = providers::names(self.home)?;
        let requested = requested.trim();
        let chosen = if requested.is_empty() {
            providers.push("+ Add custom provider".into());
            let Some(i) = screen.choose("Setup   1/4   ·   Provider", &providers)? else {
                return Ok(None);
            };
            if i + 1 == providers.len() {
                add_provider(self.home, screen)?
            } else {
                Some(providers[i].clone())
            }
        } else if requested == "add" {
            add_provider(self.home, screen)?
        } else {
            ensure!(
                providers.iter().any(|s| s == requested),
                "Unknown provider. Use /connect to choose one or /connect add."
            );
            Some(requested.to_owned())
        };
        let Some(ref name) = chosen else {
            return Ok(None);
        };
        let account = providers::identity(self.home, name)?;
        let protected = self.store.has_protected(&account)?;
        let choices = if protected {
            vec![
                "Unlock encrypted key",
                "Use a different key for this session only",
            ]
        } else {
            vec![
                "Use existing credentials or continue without a key",
                "Save a key in the OS credential store",
                "Use a key for this session only",
                "Encrypt a key locally with a passphrase",
            ]
        }
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
        let Some(action) =
            screen.choose(&format!("Setup   2/4   ·   {name}   ·   Access"), &choices)?
        else {
            return Ok(None);
        };
        let mut access = match (protected, action) {
            (true, 0) => Access::Unlocked,
            (true, _) => Access::Session,
            (false, 0) => Access::Existing,
            (false, 1) => Access::System,
            (false, 2) => Access::Session,
            _ => Access::Encrypted,
        };
        let mut key = match access {
            Access::Unlocked => Some((account.clone(), self.read_unlock(screen, name, &account)?)),
            Access::Existing => self
                .session_key
                .as_ref()
                .filter(|(id, _)| id == &account)
                .cloned(),
            _ => Some(enter_key(screen, name, &account)?),
        };
        let mut methods = vec![
            "Enter a model ID manually",
            "Fetch available models from this provider",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
        let routes = self.routes()?;
        let current = self
            .selected_model(&routes)
            .filter(|_| self.settings.provider.as_ref() == Some(name));
        if let Some(s) = current {
            methods.push(format!("Keep current model · {s}"))
        }
        let Some(method) = screen.choose("Setup   3/4   ·   Model", &methods)? else {
            return Ok(None);
        };
        let model = loop {
            if method == 2 {
                break current.map(String::from);
            }
            if method == 0 {
                break screen.model_id(name)?;
            }
            let token = CancellationToken::new();
            let rx = fixo_tui::Dashboard::operation("Fetching models");
            let fetch = async {
                let provider =
                    self.connection_with(name, "discovery", None, false, key.as_ref())?;
                self.catalog(provider, &token).await
            };
            let result = screen.wait(&Header::setup(name), fetch, &token, rx).await?;
            if token.is_cancelled() {
                return Ok(None);
            }
            match result.and_then(|data| pick_model(screen, &data, current)) {
                Ok(value) => break value,
                Err(err) => {
                    let options = [
                        "Enter a model ID manually",
                        "Retry with another key for this session",
                        "Cancel",
                    ]
                    .map(String::from);
                    let reason = display_text(&err.to_string())
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    match screen.choose(
                        &format!(
                            "Catalog unavailable   {}",
                            reason.chars().take(90).collect::<String>()
                        ),
                        &options,
                    )? {
                        Some(0) => break screen.model_id(name)?,
                        Some(1) => {
                            key = Some(enter_key(screen, name, &account)?);
                            access = Access::Session;
                        }
                        _ => return Ok(None),
                    }
                }
            }
        };
        let Some(model) = model else { return Ok(None) };
        let selection = providers::selection(self.home, name, &model)?;
        ensure!(
            selection["account"] == account,
            "Provider profile changed during setup. Start setup again."
        );
        let mut checked = None;
        let save = loop {
            let key_action = match access {
                Access::System => "save key to OS",
                Access::Encrypted => "encrypt key locally",
                Access::Session => "temporary key",
                Access::Unlocked => "unlocked key",
                Access::Existing => "keep credentials",
            };
            let choices = [
                format!("Model for this session only · {key_action}"),
                format!("Save provider and model as defaults · {key_action}"),
                "Test access before saving".into(),
                "Cancel".into(),
            ];
            let label = format!(
                "Setup   4/4   ·   New conversation   ·   {name} / {}",
                display_text(&model)
            );
            match screen.choose(&label, &choices)? {
                Some(n @ 0..=1) => break n,
                Some(2) => {
                    let token = CancellationToken::new();
                    let check = async {
                        let provider =
                            self.connection_with(name, &model, None, false, key.as_ref())?;
                        check_access(provider, &token).await
                    };
                    let result = screen
                        .wait(
                            &Header::setup(name),
                            check,
                            &token,
                            fixo_tui::Dashboard::operation("Checking access"),
                        )
                        .await?;
                    if token.is_cancelled() {
                        continue;
                    }
                    let message = match &result {
                        Ok(s) => *s,
                        Err(e) => &display_text(&e.to_string()),
                    };
                    let options = [
                        if result.is_err() {
                            "Keep selection despite failed check"
                        } else {
                            "Back to confirmation"
                        },
                        "Enter a new key for this session",
                        if protected {
                            "Unlock encrypted key again"
                        } else {
                            "Enter a new key and encrypt locally"
                        },
                        "Cancel setup",
                    ]
                    .map(String::from);
                    match screen.choose(message, &options)? {
                        Some(0) => checked = Some(message.to_owned()),
                        Some(1) => {
                            key = Some(enter_key(screen, name, &account)?);
                            access = Access::Session;
                            checked = None;
                        }
                        Some(2) => {
                            if protected {
                                key = Some((
                                    account.clone(),
                                    self.read_unlock(screen, name, &account)?,
                                ));
                                access = Access::Unlocked;
                            } else {
                                key = Some(enter_key(screen, name, &account)?);
                                access = Access::Encrypted;
                            }
                            checked = None;
                        }
                        _ => return Ok(None),
                    }
                }
                _ => return Ok(None),
            }
        };
        let Some(mut notice) =
            self.finish_access(screen, name, &account, access, key.as_ref().map(|(_, k)| k))?
        else {
            return Ok(None);
        };
        notice.push('\n');
        notice.push_str(
            checked
                .as_deref()
                .unwrap_or("Use /connect test to check access"),
        );
        Ok(Some(Choice {
            key,
            notice,
            provider: name.clone(),
            model,
            save: save == 1,
            selection,
        }))
    }
}
