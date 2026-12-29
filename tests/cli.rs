//! The commands of an application, each in a process of its own.

mod support;

use noolara::app::Files;
use noolara::prelude::*;
use noolara::record::Dialect;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod m20260101000001_create_posts {
    use noolara::prelude::*;

    pub struct CreatePosts;

    impl Migration for CreatePosts {
        fn change(&self, s: &mut Schema) {
            s.create_table("posts", |t| {
                t.string("title").not_null();
            });
        }
    }
}

mod m20260101000002_create_comments {
    use noolara::prelude::*;

    pub struct CreateComments;

    impl Migration for CreateComments {
        fn change(&self, s: &mut Schema) {
            s.create_table("comments", |t| {
                t.references("post").not_null();
            });
            s.add_index("posts", &["title"], false);
        }
    }
}

mod m20260101000003_create_dogs {
    use noolara::prelude::*;

    pub struct CreateDogs;

    impl Migration for CreateDogs {
        fn change(&self, s: &mut Schema) {
            s.create_table("dogs", |t| {
                t.string("name").not_null();
            });
        }
    }
}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Post {
    id: Id,
    title: String,
}
impl Model for Post {}

#[derive(Serialize, Deserialize)]
struct Broken {
    text: String,
}

impl Job for Broken {
    fn max_attempts() -> u32 {
        1
    }

    async fn perform(self, _: App) -> Result<()> {
        Err(Error::msg("it's broken"))
    }
}

struct PostsController;
impl Controller for PostsController {}

impl PostsController {
    async fn index(_: Context) -> Result<Response> {
        Ok(Response::text("posts"))
    }
}

async fn seeds(app: App) -> Result<()> {
    let db = app.db()?;
    let post = Post::create(db, Post { title: "Seeded".into(), ..Default::default() }).await?;
    Query::<()>::table("comments").insert(db, &[("post_id", post.id.to_value())]).await
}

async fn count(app: App, args: Vec<String>) -> Result<()> {
    println!("{}{}", args.iter().map(|arg| format!("{arg} ")).collect::<String>(), Post::count(app.db()?).await?);
    Ok(())
}

async fn fail(app: App, _: Vec<String>) -> Result<()> {
    Broken { text: "x".repeat(300) }.perform_later().await?;
    app.jobs().work_off().await.map(|_| ())
}

struct PostsMailbox;
impl Mailbox for PostsMailbox {
    async fn process(mail: IncomingMail) -> Result<()> {
        Post::create(mail.db()?, Post { title: mail.subject().into(), ..Default::default() }).await.map(|_| ())
    }
}

async fn work(app: App, _: Vec<String>) -> Result<()> {
    app.jobs().work_off().await.map(|_| ())
}

/// What the file with the schema says after the migrations, which `db:migrate` can't build into this
/// program.
fn schema(s: &mut Schema, url: &str) {
    s.version("20260101000002", Dialect::from_url(url).unwrap());
    s.create_table("comments", |t| {
        t.bigint("post_id").not_null();
        t.index(&["post_id"], false);
    });
    s.create_table("posts", |t| {
        t.string("title").not_null();
        t.index(&["title"], false);
    });
    s.add_foreign_key("comments", "posts");
}

fn application(config: Config) -> Application {
    let has_animals = config.databases.contains_key("animals");
    let url = config.database.url.clone();
    let has_schema = config.root.join("src/db/schema.rs").exists();
    let application = Application::with_config(config)
        .migrations(vec![Box::new(m20260101000001_create_posts::CreatePosts), Box::new(m20260101000002_create_comments::CreateComments)])
        .seeds(seeds)
        .job::<Broken>()
        .task("posts:count", "Count the posts", count)
        .mailbox::<PostsMailbox>("posts")
        .task("jobs:fail", "Do a job that fails", fail)
        .task("jobs:work_off", "Do the jobs that wait", work)
        .routes(|r| {
            r.controller::<PostsController>(|r| {
                r.get("/posts", PostsController::index).name("posts");
            });
            r.get("/about", |_c: Context| async { Ok(Response::text("about")) });
        });
    let application = if has_schema { application.schema(|s| schema(s, &url)) } else { application };
    if has_animals { application.migrations_of("animals", vec![Box::new(m20260101000003_create_dogs::CreateDogs)]) } else { application }
}

/// This one is no test, but the application: the others start the program of the tests again and
/// tell it what to do.
#[test]
fn program() -> ExitCode {
    let Ok(args) = std::env::var("PROGRAM_ARGS") else { return ExitCode::SUCCESS };
    println!("{START}");
    let code = noolara::cli::start_with(contained(), application, args.lines().map(String::from).collect());
    println!("{END}");
    code
}

