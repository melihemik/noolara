//! Stylesheets, scripts and images (Propshaft's role).

use super::engine::Installed;
use super::files::{Content, Files, Root, relative};
use crate::config::{AssetsConfig, Config};
use crate::security::sha256_hex;
use crate::support::lock;
use percent_encoding::percent_decode_str;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

/// What comes with the framework: Turbo, Stimulus, Action Cable, Active Storage, and Trix with
/// Action Text. A file of the app with the same name is used instead.
const BUILT_IN: &[(&str, &[u8])] = &[
    ("turbo.js", include_bytes!("../assets/turbo.js")),
    ("stimulus.js", include_bytes!("../assets/stimulus.js")),
    ("actioncable.js", include_bytes!("../assets/actioncable.js")),
    ("activestorage.js", include_bytes!("../assets/activestorage.js")),
    ("stimulus-loading.js", include_bytes!("../assets/stimulus-loading.js")),
    ("trix.js", include_bytes!("../assets/trix.js")),
    ("trix.css", include_bytes!("../assets/trix.css")),
    ("actiontext.js", include_bytes!("../assets/actiontext.js")),
];

/// The files that `/assets/...` stands for. They are looked up in the directories of
/// `assets.paths` and in those of [engines](crate::app::engine), and their URLs change with their
/// content, so that browsers can keep them.
pub struct Assets {
    /// Those of the app come first, and those of the framework last.
    files: Root,
    host: String,
    /// Whether files may change while the app runs.
    reload: bool,
    digests: Mutex<HashMap<String, (Option<SystemTime>, String)>>,
}

impl Assets {
    pub(crate) fn new(config: &Config, engines: &[Installed]) -> Self {
        let own = config.assets.paths.iter().map(|dir| config.files_in(dir));
        let usual = AssetsConfig::default().paths;
        let of_engines = engines.iter().rev().flat_map(|engine| usual.iter().map(|dir| engine.files.root(dir)));
        Assets {
            files: Root::Layers(own.chain(of_engines).chain([Files::embedded(BUILT_IN).root("")]).collect()),
            host: config.assets.host.trim_end_matches('/').to_string(),
            reload: config.views.reload,
            digests: Mutex::default(),
        }
    }

    /// The file of an asset: `find("application.css")`. Some are in the program itself, and not in a
    /// file: those of the framework, and in release builds often all others too.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        match self.content(name)? {
            Content::File(path) => Some(path),
            Content::BuiltIn(_) => None,
        }
    }

    pub(crate) fn content(&self, name: &str) -> Option<Content> {
        self.files.find(name)
    }

    pub(super) fn files(&self) -> &Root {
        &self.files
    }

    /// `asset_path("application.css")`: `/assets/application.css?v=1a2b3c4d`. Paths from the root
    /// (`/logo.png` in `public/`) and URLs stay as they are, and so do files in mails
    /// (`cid:logo.png`).
    pub fn path(&self, name: &str) -> String {
        if !is_asset(name) {
            return name.to_string();
        }
        let version = self.digest(name).map(|digest| format!("?v={digest}")).unwrap_or_default();
        format!("{}/assets/{name}{version}", self.host)
    }

    /// The same in an engine, whose own files come first: its `logo.png` is `shop/logo.png`.
    pub(crate) fn path_in(&self, engine: Option<&str>, name: &str) -> String {
        let own = engine.filter(|_| is_asset(name)).map(|engine| format!("{engine}/{name}"));
        self.path(own.filter(|own| self.content(own).is_some()).as_deref().unwrap_or(name))
    }

    /// The version of an asset, which changes with its content. None if there is no such file.
    pub fn digest(&self, name: &str) -> Option<String> {
        let known = lock(&self.digests).get(name).cloned();
        if let (Some((_, digest)), false) = (&known, self.reload) {
            return Some(digest.clone());
        }
        let content = self.content(name)?;
        let modified = content.modified();
        if let Some((time, digest)) = known
            && time == modified
        {
            return Some(digest);
        }
        let digest = sha256_hex(content.read().ok()?)[..8].to_string();
        lock(&self.digests).insert(name.to_string(), (modified, digest.clone()));
        Some(digest)
    }
}

/// Whether this is the name of an asset, and not an address already.
fn is_asset(name: &str) -> bool {
    !(name.starts_with('/') || name.contains("://") || name.starts_with("data:") || name.starts_with("cid:"))
}

