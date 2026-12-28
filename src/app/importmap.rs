//! JavaScript modules that browsers load without a build step (`importmap-rails`).
//!
//! `import "controllers/hello_controller"` works for every file in `app/javascript`. The names
//! `@hotwired/turbo-rails`, `@hotwired/stimulus`, `@hotwired/stimulus-loading`,
//! `@rails/actioncable`, `@rails/activestorage`, `trix` and `@rails/actiontext` stand for what
//! comes with the framework. Others are listed in `config/importmap.toml`:
//!
//! ```toml
//! "lodash" = "lodash.js"                                    # in vendor/javascript
//! "chart.js" = "https://cdn.jsdelivr.net/npm/chart.js@4/+esm"
//! "editor" = { to = "editor.js", preload = false }          # not before it is needed
//! "controllers/map_controller" = { preload = false }
//! ```
//!
//! An engine has both as well. Its modules are called `shop/application`, for example.

use super::assets::Assets;
use super::engine::Installed;
use super::files::Root;
use crate::config::Config;
use crate::error::{Error, Result};
use std::collections::BTreeSet;
use std::sync::OnceLock;

const PINS: &str = "importmap.toml";

const BUILT_IN: [(&str, &str); 8] = [
    ("@hotwired/turbo-rails", "turbo.js"),
    ("@hotwired/turbo", "turbo.js"),
    ("@hotwired/stimulus", "stimulus.js"),
    ("@hotwired/stimulus-loading", "stimulus-loading.js"),
    ("@rails/actioncable", "actioncable.js"),
    ("@rails/activestorage", "activestorage.js"),
    ("trix", "trix.js"),
    ("@rails/actiontext", "actiontext.js"),
];

/// A module that scripts can import.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Module {
    pub name: String,
    pub url: String,
    /// The engine that it belongs to, if any.
    pub engine: Option<String>,
    /// Whose pages should load it before they get to the script that imports it: those of the app
    /// (`None`) or of an engine.
    preloaded_by: BTreeSet<Option<String>>,
}

impl Module {
    /// Whether pages of the app, or those of this engine, should load it early.
    pub fn is_preloaded_by(&self, engine: Option<&str>) -> bool {
        self.preloaded_by.iter().any(|other| other.as_deref() == engine)
    }
}

/// An entry of `config/importmap.toml`.
#[derive(Debug, Clone, PartialEq)]
struct Pin {
    name: String,
    to: Option<String>,
    preload: bool,
}

/// What the app or one of its engines adds to the modules.
struct Part {
    engine: Option<String>,
    /// `app/javascript`
    scripts: Root,
    /// Where `importmap.toml` is.
    config: Root,
}

pub(crate) struct ImportMap {
    /// The app comes last, and has the last word.
    parts: Vec<Part>,
    reload: bool,
    modules: OnceLock<Vec<Module>>,
}

impl ImportMap {
    /// Fails if there is a mistake in `config/importmap.toml`.
    pub fn new(config: &Config, engines: &[Installed]) -> Result<Self> {
        let part = |engine: &Installed| Part {
            engine: Some(engine.name.clone()),
            scripts: engine.files.root("app/javascript"),
            config: engine.files.root("config"),
        };
        let own = Part { engine: None, scripts: Root::Dir(config.path("app/javascript")), config: Root::Dir(config.path("config")) };
        let parts: Vec<Part> = engines.iter().map(part).chain([own]).collect();
        for part in &parts {
            part.pins()?;
        }
        Ok(ImportMap { parts, reload: config.views.reload, modules: OnceLock::new() })
    }

    pub fn modules(&self, assets: &Assets) -> Vec<Module> {
        if self.reload { self.list(assets) } else { self.modules.get_or_init(|| self.list(assets)).clone() }
    }

    fn list(&self, assets: &Assets) -> Vec<Module> {
        let module = |name: &str, file: &str, engine: Option<String>| Module {
            name: name.to_string(),
            url: assets.path(file),
            engine,
            preloaded_by: BTreeSet::new(),
        };
        let mut modules: Vec<Module> = BUILT_IN.iter().map(|(name, file)| module(name, file, None)).collect();
        for part in &self.parts {
            let mut sources = String::new();
            for file in part.scripts.list().iter().filter(|file| file.ends_with(".js")) {
                let source = part.scripts.find(file).and_then(|script| script.read_text().ok());
                sources.push_str(&source.unwrap_or_default());
                let path = file.trim_end_matches(".js");
                let name = path.strip_suffix("/index").unwrap_or(path);
                if modules.iter().all(|module| module.name != name) {
                    modules.push(module(name, file, part.engine.clone()));
                }
                // The app can have its own version of a script of an engine, which is still for that.
                for own in modules.iter_mut().filter(|module| module.name == name && module.engine == part.engine) {
                    own.preloaded_by.insert(part.engine.clone());
                }
            }
            // Only those that are used are loaded early.
            let is_used = |name: &str| ['"', '\''].iter().any(|quote| sources.contains(&format!("{quote}{name}{quote}")));
            for module in modules[..BUILT_IN.len()].iter_mut().filter(|module| is_used(&module.name)) {
                module.preloaded_by.insert(part.engine.clone());
            }
        }
        for part in &self.parts {
            part.pin(&mut modules, assets);
        }
        modules
    }
}

