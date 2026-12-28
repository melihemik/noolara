//! What an app can say, in all of its languages.

use super::I18n;
use crate::app::{Content, Root};
use crate::config::Config;
use crate::error::{Error, Result};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard};
use std::time::SystemTime;

/// Adds translations in code, see [`Application::i18n`](crate::app::Application::i18n).
pub(crate) type Setup = Box<dyn Fn(&mut I18n) + Send + Sync>;

/// The translations of an app. With `views.reload`, they change with the files in `config/locales`.
pub(crate) struct Translations {
    /// Those of the app come last, so that they can say something else than those of engines.
    sources: Vec<Source>,
    reload: bool,
    default_locale: String,
    available_locales: Vec<String>,
    latest: RwLock<Latest>,
}

/// The files and closures of the app, or of an engine.
struct Source {
    root: Root,
    setup: Vec<Setup>,
}

impl Source {
    /// Its files, to see whether they have changed.
    fn files(&self) -> Vec<File> {
        let file = |name: String| self.root.find(&name).map(|content| (name, size_of(&content), content.modified()));
        self.root.list().into_iter().filter_map(file).collect()
    }
}

/// What was in the files when they were read.
struct Latest {
    i18n: Arc<I18n>,
    files: Vec<File>,
    /// Why the files as they are now can't be read. The translations are those from before.
    mistake: Option<String>,
}

/// A file, its size, and when it was changed.
type File = (String, u64, Option<SystemTime>);

fn size_of(content: &Content) -> u64 {
    match content {
        Content::File(path) => path.metadata().map_or(0, |metadata| metadata.len()),
        Content::BuiltIn(content) => content.len() as u64,
    }
}

impl Translations {
    /// Translations from these directories, each with closures that add others. The last one has the
    /// last word.
    pub fn new(config: &Config, sources: Vec<(Root, Vec<Setup>)>) -> Result<Self> {
        let latest = Latest { i18n: Arc::new(I18n::new(&config.i18n.default_locale)), files: Vec::new(), mistake: None };
        let mut translations = Translations {
            sources: sources.into_iter().map(|(root, setup)| Source { root, setup }).collect(),
            reload: config.views.reload,
            default_locale: config.i18n.default_locale.clone(),
            available_locales: config.i18n.available_locales.clone(),
            latest: RwLock::new(latest),
        };
        let latest = Latest { files: translations.files(), i18n: Arc::new(translations.read()?), mistake: None };
        translations.latest = RwLock::new(latest);
        Ok(translations)
    }

    fn files(&self) -> Vec<File> {
        self.sources.iter().flat_map(Source::files).collect()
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
        let files = self.files();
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
        for source in &self.sources {
            i18n.load(&source.root)?;
            source.setup.iter().for_each(|setup| setup(&mut i18n));
        }
        Ok(i18n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Files;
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
            Translations::new(&config, vec![(Root::Dir(config.path("config/locales")), vec![setup])])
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

    #[test]
    fn those_of_engines_come_first() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("config/locales")).unwrap();
        std::fs::write(dir.path().join("config/locales/en.yml"), "en:\n  b: app file\n  c: app file\n  d: app file\n").unwrap();
        let mut config = Config::defaults(Environment::Development);
        config.root = dir.path().into();
        let setup = |keys: &'static [&'static str], text: &'static str| -> Setup {
            Box::new(move |i18n| keys.iter().for_each(|key| i18n.add_translations("en", serde_json::json!({ *key: text }))))
        };
        let files = Files::embedded(&[("config/locales/en.yml", b"en:\n  a: engine file\n  b: engine file\n")]);
        let engine = (files.root("config/locales"), vec![setup(&["c"], "engine code")]);
        let own = (Root::Dir(config.path("config/locales")), vec![setup(&["d"], "app code")]);
        let translations = Translations::new(&config, vec![engine, own]).unwrap();
        translations.refresh().unwrap();
        let all = ["a", "b", "c", "d"].map(|key| translations.get().t("en", key, &[]));
        assert_eq!(all, ["engine file", "app file", "app file", "app code"]);
    }
}
