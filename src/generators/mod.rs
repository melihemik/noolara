//! Code generators: `noolara new`, `generate` and `destroy`.
//!
//! ```text
//! noolara generate scaffold Post title:string! body:text user:references
//! noolara generate migration AddPublishedAtToPosts published_at:datetime:index
//! noolara generate controller Pages about contact
//! noolara destroy scaffold Post
//! ```
//!
//! `noolara generate` alone lists all of them, and `noolara generate model --help` says more about
//! one. What an application always wants differently goes into `config/settings.toml`:
//!
//! ```toml
//! [generators]
//! primary_key_type = "uuid"
//! fixture = false
//! ```
//!
//! And if the code itself should look different, `lib/templates` can have templates that take the
//! place of the [built-in ones](https://github.com/melihemik/noolara/tree/main/src/generators/templates),
//! such as `lib/templates/scaffold/index.html.tt`.
//!
//! `noolara new shop --engine` makes an [engine](crate::app::engine). What is generated there belongs
//! to it, because its settings say `engine = "shop"`: the model `Product` has the table
//! `shop_products`, for example, and its templates are in `app/views/shop/products`.

mod app;
mod authentication;
mod channel;
mod controller;
mod engine;
mod field;
mod files;
mod integration_test;
mod job;
mod mailbox;
mod mailer;
mod migration;
mod model;
mod name;
mod rich_text;
mod scaffold;
mod stimulus;
mod system_test;
mod task;
mod templates;

pub use app::new_app;

use crate::app::databases::PRIMARY;
use crate::error::{Error, Result};
use crate::support::{camelize, similar};
use files::{Files, OnConflict};
use minijinja::{Value, context};
use name::Name;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;

/// One of the generators.
struct Generator {
    name: &'static str,
    arguments: &'static str,
    about: &'static str,
    /// Those of [`OPTIONS`] that change something here.
    options: &'static [&'static str],
    details: &'static str,
    run: fn(&Run) -> Result<()>,
}