impl Part {
    /// `the engine shop: config/importmap.toml`
    fn file(&self) -> String {
        self.engine.iter().map(|engine| format!("the engine {engine}: ")).collect::<String>() + "config/" + PINS
    }

    fn pins(&self) -> Result<Vec<Pin>> {
        let Some(file) = self.config.find(PINS) else { return Ok(Vec::new()) };
        let source = file.read_text().map_err(|e| e.to_string());
        source.and_then(|source| parse(&source)).map_err(|e| Error::Config(format!("{}: {e}", self.file())))
    }

    /// Change the modules, or add some, as the file says.
    fn pin(&self, modules: &mut Vec<Module>, assets: &Assets) {
        let pins = self.pins().unwrap_or_else(|e| {
            log::error!("{e}");
            Vec::new()
        });
        for Pin { name, to, preload } in pins {
            let url = to.map(|to| assets.path(&to));
            let known = modules.iter().position(|module| module.name == name);
            let module = match (known, url) {
                (Some(known), url) => {
                    let module = &mut modules[known];
                    module.url = url.unwrap_or_else(|| module.url.clone());
                    module
                }
                (None, Some(url)) => {
                    modules.push(Module { name, url, engine: self.engine.clone(), preloaded_by: BTreeSet::new() });
                    modules.last_mut().expect("just added")
                }
                (None, None) => {
                    log::error!("{}: there is no module {name:?}, and it doesn't say what it stands for", self.file());
                    continue;
                }
            };
            match preload {
                true => drop(module.preloaded_by.insert(self.engine.clone())),
                // What the app says is for all.
                false if self.engine.is_none() => module.preloaded_by.clear(),
                false => drop(module.preloaded_by.remove(&self.engine)),
            }
        }
    }
}