/// What the program contains, as if it was built in the directory that this variable names.
fn contained() -> Files {
    let Some(dir) = std::env::var_os("PROGRAM_FILES").map(PathBuf::from) else { return Files::default() };
    let names = ["config/credentials.toml.enc", "config/environments/production.toml", "config/settings.toml"];
    let files = names.iter().filter_map(|name| Some((*name, &*std::fs::read(dir.join(name)).ok()?.leak())));
    Files::embedded(files.collect::<Vec<_>>().leak())
}

const START: &str = "== output";
const END: &str = "== end of the output";

/// A directory with an application, and a database for it.
struct Site {
    dir: tempfile::TempDir,
    url: String,
}

impl Site {
    fn new(test: &str) -> Site {
        let url = match std::env::var("TEST_DATABASE_URL") {
            Ok(server) if support::is_server() => format!("{}/noolara_test_cli_{test}", server.trim_end_matches('/')),
            _ => "sqlite://storage/blog.sqlite3".to_string(),
        };
        let site = Site { dir: tempfile::tempdir().unwrap(), url };
        let secret = "0123456789abcdef".repeat(4);
        site.write(
            "config/settings.toml",
            &format!("app_name = \"Blog\"\nsecret_key_base = \"{secret}\"\n[jobs]\nadapter = \"database\"\n"),
        );
        site.write("tests/fixtures/posts.yml", "one:\n  title: One\ntwo:\n  title: Two\n");
        site.write("src/models/post.rs", "// TODO: a body\npub struct Post;\n");
        if support::is_server() {
            site.run(&["db:drop"]);
        }
        site
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["program", "--exact", "--nocapture"]).current_dir(self.path("src/models"));
        command.env("PROGRAM_ARGS", args.join("\n")).env("DATABASE_URL", &self.url).env("NOOLARA_ENV", "development");
        for name in ["RUST_LOG", "VERSION", "STEP", "NOOLARA_ROOT", "NOOLARA_MASTER_KEY", "SECRET_KEY_BASE"] {
            command.env_remove(name);
        }
        command
    }

    /// Whether it worked, and what it had to say.
    fn run(&self, args: &[&str]) -> (bool, String) {
        outcome(&mut self.command(args))
    }

    fn ok(&self, line: &str) -> String {
        let (is_ok, text) = self.run(&line.split_whitespace().collect::<Vec<_>>());
        assert!(is_ok, "{line}: {text}");
        text
    }

    fn fails(&self, line: &str) -> String {
        let (is_ok, text) = self.run(&line.split_whitespace().collect::<Vec<_>>());
        assert!(!is_ok, "{line}: {text}");
        text
    }

    /// The posts in the database.
    fn posts(&self) -> String {
        self.ok("posts:count")
    }
}

fn outcome(command: &mut Command) -> (bool, String) {
    outcome_of(command.output().unwrap())
}

fn outcome_of(output: std::process::Output) -> (bool, String) {
    let (text, errors) = (String::from_utf8(output.stdout).unwrap(), String::from_utf8(output.stderr).unwrap());
    let text = text.split_once(&format!("{START}\n")).unwrap_or_else(|| panic!("{text}{errors}")).1;
    let text = text.split_once(END).unwrap_or_else(|| panic!("{text}{errors}")).0;
    (output.status.success(), format!("{text}{errors}").trim().to_string())
}

/// In the directory of the framework there is no application either, but the command itself.
#[test]
fn outside_of_applications() {
    let elsewhere = tempfile::tempdir().unwrap();
    for dir in [elsewhere.path(), Path::new(env!("CARGO_MANIFEST_DIR"))] {
        let run = |command: &str| {
            // Without a path there is no cargo that it could start.
            let mut program = Command::new(env!("CARGO_BIN_EXE_noolara"));
            let output = program.arg(command).current_dir(dir).env("PATH", "").env_remove("NOOLARA_ROOT").output().unwrap();
            (output.status.success(), String::from_utf8([output.stdout, output.stderr].concat()).unwrap())
        };
        let (is_ok, help) = run("help");
        assert!(is_ok && help.starts_with("Usage: noolara COMMAND"), "{help}");
        let (is_ok, error) = run("routes");
        assert!(!is_ok && error.starts_with("error: routes is for applications, and this isn't the directory of one"), "{error}");
    }
}