const GENERATORS: &[Generator] = &[
    Generator {
        name: "scaffold",
        arguments: "NAME [field:type ...]",
        about: "All it takes to manage records: model, controller, views, routes, tests",
        options: &["api", "migration", "timestamps", "primary-key-type", "database", "routes", "fixture", "test", "system-test"],
        details: SCAFFOLD_HELP,
        run: scaffold::scaffold,
    },
    Generator {
        name: "scaffold_controller",
        arguments: "NAME [field:type ...]",
        about: "The same for a model that exists already",
        options: &["api", "primary-key-type", "database", "routes", "test", "system-test"],
        details: SCAFFOLD_HELP,
        run: scaffold::scaffold_controller,
    },
    Generator {
        name: "resource",
        arguments: "NAME [field:type ...]",
        about: "Model, routes, and a controller with nothing in it",
        options: &["migration", "timestamps", "primary-key-type", "database", "routes", "fixture"],
        details: FIELD_HELP,
        run: scaffold::resource,
    },
    Generator {
        name: "model",
        arguments: "NAME [field:type ...]",
        about: "A model with its migration and fixtures",
        options: &["migration", "timestamps", "primary-key-type", "database", "fixture"],
        details: FIELD_HELP,
        run: model::model,
    },
    Generator {
        name: "migration",
        arguments: "NAME [field:type ...]",
        about: "A change to the database",
        options: &["timestamps", "primary-key-type", "database"],
        details: MIGRATION_HELP,
        run: migration::migration,
    },
    Generator {
        name: "controller",
        arguments: "NAME [action ...]",
        about: "A controller with views and routes for some actions",
        options: &["api", "routes", "test"],
        details: "
Examples:
  generate controller Pages about contact
  generate controller admin/dashboard index
",
        run: controller::controller,
    },
    Generator {
        name: "authentication",
        arguments: "",
        about: "Users who sign up, sign in, and get a new password by mail",
        options: &["primary-key-type", "test"],
        details: AUTHENTICATION_HELP,
        run: authentication::authentication,
    },
    Generator {
        name: "rich_text",
        arguments: "",
        about: "An editor for texts with formatting, pictures and files",
        options: &[],
        details: "
The editor is Trix. It's added to app/javascript/application.js and to the layout, and what the
texts look like is in app/assets/stylesheets/rich_text.css and app/views/rich_text. The first
scaffold with such a field does the same.

Example:
  generate scaffold Post title:string! body:rich_text
",
        run: rich_text::rich_text,
    },
    Generator {
        name: "mailer",
        arguments: "NAME [mail ...]",
        about: "Mails with their templates and previews",
        options: &[],
        details: "
Example:
  generate mailer User welcome receipt
",
        run: mailer::mailer,
    },
    Generator {
        name: "mailbox",
        arguments: "NAME",
        about: "Does something with the mails that the application gets",
        options: &["test"],
        details: "
src/mailboxes/mod.rs says which mails these are: at first those to the name of the mailbox. There can
be parameters in the address, such as `reply+:token@example.com`.

Example:
  generate mailbox support           gets the mails to support@example.com
",
        run: mailbox::mailbox,
    },
    Generator {
        name: "job",
        arguments: "NAME [field:type ...]",
        about: "Work that is done in the background",
        options: &["queue"],
        details: "
The fields are what the job needs to know. They have the same types as those of a model:
`generate model --help` lists them.

Examples:
  generate job WeeklyReport --queue=low
  generate job SendInvoice order:references copies:integer
",
        run: job::job,
    },
    Generator {
        name: "channel",
        arguments: "NAME [action ...]",
        about: "A channel for live updates, and a script that subscribes to it",
        options: &[],
        details: "
Example:
  generate channel Chat speak
",
        run: channel::channel,
    },
    Generator {
        name: "stimulus",
        arguments: "NAME",
        about: "A Stimulus controller, for behavior in the browser",
        options: &[],
        details: "
Example:
  generate stimulus clipboard        used as data-controller=\"clipboard\"
",
        run: stimulus::stimulus,
    },
    Generator {
        name: "task",
        arguments: "NAME [task ...]",
        about: "Commands of your own",
        options: &[],
        details: "
Example:
  generate task reports send clean   run them with `cargo run -- reports:send`
",
        run: task::task,
    },
    Generator {
        name: "integration_test",
        arguments: "NAME",
        about: "A test that goes through several pages",
        options: &[],
        details: "
Example:
  generate integration_test checkout
",
        run: integration_test::integration_test,
    },
    Generator {
        name: "system_test",
        arguments: "NAME",
        about: "A test that uses the application in a browser",
        options: &[],
        details: "
Such a test takes longer than others, but it also finds out whether styles and scripts do what they
should. `cargo test` leaves them out, and `cargo test --test system` runs them.

Example:
  generate system_test checkout
",
        run: system_test::system_test,
    },
];

const FIELD_HELP: &str = "
Fields are a name and a type, and can have more to them:
  title:string!                there is always a value
  email:email:uniq             no two records have the same (`index` makes it fast to find)
  code:string{8}               at most 8 characters
  price:decimal{10,2}          10 digits, 2 of them after the point
  user:references              belongs to a User
  author:references{user}      belongs to a User as well, who is called author here
  owner:references{user,team}  belongs to a User or to a Team
  owner:references{polymorphic}
                               has the key and the type of any record
  password:digest              asked for twice, and only its digest is saved
  api_key:token                a random secret
  cover:attachment             a file; photos:attachments are several
  body:rich_text               written in an editor, with formatting, pictures and files

Shells have their own idea of {10,2} and {user,team}, unless there are quotes around the field.
{10.2} and {user.team} are the same without them.

Types:
  string text email integer smallint bigint float decimal boolean datetime date time
  binary json uuid references digest token attachment attachments rich_text

Example:
  generate model Post title:string! body:text user:references
";

const SCAFFOLD_HELP: &str = "
Fields are a name and a type: title:string! price:decimal{10,2} user:references cover:attachment
`generate model --help` lists all types.

Examples:
  generate scaffold Post title:string! body:rich_text user:references
  generate scaffold admin/post title:string! --api
";

const MIGRATION_HELP: &str = "
Some names say what to do:
  generate migration CreatePosts title:string! user:references
  generate migration AddViewsToPosts views:integer
  generate migration AddUserToPosts user:references
  generate migration RemoveViewsFromPosts views:integer
  generate migration CreateJoinTablePostsTags posts tags

