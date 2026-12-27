//! Applications that the generators write, checked like those of everybody else: they're formatted,
//! Clippy has nothing to say, and their tests pass. Building them takes minutes, so it's only done
//! on request, with the server in `TEST_DATABASE_URL` if there is one:
//! `cargo test --test generated -- --ignored`

use std::path::Path;
use std::process::Command;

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
        for line in lines.lines().map(str::trim).filter(|line| !line.is_empty()) {
            self.run(&self.dir.path().join(self.name), env!("CARGO_BIN_EXE_noolara"), &format!("generate {line}"));
        }
    }

    fn cargo(&self, args: &str) -> String {
        self.run(&self.dir.path().join(self.name), env!("CARGO"), args)
    }

    fn run(&self, dir: &Path, program: &str, args: &str) -> String {
        let mut command = Command::new(program);
        command.args(args.split_whitespace()).current_dir(dir);
        command.env("CARGO_TARGET_DIR", format!("{ROOT}/target/generated")).env("CARGO_INCREMENTAL", "0");
        if let Some((server, _)) = &self.server {
            command.env("DATABASE_URL", format!("{server}/noolara_{}", self.name.replace('-', "_")));
        }
        for name in ["NOOLARA_ENV", "RUST_LOG", "VERSION", "STEP"] {
            command.env_remove(name);
        }
        let output = command.output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "{args}:\n{text}");
        text
    }

    /// Everything that somebody would do with it.
    fn check(&self) {
        self.cargo("fmt --check");
        self.cargo("clippy --quiet --all-targets -- -D warnings");
        assert!(self.cargo("test").contains("test result: ok"));
        if self.dir.path().join(self.name).join("tests/system").exists() {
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
        assert!(self.cargo("run --quiet -- routes").contains("posts#index"));
        if self.server.is_some() {
            self.cargo("run --quiet -- db:drop");
        }
    }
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
    let settings = app.dir.path().join(app.name).join("config/settings.toml");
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