fn parse(source: &str) -> std::result::Result<Vec<Pin>, String> {
    let table: toml::Table = toml::from_str(source).map_err(|e| e.to_string())?;
    let pin = |(name, value): (String, toml::Value)| {
        let explained = |message: &str| format!("{name:?} {message}, such as \"{name}.js\" or {{ to = \"{name}.js\", preload = false }}");
        match value {
            toml::Value::String(to) => Ok(Pin { name, to: Some(to), preload: true }),
            toml::Value::Table(options) => {
                if let Some(other) = options.keys().find(|key| !["to", "preload"].contains(&key.as_str())) {
                    return Err(format!("{name:?} has no option {other:?}. Names with a dot need quotes: \"{name}.{other}\""));
                }
                let to = options.get("to").map(|to| to.as_str().map(String::from).ok_or_else(|| explained("needs a file or URL")));
                let preload = options.get("preload").map(|yes| yes.as_bool().ok_or_else(|| explained("is preloaded or not")));
                Ok(Pin { to: to.transpose()?, preload: preload.transpose()?.unwrap_or(true), name })
            }
            _ => Err(explained("needs a file or URL")),
        }
    };
    table.into_iter().map(pin).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Files;
    use crate::config::Environment;

    fn found(modules: &[Module]) -> Vec<(&str, &str, bool)> {
        modules.iter().map(|m| (m.name.as_str(), m.url.split('?').next().unwrap(), m.is_preloaded_by(None))).collect()
    }

    #[test]
    fn modules() {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["app/javascript/controllers/admin", "vendor/javascript", "config"] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        let write = |file: &str, content: &str| std::fs::write(dir.path().join(file), content).unwrap();
        write("app/javascript/application.js", "import \"@hotwired/turbo-rails\"\nimport 'controllers'");
        write("app/javascript/controllers/index.js", "");
        write("app/javascript/controllers/admin/map_controller.js", "");
        write("app/javascript/README.md", "");
        write("vendor/javascript/lodash.js", "");
        write(
            "config/importmap.toml",
            "\"lodash\" = \"lodash.js\"\n\"chart.js\" = \"https://cdn.com/chart.js\"\n\"controllers/admin/map_controller\" = { preload = false }\n\
             \"@hotwired/stimulus\" = \"https://cdn.com/stimulus.js\"\nmissing = { preload = true }",
        );
        let mut config = Config::defaults(Environment::Production);
        config.root = dir.path().to_path_buf();
        let modules = ImportMap::new(&config, &[]).unwrap().modules(&Assets::new(&config, &[]));
        assert_eq!(
            found(&modules),
            [
                ("@hotwired/turbo-rails", "/assets/turbo.js", true),
                ("@hotwired/turbo", "/assets/turbo.js", false),
                ("@hotwired/stimulus", "https://cdn.com/stimulus.js", true),
                ("@hotwired/stimulus-loading", "/assets/stimulus-loading.js", false),
                ("@rails/actioncable", "/assets/actioncable.js", false),
                ("@rails/activestorage", "/assets/activestorage.js", false),
                ("trix", "/assets/trix.js", false),
                ("@rails/actiontext", "/assets/actiontext.js", false),
                ("application", "/assets/application.js", true),
                ("controllers/admin/map_controller", "/assets/controllers/admin/map_controller.js", false),
                ("controllers", "/assets/controllers/index.js", true),
                ("chart.js", "https://cdn.com/chart.js", true),
                ("lodash", "/assets/lodash.js", true),
            ]
        );
        assert!(modules.iter().filter(|m| m.url.starts_with('/')).all(|m| m.url.contains("?v=")));
    }

    #[test]
    fn modules_of_engines() {
        let engines = [
            Installed::new(
                "shop",
                Files::embedded(&[
                    ("app/javascript/shop/application.js", b"import \"@hotwired/stimulus\"; import \"shop/controllers\"; import \"chart\""),
                    ("app/javascript/shop/controllers/index.js", b""),
                    ("app/javascript/shop/map.js", b""),
                    ("vendor/javascript/chart.js", b""),
                    ("config/importmap.toml", b"\"chart\" = \"chart.js\"\n\"shop/map\" = { preload = false }"),
                ]),
            ),
            Installed::new("blog", Files::embedded(&[("app/javascript/blog/application.js", b"")])),
        ];
        let dir = tempfile::tempdir().unwrap();
        for sub in ["app/javascript/shop/controllers", "config"] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        std::fs::write(dir.path().join("app/javascript/application.js"), "import '@hotwired/turbo-rails'").unwrap();
        std::fs::write(dir.path().join("app/javascript/shop/controllers/index.js"), "// another version").unwrap();
        let mut config = Config::defaults(Environment::Production);
        config.root = dir.path().to_path_buf();
        let modules = || ImportMap::new(&config, &engines).unwrap().modules(&Assets::new(&config, &engines));

        let all = modules();
        assert_eq!(
            found(&all)[BUILT_IN.len()..],
            [
                ("shop/application", "/assets/shop/application.js", false),
                ("shop/controllers", "/assets/shop/controllers/index.js", false),
                ("shop/map", "/assets/shop/map.js", false),
                ("blog/application", "/assets/blog/application.js", false),
                ("application", "/assets/application.js", true),
                ("chart", "/assets/chart.js", false),
            ]
        );
        let own = Assets::new(&config, &[]).path("shop/controllers/index.js");
        assert_eq!(all.iter().find(|m| m.name == "shop/controllers").unwrap().url, own, "that of the app");
        let preloaded = |modules: &[Module], engine| -> Vec<String> {
            modules.iter().filter(|m| m.is_preloaded_by(engine)).map(|m| m.name.clone()).collect()
        };
        assert_eq!(preloaded(&all, None), ["@hotwired/turbo-rails", "application"]);
        assert_eq!(preloaded(&all, Some("shop")), ["@hotwired/stimulus", "shop/application", "shop/controllers", "chart"]);
        assert_eq!(preloaded(&all, Some("blog")), ["blog/application"]);

        // The app has the last word.
        let pins = "\"chart\" = { to = \"https://cdn.com/chart.js\", preload = false }\n\"shop/map\" = { preload = true }";
        std::fs::write(dir.path().join("config/importmap.toml"), pins).unwrap();
        let all = modules();
        assert!(found(&all).contains(&("chart", "https://cdn.com/chart.js", false)));
        assert_eq!(preloaded(&all, None), ["@hotwired/turbo-rails", "shop/map", "application"]);
        assert_eq!(preloaded(&all, Some("shop")), ["@hotwired/stimulus", "shop/application", "shop/controllers"]);

        let mistaken = [Installed::new("shop", Files::embedded(&[("config/importmap.toml", b"chart = 1")]))];
        let error = ImportMap::new(&config, &mistaken).err().unwrap().to_string();
        assert!(error.contains("the engine shop: config/importmap.toml: \"chart\" needs a file or URL"), "{error}");
    }

    #[test]
    fn mistakes() {
        for (source, expected) in [
            ("chart.js = \"chart.js\"", "need quotes: \"chart.js\""),
            ("chart = 1", "needs a file or URL"),
            ("chart = { to = 1 }", "needs a file or URL"),
            ("chart = { preload = \"no\" }", "is preloaded or not"),
            ("chart", "TOML"),
        ] {
            let error = parse(source).unwrap_err();
            assert!(error.contains(expected), "{source}: {error}");
        }
    }
}
