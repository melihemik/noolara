//! Applications that the generators write, checked like those of everybody else: they're formatted,
//! Clippy has nothing to say, and their tests pass. Building them takes minutes, so it's only done
//! on request, with the server in `TEST_DATABASE_URL` if there is one:
//! `cargo test --test generated -- --ignored`

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

struct App {
    dir: tempfile::TempDir,
    name: &'static str,
    /// The server, and what `noolara new` calls its kind.
    server: Option<(String, &'static str)>,
}

impl App {
    fn new(name: &'static str, options: &str) -> App {
        let server = std::env::var("TEST_DATABASE_URL").ok().filter(|url| !url.is_empty()).map(|url| {
            let kind = if url.starts_with("mysql") { "mysql" } else { "postgresql" };
            (url.trim_end_matches('/').to_string(), kind)
        });
        let app = App { dir: tempfile::tempdir().unwrap(), name, server };
        let kind = app.server.as_ref().map_or("sqlite", |(_, kind)| kind);
        app.run(app.dir.path(), env!("CARGO_BIN_EXE_noolara"), &format!("new {name} --path {ROOT} --database {kind} --skip-git {options}"));
        app
    }

    /// Run the generators, one in each line.
    fn generate(&self, lines: &str) {
        self.generate_in("", lines);
    }

    /// The same in a directory of the application, such as that of an engine.
    fn generate_in(&self, dir: &str, lines: &str) {
        for line in lines.lines().map(str::trim).filter(|line| !line.is_empty()) {
            self.run(&self.root().join(dir), env!("CARGO_BIN_EXE_noolara"), &format!("generate {line}"));
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join(self.name)
    }

    fn cargo(&self, args: &str) -> String {
        self.run(&self.root(), env!("CARGO"), args)
    }

    fn command(&self, dir: &Path, program: &str, args: &str) -> Command {
        let mut command = Command::new(program);
        command.args(args.split_whitespace()).current_dir(dir);
        command.env("CARGO_TARGET_DIR", format!("{ROOT}/target/generated")).env("CARGO_INCREMENTAL", "0");
        if let Some((server, _)) = &self.server {
            command.env("DATABASE_URL", format!("{server}/noolara_{}", self.name.replace('-', "_")));
        }
        for name in ["NOOLARA_ENV", "RUST_LOG", "VERSION", "STEP"] {
            command.env_remove(name);
        }
        command
    }

    fn run(&self, dir: &Path, program: &str, args: &str) -> String {
        let output = self.command(dir, program, args).output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "{args}:\n{text}");
        text
    }

    /// Everything that somebody would do with it.
    fn check(&self) {
        self.cargo("fmt --all --check");
        self.cargo("clippy --quiet --workspace --all-targets -- -D warnings");
        assert!(self.cargo("test --workspace").contains("test result: ok"));
        if self.root().join("tests/system").exists() {
            self.cargo("clippy --quiet --test system -- -D warnings");
            assert!(self.cargo("test --test system").contains("test result: ok"));
        }
        if self.server.is_some() {
            self.cargo("run --quiet -- db:drop");
        }
        self.cargo("run --quiet -- db:prepare");
        self.cargo("run --quiet -- db:rollback STEP=2");
        self.cargo("run --quiet -- db:migrate");
        self.cargo("run --quiet -- db:abort_if_pending_migrations");
        assert!(self.cargo("run --quiet -- routes").contains("#index"));
        if self.server.is_some() {
            self.cargo("run --quiet -- db:drop");
        }
    }

