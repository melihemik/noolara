//! Development, test, production, or an environment of your own.

use crate::support::lock;
use std::collections::BTreeSet;
use std::sync::Mutex;

/// The running environment (`NOOLARA_ENV`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Environment {
    Development,
    Test,
    Production,
    /// Any other one, such as `staging`. It starts with the settings of production.
    Other(&'static str),
}

impl Environment {
    /// Read `NOOLARA_ENV` (falls back to `APP_ENV`, then development).
    pub fn current() -> Environment {
        Environment::current_or(Environment::Development)
    }

    /// The same with another one if nobody has said which.
    pub(crate) fn current_or(usual: Environment) -> Environment {
        let variable = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
        variable("NOOLARA_ENV").or_else(|| variable("APP_ENV")).map_or(usual, |name| Environment::parse(&name))
    }

    /// ```
    /// use noolara::config::Environment;
    /// assert_eq!(Environment::parse("prod"), Environment::Production);
    /// assert_eq!(Environment::parse("staging").as_str(), "staging");
    /// assert_eq!(Environment::parse(""), Environment::Development);
    /// ```
    pub fn parse(name: &str) -> Environment {
        // The name becomes part of file names.
        let name: String = name.to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')).collect();
        match name.as_str() {
            "" | "development" | "dev" => Environment::Development,
            "test" => Environment::Test,
            "production" | "prod" => Environment::Production,
            _ => Environment::Other(interned(name)),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Environment::Development => "development",
            Environment::Test => "test",
            Environment::Production => "production",
            Environment::Other(name) => name,
        }
    }

    pub fn is_development(&self) -> bool {
        *self == Environment::Development
    }

    pub fn is_test(&self) -> bool {
        *self == Environment::Test
    }

    pub fn is_production(&self) -> bool {
        *self == Environment::Production
    }

    /// Development or test: on the machine of a developer, not where others can reach it
    /// (`Rails.env.local?`).
    pub fn is_local(&self) -> bool {
        self.is_development() || self.is_test()
    }
}

/// Every name is kept once, for as long as the program runs.
fn interned(name: String) -> &'static str {
    static NAMES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut names = lock(&NAMES);
    if let Some(known) = names.get(name.as_str()) {
        return known;
    }
    let name: &'static str = Box::leak(name.into_boxed_str());
    names.insert(name);
    name
}

impl std::fmt::Display for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
