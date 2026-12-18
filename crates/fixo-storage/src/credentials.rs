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
use zeroize::Zeroizing;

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
    let parts: Vec<_> = body.split(':').collect();
    ensure!(
        parts.len() == 3 && parts[0].len() == 32 && parts[1].len() == 32,
        "invalid legacy credential"
    );
    let nonce = hex::decode(parts[0])?;
    let mut ciphertext = hex::decode(parts[2])?;
    ciphertext.extend(hex::decode(parts[1])?);
    let key = Zeroizing::new(hex::decode(read(home, ".machine_key")?.trim())?);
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
pub fn get(provider: &str) -> Result<Option<String>> {
    match entry(provider)?.get_password() {
        Ok(key) => Ok(Some(key)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => bail!("OS credential store unavailable, use FIXO_API_KEY"),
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
    let doc: Value =
        serde_json::from_str(&read(home, "providers.json")?).context("invalid provider file")?;
    metadata(&doc[provider])
}
pub fn import_custom(home: &Path, provider: &str, profile: &Value, account: &str) -> Result<()> {
    let doc: Value =
        serde_json::from_str(&read(home, "providers.json")?).context("invalid provider file")?;
    ensure!(
        metadata(&doc[provider])? == *profile,
        "provider definition differs from legacy settings"
    );
    save_key(home, &doc[provider]["apiKey"], account)
}
pub fn import(home: &Path, provider: &str) -> Result<()> {
    let proxy = provider == "proxy";
    let input = read(
        home,
        if proxy {
            "config.json"
        } else {
            "providers.json"
        },
    )?;
    let doc: Value = serde_json::from_str(&input).context("invalid provider file")?;
    let value = if proxy {
        ensure!(
            fixo_core::uses_default_proxy(&doc),
            "custom proxy key cannot be imported into the built-in proxy account, register the endpoint and use provider login"
        );
        &doc["freellmapi_api_key"]
    } else {
        &doc[provider]["apiKey"]
    };
    ensure!(
        doc[provider].get("custom").is_none(),
        "custom provider needs explicit configuration"
    );
    save_key(home, value, provider)
}
fn save_key(home: &Path, value: &Value, provider: &str) -> Result<()> {
    let secret = decode(home, value.as_str().context("provider not present")?)?;
    save_entry(&entry(provider)?, &secret)
}
fn save_entry(vault: &Entry, secret: &str) -> Result<()> {
    ensure!(
        !secret.is_empty()
            && secret.len() <= 8192
            && !secret.chars().any(char::is_whitespace)
            && !secret.chars().any(char::is_control),
        "expected a single nonempty API key up to 8192 bytes"
    );
    match vault.get_password() {
        Ok(current) => {
            ensure!(
                Zeroizing::new(current).as_str() == secret,
                "different credential already exists, refusing to overwrite"
            );
            return Ok(());
        }
        Err(keyring::Error::NoEntry) => {}
        Err(_) => bail!("OS credential store unavailable, use FIXO_API_KEY"),
    }
    vault
        .set_password(secret)
        .context("could not save credential")?;
    let readback = Zeroizing::new(vault.get_password().context("credential readback failed")?);
    ensure!(readback.as_str() == secret, "credential readback failed");
    Ok(())
}
pub fn login(provider: &str, read: impl FnOnce(&mut String) -> Result<()>) -> Result<()> {
    let mut secret = Zeroizing::new(String::new());
    read(&mut secret)?;
    save_entry(&entry(provider)?, secret.trim())
}
pub fn logout(provider: &str) -> Result<()> {
    match entry(provider)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => bail!("could not delete the v2 credential"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
        fs::write(&path, hex::encode([9; 32]))?;
        assert!(decode(home.path(), &enc).is_err());
        assert_eq!(fs::read_to_string(path)?, hex::encode([9; 32]));
        Ok(())
    }
}
