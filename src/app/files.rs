//! Where files come from: a directory, or the program itself.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// The names of files, and what is in them.
type Embedded = &'static [(&'static str, &'static [u8])];

/// The files of a crate that its program needs, such as templates and styles: see
/// [`files!`](crate::files) and [`run!`](crate::run!).
#[derive(Clone, Copy)]
pub struct Files(Source);

#[derive(Clone, Copy)]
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

    /// How many of them are in the program, which then works without the directory of the crate.
    pub(crate) fn in_program(&self) -> usize {
        match self.0 {
            Source::Dir(_) => 0,
            Source::Program(files) => files.len(),
        }
    }

    /// The directory of the crate, unless they are in the program.
    pub(crate) fn dir(&self) -> Option<&'static Path> {
        match self.0 {
            Source::Dir(dir) => Some(Path::new(dir)),
            Source::Program(_) => None,
        }
    }

    /// Those in one of its directories: `app/views`. All of them if it's `""`.
    pub(crate) fn root(&self, dir: &str) -> Root {
        match self.0 {
            Source::Dir(root) => Root::Dir(Path::new(root).join(dir)),
            Source::Program(files) => {
                let dir: PathBuf = Path::new(dir).components().filter(|part| *part != Component::CurDir).collect();
                let within =
                    files.iter().filter_map(|(name, content)| Some((Path::new(name).strip_prefix(&dir).ok()?.to_str()?, *content)));
                Root::Program(within.collect())
            }
        }
    }

    /// Those in a directory of the application that is at `root`. A file that is there takes the
    /// place of the one in the program.
    pub(crate) fn root_in(&self, root: &Path, dir: &str) -> Root {
        let there = root.join(dir);
        match self.root(dir) {
            Root::Program(files) if files.is_empty() => Root::Dir(there),
            Root::Dir(same) if same == there => Root::Dir(there),
            others => Root::Layers(vec![Root::Dir(there), others]),
        }
    }
}

impl Default for Files {
    fn default() -> Self {
        Files::embedded(&[])
    }
}

/// Without what is in the files.
impl fmt::Debug for Files {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Source::Dir(dir) => write!(f, "Files(in {dir})"),
            Source::Program(files) => write!(f, "Files({} in the program)", files.len()),
        }
    }
}

/// A directory with files of one kind, such as `app/views`.
#[derive(Clone)]
pub(crate) enum Root {
    Dir(PathBuf),
    /// Those in the program, by their names in this directory.
    Program(BTreeMap<&'static str, &'static [u8]>),
    /// Several, where the first one that has a file counts.
    Layers(Vec<Root>),
}

impl Root {
    /// The file of this name. It can be in a directory that is in here, but not outside.
    pub fn find(&self, name: &str) -> Option<Content> {
        match self {
            Root::Dir(dir) => Some(dir.join(relative(name)?)).filter(|path| path.is_file()).map(Content::File),
            Root::Program(files) => files.get(name).map(|content| Content::BuiltIn(content)),
            Root::Layers(roots) => roots.iter().find_map(|root| root.find(name)),
        }
    }

    /// Another version of a file, which is next to it: `gz` is that of `application.css.gz`. One
    /// that is somewhere else doesn't belong to it.
    pub fn find_next_to(&self, name: &str, extension: &str) -> Option<Content> {
        match self {
            Root::Layers(roots) => roots.iter().find(|root| root.find(name).is_some())?.find_next_to(name, extension),
            root => root.find(&format!("{name}.{extension}")),
        }
    }

    /// The names of all files, sorted: `posts/show.html`.
    pub fn list(&self) -> Vec<String> {
        match self {
            Root::Dir(dir) => {
                let mut files = Vec::new();
                list(dir, "", &mut files);
                files.sort();
                files
            }
            Root::Program(files) => files.keys().map(|name| name.to_string()).collect(),
            Root::Layers(roots) => roots.iter().flat_map(Root::list).collect::<BTreeSet<_>>().into_iter().collect(),
        }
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
    use crate::prelude::*;
    use crate::testing::TestClient;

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

        // Settings can have other names for the same directory.
        for same in ["app/views/", "./app/views", "app//views"] {
            assert_eq!(Files::embedded(FILES).root(same).list(), ["shop/index.html", "shop/show.html"], "{same}");
        }
        assert_eq!(Files::embedded(FILES).root("").list().len(), 3);
        assert_eq!(format!("{:?}", Files::embedded(FILES)), "Files(3 in the program)");
    }

    #[test]
    fn files_of_an_application_and_those_in_its_program() {
        const FILES: Embedded =
            &[("public/a.css", b"a"), ("public/a.css.gz", b"small a"), ("public/b.css", b"b"), ("public/b.css.gz", b"small b")];
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("public")).unwrap();
        for (name, content) in [("a.css", "another a"), ("c.css", "c")] {
            std::fs::write(dir.path().join("public").join(name), content).unwrap();
        }
        let files = Files::embedded(FILES).root_in(dir.path(), "public");
        assert_eq!(files.list(), ["a.css", "a.css.gz", "b.css", "b.css.gz", "c.css"]);
        let read = |content: Option<Content>| content.map(|content| content.read_text().unwrap());
        assert_eq!(["a.css", "b.css", "c.css"].map(|name| read(files.find(name)).unwrap()), ["another a", "b", "c"]);
        // The small version in the program is that of another file.
        assert_eq!(["a.css", "b.css", "c.css"].map(|name| read(files.find_next_to(name, "gz"))), [None, Some("small b".into()), None]);

