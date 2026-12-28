//! Where files come from: a directory, or the program itself.

use std::borrow::Cow;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// The names of files, and what is in them.
type Embedded = &'static [(&'static str, &'static [u8])];

/// The files of a crate that its program needs, such as templates and styles: see
/// [`files!`](crate::files).
#[derive(Debug, Clone, Copy)]
pub struct Files(Source);

#[derive(Debug, Clone, Copy)]
enum Source {
    /// The directory of the crate, while someone works on it.
    Dir(&'static str),
    Program(Embedded),
}

impl Files {
    #[doc(hidden)]
    pub const fn in_dir(dir: &'static str) -> Files {
        Files(Source::Dir(dir))
    }

    #[doc(hidden)]
    pub const fn embedded(files: Embedded) -> Files {
        Files(Source::Program(files))
    }

    /// Those in one of its directories: `app/views`.
    pub(crate) fn root(&self, dir: &str) -> Root {
        match self.0 {
            Source::Dir(root) => Root::Dir(Path::new(root).join(dir)),
            Source::Program(files) => Root::Program(files, format!("{dir}/")),
        }
    }
}

impl Default for Files {
    fn default() -> Self {
        Files::embedded(&[])
    }
}

/// A directory with files of one kind, such as `app/views`.
#[derive(Debug, Clone)]
pub(crate) enum Root {
    Dir(PathBuf),
    /// Those in the program whose names begin like this.
    Program(Embedded, String),
}

impl Root {
    /// The file of this name. It can be in a directory that is in here, but not outside.
    pub fn find(&self, name: &str) -> Option<Content> {
        let path = relative(name)?;
        match self {
            Root::Dir(dir) => Some(dir.join(path)).filter(|path| path.is_file()).map(Content::File),
            Root::Program(files, prefix) => {
                let found = files.iter().find(|(known, _)| known.strip_prefix(prefix.as_str()) == Some(name));
                found.map(|(_, content)| Content::BuiltIn(content))
            }
        }
    }

    /// The names of all files, sorted: `posts/show.html`.
    pub fn list(&self) -> Vec<String> {
        let mut files = Vec::new();
        match self {
            Root::Dir(dir) => list(dir, "", &mut files),
            Root::Program(all, prefix) => {
                files.extend(all.iter().filter_map(|(name, _)| name.strip_prefix(prefix.as_str())).map(String::from));
            }
        }
        files.sort();
        files
    }
}

fn list(dir: &Path, prefix: &str, files: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        let path = entry.path();
        if path.is_dir() {
            list(&path, &format!("{prefix}{name}/"), files);
        } else {
            files.push(format!("{prefix}{name}"));
        }
    }
}

/// What a file is made of.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Content {
    File(PathBuf),
    BuiltIn(&'static [u8]),
}

impl Content {
    pub fn read(&self) -> io::Result<Cow<'static, [u8]>> {
        match self {
            Content::File(path) => std::fs::read(path).map(Cow::from),
            Content::BuiltIn(content) => Ok(Cow::from(*content)),
        }
    }

    pub fn read_text(&self) -> io::Result<String> {
        String::from_utf8(self.read()?.into_owned()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Nothing for those in the program, which only change with it.
    pub fn modified(&self) -> Option<SystemTime> {
        match self {
            Content::File(path) => path.metadata().and_then(|metadata| metadata.modified()).ok(),
            Content::BuiltIn(_) => None,
        }
    }

    /// Where to find it, for messages.
    pub fn place(&self, name: &str) -> String {
        match self {
            Content::File(path) => path.display().to_string(),
            Content::BuiltIn(_) => name.to_string(),
        }
    }
}

/// A path below a directory, if it doesn't lead out of it.
pub(super) fn relative(path: &str) -> Option<&Path> {
    let path = Path::new(path);
    let is_inside = path.components().all(|part| matches!(part, Component::Normal(_)));
    (is_inside && !path.as_os_str().is_empty() && !path.to_string_lossy().contains('\0')).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_in_a_directory_or_in_the_program() {
        const FILES: Embedded =
            &[("app/views/shop/show.html", b"show"), ("app/views/shop/index.html", b"index"), ("config/locales/en.yml", b"en:")];
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in FILES {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let path: &'static str = dir.path().to_str().unwrap().to_string().leak();
        for files in [Files::embedded(FILES), Files::in_dir(path)] {
            let views = files.root("app/views");
            assert_eq!(views.list(), ["shop/index.html", "shop/show.html"]);
            assert_eq!(views.find("shop/index.html").unwrap().read_text().unwrap(), "index");
            for missing in ["shop/new.html", "index.html", "shop", "../../config/locales/en.yml", "/shop/index.html", ""] {
                assert_eq!(views.find(missing), None, "{missing}");
            }
            assert_eq!(files.root("config/locales").list(), ["en.yml"]);
            assert_eq!(files.root("app").list(), ["views/shop/index.html", "views/shop/show.html"]);
            assert_eq!(files.root("app/view").list(), [""; 0]);
        }
        assert!(Files::in_dir(path).root("app/views").find("shop/show.html").unwrap().modified().is_some());
        assert_eq!(Files::default().root("app/views").list(), [""; 0]);
    }
}