Fields are the same as those of models: `generate model --help` lists them.
";

const AUTHENTICATION_HELP: &str = "
From then on all pages need someone who is signed in, except for those that are listed in
src/controllers/authentication.rs.
";

/// What changes the work of generators.
struct Opt {
    name: &'static str,
    usage: &'static str,
    about: &'static str,
    default: &'static str,
}

const OPTIONS: &[Opt] = &[
    Opt { name: "api", usage: "--api", about: "JSON only: no forms and no views", default: "false" },
    Opt { name: "migration", usage: "--no-migration", about: "The table is there already", default: "true" },
    Opt { name: "timestamps", usage: "--no-timestamps", about: "Without created_at and updated_at", default: "true" },
    Opt { name: "primary-key-type", usage: "--primary-key-type=uuid", about: "UUIDs instead of numbers", default: "bigint" },
    Opt { name: "database", usage: "--database=NAME", about: "In another database than the main one", default: PRIMARY },
    Opt { name: "routes", usage: "--no-routes", about: "Without routes", default: "true" },
    Opt { name: "fixture", usage: "--no-fixture", about: "Without records for tests", default: "true" },
    Opt { name: "test", usage: "--no-test", about: "Without tests", default: "true" },
    Opt { name: "system-test", usage: "--system-test", about: "With a test in a browser, too", default: "false" },
    Opt { name: "queue", usage: "--queue=NAME", about: "The queue for the job", default: "default" },
    // Only in the settings.
    Opt { name: "engine", usage: "--engine=NAME", about: "The engine that this is", default: "" },
];

const GENERAL_OPTIONS: &str = "  -f, --force                  Overwrite files that exist already
  -s, --skip                   Leave them as they are, without asking
  -p, --pretend                Only show what would be done
  -h, --help                   Say more about a generator
";

/// A generator at work.
struct Run {
    files: Files,
    arguments: Vec<String>,
    options: BTreeMap<&'static str, String>,
    /// What remains to be done, said in the end.
    hints: RefCell<Vec<String>>,
}

impl Run {
    /// Whether an option is on.
    fn has(&self, option: &str) -> bool {
        self.option(option) == "true"
    }

    fn option(&self, option: &str) -> &str {
        let default = || OPTIONS.iter().find(|known| known.name == option).map_or("", |option| option.default);
        self.options.get(option).map_or_else(default, String::as_str)
    }

    /// The name of the database, unless it's the main one.
    fn database(&self) -> Option<&str> {
        Some(self.option("database")).filter(|name| *name != PRIMARY)
    }

    /// The name of the engine, if this isn't an application.
    fn engine(&self) -> Option<&str> {
        Some(self.option("engine")).filter(|name| !name.is_empty())
    }

    /// What others know something by. In an engine that begins with its name: `shop_products`,
    /// `shop/user_mailer`, `shop:reports`.
    fn scoped(&self, separator: &str, name: &str) -> String {
        self.engine().map_or_else(|| name.to_string(), |engine| format!("{engine}{separator}{name}"))
    }

    /// The same for the name of a type: `CleanupJob`, or `Shop::CleanupJob`.
    fn type_name(&self, class: &str) -> String {
        self.engine().map_or_else(|| class.to_string(), |engine| format!("{}::{class}", camelize(engine)))
    }

    /// The first argument.
    fn name(&self) -> Result<Name> {
        let name = self.arguments.first().ok_or_else(|| Error::msg("a name is missing; see --help"))?;
        Name::parse(name)
    }

    /// The first argument, if it's for something without a namespace.
    fn plain_name(&self) -> Result<Name> {
        let name = self.name()?;
        if name.namespace.is_empty() {
            return Ok(name);
        }
        let better = camelize(&name.prefixed(&name.given));
        Err(Error::msg(format!("this can't have a namespace; call it {better}")))
    }

    /// Those after the name.
    fn rest(&self) -> &[String] {
        self.arguments.get(1..).unwrap_or_default()
    }