/// Mail servers run a program for each mail, and give it to its standard input.
#[test]
fn mails() {
    let site = Site::new("mails");
    let receive = |source: &[u8], environment: &[(&str, &str)]| {
        let mut command = site.command(&["mailbox:receive"]);
        command.envs(environment.iter().copied()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut program = command.spawn().unwrap();
        program.stdin.take().unwrap().write_all(source).unwrap();
        let output = program.wait_with_output().unwrap();
        (output.status.code(), String::from_utf8(output.stderr).unwrap())
    };
    let source = b"To: posts@example.com\r\nSubject: =?iso-8859-1?q?Caf\xe9?=\r\n\r\nHi \xff\r\n";
    // Everything that may be better later makes the mail server try again.
    let (code, error) = receive(source, &[("DATABASE_URL", "sqlite://nowhere/at/all.sqlite3?mode=ro")]);
    assert_eq!((code, error.lines().last().unwrap().starts_with("error: ")), (Some(75), true), "{error}");
    site.ok("db:prepare");
    site.ok("db:truncate_all");
    let (code, error) = receive(b"", &[]);
    assert_eq!((code, error.trim()), (Some(75), "error: there is no mail in the standard input"));

    for _ in 0..2 {
        assert_eq!(receive(source, &[]).0, Some(0));
    }
    assert!(site.ok("jobs:stats").contains("ready:     1"), "the same mail is taken once");
    assert_eq!(site.posts(), "0");
    site.ok("jobs:work_off");
    assert_eq!(site.posts(), "1");
}

/// The names of the migrations that did something, and what.
fn steps(output: &str) -> Vec<String> {
    let lines = output.lines().filter_map(|line| line.strip_prefix("== ")?.split_once(' '));
    lines.filter(|(_, line)| line.ends_with(')')).map(|(_, line)| line.split(" (").next().unwrap().to_string()).collect()
}

#[test]
fn preparing_a_database() {
    let site = Site::new("prepare");
    if support::is_server() {
        assert!(site.fails("db:migrate").contains("`cargo run -- db:create` creates it"));
    }
    let output = site.ok("db:prepare");
    assert!(output.starts_with("Created database '"), "{output}");
    let own = ["CreatePosts: migrated", "CreateComments: migrated"];
    assert!(steps(&output).ends_with(&own.map(String::from)), "{output}");
    assert!(output.contains("   create table comments (0.") && output.contains("   add index index_posts_on_title (0."), "{output}");
    assert_eq!(site.posts(), "1", "a new database gets the seeds");
    assert_eq!((site.ok("db:prepare"), site.posts()), (String::new(), "1".into()), "and an old one stays as it is");
    assert!(site.ok("db:create").starts_with("There is already a database '"));

    site.ok("db:seed");
    assert_eq!(site.posts(), "2");
    assert!(site.fails("db:fixtures:load").contains("`cargo run -- db:truncate_all` empties all of them"));
    assert_eq!(site.posts(), "2");
    site.ok("db:truncate_all");
    assert!(site.ok("db:fixtures:load").ends_with("2  posts"));
    site.ok("db:seed:replant");
    assert_eq!(site.posts(), "1");
    site.ok("db:truncate_all");
    assert_eq!((site.posts(), site.ok("db:version")), ("0".into(), "20260101000002".into()));
    site.ok("db:reset");
    assert_eq!(site.posts(), "1");
    site.ok("db:migrate:reset");
    assert_eq!(site.posts(), "0");
    site.ok("db:setup");
    assert_eq!(site.posts(), "1");

    for command in ["db:drop", "db:reset", "db:migrate:reset", "db:truncate_all", "db:seed:replant", "db:fixtures:load"] {
        let error = site.fails(&format!("{command} -e production"));
        assert!(error.starts_with(&format!("error: {command} would destroy the production database '")), "{error}");
    }
    assert_eq!(site.posts(), "1");
    assert!(site.ok("db:drop").starts_with("Dropped database '"));
}

#[test]
fn several_databases() {
    let site = Site::new("several");
    let settings = std::fs::read_to_string(site.path("config/settings.toml")).unwrap();
    site.write("config/settings.toml", &format!("{settings}\n[databases.animals]\npool = 2\n"));
    site.write("tests/fixtures/animals/dogs.yml", "rex:\n  name: Rex\n");
    if support::is_server() {
        site.ok("db:drop --database animals");
    }
    let output = site.ok("db:prepare");
    assert_eq!(output.matches("Created database '").count(), 2, "{output}");
    assert!(output.contains("[animals] == 20260101000003 CreateDogs: migrated (") && output.contains("[animals]    create table dogs (0."));
    assert!(output.contains("\n== 20260101000002 CreateComments: migrated ("), "{output}");
    assert_eq!(site.ok("db:version --database animals"), "20260101000003");
    let status = site.ok("db:migrate:status");
    assert_eq!((status.matches("Database: ").count(), status.matches("20260101000003  CreateDogs").count()), (2, 1), "{status}");
    let status = site.ok("db:migrate:status -d animals");
    assert!(status.ends_with("up      20260101000003  CreateDogs") && !status.contains("CreatePosts"), "{status}");
    site.ok("db:truncate_all");
    assert!(site.ok("db:fixtures:load").ends_with("1  animals/dogs\n     2  posts"));

    assert!(site.ok("db:rollback -d animals").contains("[animals] == 20260101000003 CreateDogs: reverted ("));
    let pending = site.fails("db:abort_if_pending_migrations");
    assert!(pending.contains("20260101000003 CreateDogs (animals)") && !pending.contains("CreatePosts"), "{pending}");
    assert_eq!(site.ok("db:migrate -d primary"), "There is nothing to migrate.");
    assert!(site.ok("db:migrate").contains("CreateDogs: migrated ("));
    let about = site.ok("about");
    assert!(about.contains("Other databases") && about.contains("animals"), "{about}");

    assert!(site.fails("db:migrate --database=plants").contains("there is no database `plants`"));
    assert!(site.fails("db:drop -e production").contains("db:drop would destroy the production databases '"));
    assert!(site.fails("db:drop -e production --database animals").contains("db:drop would destroy the production database '"));
    assert_eq!(site.ok("db:drop").matches("Dropped database '").count(), 2);
}

#[test]
fn migrating_step_by_step() {
    let site = Site::new("migrate");
    site.ok("db:create");
    let pending = site.fails("db:abort_if_pending_migrations");
    assert!(pending.contains("20260101000002 CreateComments. To resolve this issue, run `cargo run -- db:migrate`"), "{pending}");
    assert_eq!(steps(&site.ok("db:migrate VERSION=20260101000001")).last().unwrap(), "CreatePosts: migrated");
    assert_eq!(steps(&site.ok("db:forward STEP=5")), ["CreateComments: migrated"]);
    site.ok("db:abort_if_pending_migrations");
    assert_eq!(site.ok("db:migrate"), "There is nothing to migrate.");
    assert_eq!(site.ok("db:forward"), "There is nothing to migrate.");

    let output = site.ok("db:rollback");
    assert_eq!(steps(&output), ["CreateComments: reverted"]);
    assert!(output.contains("   remove index index_posts_on_title (") && output.contains("   drop table comments ("), "{output}");
    let status = site.ok("db:migrate:status");
    assert!(status.contains("up      20260101000001  CreatePosts\ndown    20260101000002  CreateComments"), "{status}");
    assert_eq!(site.ok("db:version"), "20260101000001");
    assert_eq!(site.ok("db:migrate:down VERSION=20260101000002"), "It hasn't run yet.");
    assert_eq!(steps(&site.ok("db:migrate:up VERSION=20260101000002")), ["CreateComments: migrated"]);
    assert_eq!(site.ok("db:migrate:up VERSION=20260101000002"), "It has run already.");
    assert_eq!(steps(&site.ok("db:migrate:redo")), ["CreateComments: reverted", "CreateComments: migrated"]);
    assert_eq!(steps(&site.ok("db:migrate:down VERSION=20260101000002")), ["CreateComments: reverted"]);
    assert_eq!(steps(&site.ok("db:migrate:redo VERSION=20260101000001")), ["CreatePosts: reverted", "CreatePosts: migrated"]);

    assert!(site.fails("db:migrate:up").contains("which migration? Say VERSION=x"));
    assert!(site.fails("db:migrate:up VERSION=7").contains("there is no migration with version 7"));
    assert!(site.fails("db:rollback STEP=many").contains("STEP: \"many\" is no number"));
    assert!(steps(&site.ok("db:migrate VERSION=0")).contains(&"CreatePosts: reverted".to_string()));
    assert_eq!((site.ok("db:version"), site.ok("db:rollback")), ("0".into(), "There is nothing to revert.".into()));
    site.ok("db:drop");
}

#[test]
fn the_file_with_the_schema() {
    let site = Site::new("schema");
    let read = || std::fs::read_to_string(site.path("src/db/schema.rs")).unwrap();
    site.ok("db:prepare");
    assert!(site.fails("db:schema:load").contains("the application has no schema: db:schema:dump writes one"));
    site.write("src/db/mod.rs", "");
    let output = site.ok("db:schema:dump");
    let hint = "To make new databases from it, add `pub mod schema;` to src/db/mod.rs and this to the application:";
    assert_eq!(output, format!("Wrote src/db/schema.rs\n{hint}\n    .schema(db::schema::define)"));
    let code = read();
    assert!(code.contains("s.version(\"20260101000002\", ") && code.contains("s.create_table(\"comments\", |t| {"), "{code}");
    assert_eq!(site.ok("db:schema:dump"), "src/db/schema.rs is up to date");

    // Now that it's there, it stays like the database.
    assert_eq!(site.ok("db:migrate"), "There is nothing to migrate.");
    let output = site.ok("db:rollback");
    assert!(output.ends_with("\nWrote src/db/schema.rs"), "{output}");
    assert!(read().contains("s.version(\"20260101000001\", ") && !read().contains("comments"));
    assert!(site.ok("db:migrate:redo VERSION=20260101000001").lines().all(|line| !line.starts_with("Wrote")), "nothing is different");
    assert!(site.ok("db:migrate").ends_with("\nWrote src/db/schema.rs"));
    assert_eq!(read(), code);
    site.ok("db:rollback -e test");
    assert_eq!(read(), code, "only development changes the files of an application");

    // New databases come from it.
    let output = site.ok("db:reset");
    assert!(
        output.contains("== 20260101000002 schema: loaded (") && !output.contains("CreatePosts") && !output.contains("Wrote"),
        "{output}"
    );
    assert_eq!(site.posts(), "1");
    let output = site.ok("db:migrate:reset");
    assert!(output.contains("CreatePosts: migrated") && !output.contains("schema: loaded"), "{output}");
    let error = site.fails("db:schema:load");
    assert!(error.contains("the database isn't empty: there is the table `comments` already. db:reset begins with a new one"), "{error}");
    site.ok("db:drop");
    site.ok("db:create");
    assert!(steps(&site.ok("db:schema:load")).ends_with(&["schema: loaded".to_string()]));
    assert_eq!(
        (site.ok("db:migrate"), site.ok("db:schema:dump")),
        ("There is nothing to migrate.".into(), "src/db/schema.rs is up to date".into())
    );
}

#[test]
fn the_readmes_list_all_commands() {
    let site = Site::new("readme");
    let names = |help: String| -> Vec<String> {
        // `  destroy, d GENERATOR ...              Take back what a generator did`
        let lines = help.lines().take_while(|line| *line != "Of this application");
        let lines = lines.filter(|line| line.starts_with("  ") && !line.starts_with("   ") && !line.starts_with("  -"));
        lines.filter_map(|line| line.trim_start().split([',', ' ']).next()).map(|name| format!("`{name}`")).collect()
    };
    let mut commands = names(site.ok("help"));
    commands.extend(names(site.ok("generate --help")));
    commands.sort();
    for file in ["README.md", "README.tr.md"] {
        let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
        // Only the table of commands has nothing but names in its second column.
        let rows = text.lines().filter_map(|line| line.split(" | ").nth(1)?.strip_suffix(" |"));
        let rows = rows.map(|row| row.split(' ').map(String::from).collect::<Vec<_>>());
        let rows = rows.filter(|names| names.iter().all(|name| name.starts_with('`') && name.ends_with('`')) && names.len() > 3);
        let mut listed: Vec<String> = rows.flatten().collect();
        listed.sort();
        assert_eq!(listed, commands, "{file}");
    }
}

#[test]
fn commands_of_the_application() {
    let site = Site::new("commands");
    site.ok("db:prepare");
    assert_eq!(site.ok("posts:count there are"), "there are 1", "tasks get their arguments");
    let help = site.ok("help");
    assert!(help.contains("\n  posts:count ") && help.contains("Count the posts") && help.contains("\n  db:migrate "), "{help}");
    assert_eq!((site.ok("--help"), site.ok("-h")), (help.clone(), help));
    let help = site.ok("help routes");
    assert!(help.starts_with("Usage: cargo run -- routes [options]") && help.contains("-g, --grep PATTERN"), "{help}");
    assert_eq!(site.ok("routes --help"), help);
    assert!(site.ok("help posts:count").contains("Count the posts"));
    assert!(site.ok("generate --help").contains("scaffold"));
    assert!(site.fails("help nothing").contains("there is no command `nothing`"));

    let error = site.fails("post:count");
    assert_eq!(error, "error: there is no command `post:count`: did you mean `posts:count`? `cargo run -- help` lists them all");
    assert!(site.fails("db:migrate now").contains("db:migrate doesn't know what to do with \"now\""));
    assert!(site.fails("routes -e").contains("-e needs the name of an environment"));

    let routes = site.ok("routes");
    assert!(routes.contains("posts GET  /posts      posts#index") && routes.contains("/about"), "{routes}");
    assert!(!site.ok("routes -c PostsController").contains("/about") && !site.ok("routes -g ABOUT").contains("/posts"));
    assert!(site.ok("routes -g posts -E").contains("URI Pattern       | /posts\nController#Action | posts#index"));
    assert_eq!(site.ok("routes -g nothing"), "There are no such routes.");

    let about = site.ok("about -e production");
    assert!(about.contains("Environment      production") && about.contains("Last migration   20260101000002"), "{about}");
    assert!(site.ok("notes").contains("src/models/post.rs:\n  1  [TODO] a body"));
    assert!(site.ok("stats").contains("Models                1"));
    assert_eq!(site.ok("secret").len(), 128);
    let zones = site.ok("time:zones istanbul");
    assert!(zones.starts_with("(GMT+03:00) Europe/Istanbul") && zones.lines().count() == 1, "{zones}");
    assert_eq!(site.ok("time:zones Nowhere"), "There are no such time zones.");

    site.write("tmp/mails/ada@example.com", "Hi");
    site.write("tmp/mine", "x");
    assert_eq!((site.ok("tmp:clear"), site.ok("tmp:clear")), ("Deleted tmp/mails".into(), "There is nothing to delete.".into()));
    assert!(site.path("tmp/mine").exists());
    assert!(site.ok("cache:clear").contains("in the memory of the server"));
    site.write("config/environments/staging.toml", "[cache]\nstore = \"file\"\n");
    let kept = format!("tmp/cache/{}/{}", "ab", "0".repeat(62));
    site.write(&kept, "\nx");
    assert_eq!(site.ok("cache:clear -e staging"), "The cache is empty now (file).");
    assert!(!site.path(&kept).exists());
    assert!(site.fails("generate job Report").contains("there is no Cargo.toml"));
    site.write("Cargo.toml", "[package]\nname = \"blog\"\n");
    assert!(site.fails("generate job Report").contains("there is no src/routes.rs"));
    site.write("src/routes.rs", "// the routes\n");
    site.ok("generate job Report");
    assert!(site.path("src/jobs/report_job.rs").exists());
    site.ok("db:drop");
}

#[test]
fn failed_jobs() {
    let site = Site::new("jobs");
    site.ok("db:prepare");
    assert_eq!(site.ok("jobs:failed"), "There are no failed jobs.");
    site.ok("jobs:fail");
    assert!(site.ok("jobs:stats").contains("failed:    1"));
    let failed = site.ok("jobs:failed");
    assert!(
        failed.starts_with("#1 Broken {\"text\":\"xxx") && failed.contains("xxx...\n") && failed.ends_with("1 attempts: it's broken"),
        "{failed}"
    );
    assert!(site.ok("jobs:failed --full").contains(&"x".repeat(300)));
    assert!(site.fails("jobs:retry one").contains("\"one\" is not the id of a job"));
    assert_eq!(site.ok("jobs:retry 1"), "Job #1 will be tried again");
    assert!(site.ok("jobs:stats").contains("ready:     1"));
    assert_eq!(site.ok("jobs:discard"), "Failed jobs that are forgotten: 0");
    site.ok("db:drop");
}

/// An editor for the credentials that writes this into them, and keeps what was there in `before`.
#[cfg(unix)]
fn edit(site: &Site, content: &str, args: &[&str]) -> (bool, String) {
    use std::os::unix::fs::PermissionsExt;
    let (editor, before, private) = (site.path("editor.sh"), site.path("before"), site.path("private"));
    site.write("editor.sh", &format!("#!/bin/sh\ncp \"$2\" \"{}\"\ncat > \"$2\" <<'END'\n{content}\nEND\n", before.display()));
    std::fs::set_permissions(&editor, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(&private).unwrap();
    let mut command = site.command(args);
    command.env_remove("VISUAL").env("EDITOR", format!("{} --wait", editor.display())).env("TMPDIR", private).stdin(Stdio::null());
    outcome(&mut command)
}

#[cfg(unix)]
#[test]
fn credentials() {
    let site = Site::new("credentials");
    let edit = |content: &str, args: &[&str]| edit(&site, content, args);
    assert!(site.fails("credentials:show").contains("`cargo run -- credentials:edit` makes one"));
    let (is_ok, output) = edit("[aws]\nkey = \"abc\"", &["credentials:edit"]);
    assert!(is_ok && output.contains("config/credentials.toml.enc is encrypted and saved.\nIts key is in config/master.key"), "{output}");
    let read = |path: &str| std::fs::read_to_string(site.path(path)).unwrap();
    assert!(read("before").contains("secret_key_base = \"") && !read("config/credentials.toml.enc").contains("abc"));
    assert_eq!((site.ok("credentials:show"), site.ok("credentials:fetch aws.key")), ("[aws]\nkey = \"abc\"".into(), "abc".into()));
    assert!(site.fails("credentials:fetch aws.secret").contains("the credentials have no aws.secret"));

    let (is_ok, output) = edit("[aws", &["credentials:edit"]);
    assert!(!is_ok && output.contains("invalid TOML"), "{output}");
    assert_eq!(read("before"), "[aws]\nkey = \"abc\"\n");
    assert_eq!(edit("[aws]\nkey = \"abc\"", &["credentials:edit"]).1, "Nothing has changed.");

    // Of an environment, once someone asks for them.
    let (is_ok, output) = edit("key = \"live\"", &["credentials:edit", "-e", "production"]);
    assert!(is_ok && output.contains("config/credentials/production.toml.enc"), "{output}");
    assert_eq!((site.ok("credentials:fetch key -e production"), site.ok("credentials:fetch aws.key")), ("live".into(), "abc".into()));
    assert!(site.fails("credentials:show -e staging").contains("there is no "));

    // What a command prints for them is all that encrypted attributes need.
    let output = site.ok("db:encryption:init");
    let (is_ok, _) = edit(&output[output.find("[encryption]").unwrap()..], &["credentials:edit"]);
    assert!(is_ok && !output.contains("previous_keys"), "{output}");
    assert_eq!(site.ok("credentials:fetch encryption.key").len(), 64);
    assert!(site.ok("db:encryption:init").contains("Move it to `previous_keys"));
    assert_eq!(std::fs::read_dir(site.path("private")).unwrap().count(), 0, "nothing readable is left");
}

/// One that contains its files needs nothing but the key to its credentials.
#[cfg(unix)]
#[test]
fn a_program_alone() {
    let site = Site::new("alone");
    site.write("config/environments/production.toml", "app_name = \"The blog\"\n");
    assert!(edit(&site, "[aws]\nkey = \"abc\"", &["credentials:edit"]).0);
    let key = std::fs::read_to_string(site.path("config/master.key")).unwrap();

    let elsewhere = tempfile::tempdir().unwrap();
    let run = |line: &str, variables: &[(&str, &str)]| {
        let mut command = site.command(&line.split_whitespace().collect::<Vec<_>>());
        command.current_dir(elsewhere.path()).env("PROGRAM_FILES", site.dir.path()).env_remove("NOOLARA_ENV");
        outcome(command.envs(variables.iter().copied()))
    };
    let ok = |line: &str| {
        let (is_ok, text) = run(line, &[("NOOLARA_MASTER_KEY", key.as_str())]);
        assert!(is_ok, "{line}: {text}");
        text
    };
    ok("db:prepare");
    assert_eq!(ok("posts:count"), "1");
    // What was written isn't left in another file.
    assert!(!elsewhere.path().join("storage/blog.sqlite3-wal").exists());
    assert_eq!(ok("credentials:fetch aws.key"), "abc");
    let about = ok("about");
    for line in ["Application      The blog\n", "Environment      production\n", "In the program   3 files\n"] {
        assert!(about.contains(line), "{about}");
    }
    assert!(ok("about -e development").contains("Application      Blog\n"));

    // The key isn't in there.
    let (is_ok, text) = run("credentials:show", &[]);
    assert!(!is_ok && text.contains("needs ") && text.contains("NOOLARA_MASTER_KEY"), "{text}");

    // What is there takes the place of what is in the program.
    std::fs::create_dir_all(elsewhere.path().join("config/environments")).unwrap();
    std::fs::write(elsewhere.path().join("config/environments/production.toml"), "app_name = \"Another blog\"\n").unwrap();
    assert!(ok("about").contains("Application      Another blog\n"));
    let (is_ok, text) = run("about", &[("CONFIG_PATH", "nowhere.toml")]);
    assert!(!is_ok && text.contains("CONFIG_PATH: there is no file nowhere.toml"), "{text}");
    ok("db:drop -e development");
}

/// Building a program takes long, so for these tests this one only does as if. The one in
/// `generated.rs` is real.
#[cfg(unix)]
const CARGO: &str = r#"#!/bin/sh
case "$1" in
    build) sleep 0.5; cat "$BUILD/messages"; exit "$(cat "$BUILD/status")" ;;
    run) exec "$PROGRAM" program --exact --nocapture ;;
