//! Attributes that only the application can read (`ActiveRecord::Encryption`).
//!
//! ```
//! use noolara::prelude::*;
//!
//! #[derive(Model, Debug, Clone, Default)]
//! struct Patient {
//!     id: Id,
//!     #[encrypts(deterministic)]
//!     #[normalizes(strip, downcase)]
//!     #[validates(uniqueness)]
//!     email: String,
//!     #[encrypts]
//!     history: Option<String>,
//! }
//! impl Model for Patient {}
//! ```
//!
//! The program works with the values, while the database has something like `enc:r:3q2+7w…`.
//! Whoever gets hold of a backup learns nothing from it.
//!
//! * `#[encrypts]` turns the same value into something different every time. The database can't
//!   even tell which rows are alike, so there is no way to find any by it.
//! * `#[encrypts(deterministic)]` always turns it into the same. So records can be found by it
//!   (`find_by`, `where_eq`, `where_in`), and it can be unique and have an index.
//!
//! Other conditions, sorting and computing by such a column are errors, because the database has
//! nothing to go by. SQL of your own (`filter`, `db.fetch_all`) isn't checked, and deals with what
//! is stored.
//!
//! The column has to be a `text`, whatever the type of the field is, and can't get its value from
//! a default in the database. A `string` has room for up to 150 bytes.
//!
//! Requests are logged with their parameters. Names of those that nobody should read there belong
//! into `filter_parameters` of the section `[security]`.
//!
//! # Keys
//!
//! `cargo run -- db:encryption:init` makes up a key, which belongs into the
//! [credentials](crate::config::Credentials):
//!
//! ```toml
//! [encryption]
//! key = "…"
//! ```
//!
//! Without the key nobody can read the data again, so keep a copy of it somewhere else. To replace
//! it, move the old one to `previous_keys = ["…"]`: rows are read and found with all of them, and
//! written with the new one. [`Record::encrypt`](super::Record::encrypt) does that for a row that
//! would not be saved otherwise:
//!
//! ```no_run
//! # use noolara::prelude::*;
//! # #[derive(Model, Debug, Clone, Default)] struct Patient { id: Id, #[encrypts] history: Option<String> }
//! # impl Model for Patient {}
//! # async fn rotate(db: &Db) -> Result<()> {
//! Patient::query().find_each(db, |patient| async move { patient.encrypt(db).await }).await
//! # }
//! ```
//!
//! # What was there before
//!
//! With `support_unencrypted_data = true` in `[encryption]`, values that aren't encrypted are read
//! and found, too, until they are saved or `encrypt` is called for their record. That's how a column
//! that has data already gets its `#[encrypts]`. In tests it's the default, because fixtures get
//! into the database as they are written.
//!
//! A [`Db`](super::Db) without an application gets its keys from
//! [`Db::encrypt_with`](super::Db::encrypt_with).

use super::value::Value;
use crate::error::{Error, Result};
use crate::security::{KeyGenerator, MessageEncryptor};
use serde::{Serialize, Serializer};
use std::fmt;
use std::sync::{Arc, LazyLock};

const RANDOM: &str = "enc:r:";
const DETERMINISTIC: &str = "enc:d:";

/// The keys for [encrypted attributes](self).
#[derive(Clone)]
pub struct Encryption {
    /// The first one is for writing, all of them are for reading.
    keys: Vec<Arc<DerivedLater>>,
    supports_unencrypted: bool,
}

/// It takes a while, and most applications don't encrypt anything.
type DerivedLater = LazyLock<Keys, Box<dyn FnOnce() -> Keys + Send>>;

struct Keys {
    random: MessageEncryptor,
    deterministic: MessageEncryptor,
    /// Makes nonces of texts.
    nonces: [u8; 32],
}

impl Keys {
    fn new(key: &str) -> Self {
        let generator = KeyGenerator::new(key);
        let encryptor = |purpose: &str| MessageEncryptor::new(generator.generate_key(purpose));
        Keys {
            random: encryptor("encrypted attribute"),
            deterministic: encryptor("deterministic attribute"),
            nonces: generator.generate_key("deterministic attribute nonce"),
        }
    }
}

