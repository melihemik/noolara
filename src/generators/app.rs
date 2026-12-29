//! `noolara new`

use super::engine::{Host, dependency};
use super::files::{Files, OnConflict, say};
use super::name::is_keyword;
use super::templates::{fill, of_engine, templates};
use crate::error::{Error, Result};
use crate::routing::is_engine_name;
use crate::support::{humanize, similar, underscore};
use minijinja::context;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

/// The files of a new application. Each has a template of the same name in `templates/app`,
/// except for those whose names begin with a dot.
pub(super) const FILES: &[(&str, &str)] = templates![
    "app/Cargo.toml",
    "app/Dockerfile",
    "app/README.md",
    "app/app/assets/stylesheets/application.css",
    "app/app/javascript/application.js",
    "app/app/javascript/controllers/application.js",
    "app/app/javascript/controllers/hello_controller.js",
    "app/app/javascript/controllers/index.js",
    "app/app/views/layouts/application.html",
    "app/app/views/layouts/mailer.html",
    "app/app/views/layouts/mailer.text",
    "app/app/views/pages/home.html",
    "app/app/views/pwa/manifest.json",
    "app/app/views/pwa/service-worker.js",
    "app/build.rs",
    "app/config/environments/development.toml",
    "app/config/environments/production.toml",
    "app/config/environments/test.toml",
    "app/config/importmap.toml",
    "app/config/locales/en.yml",
    "app/config/locales/tr.yml",
    "app/config/settings.toml",
    "app/dockerignore",
    "app/github/dependabot.yml",
    "app/github/workflows/ci.yml",
    "app/gitignore",
    "app/public/error.html",
    "app/public/icon.svg",
    "app/public/robots.txt",
    "app/rustfmt.toml",
    "app/src/channels/mod.rs",
    "app/src/controllers/application_controller.rs",
    "app/src/controllers/mod.rs",
    "app/src/controllers/pages_controller.rs",
    "app/src/db/migrate/mod.rs",
    "app/src/db/mod.rs",
    "app/src/db/schema.rs",
    "app/src/db/seeds.rs",
    "app/src/jobs/mod.rs",
    "app/src/lib.rs",
    "app/src/mailers/mod.rs",
    "app/src/main.rs",
    "app/src/models/mod.rs",
    "app/src/routes.rs",
    "app/src/tasks/mod.rs",
    "app/tests/app/health.rs",
    "app/tests/app/main.rs",
    "app/tests/app/pages_controller.rs",
    "app/tests/app/support.rs",
];

/// Those that say something else in an engine, or are only there.
pub(super) const ENGINE_FILES: &[(&str, &str)] = templates![
    "engine/Cargo.toml",
    "engine/README.md",
    "engine/app/views/pages/home.html",
    "engine/config/locales/en.yml",
    "engine/config/locales/tr.yml",
    "engine/config/settings.toml",
    "engine/src/lib.rs",
];

/// The pages for errors: a status, what is wrong, and what can be done about it.
const ERROR_PAGES: &[(&str, &str, &str)] = &[
    ("404", "There is no such page.", "The address may have a typo, or the page may have moved."),
    ("406", "This isn't available in the form you asked for.", "The address may have the wrong ending."),
    ("406-unsupported-browser", "Your browser is not supported.", "Please upgrade it to continue."),
    ("422", "This change was refused.", "Maybe the form was open for too long, or it changes something that isn't yours."),
    ("500", "Something went wrong.", "It isn't your fault. Please try again later."),
];

const HELP: &str = "\
Usage: noolara new PATH [options]

Makes a new application in this directory, or in the current one: `noolara new .`

Options:
  -d, --database=NAME          sqlite (default), postgresql or mysql
      --api                    JSON only: no pages, styles and scripts
      --engine                 A part for other applications, and a small one around it to try it.
                               In the directory of an application, that one gets it too
      --path=DIRECTORY         Use the noolara in this directory
      --git=URL                Use the noolara of this repository
      --skip-git               Without a Git repository
      --skip-ci                Without a workflow for GitHub Actions
      --skip-docker            Without a Dockerfile
  -f, --force                  Overwrite files that exist already
  -s, --skip                   Leave them as they are, without asking
  -p, --pretend                Only show what would be done
  -h, --help                   Show this
";

const REPOSITORY: &str = "https://github.com/melihemik/noolara";

/// What `noolara new` was told.
#[derive(Debug, Clone, PartialEq)]
struct Options {
    path: String,
    database: Option<String>,
    is_api: bool,
    is_engine: bool,
    noolara_path: Option<String>,
    noolara_git: Option<String>,
    has_git: bool,
    has_ci: bool,
    has_docker: bool,
    on_conflict: OnConflict,
    pretends: bool,
}

