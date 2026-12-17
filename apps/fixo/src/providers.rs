//! Named endpoint metadata is stored separately from OS credentials.
//! An endpoint override must never borrow a provider's saved credential.
use super::*;
use fixo_storage::credentials;
fn validate(name: &str, profile: &Value) -> Result<()> {
    ensure!(
        !REGISTRY.iter().any(|r| r.0 == name),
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
    if !dry_run {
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
impl Client<'_> {
    pub(super) fn connection(
        &self,
        name: &str,
        model: &str,
        endpoint: Option<&str>,
        fallback: bool,
    ) -> Result<Provider> {
        let env_key = env::var(if fallback {
            "FIXO_FALLBACK_API_KEY"
        } else {
            "FIXO_API_KEY"
        })
        .ok();
        let custom = !REGISTRY.iter().any(|r| r.0 == name);
        if custom && endpoint.is_none() {
            let profile = self.store.preference(&format!("provider:{name}"))?;
            ensure!(
                !profile.is_null(),
                "unknown provider, use provider add or set FIXO_API_URL"
            );
            validate(name, &profile)?;
            let id = account(name, &profile);
            let key = match env_key {
                Some(k) => k,
                None if self.store.preference(&id)? == true => {
                    credentials::get(&id)?.context("custom key unavailable")?
                }
                None => String::new(),
            };
            let protocol = if profile["openAICompat"] == true {
                "openai"
            } else {
                "anthropic"
            };
            return Provider::new(protocol, profile["baseUrl"].as_str(), model, key);
        }
        let key = if let Some(key) = env_key {
            key
        } else if endpoint.is_some() {
            String::new()
        } else if let Ok(key) = env::var(format!("{}_API_KEY", name.to_ascii_uppercase())) {
            key
        } else {
            credentials::get(name)?.unwrap_or_default()
        };
        Provider::new(name, endpoint, model, key)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