    /// Write a file from a template.
    fn create(&self, path: &str, template: &str, values: Value) -> Result<()> {
        if self.files.is_undoing() {
            return self.files.create(path, "");
        }
        self.files.create(path, &self.render(template, values)?)
    }

    fn render(&self, template: &str, values: Value) -> Result<String> {
        let values = context! { ..templates::of_engine(self.engine()), ..values };
        templates::render(self.files.root(), template, values)
    }

    /// Whether a file says the same as its template: nobody has added something.
    fn is_new(&self, path: &str, template: &str) -> Result<bool> {
        let (file, new) = (self.files.read(path), self.render(template, context! {})?);
        Ok(file.split_whitespace().eq(new.split_whitespace()))
    }

    /// Say something in the end, unless everything is taken back.
    fn hint(&self, hint: impl Into<String>) {
        let mut hints = self.hints.borrow_mut();
        let hint = hint.into();
        if !self.files.is_undoing() && !hints.contains(&hint) {
            hints.push(hint);
        }
    }

    /// The name of the application's library: `blog`.
    fn library(&self) -> String {
        let manifest: Option<toml::Table> = self.files.read("Cargo.toml").parse().ok();
        let name = manifest.as_ref().and_then(|manifest| manifest.get("package")?.get("name")?.as_str());
        name.unwrap_or("app").replace('-', "_")
    }

    /// Add a file to the tests that send requests to the application.
    fn test(&self, module: &str, template: &str, values: Value) -> Result<()> {
        if !self.has("test") {
            return Ok(());
        }
        self.create(&format!("tests/app/{module}.rs"), template, values)?;
        self.files.declare("tests/app/main.rs", &[&format!("mod {module};")])
    }

    /// The same for tests with these names, which are added to those that the file has already, or
    /// taken from them.
    fn tests(&self, module: &str, template: &str, values: Value, names: &[String]) -> Result<()> {
        let path = format!("tests/app/{module}.rs");
        let existing = files::functions_in(&self.files.read(&path), None);
        let is_undoing = self.files.is_undoing();
        if existing.is_empty() || !self.has("test") || (is_undoing && existing.iter().all(|name| names.contains(name))) {
            return self.test(module, template, values);
        }
        let source = if is_undoing { String::new() } else { self.render(template, values)? };
        self.files.add_functions(&path, None, &source, names)
    }
}

/// What `generate` alone says: all generators.
pub fn help() -> String {
    let mut text = String::from(
        "Usage: noolara generate GENERATOR [arguments] [options]     (or g)\n       noolara destroy GENERATOR [arguments]                (or d) takes back what it did\n\n",
    );
    for generator in GENERATORS {
        let usage = format!("{} {}", generator.name, generator.arguments);
        text.push_str(&format!("  {:<44} {}\n", usage.trim_end(), generator.about));
    }
    text + "\nOptions:\n"
        + GENERAL_OPTIONS
        + "\n`noolara generate model --help` says more about a generator, for example which types fields have.\n"
}

impl Generator {
    fn help(&self) -> String {
        let usage = format!("generate {} {}", self.name, self.arguments);
        let mut text = format!("Usage: noolara {} [options]\n\n{}.\n{}\nOptions:\n", usage.trim_end(), self.about, self.details);
        for option in OPTIONS.iter().filter(|option| self.options.contains(&option.name)) {
            text.push_str(&format!("  {:<28} {}\n", option.usage, option.about));
        }
        text + GENERAL_OPTIONS
    }
}

/// `generate(root, ["model", "Post", "title:string"])` for the application in this directory.
pub fn generate(root: &Path, args: &[String]) -> Result<()> {
    run(root, args, false)
}

/// Take back what a generator did: `destroy(root, ["model", "Post"])`.
pub fn destroy(root: &Path, args: &[String]) -> Result<()> {
    run(root, args, true)
}