esac
"#;

/// `noolara dev`, which works on the application of a site.
#[cfg(unix)]
struct Workshop {
    port: u16,
    tool: Child,
    /// What it and its servers have to say.
    lines: mpsc::Receiver<String>,
}

#[cfg(unix)]
impl Workshop {
    fn new(site: &Site) -> Workshop {
        use std::os::unix::fs::PermissionsExt;
        site.write("Cargo.toml", "[package]\nname = \"blog\"\n");
        site.write("bin/cargo", CARGO);
        std::fs::set_permissions(site.path("bin/cargo"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut tool = Self::tool(site, port).spawn().unwrap();
        let (sender, lines) = mpsc::channel();
        let output = BufReader::new(tool.stderr.take().unwrap());
        std::thread::spawn(move || output.lines().map_while(|line| sender.send(line.ok()?).ok()).for_each(drop));
        Workshop { port, tool, lines }
    }

    fn tool(site: &Site, port: u16) -> Command {
        let mut tool = site.command(&["server"]);
        let mut command = Command::new(env!("CARGO_BIN_EXE_noolara"));
        for (name, value) in tool.current_dir(site.dir.path()).get_envs() {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        let path = std::env::var("PATH").unwrap();
        command.env("PATH", format!("{}:{path}", site.path("bin").display())).env("PROGRAM", std::env::current_exe().unwrap());
        command.env("BUILD", site.path("build")).args(["dev", "--port", &port.to_string()]).current_dir(site.path("src/models"));
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        command
    }

    /// A file is written, and cargo is going to say this about it.
    fn change(site: &Site, file: &str, content: &str, messages: &str, status: u8) {
        site.write("build/messages", messages);
        site.write("build/status", &status.to_string());
        site.write(file, content);
    }

    /// Wait until somebody says this.
    fn hear(&self, words: &str) {
        let end = Instant::now() + Duration::from_secs(20);
        let mut heard = String::new();
        while let Ok(line) = self.lines.recv_timeout(end.saturating_duration_since(Instant::now())) {
            if line.contains(words) {
                return;
            }
            heard.push_str(&format!("{line}\n"));
        }
        panic!("nobody has said {words:?}:\n{heard}");
    }

    fn connect(&self) -> TcpStream {
        let connection = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        connection.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        connection
    }

    /// Like browsers, this asks again if there is somebody else to ask.
    fn ask(&self, request: &str) -> String {
        loop {
            let answer = ask(self.connect(), request);
            if !answer.starts_with("HTTP/1.1 307 ") {
                return answer;
            }
        }
    }
}

#[cfg(unix)]
fn ask(mut connection: TcpStream, request: &str) -> String {
    write!(connection, "{request} HTTP/1.1\r\nhost: localhost\r\naccept: text/html\r\nconnection: close\r\n\r\n").unwrap();
    let mut answer = String::new();
    connection.read_to_string(&mut answer).unwrap();
    answer
}

#[cfg(unix)]
impl Drop for Workshop {
    fn drop(&mut self) {
        // Its server ends with it.
        let _ = Command::new("sh").args(["-c", &format!("kill {}", self.tool.id())]).status();
        let _ = self.tool.wait();
    }
}

#[cfg(unix)]
#[test]
fn developing() {
    let site = Site::new("developing");
    site.ok("db:prepare");
    Workshop::change(&site, "src/main.rs", "", "", 0);
    let workshop = Workshop::new(&site);
    workshop.hear("Listening on http://127.0.0.1:");
    let answer = workshop.ask("GET /posts");
    assert!(answer.starts_with("HTTP/1.1 200 ") && answer.ends_with("\r\n\r\nposts"), "{answer}");

    let taken = Workshop::tool(&site, workshop.port).output().unwrap();
    let error = String::from_utf8(taken.stderr).unwrap();
    assert!(!taken.status.success() && error.contains("another program is using this port"), "{error}");

    // Browsers keep a connection for the next request.
    let mut kept = workshop.connect();
    write!(kept, "HEAD /posts HTTP/1.1\r\nhost: localhost\r\n\r\n").unwrap();
    assert!(kept.read(&mut [0; 4096]).unwrap() > 0);
    let mistake =
        r#"{"reason":"compiler-message","message":{"level":"error","message":"no `x`","rendered":"\u001b[1merror\u001b[0m: no `x`\n"}}"#;
    Workshop::change(&site, "src/models/post.rs", "x", mistake, 101);
    workshop.hear("=> src/models/post.rs has changed");
    workshop.hear("Stopping");
    assert_eq!(kept.read(&mut [0; 4096]).unwrap(), 0, "that request must not get here");
    // It has to wait until cargo is ready.
    let answer = workshop.ask("GET /posts");
    assert!(answer.starts_with("HTTP/1.1 500 ") && answer.contains("<span class=\"bold\">error</span>: no `x`</pre>"), "{answer}");
    workshop.hear("error: no `x`");
    assert!(!workshop.ask("POST /posts").contains("<script>"));

    // The page waits for this.
    let connection = workshop.connect();
    let waiting = std::thread::spawn(move || ask(connection, "GET /noolara/dev/wait"));
    std::thread::sleep(Duration::from_millis(100));
    Workshop::change(&site, "src/models/post.rs", "y", "", 0);
    assert!(waiting.join().unwrap().starts_with("HTTP/1.1 204 "));
    let answer = workshop.ask("GET /posts");
    assert!(answer.ends_with("posts"), "nobody is turned away meanwhile: {answer}");
    // A new program starts with the settings that are there now.
    Workshop::change(&site, "config/environments/development.toml", "app_name = [", "", 0);
    for _ in 0..2 {
        workshop.hear("=> The application has ended by itself (exit status: ");
        assert!(workshop.ask("GET /posts").contains("<button>Try it again</button>"));
        assert!(workshop.ask("POST /noolara/dev/retry").starts_with("HTTP/1.1 204 "));
    }
    Workshop::change(&site, "config/environments/development.toml", "app_name = \"Blog\"", "", 0);
    workshop.hear("=> config/environments/development.toml has changed");
    assert!(workshop.ask("GET /posts").ends_with("posts"));

    let port = workshop.port;
    drop(workshop);
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "all of them have ended");
}
