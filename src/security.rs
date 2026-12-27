//! Cryptographic building blocks: `MessageVerifier` (signed messages),
//! `MessageEncryptor` (authenticated encryption), `KeyGenerator`, password hashing
//! (`has_secure_password`), secure token comparison and CSRF tokens.

use crate::error::{Error, Result};
use crate::support::lock;
use crate::support::time::now;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;

type HmacSha256 = Hmac<Sha256>;

/// Derives purpose-specific keys from `secret_key_base` with PBKDF2-HMAC-SHA256,
/// like `ActiveSupport::KeyGenerator`. Derived keys are cached.
pub struct KeyGenerator {
    secret: Vec<u8>,
    iterations: u32,
    cache: Mutex<HashMap<String, [u8; 32]>>,
}

impl KeyGenerator {
    pub fn new(secret: impl AsRef<[u8]>) -> Self {
        KeyGenerator { secret: secret.as_ref().to_vec(), iterations: 1000, cache: Mutex::new(HashMap::new()) }
    }

    /// Derive a 32-byte key for the given salt (e.g. `"encrypted cookie"`).
    pub fn generate_key(&self, salt: &str) -> [u8; 32] {
        if let Some(k) = lock(&self.cache).get(salt) {
            return *k;
        }
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha256>(&self.secret, salt.as_bytes(), self.iterations, &mut key);
        lock(&self.cache).insert(salt.to_string(), key);
        key
    }
}

/// Signs messages so they can't be tampered with (but can be read): `ActiveSupport::MessageVerifier`.
///
/// ```
/// use noolara::security::MessageVerifier;
/// let v = MessageVerifier::new(b"secret");
/// let token = v.generate(&42u32).unwrap();
/// assert_eq!(v.verify::<u32>(&token), Some(42));
/// assert_eq!(v.verify::<u32>(&format!("{token}x")), None);
/// ```
#[derive(Clone)]
pub struct MessageVerifier {
    key: Vec<u8>,
    purpose: String,
}

impl MessageVerifier {
    pub fn new(key: impl AsRef<[u8]>) -> Self {
        MessageVerifier { key: key.as_ref().to_vec(), purpose: String::new() }
    }

    /// A verifier for messages with one purpose: those made for another one are not valid, so
    /// that e.g. a token to unsubscribe can't be used to log in.
    ///
    /// ```
    /// # use noolara::security::MessageVerifier;
    /// let v = MessageVerifier::new(b"secret");
    /// let token = v.for_purpose("unsubscribe").generate(&42u32).unwrap();
    /// assert_eq!(v.for_purpose("unsubscribe").verify::<u32>(&token), Some(42));
    /// assert_eq!(v.for_purpose("login").verify::<u32>(&token), None);
    /// ```
    pub fn for_purpose(&self, purpose: &str) -> Self {
        MessageVerifier { key: self.key.clone(), purpose: purpose.to_string() }
    }

    /// What identifies a text for those who have the key, and tells others nothing about it.
    pub(crate) fn digest(&self, text: &str) -> String {
        MessageVerifier { key: self.key.clone(), purpose: format!("{}\0digest", self.purpose) }.sign(text)
    }