        // No directory is searched twice, and nothing is searched for that isn't there.
        let here: &'static str = dir.path().to_str().unwrap().to_string().leak();
        for files in [Files::in_dir(here), Files::default(), Files::embedded(FILES)] {
            assert!(matches!(files.root_in(dir.path(), "app/views"), Root::Dir(_)), "{files:?}");
        }
    }

    /// An application whose files are all in the program, in this directory.
    async fn visit(dir: &Path) -> TestClient {
        const FILES: Embedded = &[
            ("app/assets/stylesheets/application.css", b"body { color: red }"),
            ("app/assets/stylesheets/application.css.gz", b"zipped"),
            ("app/javascript/application.js", b"import \"chart\""),
            (
                "app/views/layouts/application.html",
                b"{{ app_name }}: {{ content }} {{ stylesheet_link_tag(\"application\") }} {{ javascript_importmap_tags() }}",
            ),
            ("app/views/pages/home.html", b"{{ t(\"hello\") }} {{ t(\"bye\") }}"),
            ("config/environments/production.toml", b"secret_key_base = \"0123456789abcdef0123456789abcdef\"\n[database]\nurl = \"\""),
            ("config/importmap.toml", b"\"chart\" = \"charts/v4.js\""),
            ("config/locales/en.yml", b"en:\n  hello: Hello\n  bye: Bye"),
            ("config/settings.toml", b"app_name = \"Shop\"\n[owner]\nname = \"Ada\""),
            ("public/.well-known/security.txt", b"Contact: mailto:ada@example.com"),
            ("public/404.html", b"Not here"),
            ("public/404.tr.html", b"Burada yok"),
            ("public/about.html", b"0123456789"),
            ("public/docs/index.html", b"Documents"),
            ("public/robots.txt", b"User-agent: *"),
            ("vendor/javascript/charts/v4.js", b"draw()"),
        ];
        let config = Config::load_with(Files::embedded(FILES), dir, Environment::Production).unwrap();
        assert_eq!(config.get::<String>("owner.name"), Some("Ada".into()));
        let application = Application::with_config(config)
            .middleware(|c: Context, next: Next| async move {
                c.set_locale(&c.preferred_locale().unwrap_or_default());
                next(c).await
            })
            .routes(|r| {
                r.root(|c: Context| async move { c.render("pages/home", ()) });
            });
        TestClient::new(application.build().await.unwrap())
    }

    #[tokio::test]
    async fn an_application_in_its_program() {
        let dir = tempfile::tempdir().unwrap();
        let client = visit(dir.path()).await;
        let page = client.get("/").await.assert_ok().assert_contains("Shop: Hello Bye");
        let style = format!("/assets/application.css?v={}", client.app().assets().digest("application.css").unwrap());
        page.assert_contains(&style).assert_contains("\"chart\":\"/assets/charts/v4.js?v=");
        assert_eq!(client.get("/assets/charts/v4.js").await.body, "draw()");

        let style = client.get(&style).await.assert_ok().assert_header("cache-control", "public, max-age=31536000, immutable");
        assert_eq!((style.body.as_str(), style.header("vary")), ("body { color: red }", Some("Accept-Encoding")));
        let page = client.get("/about").await.assert_ok().assert_header("content-type", "text/html; charset=utf-8");
        assert_eq!(page.body, "0123456789");
        for (path, content) in
            [("/robots.txt", "User-agent: *"), ("/docs", "Documents"), ("/.well-known/security.txt", "Contact: mailto:ada@example.com")]
        {
            client.get(path).await.assert_ok().assert_contains(content);
        }
        assert_eq!(client.get("/nowhere").await.assert_status(404).body, "Not here");
        client.default_header("accept-language", "tr");
        assert_eq!(client.get("/nowhere").await.assert_status(404).body, "Burada yok");
        // Settings and templates aren't for visitors.
        for path in ["/config/settings.toml", "/../config/settings.toml", "/assets/../settings.toml"] {
            client.get(path).await.assert_status(404);
        }
    }

    #[tokio::test]
    async fn files_that_take_the_place_of_those_in_the_program() {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in [
            ("app/assets/stylesheets/application.css", "body { color: blue }"),
            ("app/views/pages/home.html", "Welcome! {{ t(\"hello\") }}"),
            ("config/locales/tr.yml", "tr:\n  hello: Merhaba"),
            ("config/settings.toml", "app_name = \"Store\"\n[owner]\nname = \"Ada\""),
            ("public/about.html", "About"),
            ("public/robots.txt", "User-agent: none"),
        ] {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let client = visit(dir.path()).await;
        client.get("/").await.assert_ok().assert_contains("Store: Welcome! Hello");
        client.default_header("accept-language", "tr");
        client.get("/").await.assert_ok().assert_contains("Store: Welcome! Merhaba");
        assert_eq!(client.get("/robots.txt").await.body, "User-agent: none");
        assert_eq!(client.get("/docs").await.body, "Documents");
        // The smaller version in the program is that of another file.
        client.default_header("accept-encoding", "gzip");
        let style = client.get("/assets/application.css").await.assert_ok();
        assert_eq!((style.body.as_str(), style.header("content-encoding")), ("body { color: blue }", None));
    }
}
