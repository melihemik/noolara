//! Secrets in the repository, but encrypted.

use super::Environment;
use crate::app::{Content, Files};
use crate::error::{Error, Result};
use crate::security::MessageEncryptor;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Encrypted credentials: `config/credentials.toml.enc`, unlocked by `config/master.key` or the
/// `NOOLARA_MASTER_KEY` environment variable. An environment can have its own in
/// `config/credentials/<environment>.toml.enc`, with the key next to it.
pub struct Credentials {
    root: PathBuf,
    pub content_path: PathBuf,
    pub key_path: PathBuf,
    /// Those in the program, which count as long as there is no file.
    built_in: Option<Content>,
}

impl Credentials {
    /// The credentials for an environment: its own if it has some, and the shared ones otherwise.
    pub fn new(root: &Path, env: Environment) -> Self {
        Self::find(root, env, &Files::default())
    }

    /// The same for a program that may contain them.
    pub(crate) fn find(root: &Path, env: Environment, files: &Files) -> Self {
        let own = Self::only_for(root, env).or_in(files);
        if own.content_path.exists() || own.built_in.is_some() { own } else { Self::shared(root).or_in(files) }
    }

    /// Those that all environments without their own use.
    pub fn shared(root: &Path) -> Self {
        Self::at(root, "config/credentials.toml.enc", "config/master.key")
    }

    /// Those of one environment, whether they exist or not.
    pub fn only_for(root: &Path, env: Environment) -> Self {
        Self::at(root, &format!("config/credentials/{env}.toml.enc"), &format!("config/credentials/{env}.key"))
    }

    fn at(root: &Path, content: &str, key: &str) -> Self {
        Credentials { root: root.to_path_buf(), content_path: root.join(content), key_path: root.join(key), built_in: None }
    }

    /// Take them from the program if there is no file.
    pub(crate) fn or_in(mut self, files: &Files) -> Self {
        let name = self.content_path.strip_prefix(&self.root).ok().and_then(Path::to_str);
        self.built_in = name.and_then(|name| files.root("").find(name));
        self
    }

    fn content(&self) -> Result<Option<String>> {
        match &self.built_in {
            _ if self.content_path.exists() => Ok(Some(std::fs::read_to_string(&self.content_path)?)),
            Some(content) => Ok(Some(content.read_text()?)),
            None => Ok(None),
        }
    }

    fn key(&self) -> Result<Option<String>> {
        match std::env::var("NOOLARA_MASTER_KEY") {
            Ok(key) if !key.trim().is_empty() => Ok(Some(key.trim().to_string())),
            _ if self.key_path.exists() => Ok(Some(std::fs::read_to_string(&self.key_path)?.trim().to_string())),
            _ => Ok(None),
        }
    }

    /// Decrypt the credentials (None when there is no credentials file).
    pub fn read(&self) -> Result<Option<toml::Value>> {
        let Some(plain) = self.read_plaintext()? else { return Ok(None) };
        toml::from_str(&plain).map(Some).map_err(|e| Error::Config(format!("{}: {e}", self.content_path.display())))
    }

    /// Decrypted TOML text.
    pub fn read_plaintext(&self) -> Result<Option<String>> {
        let Some(content) = self.content()? else { return Ok(None) };
        let file = self.content_path.display();
        let missing = || Error::Config(format!("{file} needs {} or NOOLARA_MASTER_KEY", self.key_path.display()));
        let encryptor = MessageEncryptor::from_hex_key(&self.key()?.ok_or_else(missing)?)?;
        let decrypted = encryptor.decrypt_bytes(content.trim());
        let decrypted = decrypted.ok_or_else(|| Error::Config(format!("the master key doesn't fit {file}")))?;
        String::from_utf8(decrypted).map(Some).map_err(|e| Error::Config(e.to_string()))
    }

    /// Encrypt and write TOML text, creating a master key if needed.
    pub fn write_plaintext(&self, toml_text: &str) -> Result<()> {
        toml::from_str::<toml::Value>(toml_text).map_err(|e| Error::Config(format!("invalid TOML: {e}")))?;
        let key = match self.key()? {
            Some(key) => key,
            None if self.content_path.exists() => {
                return Err(Error::Config(format!("{} is missing", self.key_path.display())));
            }
            None => self.create_key()?,
        };
        let encrypted = MessageEncryptor::from_hex_key(&key)?.encrypt_bytes(toml_text.as_bytes())?;
        if let Some(dir) = self.content_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Ok(std::fs::write(&self.content_path, encrypted)?)
    }

    fn create_key(&self) -> Result<String> {
        let key = crate::support::secure_random_hex(32);
        write_secret(&self.key_path, &key)?;
        self.ignore_key()?;
        Ok(key)
    }

    /// Whoever has the key can read everything, so it must not get into the repository.
    fn ignore_key(&self) -> Result<()> {
        let gitignore = self.root.join(".gitignore");
        let Ok(mut rules) = std::fs::read_to_string(&gitignore) else { return Ok(()) };
        let Ok(key) = self.key_path.strip_prefix(&self.root) else { return Ok(()) };
        let rule = format!("/{}", key.display());
        let covers = |line: &str| line == rule || line == "*.key" || line == "/config/credentials/*.key" && rule != "/config/master.key";
        if !rules.lines().any(|line| covers(line.trim())) {
            if !rules.is_empty() && !rules.ends_with('\n') {
                rules.push('\n');
            }
            rules.push_str(&format!("{rule}\n"));
            std::fs::write(&gitignore, rules)?;
        }
        Ok(())
    }
}

/// Write a file that only its owner can read.
pub(super) fn write_secret(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(content.as_bytes())
}