    fn sign(&self, data: &str) -> String {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&self.key).expect("hmac accepts any key length");
        if !self.purpose.is_empty() {
            mac.update(self.purpose.as_bytes());
            mac.update(b"\0");
        }
        mac.update(data.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    /// Serialize and sign a value: `"<base64 json>--<hex hmac>"`.
    pub fn generate<T: Serialize>(&self, value: &T) -> Result<String> {
        let json = serde_json::to_vec(value)?;
        let data = URL_SAFE_NO_PAD.encode(json);
        let sig = self.sign(&data);
        Ok(format!("{data}--{sig}"))
    }

    /// Sign a value that expires at the given time (`None`: never).
    pub fn generate_expiring<T: Serialize>(&self, value: &T, expires_at: impl Into<Option<DateTime<Utc>>>) -> Result<String> {
        self.generate(&expiring(value, expires_at.into())?)
    }

    /// Verify and decode a signed message; `None` if tampered or malformed.
    pub fn verify<T: DeserializeOwned>(&self, message: &str) -> Option<T> {
        let (data, sig) = message.rsplit_once("--")?;
        let expected = self.sign(data);
        if !secure_compare(expected.as_bytes(), sig.as_bytes()) {
            return None;
        }
        let json = URL_SAFE_NO_PAD.decode(data).ok()?;
        serde_json::from_slice(&json).ok()
    }

    /// Verify a message produced by [`MessageVerifier::generate_expiring`].
    pub fn verify_expiring<T: DeserializeOwned>(&self, message: &str) -> Option<T> {
        unexpired(self.verify(message)?)
    }
}

/// A value together with the time at which it expires.
fn expiring<T: Serialize>(value: &T, expires_at: Option<DateTime<Utc>>) -> Result<Value> {
    Ok(json!({ "v": serde_json::to_value(value)?, "exp": expires_at.map(|time| time.timestamp()) }))
}

fn unexpired<T: DeserializeOwned>(mut envelope: Value) -> Option<T> {
    let expired = match envelope.get("exp")? {
        Value::Null => false,
        time => now().timestamp() > time.as_i64()?,
    };
    if expired { None } else { serde_json::from_value(envelope.get_mut("v")?.take()).ok() }
}

/// Encrypts and authenticates messages with AES-256-GCM: `ActiveSupport::MessageEncryptor`.
///
/// ```
/// use noolara::security::MessageEncryptor;
/// let e = MessageEncryptor::new([7u8; 32]);
/// let token = e.encrypt_and_sign(&"secret data").unwrap();
/// assert_eq!(e.decrypt_and_verify::<String>(&token).as_deref(), Some("secret data"));
/// ```
#[derive(Clone)]
pub struct MessageEncryptor {
    cipher: Aes256Gcm,
    purpose: String,
}

impl MessageEncryptor {
    pub fn new(key: [u8; 32]) -> Self {
        MessageEncryptor { cipher: Aes256Gcm::new(&key.into()), purpose: String::new() }
    }

    /// An encryptor for messages with one purpose: it can't decrypt those made for another one.
    pub fn for_purpose(&self, purpose: &str) -> Self {
        MessageEncryptor { cipher: self.cipher.clone(), purpose: purpose.to_string() }
    }

    /// Build from a hex-encoded 32-byte key (as stored in `config/master.key`).
    pub fn from_hex_key(hex_key: &str) -> Result<Self> {
        let bytes = hex::decode(hex_key.trim()).map_err(|e| Error::Config(format!("invalid key: {e}")))?;
        let key: [u8; 32] = bytes.try_into().map_err(|_| Error::Config("key must be 32 bytes (64 hex chars)".into()))?;
        Ok(Self::new(key))
    }

    pub fn encrypt_bytes(&self, plaintext: &[u8]) -> Result<String> {
        let mut nonce = [0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        self.encrypt_with(plaintext, nonce)
    }

    /// The same message each time that a text is encrypted, so that it can be compared. The nonce
    /// depends on the text, because no two texts may have the same one.
    pub(crate) fn encrypt_deterministically(&self, plaintext: &[u8], nonce_key: &[u8]) -> Result<String> {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(nonce_key).expect("hmac accepts any key length");
        mac.update(plaintext);
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&mac.finalize().into_bytes()[..12]);
        self.encrypt_with(plaintext, nonce)
    }

    fn encrypt_with(&self, plaintext: &[u8], nonce: [u8; 12]) -> Result<String> {
        let payload = Payload { msg: plaintext, aad: self.purpose.as_bytes() };
        let ct = self.cipher.encrypt(Nonce::from_slice(&nonce), payload).map_err(|_| Error::msg("encryption failed"))?;
        Ok(format!("{}--{}", STANDARD.encode(ct), STANDARD.encode(nonce)))
    }

