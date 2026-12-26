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

use super::assets::Assets;
use crate::config::Config;
use crate::error::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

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
    /// Whether browsers should load it before they get to the script that imports it.
    pub preload: bool,
}

/// An entry of `config/importmap.toml`.
#[derive(Debug, Clone, PartialEq)]
struct Pin {
    name: String,
    to: Option<String>,
    preload: bool,
}

pub(crate) struct ImportMap {
    file: PathBuf,
    dir: PathBuf,
    reload: bool,
    modules: OnceLock<Vec<Module>>,
}

impl ImportMap {
    /// Fails if there is a mistake in `config/importmap.toml`.
    pub fn new(config: &Config) -> Result<Self> {
        let file = config.path("config/importmap.toml");
        pins(&file)?;
        Ok(ImportMap { file, dir: config.path("app/javascript"), reload: config.views.reload, modules: OnceLock::new() })
    }

    pub fn modules(&self, assets: &Assets) -> Vec<Module> {
        if self.reload { self.list(assets) } else { self.modules.get_or_init(|| self.list(assets)).clone() }
    }

    fn list(&self, assets: &Assets) -> Vec<Module> {
        let mut sources = String::new();
        let mut own = Vec::new();
        list_modules(&self.dir, "", &mut |file| {
            sources.push_str(&std::fs::read_to_string(self.dir.join(file)).unwrap_or_default());
            let path = file.trim_end_matches(".js");
            let name = path.strip_suffix("/index").unwrap_or(path);
            own.push(Module { name: name.to_string(), url: assets.path(file), preload: true });
        });
        // Only what the app uses is loaded early.
        let is_used = |name: &str| ['"', '\''].iter().any(|quote| sources.contains(&format!("{quote}{name}{quote}")));
        let built_in =
            BUILT_IN.iter().map(|(name, file)| Module { name: name.to_string(), url: assets.path(file), preload: is_used(name) });
        let mut modules: Vec<Module> = built_in.chain(own).collect();

        let pins = pins(&self.file).unwrap_or_else(|e| {
            log::error!("{e}");
            Vec::new()
        });
        for pin in pins {
            let url = pin.to.map(|to| assets.path(&to));
            match (modules.iter_mut().find(|module| module.name == pin.name), url) {
                (Some(module), url) => {
                    module.url = url.unwrap_or_else(|| module.url.clone());
                    module.preload = pin.preload;
                }
                (None, Some(url)) => modules.push(Module { name: pin.name, url, preload: pin.preload }),
                (None, None) => {
                    log::error!("config/importmap.toml: there is no module {:?}, and it doesn't say what it stands for", pin.name)
                }
            }
        }
        modules
    }
}

/// All scripts in a directory: `controllers/hello_controller.js`.
fn list_modules(dir: &Path, prefix: &str, each: &mut impl FnMut(&str)) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()).collect();
    entries.sort();
    for path in entries {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue };
        if path.is_dir() {
            list_modules(&path, &format!("{prefix}{name}/"), each);
        } else if name.ends_with(".js") {
            each(&format!("{prefix}{name}"));
        }
    }
}

fn pins(file: &Path) -> Result<Vec<Pin>> {
    let source = match std::fs::read_to_string(file) {
        Ok(source) => source,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::Config(format!("{}: {e}", file.display()))),
    };
    parse(&source).map_err(|e| Error::Config(format!("config/importmap.toml: {e}")))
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
    use crate::config::Environment;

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
        let modules = ImportMap::new(&config).unwrap().modules(&Assets::new(&config));
        let found: Vec<_> = modules.iter().map(|m| (m.name.as_str(), m.url.split('?').next().unwrap(), m.preload)).collect();
        assert_eq!(
            found,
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