impl Options {
    /// Nothing if there is no path or someone needs help.
    fn parse(args: &[String]) -> Result<Option<Options>> {
        let mut options = Options {
            path: String::new(),
            database: None,
            is_api: false,
            is_engine: false,
            noolara_path: None,
            noolara_git: None,
            has_git: true,
            has_ci: true,
            has_docker: true,
            on_conflict: OnConflict::Ask,
            pretends: false,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, value) = arg.split_once('=').map_or((arg.as_str(), None), |(name, value)| (name, Some(value.to_string())));
            let mut value = || {
                let value = value.clone().or_else(|| args.next().cloned()).filter(|value| !value.is_empty());
                value.ok_or_else(|| Error::msg(format!("{name} needs a value")))
            };
            match name {
                "-h" | "--help" => return Ok(None),
                "-d" | "--database" => options.database = Some(value()?),
                "--git" => options.noolara_git = Some(value()?),
                "--path" => {
                    let path = value()?;
                    let path = std::fs::canonicalize(&path).map_err(|e| Error::msg(format!("--path {path}: {e}")))?;
                    options.noolara_path = Some(path.display().to_string());
                }
                "--api" => options.is_api = true,
                "--engine" => options.is_engine = true,
                "--skip-git" => options.has_git = false,
                "--skip-ci" => options.has_ci = false,
                "--skip-docker" => options.has_docker = false,
                "-f" | "--force" => options.on_conflict = OnConflict::Overwrite,
                "-s" | "--skip" => options.on_conflict = OnConflict::Skip,
                "-p" | "--pretend" => options.pretends = true,
                _ if name.starts_with('-') => return Err(Error::msg(format!("there is no option {name}\n\n{HELP}"))),
                _ if options.path.is_empty() => options.path = arg.clone(),
                _ => return Err(Error::msg(format!("one application at a time: what is {arg} for?\n\n{HELP}"))),
            }
        }
        Ok(Some(options).filter(|options| !options.path.is_empty()))
    }
}

/// `noolara new blog --database=postgresql`: write a new application to a directory below this
/// one. Without arguments, or with `--help`, it says which options there are.
pub fn new_app(dir: &Path, args: &[String]) -> Result<()> {
    let Some(options) = Options::parse(args)? else {
        println!("{HELP}");
        return Ok(());
    };
    let root = dir.join(&options.path);
    let name = name_of(&root, options.is_engine)?;
    if root.join("Cargo.toml").exists() && options.on_conflict == OnConflict::Ask {
        let path = &options.path;
        return Err(Error::msg(format!("{path} has a Cargo.toml already; `noolara new {path} --force` overwrites what is there")));
    }
    let library = name.replace('-', "_");
    let host = options.is_engine.then(|| Host::around(&root)).flatten();
    let files = |root: &Path| Files::new(root, options.on_conflict).pretending(options.pretends);
    write(&files(&root).of_engine(options.is_engine.then_some(&library)), &name, &options, host.as_ref())?;
    if options.has_git && !options.pretends {
        init_repository(&root);
    }
    if let Some(host) = &host {
        println!("\nThe application gets it too:\n");
        host.add(&name, &files(&host.root))?;
    }
    // An application has its directory for itself. An engine in one is there with the others.
    let first = if options.path == "." || host.is_some() { String::new() } else { format!("  cd {}\n", options.path) };
    let place = if options.is_engine && !options.is_api { format!("/{library}") } else { String::new() };
    println!(
        "\nThis is what comes next:\n\n{first}  cargo run -- db:prepare\n  cargo run -- dev\n\nThen there is something to see at http://localhost:3000{place}"
    );
    if host.is_some() {
        println!("What is generated in {} belongs to the engine, and `cargo run -- dev` starts it alone there.", options.path);
    }
    Ok(())
}

