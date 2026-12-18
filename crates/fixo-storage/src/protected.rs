//! Optional local vault. The passphrase and decrypted key never enter preferences.
use crate::{
    Store,
    credentials::{Secret, validate_secret},
};
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use anyhow::{Context, Result, ensure};
use ring::{
    pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use std::num::NonZeroU32;
use zeroize::Zeroizing;

// Version 1 fixes the KDF parameters. Header = version, 16-byte salt, 12-byte nonce.
const HEADER: usize = 29;
fn cipher(salt: &[u8], passphrase: &str) -> Result<Aes256Gcm> {
    let mut key = Zeroizing::new([0u8; 32]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(600_000).context("invalid iteration count")?,
        salt,
        passphrase.as_bytes(),
        key.as_mut(),
    );
    Ok(Aes256Gcm::new((&*key).into()))
}
fn record(account: &str) -> String {
    format!("protected:v1:{account}")
}
impl Store {
    pub fn has_protected(&self, account: &str) -> Result<bool> {
        Ok(!self.preference(&record(account))?.is_null())
    }
    pub fn protect(&self, account: &str, secret: &str, passphrase: &str) -> Result<()> {
        validate_secret(secret)?;
        ensure!(
            passphrase.chars().count() >= 12 && passphrase != secret,
            "Choose a separate passphrase of at least 12 characters."
        );
        let name = record(account);
        let mut data = vec![1u8; HEADER];
        SystemRandom::new()
            .fill(&mut data[1..])
            .ok()
            .context("Unable to generate vault salt")?;
        let encrypted = cipher(&data[1..17], passphrase)?
            .encrypt(
                Nonce::from_slice(&data[17..]),
                Payload {
                    msg: secret.as_bytes(),
                    aad: name.as_bytes(),
                },
            )
            .ok()
            .context("Unable to encrypt key")?;
        data.extend(encrypted);
        let encoded = serde_json::to_string(&hex::encode(data))?;
        ensure!(
            self.db.execute(
                "INSERT OR IGNORE INTO preferences(name,value) VALUES(?,?)",
                [&name, &encoded]
            )? == 1,
            "Encrypted key already exists. Use /unlock or forget the local key first."
        );
        Ok(())
    }
    pub fn unlock(&self, account: &str, passphrase: &str) -> Result<Secret> {
        let name = record(account);
        let value = self.preference(&name)?;
        let data = hex::decode(value.as_str().context("No encrypted key. Use /connect.")?)
            .context("Invalid encrypted key")?;
        ensure!(
            data.len() > HEADER + 16 && data[0] == 1,
            "Invalid encrypted key"
        );
        let bytes = Zeroizing::new(
            cipher(&data[1..17], passphrase)?
                .decrypt(
                    Nonce::from_slice(&data[17..HEADER]),
                    Payload {
                        msg: &data[HEADER..],
                        aad: name.as_bytes(),
                    },
                )
                .ok()
                .context("Incorrect passphrase or damaged key. Try /unlock again.")?,
        );
        let secret = Secret::new(std::str::from_utf8(&bytes)?.to_owned());
        validate_secret(&secret)?;
        Ok(secret)
    }
    pub fn remove_protected(&self, account: &str) -> Result<()> {
        ensure!(
            self.db
                .execute("DELETE FROM preferences WHERE name=?", [record(account)])?
                == 1,
            "No encrypted key for this provider"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted_keys_persist_and_fail_closed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let key = "this-is-a-test-key";
        let pass = "sample phrase for tests";
        let db = Store::open(dir.path())?;
        assert!(db.protect("a", key, key).is_err());
        db.protect("a", key, pass)?;
        drop(db);
        let db = Store::open(dir.path())?;
        assert!(db.has_protected("a")?);
        assert!(db.protect("a", "replacement", pass).is_err());
        assert!(db.unlock("a", "wrong").is_err());
        assert!(db.unlock("a", pass)?.as_str() == key);
        let value = db.preference(&record("a"))?;
        assert!(!value.to_string().contains(key));
        db.set_preference(&record("b"), &value)?;
        assert!(db.unlock("b", pass).is_err());
        let mut data = hex::decode(value.as_str().context("missing blob")?)?;
        data[HEADER] ^= 1;
        db.set_preference(&record("a"), &serde_json::json!(hex::encode(data)))?;
        assert!(db.unlock("a", pass).is_err());
        db.remove_protected("a")?;
        assert!(!db.has_protected("a")?);
        Ok(())
    }
}