/// The path of a request, decoded, without the slashes around it. None if it leads out of the
/// directory that files are served from.
pub(super) fn requested_file(path: &str) -> Option<String> {
    let path = percent_decode_str(path).decode_utf8().ok()?;
    let path = path.trim_matches('/');
    (path.is_empty() || relative(path).is_some()).then(|| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Files;
    use crate::config::Environment;
    use std::path::Path;

    fn assets_in(dir: &Path, engines: &[Installed]) -> Assets {
        let mut config = Config::defaults(Environment::Development);
        config.assets.paths = vec![dir.display().to_string()];
        Assets::new(&config, engines)
    }

    #[test]
    fn assets() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("icons")).unwrap();
        std::fs::write(dir.path().join("icons/a.svg"), "one").unwrap();
        std::fs::write(dir.path().join("../outside.txt"), "x").ok();
        let assets = assets_in(dir.path(), &[]);
        let version = format!("/assets/icons/a.svg?v={}", &sha256_hex("one")[..8]);
        assert_eq!(assets.path("icons/a.svg"), version);
        assert_eq!(assets.path("missing.css"), "/assets/missing.css");
        for untouched in ["/logo.png", "https://cdn.com/a.js", "//cdn.com/a.js", "data:image/png;base64,x", "cid:logo.png"] {
            assert_eq!(assets.path(untouched), untouched);
        }
        for outside in ["../outside.txt", "icons/../../outside.txt", "/etc/passwd", "", "icons"] {
            assert_eq!(assets.find(outside), None, "{outside}");
        }
        std::fs::write(dir.path().join("icons/a.svg"), "two").unwrap();
        let later = std::fs::File::options().write(true).open(dir.path().join("icons/a.svg")).unwrap();
        later.set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        assert_ne!(assets.path("icons/a.svg"), version, "the file has changed");
    }

    #[test]
    fn built_in_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let assets = assets_in(dir.path(), &[]);
        for (name, _) in BUILT_IN {
            assert!(assets.path(name).contains("?v=") && matches!(assets.content(name), Some(Content::BuiltIn(_))), "{name}");
            assert_eq!(assets.find(name), None);
        }
        std::fs::write(dir.path().join("turbo.js"), "mine").unwrap();
        assert_eq!(assets.path("turbo.js"), format!("/assets/turbo.js?v={}", &sha256_hex("mine")[..8]));
        assert_eq!(assets.content("other.js"), None);
    }

    #[test]
    fn those_of_engines() {
        let files = Files::embedded(&[
            ("app/assets/stylesheets/shop/application.css", b"shop"),
            ("app/assets/images/shop/logo.svg", b"logo"),
            ("app/javascript/shop/application.js", b"js"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("shop")).unwrap();
        std::fs::write(dir.path().join("application.css"), "app").unwrap();
        std::fs::write(dir.path().join("shop/logo.svg"), "another logo").unwrap();
        let assets = assets_in(dir.path(), &[Installed::new("shop", files)]);
        let path = |file: &str, content: &str| format!("/assets/{file}?v={}", &sha256_hex(content)[..8]);
        assert_eq!(assets.path("shop/application.css"), path("shop/application.css", "shop"));
        assert_eq!(assets.path("shop/logo.svg"), path("shop/logo.svg", "another logo"), "the app has its own");
        // In templates of the engine.
        assert_eq!(assets.path_in(Some("shop"), "application.css"), path("shop/application.css", "shop"));
        assert_eq!(assets.path_in(Some("shop"), "application.js"), path("shop/application.js", "js"));
        assert_eq!(assets.path_in(Some("shop"), "shop/logo.svg"), path("shop/logo.svg", "another logo"));
        assert_eq!(assets.path_in(Some("shop"), "/logo.svg"), "/logo.svg");
        assert_eq!(assets.path_in(Some("blog"), "application.css"), path("application.css", "app"));
        assert_eq!(assets.path_in(None, "application.css"), path("application.css", "app"));
    }

    #[test]
    fn requests() {
        assert_eq!(requested_file("/docs/%C5%9Eubat.pdf").as_deref(), Some("docs/Şubat.pdf"));
        assert_eq!(requested_file("/").as_deref(), Some(""));
        for outside in ["/../etc/passwd", "/%2e%2e/etc/passwd", "/a/%2E%2E/%2E%2E/b", "/a%00b", "/%ff"] {
            assert_eq!(requested_file(outside), None, "{outside}");
        }
        assert_eq!(requested_file("//etc/passwd").as_deref(), Some("etc/passwd"));
    }
}
