//! What stands after the name of a command.

use super::Command;
use crate::error::{Error, Result};
use crate::support::similar;
use std::str::FromStr;

/// An option of a command: `-p, --port PORT`.
pub(super) struct Opt {
    pub short: &'static str,
    pub long: &'static str,
    /// What its value is called, or nothing if it has none.
    pub value: &'static str,
    pub about: &'static str,
}

/// Arguments that fit the command.
#[derive(Debug, Default)]
pub(super) struct Args {
    /// All, as they were written.
    pub all: Vec<String>,
    /// Those that are no options.
    pub plain: Vec<String>,
    options: Vec<(&'static str, String)>,
    /// `VERSION=x`
    variables: Vec<(String, String)>,
}

impl Args {
    pub fn parse(command: &Command, all: Vec<String>) -> Result<Args> {
        let mut args = Args::default();
        let Some(options) = command.options else { return Ok(Args { all, ..args }) };
        let mistake = |what: String| Error::msg(format!("{what}; see `cargo run -- help {}`", command.name));

        let mut rest = all.iter();
        while let Some(arg) = rest.next() {
            let (name, value) = arg.split_once('=').map_or((arg.as_str(), None), |(name, value)| (name, Some(value.to_string())));
            if let Some(value) = value.clone().filter(|_| command.arguments.contains(&format!("{name}="))) {
                args.variables.push((name.to_string(), value));
                continue;
            }
            if !arg.starts_with('-') || arg.len() == 1 {
                args.plain.push(arg.clone());
                continue;
            }
            let Some(option) = options.iter().find(|option| option.long == name || option.short == name) else {
                // -p3000
                let joined =
                    options.iter().find(|option| !option.value.is_empty() && !arg.starts_with("--") && arg.starts_with(option.short));
                if let Some(option) = joined {
                    args.options.push((option.long, arg[option.short.len()..].to_string()));
                    continue;
                }
                let similar = similar(name, options.iter().map(|option| option.long));
                let similar = similar.map_or(String::new(), |known| format!(", but there is {known}"));
                return Err(mistake(format!("{} has no option {name}{similar}", command.name)));
            };
            let value = match (option.value.is_empty(), value) {
                (true, None) => String::new(),
                (true, Some(_)) => return Err(mistake(format!("{name} has no value"))),
                (false, value) => value.or_else(|| rest.next().cloned()).ok_or_else(|| mistake(format!("{name} needs a value")))?,
            };
            args.options.push((option.long, value));
        }

        let expected: Vec<&str> = command.arguments.split_whitespace().filter(|word| !word.contains('=')).collect();
        let is_open = expected.iter().any(|word| word.contains("..."));
        if let Some(extra) = args.plain.get(expected.len()).filter(|_| !is_open) {
            return Err(mistake(format!("{} doesn't know what to do with {extra:?}", command.name)));
        }
        Ok(Args { all, ..args })
    }

    pub fn has(&self, option: &str) -> bool {
        self.option(option).is_some()
    }

    /// The value of an option, by its long name.
    pub fn option(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|(known, _)| *known == name).map(|(_, value)| value.as_str())
    }

    /// The value of an option that is a number.
    pub fn number<T: FromStr>(&self, name: &str) -> Result<Option<T>> {
        self.option(name).map(|value| as_number(name, value)).transpose()
    }

    /// `VERSION=x`, among the arguments or in the environment.
    pub fn variable(&self, name: &str) -> Option<String> {
        let given = self.variables.iter().rev().find(|(known, _)| known == name).map(|(_, value)| value.clone());
        given.or_else(|| std::env::var(name).ok()).filter(|value| !value.is_empty())
    }

    /// `STEP=2`
    pub fn steps(&self) -> Result<usize> {
        self.variable("STEP").map_or(Ok(1), |value| as_number("STEP", &value))
    }

    /// `VERSION=x`, for commands that can't do without.
    pub fn version(&self) -> Result<String> {
        self.variable("VERSION").ok_or_else(|| Error::msg("which migration? Say VERSION=x; `cargo run -- db:migrate:status` lists them"))
    }
}

fn as_number<T: FromStr>(name: &str, value: &str) -> Result<T> {
    value.parse().map_err(|_| Error::msg(format!("{name}: {value:?} is no number that fits")))
}

#[cfg(test)]
mod tests {
    use super::super::command;
    use super::*;

    fn parse(line: &str) -> Result<Args> {
        let mut words = line.split_whitespace().map(String::from);
        Args::parse(command(&words.next().unwrap()).unwrap(), words.collect())
    }

    #[test]
    fn options_and_variables() {
        for line in ["server -p 80 --binding ::1", "server --port=80 -b=::1", "s -p80 -b::1", "server -p 1 -b ::1 -p 80"] {
            let args = parse(line).unwrap();
            assert_eq!((args.number("--port").unwrap(), args.option("--binding")), (Some(80u16), Some("::1")), "{line}");
        }
        assert_eq!(parse("db:migrate VERSION=0").unwrap().variable("VERSION").as_deref(), Some("0"));
        assert_eq!((parse("db:rollback STEP=3").unwrap().steps().unwrap(), parse("db:rollback").unwrap().steps().unwrap()), (3, 1));
        assert_eq!(parse("jobs:retry 7").unwrap().plain, ["7"]);
        assert!(parse("routes --expanded").unwrap().has("--expanded"));
        assert_eq!(parse("generate model Post --no-fixture").unwrap().all, ["model", "Post", "--no-fixture"]);
    }

    #[test]
    fn mistakes() {
        for (line, message) in [
            ("server --prot 80", "server has no option --prot, but there is --port; see `cargo run -- help server`"),
            ("server -p", "-p needs a value"),
            ("routes --expanded=yes", "--expanded has no value"),
            ("db:migrate 20260101", "db:migrate doesn't know what to do with \"20260101\""),
            ("db:migrate STEP=1", "db:migrate doesn't know what to do with \"STEP=1\""),
            ("jobs:retry 7 8", "doesn't know what to do with \"8\""),
        ] {
            let error = parse(line).unwrap_err().to_string();
            assert!(error.contains(message), "{line}: {error}");
        }
        let error = parse("server -p 70000").unwrap().number::<u16>("--port").unwrap_err().to_string();
        assert_eq!(error, "--port: \"70000\" is no number that fits");
        assert!(parse("db:rollback STEP=all").unwrap().steps().is_err());
        assert!(parse("db:migrate:up").unwrap().version().unwrap_err().to_string().contains("VERSION=x"));
    }
}