    /// With `noolara dev`, browsers get what a file of an engine says now, and what the compiler has
    /// to say about it.
    #[cfg(unix)]
    fn check_dev(&self, engine: &str) {
        self.cargo("run --quiet -- db:prepare");
        let port = free_port();
        let mut tool = self.command(&self.root(), env!("CARGO_BIN_EXE_noolara"), &format!("dev -p {port}"));
        let mut tool = tool.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let file = self.root().join(format!("engines/{engine}/src/routes.rs"));
        let (before, mark) = (std::fs::read_to_string(&file).unwrap(), "        // noolara:routes");
        let mut answers = Vec::new();
        for (words, status, content) in [("greeting", 500, "cannot find value `greeting`"), ("\"hello\"", 200, "\r\n\r\nhello")] {
            let route = format!("        r.get(\"/hello\", |_c: Context| async {{ Ok(Response::text({words})) }});\n{mark}");
            std::fs::write(&file, before.replace(mark, &route)).unwrap();
            // It takes a moment until the change is noticed. From then on, requests wait.
            let answer = (0..100).find_map(|_| {
                std::thread::sleep(Duration::from_millis(100));
                let answer = get(port, &format!("/{engine}/hello")).unwrap_or_default();
                (answer.starts_with(&format!("HTTP/1.1 {status} ")) && answer.contains(content)).then_some(content)
            });
            answers.push(answer);
        }
        std::fs::write(&file, before).unwrap();
        Command::new("sh").args(["-c", &format!("kill {}", tool.id())]).status().unwrap();
        assert!(tool.wait().unwrap().success());
        assert_eq!(answers, [Some("cannot find value `greeting`"), Some("\r\n\r\nhello")]);
        if self.server.is_some() {
            self.cargo("run --quiet -- db:drop");
        }
    }

