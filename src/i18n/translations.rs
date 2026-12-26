//! What an app can say, in all of its languages.

use super::I18n;
use crate::config::Config;
use crate::error::{Error, Result};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard};
use std::time::SystemTime;

/// Adds translations in code, see [`Application::i18n`](crate::app::Application::i18n).
pub(crate) type Setup = Box<dyn Fn(&mut I18n) + Send + Sync>;

/// The translations of an app. With `views.reload`, they change with the files in `config/locales`.
pub(crate) struct Translations {
    dir: PathBuf,
    reload: bool,
    default_locale: String,
    available_locales: Vec<String>,
    setup: Vec<Setup>,
    latest: RwLock<Latest>,
}

/// What was in the files when they were read.
struct Latest {
    i18n: Arc<I18n>,
    files: Vec<File>,
    /// Why the files as they are now can't be read. The translations are those from before.
    mistake: Option<String>,
}

/// A file, its size, and when it was changed.
type File = (PathBuf, u64, Option<SystemTime>);

impl Translations {
    pub fn new(config: &Config, setup: Vec<Setup>) -> Result<Self> {
        let latest = Latest { i18n: Arc::new(I18n::new(&config.i18n.default_locale)), files: Vec::new(), mistake: None };
        let mut translations = Translations {
            dir: config.path("config/locales"),
            reload: config.views.reload,
            default_locale: config.i18n.default_locale.clone(),
            available_locales: config.i18n.available_locales.clone(),
            setup,
            latest: RwLock::new(latest),
        };
        let latest = Latest { files: files_in(&translations.dir), i18n: Arc::new(translations.read()?), mistake: None };
        translations.latest = RwLock::new(latest);
        Ok(translations)
    }

    /// The translations as they are now.
    pub fn get(&self) -> Arc<I18n> {
        self.latest().i18n.clone()
    }

    fn latest(&self) -> RwLockReadGuard<'_, Latest> {
        self.latest.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Read the files again if they have changed. As long as there is a mistake in one of them,
    /// this is an error, and nothing else changes.
    pub fn refresh(&self) -> Result<()> {
        if !self.reload {
            return Ok(());
        }
        let files = files_in(&self.dir);
        if self.latest().files != files {
            let read = self.read();
            let mut latest = self.latest.write().unwrap_or_else(PoisonError::into_inner);
            latest.files = files;
            latest.mistake = match read {
                Ok(i18n) => {
                    latest.i18n = Arc::new(i18n);
                    None
                }
                Err(Error::Config(mistake)) => Some(mistake),
                Err(e) => Some(e.to_string()),
            };
            if let Some(mistake) = &latest.mistake {
                log::warn!("The translations are still those from before, because of a mistake in {mistake}");
            }
        }
        self.latest().mistake.clone().map_or(Ok(()), |mistake| Err(Error::Config(mistake)))
    }

    fn read(&self) -> Result<I18n> {
        let mut i18n = I18n::new(&self.default_locale);
        i18n.set_available_locales(self.available_locales.clone());
        i18n.load_dir(&self.dir)?;
        for setup in &self.setup {
            setup(&mut i18n);
        }
        Ok(i18n)
    }
}

/// All files in a directory and the ones in it.
fn files_in(dir: &Path) -> Vec<File> {
    let mut files = Vec::new();
    for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()) {
        match path.metadata() {
            Ok(metadata) if metadata.is_dir() => files.extend(files_in(&path)),
            metadata => {
                let (size, time) = (metadata.as_ref().map_or(0, Metadata::len), metadata.and_then(|metadata| metadata.modified()).ok());
                files.push((path, size, time));
            }
        }
    }
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Environment;

    #[test]
    fn files_that_change() {
        let dir = tempfile::tempdir().unwrap();
        let write = |file: &str, text: &str| {
            let path = dir.path().join("config/locales").join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let new = |env| {
            let mut config = Config::defaults(env);
            config.root = dir.path().into();
            let setup: Setup = Box::new(|i18n| i18n.add_translations("en", serde_json::json!({ "own": "always there" })));
            Translations::new(&config, vec![setup])
        };
        let say = |translations: &Translations, key: &str| translations.get().t("en", key, &[]);

        write("en.yml", "en:\n  hello: Hi\n  bye: Bye\n");
        let (translations, in_production) = (new(Environment::Development).unwrap(), new(Environment::Production).unwrap());
        let before = translations.get();
        translations.refresh().unwrap();
        assert!(Arc::ptr_eq(&before, &translations.get()), "nothing has changed");

        write("en.yml", "en:\n  hello: Good morning\n");
        write("posts/en.toml", "[en]\ntitle = \"Posts\"\n");
        translations.refresh().unwrap();
        assert_eq!((say(&translations, "hello"), say(&translations, "title")), ("Good morning".into(), "Posts".into()));
        assert_eq!((say(&translations, "bye"), say(&translations, "own")), ("translation missing: en.bye".into(), "always there".into()));

        write("posts/en.toml", "[en]\ntitle = Posts\n");
        for _ in 0..2 {
            let mistake = translations.refresh().unwrap_err().to_string();
            assert!(mistake.contains("posts/en.toml"), "{mistake}");
        }
        assert_eq!(say(&translations, "title"), "Posts", "from before the mistake");
        assert!(new(Environment::Development).is_err());

        std::fs::remove_file(dir.path().join("config/locales/posts/en.toml")).unwrap();
        translations.refresh().unwrap();
        assert_eq!(say(&translations, "title"), "translation missing: en.title");

        in_production.refresh().unwrap();
        assert_eq!(say(&in_production, "hello"), "Hi");
    }
}
