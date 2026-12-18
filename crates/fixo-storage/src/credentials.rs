//! Explicit, per-provider import. Never update the v1 key file, even on error.
use aes_gcm::{
    AesGcm, KeyInit,
    aead::{Aead, consts::U16},
    aes::Aes256,
};
use anyhow::{Context, Result, bail, ensure};
use keyring::Entry;
use serde_json::Value;
use std::{fs, path::Path};
use zeroize::{Zeroize, Zeroizing};

pub type Secret = Zeroizing<String>;
type V1Cipher = AesGcm<Aes256, U16>;

fn read(home: &Path, name: &str) -> Result<Zeroizing<String>> {
    let path = home.join(name);
    let info = path.symlink_metadata()?;
    ensure!(
        info.is_file() && info.len() <= 4 * 1024 * 1024,
        "invalid legacy provider file"
    );
    Ok(Zeroizing::new(fs::read_to_string(path)?))
}
fn decode(home: &Path, value: &str) -> Result<Zeroizing<String>> {
    ensure!(!value.trim().is_empty(), "missing v1 key");
    let Some(body) = value.strip_prefix("ENC:") else {
        return Ok(Zeroizing::new(value.into()));
    };
    let parts: Vec<_> = body.splitn(4, ':').collect();
    ensure!(
        parts.len() == 3
            && parts[0].len() == 32
            && parts[1].len() == 32
            && parts[2].len() <= 2 * 8192
            && parts
                .iter()
                .all(|s| s.bytes().all(|c| c.is_ascii_hexdigit())),
        "invalid legacy credential"
    );
    let nonce = hex::decode(parts[0])?;
    let mut ciphertext = hex::decode(parts[2])?;
    ciphertext.extend(hex::decode(parts[1])?);
    let key = Zeroizing::new(
        hex::decode(read(home, ".machine_key")?.trim())
            .map_err(|_| anyhow::anyhow!("invalid machine key"))?,
    );
    let cipher =
        V1Cipher::new_from_slice(&key).map_err(|_| anyhow::anyhow!("invalid machine key"))?;
    let plain = Zeroizing::new(
        cipher
            .decrypt(aes_gcm::Nonce::from_slice(&nonce), ciphertext.as_slice())
            .map_err(|_| anyhow::anyhow!("legacy key authentication failed"))?,
    );
    let text = std::str::from_utf8(&plain)?;
    ensure!(!text.trim().is_empty(), "empty key");
    Ok(Zeroizing::new(text.into()))
}
fn entry(provider: &str) -> Result<Entry> {
    ensure!(
        !provider.is_empty()
            && provider
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-'),
        "invalid built-in provider"
    );
    Ok(Entry::new("fixo-cli-v2", provider)?)
}
/// Keep OS readbacks in a temporary zeroizing buffer. The borrowed key cannot
/// outlive the callback. Each request looks up just one account.
fn with_entry<T>(vault: &Entry, consume: impl FnOnce(&str) -> Result<T>) -> Result<Option<T>> {
    match vault.get_password() {
        Ok(key) => {
            let key = Zeroizing::new(key);
            validate_secret(&key)?;
            consume(&key).map(Some)
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => bail!(
            "Cannot read the OS credential store. Open /connect to enter a session key or use encrypted storage."
        ),
    }
}
// macOS controls Keychain interaction for the entire process. Serialize reads,
// explicit unlocks and writes, and never re-enable interaction if the caller
// had already disabled it. Drop both guards before running any user callback.
#[cfg(target_os = "macos")]
static KEYCHAIN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "macos")]
fn quiet_keychain<T>(operation: impl FnOnce() -> Result<T>) -> Result<T> {
    use security_framework::os::macos::keychain::SecKeychain;
    let _guard = KEYCHAIN
        .lock()
        .map_err(|_| anyhow::anyhow!("Keychain unavailable"))?;
    let _quiet = SecKeychain::user_interaction_allowed()?
        .then(SecKeychain::disable_user_interaction)
        .transpose()?;
    ensure!(
        !SecKeychain::user_interaction_allowed()?,
        "Could not disable Keychain prompts"
    );
    operation()
}

pub fn with_key<T>(provider: &str, consume: impl FnOnce(&str) -> Result<T>) -> Result<Option<T>> {
    #[cfg(target_os = "macos")]
    {
        let key = quiet_keychain(|| with_entry(&entry(provider)?, |k| Ok(Secret::new(k.to_owned()))))
            .context("Keychain access unavailable. Run /unlock once in fixo-rs -i, or use /connect for a session key.")?;
        key.map(|k| consume(&k)).transpose()
    }
    #[cfg(not(target_os = "macos"))]
    with_entry(&entry(provider)?, consume)
}

/// Explicit interactive action only. Automatic reads must use with_key.
pub fn unlock_key(provider: &str) -> Result<Option<Secret>> {
    #[cfg(target_os = "macos")]
    let _guard = KEYCHAIN
        .lock()
        .map_err(|_| anyhow::anyhow!("Keychain unavailable"))?;
    with_entry(&entry(provider)?, |key| Ok(Secret::new(key.to_owned())))
}

