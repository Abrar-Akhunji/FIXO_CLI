//! Terminal-only provider onboarding. No credentials or catalog requests at startup.
use super::*;
use fixo_tui::{Header, Screen};

pub(super) struct Choice {
    pub provider: String,
    pub model: String,
    pub save: bool,
    pub selection: Value,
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

impl Client<'_> {
    pub(super) async fn onboarding(&self, screen: &mut Screen) -> Result<Option<Choice>> {
        self.check_provider_switch()?;
        let providers = providers::names(self.home)?;
        let Some(i) = screen.choose("Setup   1/4   ·   Provider", &providers)? else {
            return Ok(None);
        };
        let name = &providers[i];
        let account = providers::identity(self.home, name)?;
        let choices = [
            "Use existing credentials or continue without a key",
            "Save a key now in the OS credential store",
        ]
        .map(String::from);
        let Some(action) =
            screen.choose(&format!("Setup   2/4   ·   {name}   ·   Access"), &choices)?
        else {
            return Ok(None);
        };
        if action == 1 {
            fixo_storage::credentials::login(&account, |secret| screen.secret(name, secret))?;
            if account != *name {
                self.store.set_preference(&account, &json!(true))?;
            }
        }
        let methods = [
            "Enter a model ID manually",
            "Fetch available models from this provider",
        ]
        .map(String::from);
        let Some(method) = screen.choose("Setup   3/4   ·   Model", &methods)? else {
            return Ok(None);
        };
        let model = if method == 0 {
            screen.model_id(name)?
        } else {
            let token = CancellationToken::new();
            let (_tx, rx) = fixo_tui::activity_channel();
            let fetch = async {
                let provider = self.connection(name, "discovery", None, false)?;
                self.catalog(provider, &token).await
            };
            let result = screen.wait(&Header::setup(name), fetch, &token, rx).await?;
            if token.is_cancelled() {
                return Ok(None);
            }
            match result.and_then(|data| pick_model(screen, &data, None)) {
                Ok(value) => value,
                Err(err) => {
                    let options = ["Enter a model ID manually", "Cancel"].map(String::from);
                    let reason = display_text(&err.to_string())
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    if screen.choose(
                        &format!(
                            "Catalog unavailable   {}",
                            reason.chars().take(90).collect::<String>()
                        ),
                        &options,
                    )? != Some(0)
                    {
                        return Ok(None);
                    }
                    screen.model_id(name)?
                }
            }
        };
        let Some(model) = model else { return Ok(None) };
        let selection = providers::selection(self.home, name, &model)?;
        ensure!(
            selection["account"] == account,
            "Provider profile changed during setup. Start setup again."
        );
        let choices = [
            "Use for this session only",
            "Save provider and model as defaults",
            "Cancel",
        ]
        .map(String::from);
        let label = format!(
            "Setup   4/4   ·   New conversation   ·   {name} / {}",
            display_text(&model)
        );
        let Some(save @ 0..=1) = screen.choose(&label, &choices)? else {
            return Ok(None);
        };
        Ok(Some(Choice {
            provider: name.clone(),
            model,
            save: save == 1,
            selection,
        }))
    }
}
