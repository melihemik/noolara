//! Commands about secrets.

use super::args::{Args, Opt};
use super::opt;
use crate::config::{Config, Credentials, Environment};
use crate::error::{Error, Result};
use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) const OPTIONS: &[Opt] =
    &[opt("-e", "--environment", "NAME", "Those of this environment, in config/credentials, instead of the shared ones")];

/// Those of the environment that was asked for, and the ones in use otherwise.
fn credentials(config: &Config, args: &Args) -> Credentials {
    match args.option("--environment") {
        Some(name) => Credentials::only_for(&config.root, Environment::parse(name)).or_in(&config.files),
        None => Credentials::find(&config.root, config.env, &config.files),
    }
}

fn missing(credentials: &Credentials) -> Error {
    Error::msg(format!("there is no {} yet; `cargo run -- credentials:edit` makes one", credentials.content_path.display()))
}

pub(super) fn secret(_: &Config, _: &Args) -> Result<()> {
    println!("{}", crate::security::generate_secret());
    Ok(())
}

/// A key for encrypted attributes, and where it belongs.
pub(super) fn encryption(config: &Config, _: &Args) -> Result<()> {
    println!("Add this to the credentials with `cargo run -- credentials:edit`, and keep a copy of it in a safe place:\n");
    println!("[encryption]\nkey = \"{}\"", crate::support::secure_random_hex(32));
    if !config.encryption.key.is_empty() {
        println!("\nThere is a key already. Move it to `previous_keys = [\"…\"]`, or nothing that was written with it can be read again.");
    }
    Ok(())
}

pub(super) fn show(config: &Config, args: &Args) -> Result<()> {
    let credentials = credentials(config, args);
    println!("{}", credentials.read_plaintext()?.ok_or_else(|| missing(&credentials))?.trim_end());
    Ok(())
}

pub(super) fn fetch(config: &Config, args: &Args) -> Result<()> {
    let credentials = credentials(config, args);
    let name = args.plain.first().ok_or_else(|| Error::msg("which one? For example: credentials:fetch aws.access_key_id"))?;
    println!("{}", find(&credentials.read()?.ok_or_else(|| missing(&credentials))?, name)?);
    Ok(())
}

/// `aws.access_key_id`
fn find(all: &toml::Value, name: &str) -> Result<String> {
    let found = name.split('.').try_fold(all, |table, key| table.get(key));
    match found.ok_or_else(|| Error::msg(format!("the credentials have no {name}")))? {
        toml::Value::String(text) => Ok(text.clone()),
        value @ toml::Value::Table(_) => Ok(toml::to_string(value).map_err(|e| Error::Config(e.to_string()))?.trim_end().to_string()),
        value => Ok(value.to_string()),
    }
}

/// A directory that nobody else can read, and that is gone in the end.
struct Private(PathBuf);

impl Private {
    fn new() -> Result<Private> {
        let dir = Private(std::env::temp_dir().join(format!("noolara-{}", crate::support::secure_random_hex(8))));
        #[allow(unused_mut)]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir.0)?;
        Ok(dir)
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn edit(config: &Config, args: &Args) -> Result<()> {
    let credentials = credentials(config, args);
    let before = credentials.read_plaintext()?;
    let dir = Private::new()?;
    let path = dir.0.join("credentials.toml");
    std::fs::write(&path, before.clone().unwrap_or_else(template))?;
    loop {
        open_editor(&path)?;
        let after = std::fs::read_to_string(&path)?;
        if before.as_ref() == Some(&after) {
            println!("Nothing has changed.");
            return Ok(());
        }
        match credentials.write_plaintext(&after) {
            Ok(()) => break,
            // Better than to do all of it again.
            Err(e) if std::io::stdin().is_terminal() => {
                eprintln!("error: {e}\nPress Enter to go on editing, or Ctrl-D to give up.");
                if std::io::stdin().lock().read_line(&mut String::new())? == 0 {
                    return Err(Error::msg("nothing was saved"));
                }
            }
            Err(e) => return Err(e),
        }
    }
    let name = |path: &Path| path.strip_prefix(&config.root).unwrap_or(path).display().to_string();
    println!("{} is encrypted and saved.", name(&credentials.content_path));
    if before.is_none() {
        println!("Its key is in {}: keep it, but not in the repository.", name(&credentials.key_path));
    }
    Ok(())
}

fn template() -> String {
    format!(
        "# These take precedence over the settings in config: a table here has the name that it has there.\n\
         secret_key_base = \"{}\"\n\n\
         # [mailer.smtp]\n# password = \"...\"\n",
        crate::security::generate_secret()
    )
}

/// `$VISUAL` and `$EDITOR` can have arguments: `code --wait`.
fn open_editor(path: &Path) -> Result<()> {
    let editor = ["VISUAL", "EDITOR"].iter().find_map(|name| std::env::var(name).ok().filter(|editor| !editor.trim().is_empty()));
    let editor = editor.unwrap_or_else(|| "vi".into());
    let mut words = editor.split_whitespace();
    let status = Command::new(words.next().unwrap_or("vi")).args(words).arg(path).status();
    let status = status.map_err(|e| Error::msg(format!("can't start {editor}: {e}; EDITOR says which program to use")))?;
    if status.success() { Ok(()) } else { Err(Error::msg(format!("{editor} ended with {status}, so nothing was saved"))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_credentials() {
        let all: toml::Value = toml::from_str("key = 'x'\nport = 25\n[aws]\nid = 'a\"b'\nregions = ['eu']").unwrap();
        let find = |name: &str| find(&all, name).map_err(|e| e.to_string());
        assert_eq!((find("key").unwrap(), find("port").unwrap(), find("aws.id").unwrap()), ("x".into(), "25".into(), "a\"b".into()));
        assert_eq!((find("aws.regions").unwrap(), find("aws").unwrap()), ("[\"eu\"]".into(), "id = 'a\"b'\nregions = [\"eu\"]".into()));
        assert_eq!(find("aws.secret").unwrap_err(), "the credentials have no aws.secret");
        assert!(find("key.of.text").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn secrets_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Private::new().unwrap();
        let path = dir.0.clone();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::write(path.join("credentials.toml"), "x").unwrap();
        drop(dir);
        assert!(!path.exists());
    }
}