fn run(root: &Path, args: &[String], undoes: bool) -> Result<()> {
    let Some((name, args)) = args.split_first().filter(|(name, _)| !["help", "-h", "--help"].contains(&name.as_str())) else {
        println!("{}", help());
        return Ok(());
    };
    let Some(generator) = GENERATORS.iter().find(|generator| generator.name == name.replace('-', "_")) else {
        let hint = similar(name, GENERATORS.iter().map(|generator| generator.name)).map(|name| format!(", did you mean {name}?"));
        return Err(Error::msg(format!("there is no generator {name}{}\n\n{}", hint.unwrap_or_default(), help())));
    };
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{}", generator.help());
        return Ok(());
    }
    if let Some(missing) = ["Cargo.toml", "src/routes.rs"].iter().find(|path| !root.join(path).exists()) {
        let dir = root.display();
        return Err(Error::msg(format!(
            "{dir} isn't the directory of a noolara application: there is no {missing}. `noolara new blog` makes one"
        )));
    }
    let run = parse(root, generator, args, undoes)?;
    (generator.run)(&run)?;
    let hints = run.hints.take();
    if !hints.is_empty() {
        println!("\n{}", hints.join("\n"));
    }
    Ok(())
}

/// Tell options from arguments. What the application has set in `[generators]` comes first.
fn parse(root: &Path, generator: &Generator, args: &[String], undoes: bool) -> Result<Run> {
    let mut options = defaults(root)?;
    let mut arguments = Vec::new();
    let mut on_conflict = OnConflict::Ask;
    let mut pretends = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-f" | "--force" => on_conflict = OnConflict::Overwrite,
            "-s" | "--skip" => on_conflict = OnConflict::Skip,
            "-p" | "--pretend" => pretends = true,
            arg if arg.starts_with('-') => {
                let (name, value) = arg.split_once('=').map_or((arg, None), |(name, value)| (name, Some(value.to_string())));
                let name = name.trim_start_matches('-').replace('_', "-");
                let (name, is_off) = match name.strip_prefix("no-").or(name.strip_prefix("skip-")) {
                    Some(name) => (name, true),
                    None => (name.as_str(), false),
                };
                let Some(option) = OPTIONS.iter().find(|option| option.name == name && generator.options.contains(&name)) else {
                    return Err(Error::msg(format!("{} has no option {arg}\n\n{}", generator.name, generator.help())));
                };
                let is_switch = ["true", "false"].contains(&option.default);
                let value = match value {
                    Some(value) if !is_off => value,
                    None if is_switch => (!is_off).to_string(),
                    None if !is_off => args.next().cloned().ok_or_else(|| Error::msg(format!("{arg} needs a value")))?,
                    _ => return Err(Error::msg(format!("{arg} makes no sense"))),
                };
                options.insert(option.name, value);
            }
            arg => arguments.push(arg.to_string()),
        }
    }
    let engine = options.get("engine").filter(|name| !name.is_empty()).cloned();
    if engine.is_some() && options.get("database").is_some_and(|name| name != PRIMARY) {
        return Err(Error::msg("the tables of an engine are in the main database of the application that it's in"));
    }
    let expected = generator.arguments.split_whitespace().count();
    if !generator.arguments.contains('[')
        && let Some(surplus) = arguments.get(expected)
    {
        return Err(Error::msg(format!("{} doesn't know what to do with {surplus}\n\n{}", generator.name, generator.help())));
    }
    let files = Files::new(root, on_conflict).of_engine(engine.as_deref()).undoing(undoes).pretending(pretends);
    Ok(Run { files, arguments, options, hints: RefCell::default() })
}

/// `[generators]` in `config/settings.toml`.
fn defaults(root: &Path) -> Result<BTreeMap<&'static str, String>> {
    let settings = std::fs::read_to_string(root.join("config/settings.toml")).unwrap_or_default();
    let settings: toml::Table = settings.parse().map_err(|e| Error::Config(format!("config/settings.toml: {e}")))?;
    let mut options = BTreeMap::new();
    for (name, value) in settings.get("generators").and_then(|section| section.as_table()).into_iter().flatten() {
        let Some(option) = OPTIONS.iter().find(|option| option.name == name.replace('_', "-")) else {
            let known: Vec<String> = OPTIONS.iter().map(|option| option.name.replace('-', "_")).collect();
            return Err(Error::Config(format!("[generators] in config/settings.toml: there is no {name}, only {}", known.join(", "))));
        };
        options.insert(option.name, value.as_str().map_or_else(|| value.to_string(), String::from));
    }
    Ok(options)
}

#[cfg(test)]
mod tests;