/// v1 JSON can contain several unrelated plaintext credentials. Clear parsed
/// strings as well as the original bytes, including on validation failures.
struct LegacyDocument(Value);
impl LegacyDocument {
    fn load(home: &Path, name: &str) -> Result<Self> {
        let input = read(home, name)?;
        Ok(Self(
            serde_json::from_str(&input).map_err(|_| anyhow::anyhow!("invalid provider file"))?,
        ))
    }
    fn clear(value: &mut Value) {
        match value {
            Value::String(text) => text.zeroize(),
            Value::Array(items) => items.iter_mut().for_each(Self::clear),
            Value::Object(items) => items.values_mut().for_each(Self::clear),
            _ => {}
        }
    }
}
impl Drop for LegacyDocument {
    fn drop(&mut self) {
        Self::clear(&mut self.0)
    }
}

fn metadata(entry: &Value) -> Result<Value> {
    let p = entry
        .get("custom")
        .context("no custom provider definition")?;
    Ok(
        serde_json::json!({"displayName":p["displayName"].as_str().context("missing display name")?,"baseUrl":p["baseUrl"].as_str().context("missing endpoint")?,"openAICompat":p["openAICompat"].as_bool().context("missing protocol")?}),
    )
}
pub fn legacy_profile(home: &Path, provider: &str) -> Result<Value> {
    let legacy = LegacyDocument::load(home, "providers.json")?;
    metadata(&legacy.0[provider])
}
// Preview and import perform identical decoding and endpoint checks. Opening
// the OS vault is strictly a second step, never needed by preview.
fn legacy_key(home: &Path, provider: &str, custom: Option<&Value>) -> Result<Secret> {
    let proxy = provider == "proxy" && custom.is_none();
    let legacy = LegacyDocument::load(
        home,
        if proxy {
            "config.json"
        } else {
            "providers.json"
        },
    )?;
    let doc = &legacy.0;
    let value = if proxy {
        ensure!(
            doc[provider].get("custom").is_none(),
            "custom provider needs explicit configuration"
        );
        ensure!(
            fixo_core::uses_default_proxy(doc),
            "custom proxy key cannot be imported into the built-in proxy account, register the endpoint and use provider login"
        );
        &doc["freellmapi_api_key"]
    } else {
        if let Some(profile) = custom {
            ensure!(
                metadata(&doc[provider])? == *profile,
                "provider definition differs from legacy settings"
            );
        } else {
            ensure!(
                doc[provider].get("custom").is_none(),
                "custom provider needs explicit configuration"
            );
        }
        &doc[provider]["apiKey"]
    };
    let secret = decode(home, value.as_str().context("provider not present")?)?;
    validate_secret(&secret)?;
    Ok(secret)
}
pub fn validate_import(home: &Path, provider: &str, custom: Option<&Value>) -> Result<()> {
    legacy_key(home, provider, custom).map(drop)
}
pub fn import_custom(home: &Path, provider: &str, profile: &Value, account: &str) -> Result<()> {
    let secret = legacy_key(home, provider, Some(profile))?;
    save_entry(&entry(account)?, &secret)
}
pub fn import(home: &Path, provider: &str) -> Result<()> {
    let secret = legacy_key(home, provider, None)?;
    save_entry(&entry(provider)?, &secret)
}
pub fn validate_secret(secret: &str) -> Result<()> {
    ensure!(
        !secret.is_empty()
            && secret.len() <= 8192
            && !secret.chars().any(char::is_whitespace)
            && !secret.chars().any(char::is_control),
        "expected a single nonempty API key up to 8192 bytes"
    );
    Ok(())
}
fn save_entry(vault: &Entry, secret: &str) -> Result<()> {
    validate_secret(secret)?;
    #[cfg(target_os = "macos")]
    let _guard = KEYCHAIN
        .lock()
        .map_err(|_| anyhow::anyhow!("Keychain unavailable"))?;
    match vault.get_password() {
        Ok(current) => {
            ensure!(
                Zeroizing::new(current).as_str() == secret,
                "different credential already exists, refusing to overwrite"
            );
            return Ok(());
        }
        Err(keyring::Error::NoEntry) => {}
        Err(_) => bail!(
            "Cannot access the OS credential store. Unlock it or choose another storage option in /connect."
        ),
    }
    vault
        .set_password(secret)
        .context("could not save credential")?;
    let readback = Zeroizing::new(vault.get_password().context("credential readback failed")?);
    ensure!(readback.as_str() == secret, "credential readback failed");
    Ok(())
}
pub fn save(provider: &str, secret: &str) -> Result<()> {
    save_entry(&entry(provider)?, secret)
}
pub fn login(provider: &str, read: impl FnOnce(&mut String) -> Result<()>) -> Result<()> {
    let mut secret = Zeroizing::new(String::new());
    read(&mut secret)?;
    save_entry(&entry(provider)?, secret.trim())
}
pub fn logout(provider: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let _guard = KEYCHAIN
        .lock()
        .map_err(|_| anyhow::anyhow!("Keychain unavailable"))?;
    match entry(provider)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => bail!("could not delete the v2 credential"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(target_os = "macos")]
    fn quiet_reads_restore_interaction_even_on_errors() -> Result<()> {
        use security_framework::os::macos::keychain::SecKeychain;
        let before = SecKeychain::user_interaction_allowed()?;
        for fail in [false, true] {
            let result = quiet_keychain(|| {
                assert!(!SecKeychain::user_interaction_allowed()?);
                ensure!(!fail, "fixture failure");
                Ok(())
            });
            assert_eq!(result.is_err(), fail);
            assert_eq!(SecKeychain::user_interaction_allowed()?, before);
        }
        Ok(())
    }
    #[test]
    fn inaccessible_vault_never_reports_a_successful_write() -> Result<()> {
        let vault = Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
        let mock = vault
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .ok_or_else(|| anyhow::anyhow!("missing mock"))?;
        mock.set_error(keyring::Error::NoStorageAccess(Box::new(
            std::io::Error::other("locked"),
        )));
        let error = save_entry(&vault, "synthetic-test")
            .err()
            .ok_or_else(|| anyhow::anyhow!("expected unavailable vault"))?;
        assert!(error.to_string().contains("OS credential store"));
        assert!(matches!(vault.get_password(), Err(keyring::Error::NoEntry)));
        Ok(())
    }
    #[test]
    fn credentials_are_verified_and_cannot_be_overwritten() -> Result<()> {
        let vault = Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
        for invalid in ["", " first", "first\nsecond"] {
            assert!(save_entry(&vault, invalid).is_err());
        }
        save_entry(&vault, "fixture")?;
        save_entry(&vault, "fixture")?;
        assert!(save_entry(&vault, "different").is_err());
        assert_eq!(vault.get_password()?, "fixture");
        vault.delete_credential()?;
        assert!(matches!(vault.get_password(), Err(keyring::Error::NoEntry)));
        Ok(())
    }
    #[test]
    fn scoped_vault_reads_isolate_concurrent_consumers_and_propagate_errors() -> Result<()> {
        let first = Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
        let second = Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
        assert_eq!(with_entry(&first, |_| Ok(1))?, None);
        save_entry(&first, "first-fixture")?;
        save_entry(&second, "second-fixture")?;
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|s| -> Result<()> {
            let values = [(&first, "first-fixture"), (&second, "second-fixture")].map(
                |(entry, expected)| {
                    let barrier = &barrier;
                    s.spawn(move || {
                        with_entry(entry, |key| {
                            barrier.wait();
                            Ok(key == expected)
                        })
                    })
                },
            );
            for value in values {
                assert_eq!(
                    value
                        .join()
                        .map_err(|_| anyhow::anyhow!("thread failed"))??,
                    Some(true)
                )
            }
            Ok(())
        })?;
        let error = with_entry::<()>(&first, |_| bail!("consumer failed"))
            .err()
            .context("missing callback failure")?;
        assert_eq!(error.to_string(), "consumer failed");
        first.delete_credential()?;
        assert!(with_entry(&first, |_| Ok(()))?.is_none());
        assert_eq!(with_entry(&second, |k| Ok(k.len()))?, Some(14));
        Ok(())
    }
    #[test]
    fn legacy_round_trip_and_wrong_key() -> Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join(".machine_key");
        fs::write(&path, hex::encode([7; 32]))?;
        let cipher = V1Cipher::new_from_slice(&[7; 32]).map_err(|_| anyhow::anyhow!("key"))?;
        let nonce = [5; 16];
        let result = cipher
            .encrypt(aes_gcm::Nonce::from_slice(&nonce), b"test-value".as_slice())
            .map_err(|_| anyhow::anyhow!("encode"))?;
        let (body, tag) = result.split_at(result.len() - 16);
        let enc = format!(
            "ENC:{}:{}:{}",
            hex::encode(nonce),
            hex::encode(tag),
            hex::encode(body)
        );
        assert_eq!(decode(home.path(), &enc)?.as_str(), "test-value");
        fs::write(
            home.path().join("providers.json"),
            serde_json::json!({"openai":{"apiKey":enc}}).to_string(),
        )?;
        validate_import(home.path(), "openai", None)?;
        let vault = Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default());
        save_entry(&vault, &legacy_key(home.path(), "openai", None)?)?;
        assert_eq!(vault.get_password()?, "test-value");
        fs::write(&path, hex::encode([9; 32]))?;
        assert!(decode(home.path(), &enc).is_err());
        assert!(validate_import(home.path(), "openai", None).is_err());
        assert_eq!(fs::read_to_string(path)?, hex::encode([9; 32]));
        Ok(())
    }
}