impl Encryption {
    /// With a key that nobody can guess, such as one from `db:encryption:init`.
    pub fn new(key: &str) -> Result<Self> {
        Ok(Encryption { keys: vec![Self::keys(key)?], supports_unencrypted: false })
    }

    /// A key that was used before.
    pub fn with_previous_key(mut self, key: &str) -> Result<Self> {
        self.keys.push(Self::keys(key)?);
        Ok(self)
    }

    /// Read and find values that aren't encrypted, too.
    pub fn support_unencrypted_data(mut self, supports: bool) -> Self {
        self.supports_unencrypted = supports;
        self
    }

    fn keys(key: &str) -> Result<Arc<DerivedLater>> {
        let key = key.trim().to_string();
        if key.len() < 32 {
            return Err(Error::Config("the key for encrypted attributes is too short: `db:encryption:init` makes one up".into()));
        }
        Ok(Arc::new(LazyLock::new(Box::new(move || Keys::new(&key)))))
    }

    /// In how many ways the same text may have been written.
    pub(crate) fn ways(&self) -> usize {
        self.keys.len() + usize::from(self.supports_unencrypted)
    }

    fn encrypt(&self, secret: &Secret) -> Result<Value> {
        let text = match &*secret.value {
            Value::Null => return Ok(Value::Null),
            Value::Bytes(bytes) => bytes.clone(),
            value => value.to_string().into_bytes(),
        };
        let Some(keys) = self.keys.get(secret.way) else { return Ok(value_of(text)) };
        Ok(Value::Text(if secret.is_deterministic {
            format!("{DETERMINISTIC}{}", keys.deterministic.encrypt_deterministically(&text, &keys.nonces)?)
        } else {
            format!("{RANDOM}{}", keys.random.encrypt_bytes(&text)?)
        }))
    }

    /// The parameters of a statement as the database gets them.
    pub(crate) fn encrypt_all(&self, params: &[Value]) -> Result<Vec<Value>> {
        let encrypt = |value: &Value| match value {
            Value::Secret(secret) => self.encrypt(secret),
            other => Ok(other.clone()),
        };
        params.iter().map(encrypt).collect()
    }

    pub(crate) fn decrypt(&self, value: Value) -> Result<Value> {
        let Value::Text(text) = &value else { return Ok(value) };
        type Choose = fn(&Keys) -> &MessageEncryptor;
        let marks: [(&str, Choose); 2] = [(RANDOM, |keys| &keys.random), (DETERMINISTIC, |keys| &keys.deterministic)];
        let Some((message, encryptor)) = marks.iter().find_map(|(mark, choose)| Some((text.strip_prefix(mark)?, choose))) else {
            return if self.supports_unencrypted {
                Ok(value)
            } else {
                Err(Error::msg("it isn't encrypted, and encryption.support_unencrypted_data is off"))
            };
        };
        let decrypted = self.keys.iter().find_map(|keys| encryptor(keys).decrypt_bytes(message));
        decrypted.map(value_of).ok_or_else(|| Error::msg("it can't be decrypted: none of the keys fits, or somebody has changed it"))
    }
}

impl fmt::Debug for Encryption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encryption").field("keys", &self.keys.len()).field("supports_unencrypted", &self.supports_unencrypted).finish()
    }
}

/// Fields make of a text what they need, as those of a form do.
fn value_of(text: Vec<u8>) -> Value {
    String::from_utf8(text).map_or_else(|error| Value::Bytes(error.into_bytes()), Value::Text)
}

/// A value that must not get into the database as it is. It's encrypted when the statement is sent.
#[derive(Clone, PartialEq)]
pub struct Secret {
    value: Box<Value>,
    is_deterministic: bool,
    /// Which of the ways to write it is meant. The first one is the current one.
    way: usize,
}

