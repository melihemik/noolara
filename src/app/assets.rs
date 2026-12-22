//! Stylesheets, scripts and images (Propshaft's role).

use crate::config::Config;
use crate::security::sha256_hex;
use percent_encoding::percent_decode_str;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// The files that `/assets/...` stands for. They are looked up in the directories of
/// `assets.paths`, and their URLs change with their content, so that browsers can keep them.
pub struct Assets {
    dirs: Vec<PathBuf>,
    host: String,
    /// Whether files may change while the app runs.
    reload: bool,
    digests: Mutex<HashMap<String, (Option<SystemTime>, String)>>,
}

impl Assets {
    pub(crate) fn new(config: &Config) -> Self {
        Assets {
            dirs: config.assets.paths.iter().map(|dir| config.path(dir)).collect(),
            host: config.assets.host.trim_end_matches('/').to_string(),
            reload: config.views.reload,
            digests: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn in_dir(dir: PathBuf) -> Self {
        Assets { dirs: vec![dir], host: String::new(), reload: true, digests: Mutex::default() }
    }

    /// The file of an asset: `find("application.css")`.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        let name = relative(name)?;
        self.dirs.iter().map(|dir| dir.join(name)).find(|path| path.is_file())
    }

    /// `asset_path("application.css")`: `/assets/application.css?v=1a2b3c4d`. Paths from the root
    /// (`/logo.png` in `public/`) and URLs stay as they are.
    pub fn path(&self, name: &str) -> String {
        if name.starts_with('/') || name.contains("://") || name.starts_with("data:") {
            return name.to_string();
        }
        let version = self.digest(name).map(|digest| format!("?v={digest}")).unwrap_or_default();
        format!("{}/assets/{name}{version}", self.host)
    }

    /// The version of an asset, which changes with its content. None if there is no such file.
    pub fn digest(&self, name: &str) -> Option<String> {
        let known = self.digests.lock().unwrap_or_else(|e| e.into_inner()).get(name).cloned();
        if let (Some((_, digest)), false) = (&known, self.reload) {
            return Some(digest.clone());
        }
        let path = self.find(name)?;
        let modified = path.metadata().ok()?.modified().ok();
        if let Some((time, digest)) = known
            && time == modified
        {
            return Some(digest);
        }
        let digest = sha256_hex(std::fs::read(path).ok()?)[..8].to_string();
        self.digests.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), (modified, digest.clone()));
        Some(digest)
    }
}

/// A path below a directory, if it doesn't lead out of it.
fn relative(path: &str) -> Option<&Path> {
    let path = Path::new(path);
    let is_inside = path.components().all(|part| matches!(part, Component::Normal(_)));
    (is_inside && !path.as_os_str().is_empty() && !path.to_string_lossy().contains('\0')).then_some(path)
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

    #[test]
    fn assets() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("icons")).unwrap();
        std::fs::write(dir.path().join("icons/a.svg"), "one").unwrap();
        std::fs::write(dir.path().join("../outside.txt"), "x").ok();
        let assets = Assets::in_dir(dir.path().to_path_buf());
        let version = format!("/assets/icons/a.svg?v={}", &sha256_hex("one")[..8]);
        assert_eq!(assets.path("icons/a.svg"), version);
        assert_eq!(assets.path("missing.css"), "/assets/missing.css");
        for untouched in ["/logo.png", "https://cdn.com/a.js", "//cdn.com/a.js", "data:image/png;base64,x"] {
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
    fn requests() {
        assert_eq!(requested_file("/docs/%C5%9Eubat.pdf").as_deref(), Some("docs/Şubat.pdf"));
        assert_eq!(requested_file("/").as_deref(), Some(""));
        for outside in ["/../etc/passwd", "/%2e%2e/etc/passwd", "/a/%2E%2E/%2E%2E/b", "/a%00b", "/%ff"] {
            assert_eq!(requested_file(outside), None, "{outside}");
        }
        assert_eq!(requested_file("//etc/passwd").as_deref(), Some("etc/passwd"));
    }
}