/// The name of the package, which is that of the directory.
fn name_of(root: &Path, is_engine: bool) -> Result<String> {
    let what = if is_engine { "an engine" } else { "an application" };
    let absolute = std::path::absolute(root)?;
    // `blog/.` is `blog`.
    let given = absolute.components().rev().find_map(|part| part.as_os_str().to_str().filter(|part| *part != ".")).unwrap_or_default();
    let name = underscore(given).replace(' ', "_");
    // `my-blog` stays as it is.
    let name = if given.contains('-') { name.replace('_', "-") } else { name };
    let is_fine = name.starts_with(|c: char| c.is_ascii_lowercase()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
    if !is_fine {
        return Err(Error::msg(format!("{what} can't be called {given:?}: use the letters a-z, digits, - and _")));
    }
    // Crates that its own would be mixed up with.
    let taken = ["alloc", "core", "log", "noolara", "proc_macro", "serde", "serde_json", "std", "test", "tokio"];
    if is_keyword(&name) || taken.contains(&name.replace('-', "_").as_str()) {
        return Err(Error::msg(format!("{what} can't be called {name}, because that means something else in Rust; try {name}_app")));
    }
    if is_engine && !is_engine_name(&name.replace('-', "_")) {
        return Err(Error::msg(format!("an engine can't be called {name}, because every application has something of this name")));
    }
    Ok(name)
}

/// What someone may write, the name that it stands for, and that of its [`Dialect`].
///
/// [`Dialect`]: crate::record::Dialect
const DATABASES: &[(&str, &str, &str)] = &[
    ("sqlite", "sqlite", "Sqlite"),
    ("sqlite3", "sqlite", "Sqlite"),
    ("postgresql", "postgresql", "Postgres"),
    ("postgres", "postgresql", "Postgres"),
    ("pg", "postgresql", "Postgres"),
    ("mysql", "mysql", "MySql"),
    ("mariadb", "mysql", "MySql"),
];

fn write(files: &Files, app: &str, options: &Options, host: Option<&Host>) -> Result<()> {
    let given = options.database.as_deref().unwrap_or_else(|| host.map_or("sqlite", Host::database));
    let Some((_, database, dialect)) = DATABASES.iter().find(|(name, ..)| *name == given) else {
        let hint = similar(given, DATABASES.iter().map(|(name, ..)| *name)).map(|name| format!(", did you mean {name}?"));
        let hint = hint.unwrap_or_default();
        return Err(Error::msg(format!("there is no database {given}{hint} Use sqlite, postgresql or mysql.")));
    };
    let library = app.replace('-', "_");
    let url = |env: &str| match *database {
        "postgresql" => format!("postgres://localhost/{library}_{env}"),
        "mysql" => format!("mysql://root@localhost/{library}_{env}"),
        _ if env == "test" => "sqlite::memory:".into(),
        _ => format!("sqlite://storage/{env}.sqlite3"),
    };
    let feature = if *database == "postgresql" { "postgres" } else { database };
    let features = match *database {
        // Which one it is, a feature of the engine says.
        _ if options.is_engine => ", default-features = false".to_string(),
        "sqlite" => String::new(),
        _ => format!(", default-features = false, features = [\"{feature}\"]"),
    };
    let from_repository = |url: &str| {
        // With the version, `cargo update` doesn't take one that the app wasn't written for.
        let version = concat!(env!("CARGO_PKG_VERSION_MAJOR"), ".", env!("CARGO_PKG_VERSION_MINOR"));
        format!("git = {}, version = \"{version}\"", toml::Value::from(url))
    };
    let source = match (&options.noolara_path, &options.noolara_git) {
        (Some(path), _) => format!("path = {}", toml::Value::from(path.as_str())),
        (None, Some(url)) => from_repository(url),
        (None, None) => host.and_then(Host::noolara).unwrap_or_else(|| from_repository(REPOSITORY)),
    };
    // What a workspace knows about noolara can't be changed by those in it.
    let noolara = if source.starts_with("workspace") { format!("{{ {source} }}") } else { format!("{{ {source}{features} }}") };
    let elsewhere = format!("git = \"https://example.com/{app}\"");
    let values = context! {
        app,
        library,
        title => humanize(&library),
        database,
        dialect,
        urls => context! { development => url("development"), test => url("test"), production => url("production") },
        noolara,
        feature,
        dependency => dependency(app, &host.map_or(elsewhere, Host::source)),
        is_api => options.is_api,
        is_member => host.is_some_and(|host| host.has_workspace),
        has_docker => options.has_docker,
        ..of_engine(options.is_engine.then_some(&library))
    };
    // Those of an engine take the place of the same ones of an application.
    let templates = FILES.iter().chain(ENGINE_FILES.iter().filter(|_| options.is_engine));
    let templates: BTreeMap<_, _> = templates.filter_map(|(name, source)| Some((name.split_once('/')?.1, (*name, *source)))).collect();
    for (path, (template, source)) in templates {
        // Nobody looks for workflows inside of another repository.
        let is_ignored = host.is_some() && path.starts_with("github");
        if !is_wanted(path, options) || is_ignored || path == "public/error.html" {
            continue;
        }
        let is_hidden = ["dockerignore", "github", "gitignore"].iter().any(|name| path.starts_with(name));
        let path = if is_hidden { format!(".{path}") } else { path.to_string() };
        files.create(&path, &fill(template, source, values.clone())?)?;
    }
    let source = FILES.iter().find(|(name, _)| *name == "app/public/error.html").map_or("", |(_, source)| source);
    let is_needed = |name: &str| !options.is_engine && !(options.is_api && name.contains("browser"));
    for (name, title, text) in ERROR_PAGES.iter().filter(|(name, ..)| is_needed(name)) {
        let status = &name[..3];
        files.create(&format!("public/{name}.html"), &fill("error.html", source, context! { status, title, text })?)?;
    }
    for path in ["storage/.keep", "tests/fixtures/.keep"].iter().chain((!options.is_api).then_some(&"app/assets/images/.keep")) {
        files.create(path, "")?;
    }
    Ok(())
}

fn is_wanted(path: &str, options: &Options) -> bool {
    // What there are pages for.
    let is_visible = ["app/assets", "app/javascript", "app/views/layouts/application", "app/views/p", "config/importmap"];
    let is_visible = is_visible.iter().any(|start| path.starts_with(start)) || path.contains("pages") || path.ends_with("icon.svg");
    // An application has these, whatever is in it.
    let is_central = ["Dockerfile", "dockerignore", "public", "app/views/pwa", "config/environments/production", "src/db/schema"];
    match path {
        _ if options.is_engine && is_central.iter().any(|start| path.starts_with(start)) => false,
        "tests/app/health.rs" => options.is_api,
        "Dockerfile" | "dockerignore" => options.has_docker,
        _ if path.starts_with("github") => options.has_ci,
        _ => !(options.is_api && is_visible),
    }
}

/// Like `cargo new`, which does it unless there is one already.
fn init_repository(root: &Path) {
    let git = |args: &[&str]| {
        let status = Command::new("git").args(args).current_dir(root).stdout(Stdio::null()).stderr(Stdio::null()).status();
        status.is_ok_and(|status| status.success())
    };
    if !git(&["rev-parse", "--is-inside-work-tree"]) && git(&["init"]) {
        say("run", "git init");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Environment};

    fn parse(args: &str) -> Result<Option<Options>> {
        Options::parse(&args.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn options() {
        let options = parse("blog -d postgresql --git=https://example.com/noolara --api").unwrap().unwrap();
        assert_eq!((options.path.as_str(), options.database.as_deref(), options.is_api), ("blog", Some("postgresql"), true));
        assert_eq!((options.noolara_git.as_deref(), options.noolara_path), (Some("https://example.com/noolara"), None));
        assert!(parse("--path . blog").unwrap().unwrap().noolara_path.unwrap().starts_with('/'));
        assert!(parse("").unwrap().is_none() && parse("blog --help").unwrap().is_none());
        for wrong in ["blog --databse mysql", "blog shop", "blog --path", "blog --path=/does/not/exist"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn names() {
        for (path, name) in
            [("blog", "blog"), ("work/My Blog", "my_blog"), ("my-blog", "my-blog"), ("MyBlog/.", "my_blog"), ("blog2", "blog2")]
        {
            assert_eq!(name_of(Path::new(path), false).unwrap(), name, "{path}");
            assert_eq!(name_of(Path::new(path), true).unwrap(), name, "{path}");
        }
        for path in ["2blog", "serde", "crate", "blög", "test", "my.blog"] {
            assert!(name_of(Path::new(path), false).is_err(), "{path}");
        }
        assert!(name_of(Path::new("layouts"), false).is_ok() && name_of(Path::new("layouts"), true).is_err());
    }

    #[test]
    fn all_templates_can_be_filled_in() {
        let dir = tempfile::tempdir().unwrap();
        for (args, exists, is_missing) in [
            ("blog", "app/javascript/application.js", "tests/app/health.rs"),
            ("cms --engine", "app/javascript/cms/application.js", "public"),
            ("bank -d pg --engine --api", "tests/app/health.rs", "app/javascript"),
            ("shop -d mysql --api", "tests/app/health.rs", "app/javascript"),
            ("notes -d pg --skip-ci --skip-docker", "public/404.html", ".github"),
        ] {
            new_app(dir.path(), &format!("{args} --skip-git").split_whitespace().map(String::from).collect::<Vec<_>>()).unwrap();
            let root = dir.path().join(args.split(' ').next().unwrap());
            assert!(root.join(exists).exists() && !root.join(is_missing).exists(), "{args}");
            let manifest: toml::Table = std::fs::read_to_string(root.join("Cargo.toml")).unwrap().parse().unwrap();
            let noolara = &manifest["dependencies"]["noolara"];
            assert!(noolara.get("git").is_some() && env!("CARGO_PKG_VERSION").starts_with(noolara["version"].as_str().unwrap()));
            for env in ["development", "test", "production"] {
                let config = Config::load_from(&root, Environment::parse(env)).unwrap();
                assert!(config.warnings.is_empty(), "{:?}", config.warnings);
            }
        }
        assert!(new_app(dir.path(), &["blog".into()]).is_err());
    }
}