    pub fn decrypt_bytes(&self, message: &str) -> Option<Vec<u8>> {
        let (ct, nonce) = message.trim().split_once("--")?;
        let ct = STANDARD.decode(ct).ok()?;
        let nonce = STANDARD.decode(nonce).ok()?;
        if nonce.len() != 12 {
            return None;
        }
        self.cipher.decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: self.purpose.as_bytes() }).ok()
    }

    pub fn encrypt_and_sign<T: Serialize>(&self, value: &T) -> Result<String> {
        self.encrypt_bytes(&serde_json::to_vec(value)?)
    }

    pub fn decrypt_and_verify<T: DeserializeOwned>(&self, message: &str) -> Option<T> {
        serde_json::from_slice(&self.decrypt_bytes(message)?).ok()
    }

    /// Encrypt a value that expires at the given time (`None`: never).
    pub fn encrypt_expiring<T: Serialize>(&self, value: &T, expires_at: impl Into<Option<DateTime<Utc>>>) -> Result<String> {
        self.encrypt_and_sign(&expiring(value, expires_at.into())?)
    }

    /// Decrypt a message produced by [`MessageEncryptor::encrypt_expiring`].
    pub fn decrypt_expiring<T: DeserializeOwned>(&self, message: &str) -> Option<T> {
        self.decrypt_with_expiry(message).map(|(value, _)| value)
    }

    /// The same, together with the time at which it expires.
    pub(crate) fn decrypt_with_expiry<T: DeserializeOwned>(&self, message: &str) -> Option<(T, Option<DateTime<Utc>>)> {
        let envelope: Value = self.decrypt_and_verify(message)?;
        let expires_at = envelope.get("exp")?.as_i64().and_then(|time| DateTime::from_timestamp(time, 0));
        Some((unexpired(envelope)?, expires_at))
    }
}

/// Constant-time comparison (`ActiveSupport::SecurityUtils.secure_compare`).
pub fn secure_compare(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// SHA-256 hex digest.
pub fn sha256_hex(data: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(data.as_ref()))
}

/// Generate a new random secret (`rails secret`): 64 random bytes, hex-encoded.
pub fn generate_secret() -> String {
    crate::support::secure_random_hex(64)
}

/// Password hashing with Argon2id, the engine behind `has_secure_password`.
pub mod password {
    use super::*;
    use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng};
    use argon2::{Algorithm, Argon2, Params, Version};
    use std::sync::atomic::{AtomicBool, Ordering};

    static MIN_COST: AtomicBool = AtomicBool::new(false);

    /// Hash with as little effort as possible from now on, so that tests are fast
    /// (`ActiveModel::SecurePassword.min_cost`). Applications do so in the test environment.
    pub fn set_min_cost(on: bool) {
        MIN_COST.store(on, Ordering::Relaxed);
    }

    fn hasher() -> Argon2<'static> {
        if MIN_COST.load(Ordering::Relaxed)
            && let Ok(params) = Params::new(Params::MIN_M_COST, Params::MIN_T_COST, Params::MIN_P_COST, None)
        {
            return Argon2::new(Algorithm::default(), Version::default(), params);
        }
        Argon2::default()
    }

    /// Hash a password into a PHC string suitable for a `password_digest` column.
    pub fn hash(password: &str) -> Result<String> {
        let salt = SaltString::generate(&mut OsRng);
        hasher()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| Error::msg(format!("password hashing failed: {e}")))
    }

    /// Check a password against a digest produced by [`hash`].
    pub fn verify(password: &str, digest: &str) -> bool {
        match PasswordHash::new(digest) {
            Ok(parsed) => Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok(),
            Err(_) => false,
        }
    }
}

/// Cross-site request forgery protection tokens. Tokens handed to forms are masked
/// with a one-time pad (like Rails) so they differ on every render (BREACH mitigation).
pub mod csrf {
    use super::*;