    /// Built like for production, the program is all that a server needs. These are the pages that
    /// it shows, and something that has to be on each of them.
    fn check_program(&self, engines: &[&str], pages: &[(&str, &str)]) {
        // `--release` would build everything that noolara depends on once more.
        let parts = engines.iter().chain([&self.name]).map(|part| format!("--config profile.dev.package.{part}.debug-assertions=false"));
        self.cargo(&format!("build --quiet {}", parts.collect::<Vec<_>>().join(" ")));
        let server = self.dir.path().join("server");
        std::fs::create_dir(&server).unwrap();
        std::fs::copy(format!("{ROOT}/target/generated/debug/{}", self.name), server.join("program")).unwrap();
        std::fs::rename(self.root(), self.dir.path().join("away")).unwrap();

        let port = free_port();
        let command = |args: &str| {
            let mut command = Command::new(server.join("program"));
            command.args(args.split_whitespace()).current_dir(&server).env_remove("NOOLARA_ENV").env_remove("RUST_LOG");
            if let Some((server, _)) = &self.server {
                command.env("DATABASE_URL", format!("{server}/noolara_{}", self.name.replace('-', "_")));
            }
            command.env("SECRET_KEY_BASE", "0123456789abcdef".repeat(4)).env("NOOLARA__SECURITY__FORCE_SSL", "false");
            command
        };
        let run = |args: &str| {
            let output = command(args).output().unwrap();
            let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            assert!(output.status.success(), "{args}:\n{text}");
            text
        };
        run("db:prepare");
        let about = run("about");
        assert!(about.contains("production\n") && about.contains("In the program"), "{about}");

        let mut child = command(&format!("server -p {port} -b 127.0.0.1")).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let answers: Vec<_> = pages.iter().map(|(path, _)| get(port, path)).collect();
        child.kill().unwrap();
        child.wait().unwrap();
        for ((path, content), answer) in pages.iter().zip(answers) {
            let answer = answer.unwrap_or_else(|| panic!("no answer for {path}"));
            assert!(answer.starts_with("HTTP/1.1 200 ") && answer.contains(content), "{path}: {answer}");
        }

        std::fs::rename(self.dir.path().join("away"), self.root()).unwrap();
        if self.server.is_some() {
            self.cargo("run --quiet -- db:drop");
        }
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// What the server at this port says, as soon as there is one.
fn get(port: u16, path: &str) -> Option<String> {
    let mut stream = (0..100).find_map(|_| {
        std::thread::sleep(Duration::from_millis(50));
        TcpStream::connect(("127.0.0.1", port)).ok()
    })?;
    write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").ok()?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).ok()?;
    Some(String::from_utf8_lossy(&answer).into_owned())
}

#[test]
#[ignore = "takes minutes"]
fn pages() {
    let app = App::new("noolara-shop", "");
    app.generate(
        "authentication
        model Category name:string!:uniq
        scaffold Post title:string{80}!:uniq body:text user:references category:references views:integer price:decimal{10,2} \
            rating:float published:boolean due_on:date starts_at:datetime opens_at:time cover:attachment photos:attachments \
            type:string data:json --system-test
        scaffold admin/product name:string! price:decimal --system-test
        scaffold Note text:text key:uuid --primary-key-type uuid
        scaffold Mark note:references place:string
        scaffold News title:string --system-test
        scaffold Article title:string! body:rich_text! summary:rich_text cover:attachment --system-test
        scaffold admin/page body:rich_text --primary-key-type uuid
        model Comment body:text! subject:references{polymorphic}
        scaffold Reaction emoji:string! target:references{post.note.reaction} author:references{user} --system-test
        scaffold Profile user:references:uniq bio:text --system-test
        resource Tag name:string
        migration AddPlaceToTags place:references{post.category}
        migration RemovePlaceFromTags place:references{post.category}
        migration AddSlugToPosts slug:string:index
        migration RemoveSlugFromPosts slug:string
        migration CreateJoinTablePostsTags posts tags
        controller Pages about contact
        controller admin/dashboard index
        mailer User welcome receipt
        mailbox Replies
        job Cleanup --queue=low
        job PublishPost post:references at:datetime note:text
        channel Chat speak
        stimulus clipboard
        task reports send clean
        integration_test checkout
        system_test checkout
        scaffold Dog name:string! age:integer photo:attachment --database=animals --system-test",
    );
    let settings = app.root().join("config/settings.toml");
    let content = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(settings, content + "\n[databases.animals]\n").unwrap();
    app.check();
}

#[test]
#[ignore = "takes minutes"]
fn api() {
    let app = App::new("noolara-api", "--api");
    app.generate(
        "model User name:string email:email!:uniq password:digest api_key:token
        scaffold Post title:string{80}!:uniq body:text user:references views:integer price:decimal{10,2} rating:float \
            published:boolean due_on:date starts_at:datetime opens_at:time cover:attachment data:json key:uuid
        scaffold admin/product name:string! price:decimal owner:references{polymorphic}
        scaffold Profile user:references:uniq bio:text
        scaffold Article title:string! body:rich_text!
        scaffold Like liked:references{post.article}:uniq user:references
        controller Status show
        job Cleanup
        mailer User welcome
        mailbox Support
        mailbox Rest --no-test",
    );
    app.check();
}

/// An engine alone, with everything that can be generated in it.
#[test]
#[ignore = "takes minutes"]
fn engine() {
    let app = App::new("noolara-parts", "--engine");
    app.generate(
        "model Maker name:string!:uniq
        scaffold Product title:string{80}!:uniq body:text maker:references price:decimal{10,2} published:boolean due_on:date \
            starts_at:datetime cover:attachment photos:attachments data:json --system-test
        scaffold admin/vendor name:string! --system-test
        scaffold Note text:text key:uuid --primary-key-type uuid
        scaffold Article title:string! body:rich_text! --system-test
        scaffold Review text:text subject:references{product,maker} author:references{maker} --system-test
        resource Tag name:string
        migration CreateJoinTableProductsTags products tags
        migration AddSlugToProducts slug:string:index
        controller Pages about contact
        controller admin/dashboard index
        mailer Order receipt
        mailbox Orders
        job Cleanup --queue=low
        job PublishProduct product:references at:datetime
        channel Chat speak
        stimulus clipboard
        task reports send clean
        integration_test checkout
        system_test checkout",
    );
    app.check();
}

/// An application with engines in its directory, which have some of the same names.
#[test]
#[ignore = "takes minutes"]
fn application_with_engines() {
    let app = App::new("noolara-site", "");
    let new = |args: &str| app.run(&app.root(), env!("CARGO_BIN_EXE_noolara"), &format!("new {args} --engine --skip-git"));
    new("engines/shop");
    new("engines/stock-api --api");
    let generators = "model Maker name:string!
        scaffold Product title:string! maker:references
        job Cleanup
        mailer Order receipt
        channel Chat speak
        task reports send";
    app.generate_in("engines/shop", generators);
    app.generate_in("engines/stock-api", "scaffold Product title:string!\n job Cleanup");
    app.generate(generators);
    #[cfg(unix)]
    app.check_dev("shop");
    app.check_program(
        &["shop", "stock-api"],
        &[
            ("/", "<title>"),
            ("/products", "/assets/application.css?v="),
            ("/shop/products", "/assets/shop/application.css?v="),
            ("/assets/application.css", "{"),
            ("/assets/shop/application.css", "{"),
            ("/stock_api/products", "[]"),
            ("/robots.txt", "What crawlers may visit"),
        ],
    );
    app.generate("authentication\n migration AddStockToProducts stock:integer");
    app.check();
}