impl Secret {
    /// All values that a row may have for this one.
    pub(crate) fn in_all_ways(&self, ways: usize) -> impl Iterator<Item = Value> {
        (0..ways.max(1)).map(|way| Value::Secret(Secret { way, ..self.clone() }))
    }

    pub(crate) fn value(&self) -> &Value {
        &self.value
    }
}

/// What is printed ends up in a log.
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[ENCRYPTED]")
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// The encrypted columns of a table, and whether that's deterministic.
pub(crate) type Encrypted = &'static [(&'static str, bool)];

/// Whether a column is encrypted deterministically, if it's encrypted.
pub(crate) fn is_deterministic(encrypted: Encrypted, column: &str) -> Option<bool> {
    encrypted.iter().find(|(name, _)| *name == column).map(|(_, is_deterministic)| *is_deterministic)
}

/// The value of a column for a statement: a secret if the column is encrypted.
pub(crate) fn conceal(encrypted: Encrypted, column: &str, value: Value) -> Value {
    match is_deterministic(encrypted, column) {
        Some(is_deterministic) => Value::Secret(Secret { value: Box::new(value), is_deterministic, way: 0 }),
        None => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210";

    fn secret(value: impl Into<Value>, is_deterministic: bool) -> Secret {
        Secret { value: Box::new(value.into()), is_deterministic, way: 0 }
    }

    #[test]
    fn there_and_back() {
        let encryption = Encryption::new(KEY).unwrap();
        for is_deterministic in [false, true] {
            for value in [Value::from("Çok gizli"), "".into(), Value::Bytes(vec![255, 0, 1])] {
                let encrypted = encryption.encrypt(&secret(value.clone(), is_deterministic)).unwrap();
                assert!(!encrypted.to_string().contains("gizli"));
                assert_eq!(encryption.decrypt(encrypted).unwrap(), value);
            }
        }
        assert_eq!(encryption.decrypt(encryption.encrypt(&secret(42, false)).unwrap()).unwrap(), Value::from("42"));
        assert_eq!(encryption.decrypt(Value::Null).unwrap(), Value::Null);
        assert!(Encryption::new("short").is_err());
        assert_eq!(
            format!("{:?} {encryption:?}", Value::Secret(secret("x", true))),
            "Secret([ENCRYPTED]) Encryption { keys: 1, supports_unencrypted: false }"
        );
    }

    #[test]
    fn what_can_be_compared() {
        let encryption = Encryption::new(KEY).unwrap();
        let encrypt = |text: &str, is_deterministic| encryption.encrypt(&secret(text, is_deterministic)).unwrap();
        assert_eq!(encrypt("ada", true), encrypt("ada", true));
        assert_ne!(encrypt("ada", true), encrypt("Ada", true));
        assert_ne!(encrypt("ada", false), encrypt("ada", false));
        assert!(encrypt(&"x".repeat(150), true).to_string().len() <= 255, "a string has room for it");
    }

    #[test]
    fn other_keys() {
        let (old, other) = (Encryption::new(OTHER).unwrap(), Encryption::new(KEY).unwrap());
        let encrypted = old.encrypt(&secret("ada", true)).unwrap();
        assert!(other.decrypt(encrypted.clone()).unwrap_err().to_string().contains("none of the keys fits"));
        assert!(other.decrypt("ada".into()).unwrap_err().to_string().contains("it isn't encrypted"));

        let new = other.with_previous_key(OTHER).unwrap().support_unencrypted_data(true);
        assert_eq!(new.decrypt(encrypted.clone()).unwrap(), Value::from("ada"));
        assert_eq!(new.decrypt("ada".into()).unwrap(), Value::from("ada"));
        let ways = new.encrypt_all(&secret("ada", true).in_all_ways(new.ways()).collect::<Vec<_>>()).unwrap();
        assert!(ways.len() == 3 && ways[0] != ways[1]);
        assert_eq!(ways[1..], [encrypted, "ada".into()]);
    }
}