    /// A new random session token.
    pub fn new_token() -> String {
        crate::support::secure_random_urlsafe(32)
    }

    /// Mask the session token for embedding in a page.
    pub fn mask(token: &str) -> String {
        let raw = URL_SAFE_NO_PAD.decode(token).unwrap_or_default();
        let mut pad = vec![0u8; raw.len()];
        rand::rngs::OsRng.fill_bytes(&mut pad);
        let encrypted: Vec<u8> = raw.iter().zip(&pad).map(|(a, b)| a ^ b).collect();
        let mut out = pad;
        out.extend(encrypted);
        URL_SAFE_NO_PAD.encode(out)
    }

    /// Check a token submitted by the client (masked or unmasked) against the session token.
    pub fn verify(session_token: &str, submitted: &str) -> bool {
        let Ok(raw) = URL_SAFE_NO_PAD.decode(session_token) else { return false };
        let Ok(sub) = URL_SAFE_NO_PAD.decode(submitted.trim()) else { return false };
        if sub.len() == raw.len() {
            return secure_compare(&sub, &raw);
        }
        if sub.len() == raw.len() * 2 {
            let (pad, enc) = sub.split_at(raw.len());
            let unmasked: Vec<u8> = pad.iter().zip(enc).map(|(a, b)| a ^ b).collect();
            return secure_compare(&unmasked, &raw);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifier_and_encryptor() {
        let kg = KeyGenerator::new("secret_key_base");
        let key = kg.generate_key("signed cookie");
        assert_eq!(key, kg.generate_key("signed cookie"));
        assert_ne!(key, kg.generate_key("encrypted cookie"));
        let v = MessageVerifier::new(key);
        let msg = v.generate(&serde_json::json!({"user_id": 1})).unwrap();
        assert_eq!(v.verify::<serde_json::Value>(&msg).unwrap()["user_id"], 1);
        let bad = msg.replace("--", "x--");
        assert!(v.verify::<serde_json::Value>(&bad).is_none());
        let exp = v.generate_expiring(&"reset", chrono::Utc::now() - chrono::Duration::seconds(5)).unwrap();
        assert!(v.verify_expiring::<String>(&exp).is_none());

        let e = MessageEncryptor::new(kg.generate_key("encrypted cookie"));
        let token = e.encrypt_and_sign(&vec![1, 2, 3]).unwrap();
        assert_eq!(e.decrypt_and_verify::<Vec<i32>>(&token), Some(vec![1, 2, 3]));
        assert!(MessageEncryptor::new([1; 32]).decrypt_and_verify::<Vec<i32>>(&token).is_none());

        let (theme, session) = (e.for_purpose("cookie.theme"), e.for_purpose("cookie.session"));
        let token = theme.encrypt_expiring(&"dark", None).unwrap();
        assert_eq!(theme.decrypt_expiring::<String>(&token).as_deref(), Some("dark"));
        assert_eq!(session.decrypt_expiring::<String>(&token), None, "made for another purpose");
        let expired = theme.encrypt_expiring(&"dark", Utc::now() - chrono::Duration::seconds(5)).unwrap();
        assert_eq!(theme.decrypt_expiring::<String>(&expired), None);
        let plain = theme.encrypt_and_sign(&json!({"v": "dark"})).unwrap();
        assert_eq!(theme.decrypt_expiring::<String>(&plain), None, "no expiry date");
    }

    #[test]
    fn passwords_and_csrf() {
        let digest = password::hash("hunter22").unwrap();
        assert!(password::verify("hunter22", &digest));
        assert!(!password::verify("wrong", &digest));
        let t = csrf::new_token();
        let masked = csrf::mask(&t);
        assert_ne!(masked, csrf::mask(&t));
        assert!(csrf::verify(&t, &masked));
        assert!(csrf::verify(&t, &t));
        assert!(!csrf::verify(&t, &csrf::new_token()));
    }
}
