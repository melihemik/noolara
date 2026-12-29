//! The commands of an application: `cargo run -- db:migrate`.

mod application;
mod args;
mod code;
mod console;
mod credentials;
mod database;
mod dev;
mod jobs;

use crate::app::builder::Task;
use crate::app::{App, Application, Files};
use crate::config::{Config, DEFAULT_CONFIG_PATH, Environment, LogConfig};
use crate::error::{Error, Result};
use crate::routing::BoxFuture;
use crate::support::{current, similar};
use args::{Args, Opt};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

struct Command {
    name: &'static str,
    short: &'static str,
    /// What comes after the name: `ID` has to be there, `[ID]` can be, and `...` stands for more.
    arguments: &'static str,
    about: &'static str,
    /// None if it's the command itself that makes sense of its arguments.
    options: Option<&'static [Opt]>,
    run: Run,
}

enum Run {
    /// It needs nothing but the settings.
    Settings(fn(&Config, &Args) -> Result<()>),
    /// It has something to do before the application is built, for which there has to be a database.
    Application(fn(Application, Args) -> BoxFuture<Result<()>>),
    App(fn(App, Args) -> BoxFuture<Result<()>>),
}

impl Command {
    const fn new(name: &'static str, arguments: &'static str, about: &'static str, run: Run) -> Command {
        Command { name, short: "", arguments, about, options: Some(&[]), run }
    }

    const fn short(self, short: &'static str) -> Command {
        Command { short, ..self }
    }

    const fn options(self, options: &'static [Opt]) -> Command {
        Command { options: Some(options), ..self }
    }

    /// With arguments that only the command understands.
    const fn raw(self) -> Command {
        Command { options: None, ..self }
    }
}

const fn opt(short: &'static str, long: &'static str, value: &'static str, about: &'static str) -> Opt {
    Opt { short, long, value, about }
}

/// For commands that are about all databases otherwise.
static ONLY: &[Opt] = &[opt("-d", "--database", "NAME", "Only this one of several databases")];
/// For commands that are about one of them.
static ANOTHER: &[Opt] = &[opt("-d", "--database", "NAME", "Another database than the main one")];

static COMMANDS: &[(&str, &[Command])] = &[
    (
        "Application",
        &[
            Command::new(
                "server",
                "",
                "Start the web server, as without any command",
                Run::App(|app, args| Box::pin(application::server(app, args))),
            )
            .short("s")
            .options(&[
                opt("-p", "--port", "PORT", "Listen here instead of at server.port"),
                opt("-b", "--binding", "HOST", "Listen at this address instead of server.host"),
            ]),
            Command::new("dev", "", "Start the server, and again whenever the code changes", {
                Run::Application(|app, args| {
                    Box::pin(async move {
                        if cfg!(windows) {
                            let problem = "Windows can't replace a program that runs, such as this one: use `noolara dev` instead";
                            return Err(Error::msg(problem));
                        }
                        dev::run(app.config(), &args).await
                    })
                })
            })
            .options(&[
                opt("-p", "--port", "PORT", "Listen here instead of at server.port"),
                opt("-b", "--binding", "HOST", "Listen at this address instead of server.host"),
            ]),
            Command::new("routes", "", "List the routes", Run::App(|app, args| Box::pin(application::routes(app, args)))).options(&[
                opt("-g", "--grep", "PATTERN", "Only those with this in their name, path, method or action"),
                opt("-c", "--controller", "NAME", "Only those of this controller: posts, admin/posts or PostsController"),
                opt("-E", "--expanded", "", "One below the other, for narrow windows"),
            ]),
            Command::new(
                "about",
                "",
                "Show versions and the most important settings",
                Run::App(|app, _| Box::pin(application::about(app))),
            ),
            Command::new(
                "generate",
                "GENERATOR ...",
                "Write code; without a name it lists what there is",
                Run::Settings(application::generate),
            )
            .short("g")
            .raw(),
            Command::new("destroy", "GENERATOR ...", "Take back what a generator did", Run::Settings(application::destroy))
                .short("d")
                .raw(),
            Command::new("stats", "", "Count the lines of code", Run::Settings(code::stats)),
            Command::new("notes", "", "List comments with TODO, FIXME or OPTIMIZE", Run::Settings(code::notes)).options(&[opt(
                "-a",
                "--annotations",
                "WORDS",
                "Look for these instead: TODO,HACK",
            )]),
            Command::new(
                "time:zones",
                "[NAME]",
                "List the time zones there are, or those with this in their name or offset",
                Run::Settings(application::time_zones),
            ),
            Command::new("cache:clear", "", "Empty the cache", Run::App(|app, _| Box::pin(application::clear_cache(app)))),
            Command::new("tmp:clear", "", "Delete mails, screenshots and files of tests from tmp", Run::Settings(application::clear_tmp)),
            Command::new(
                "help",
                "[COMMAND]",
                "List the commands, or explain one",
                Run::Application(|app, args| Box::pin(help(app, args.plain.first().cloned()))),
            ),
        ],
    ),
    (
        "Database",
        &[
            Command::new("db:prepare", "", "Get it ready: create it if there is none, migrate, and seed a new one", {
                Run::Application(|app, args| Box::pin(database::prepare(app, args)))
            })
            .options(ONLY),
            Command::new("db:migrate", "[VERSION=x]", "Run the migrations that wait, or go to this version", {
                Run::App(|app, args| Box::pin(database::migrate(app, args)))
            })
            .options(ONLY),
            Command::new("db:migrate:status", "", "List the migrations", Run::App(|app, args| Box::pin(database::status(app, args))))
                .options(ONLY),
            Command::new("db:migrate:up", "VERSION=x", "Run this migration", Run::App(|app, args| Box::pin(database::up(app, args))))
                .options(ANOTHER),
            Command::new("db:migrate:down", "VERSION=x", "Revert this migration", {
                Run::App(|app, args| Box::pin(database::down(app, args)))
            })
            .options(ANOTHER),
            Command::new("db:migrate:redo", "[STEP=n] [VERSION=x]", "Revert the last migration, or this one, and run it again", {
                Run::App(|app, args| Box::pin(database::redo(app, args)))
            })
            .options(ANOTHER),
            Command::new("db:migrate:reset", "", "Drop, create and migrate", {
                Run::Application(|app, args| Box::pin(database::reset(app, args, false)))
            })
            .options(ONLY),
            Command::new("db:rollback", "[STEP=n]", "Revert the last migration, or the last n", {
                Run::App(|app, args| Box::pin(database::rollback(app, args)))
            })
            .options(ANOTHER),
            Command::new("db:forward", "[STEP=n]", "Run the next migration, or the next n", {
                Run::App(|app, args| Box::pin(database::forward(app, args)))
            })
            .options(ANOTHER),
            Command::new("db:schema:dump", "", "Write down how the tables look, as src/db/schema.rs", {
                Run::App(|app, args| Box::pin(database::dump_schema(app, args)))
            })
            .options(ONLY),
            Command::new("db:schema:load", "", "Make the tables of an empty database from src/db/schema.rs", {
                Run::App(|app, args| Box::pin(database::load_schema(app, args)))
            })
            .options(ONLY),
            Command::new("db:version", "", "Show the version of the last migration", {
                Run::App(|app, args| Box::pin(database::version(app, args)))
            })
            .options(ANOTHER),
            Command::new("db:abort_if_pending_migrations", "", "Fail if there are migrations that wait", {
                Run::App(|app, _| Box::pin(database::abort_if_pending(app)))
            }),
            Command::new("db:create", "", "Create the database", Run::Application(|app, args| Box::pin(database::create(app, args))))
                .options(ONLY),
            Command::new("db:drop", "", "Drop the database", Run::Application(|app, args| Box::pin(database::drop(app, args))))
                .options(ONLY),
            Command::new("db:setup", "", "Create, migrate and seed", Run::Application(|app, args| Box::pin(database::setup(app, args))))
                .options(ONLY),
            Command::new("db:reset", "", "Drop, create, migrate and seed", {
                Run::Application(|app, args| Box::pin(database::reset(app, args, true)))
            })
            .options(ONLY),
            Command::new("db:seed", "", "Run the seeds", Run::App(|app, _| Box::pin(database::seed(app)))),
            Command::new("db:seed:replant", "", "Empty the tables and run the seeds", {
                Run::App(|app, args| Box::pin(database::replant(app, args)))
            })
            .options(ONLY),
            Command::new("db:truncate_all", "", "Empty the tables", Run::App(|app, args| Box::pin(database::truncate_all(app, args))))
                .options(ONLY),
            Command::new("db:fixtures:load", "", "Fill the tables with the records in tests/fixtures", {
                Run::App(|app, _| Box::pin(database::load_fixtures(app)))
            }),
            Command::new("db:encryption:init", "", "Make up a key for encrypted attributes", Run::Settings(credentials::encryption)),
            Command::new("dbconsole", "[-- ARGUMENTS...]", "Open the database (--database NAME: another) in sqlite3, psql or mysql", {
                Run::Settings(console::open)
            })
            .short("db")
            .raw(),
        ],
    ),
    (
        "Jobs, mails and files",
        &[
            Command::new(
                "jobs:work",
                "",
                "Do the jobs that wait in the database",
                Run::Application(|app, args| Box::pin(jobs::work(app, args))),
            )
            .options(&[
                opt("-q", "--queues", "NAMES", "Only those of these queues: mailers,reports*"),
                opt("-w", "--workers", "COUNT", "So many at the same time"),
            ]),
            Command::new("jobs:stats", "", "Count the jobs", Run::App(|app, _| Box::pin(jobs::stats(app)))),
            Command::new("jobs:failed", "", "List the failed jobs", Run::App(|app, args| Box::pin(jobs::failed(app, args))))
                .options(&[opt("-f", "--full", "", "With all of their arguments, however long")]),
            Command::new(
                "jobs:retry",
                "[ID]",
                "Try all failed jobs again, or this one",
                Run::App(|app, args| Box::pin(jobs::retry(app, args))),
            ),
            Command::new(
                "jobs:discard",
                "[ID]",
                "Forget all failed jobs, or this one",
                Run::App(|app, args| Box::pin(jobs::discard(app, args))),
            ),
            Command::new("jobs:clear", "", "Remove finished jobs from the database", Run::App(|app, _| Box::pin(jobs::clear(app)))),
            Command::new("mailbox:receive", "", "Take a mail from the standard input, for mail servers", {
                Run::Application(|app, _| Box::pin(jobs::receive_mail(app)))
            }),
            Command::new("storage:purge_unattached", "", "Delete files that no record needs", {
                Run::App(|app, args| Box::pin(application::purge_unattached(app, args)))
            })
            .options(&[opt("-o", "--older-than", "HOURS", "Those that are older than this, instead of 48 hours")]),
        ],
    ),
    (
        "Secrets",
        &[
            Command::new("credentials:edit", "", "Edit the encrypted credentials with $EDITOR", Run::Settings(credentials::edit))
                .options(credentials::OPTIONS),
            Command::new("credentials:show", "", "Print the credentials", Run::Settings(credentials::show)).options(credentials::OPTIONS),
            Command::new("credentials:fetch", "NAME", "Print one of them: aws.access_key_id", Run::Settings(credentials::fetch))
                .options(credentials::OPTIONS),
            Command::new("secret", "", "Make up a value for SECRET_KEY_BASE", Run::Settings(credentials::secret)),
        ],
    ),
];

fn command(name: &str) -> Option<&'static Command> {
    let mut commands = COMMANDS.iter().flat_map(|(_, commands)| commands.iter());
    commands.find(|command| command.name == name || !command.short.is_empty() && command.short == name)
}

/// The program of an application: it does what the arguments say, and starts the server if there
/// are none.
///
/// ```no_run
/// use noolara::prelude::*;
/// use std::process::ExitCode;
///
/// fn application(config: Config) -> Application {
///     Application::with_config(config).routes(|r| {
///         r.root(|_c: Context| async { Ok(Response::text("Hello!")) });
///     })
/// }
///
/// fn main() -> ExitCode {
///     noolara::run(application)
/// }
/// ```
///
/// `cargo run -- help` lists the commands, those of [`Application::task`] too. `-e production` runs
/// one of them in another environment than `NOOLARA_ENV` says.
///
/// This program reads templates, settings and all other files from the directory of the
/// application. With an exclamation mark, [`run!`](crate::run!), it can contain them.
pub fn main(application: impl FnOnce(Config) -> Application) -> ExitCode {
    main_with(Files::default(), application)
}

#[doc(hidden)]
pub fn main_with(files: Files, application: impl FnOnce(Config) -> Application) -> ExitCode {
    start_with(files, application, std::env::args().skip(1).collect())
}

/// The same with these arguments instead of those of the process.
pub fn start(application: impl FnOnce(Config) -> Application, args: Vec<String>) -> ExitCode {
    start_with(Files::default(), application, args)
}

#[doc(hidden)]
pub fn start_with(files: Files, application: impl FnOnce(Config) -> Application, mut args: Vec<String>) -> ExitCode {
    let outcome = environment_in(&mut args).and_then(|env| {
        // Nobody works on a program that contains everything, so it's in use somewhere.
        let usual = if files.in_program() > 0 { Environment::Production } else { Environment::Development };
        let env = env.unwrap_or_else(|| Environment::current_or(usual));
        let config = Config::load_with(files, &root_for(&files), env)?;
        // What the application does with files works the same from all of its directories.
        std::env::set_current_dir(&config.root)?;
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        runtime.block_on(run(application(config), args))
    });
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Build the application in this directory and start its server, as `cargo run -- server` with these
/// arguments does. Whenever the code changes, the program is built again and takes the place of the
/// one before. While the code has mistakes, browsers get to see them.
///
/// This is `noolara dev`. Unlike `cargo run -- dev` it doesn't need a program that can be built. On
/// Windows it's the only way, because a program can't be replaced there while it runs.
pub fn dev(root: &Path, mut args: Vec<String>) -> Result<()> {
    let env = environment_in(&mut args)?.unwrap_or_else(Environment::current);
    let command = command("dev").ok_or_else(|| unknown("dev", &[]))?;
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{}", explain(command));
        return Ok(());
    }
    let args = Args::parse(command, args)?;
    let config = Config::load_with(Files::default(), root, env)?;
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(dev::run(&config, &args))
}

/// Someone who works on an application may start it from anywhere, such as the directory of another
/// one that it's a part of.
fn root_for(files: &Files) -> PathBuf {
    let is_named = std::env::var_os("NOOLARA_ROOT").is_some_and(|root| !root.is_empty());
    let own = files.dir().filter(|dir| !is_named && dir.join(DEFAULT_CONFIG_PATH).is_file());
    own.map_or_else(Config::find_root, Path::to_path_buf)
}

/// Take `-e production` out of the arguments, or `NOOLARA_ENV=production`. It stays where it makes a
/// difference that someone asked for an environment.
fn environment_in(args: &mut Vec<String>) -> Result<Option<Environment>> {
    let is_long = |arg: &str| arg.starts_with("--environment=") || arg.starts_with("NOOLARA_ENV=");
    // What comes after `--` is for others: dbconsole -- -e "SELECT 1"
    let mut own = args.iter().take_while(|arg| *arg != "--");
    let Some(at) = own.position(|arg| is_long(arg) || arg == "-e" || arg == "--environment") else { return Ok(None) };
    let arg = args.remove(at);
    let name = match arg.split_once('=') {
        Some((_, name)) => name.to_string(),
        None if at < args.len() => args.remove(at),
        None => String::new(),
    };
    if name.is_empty() {
        return Err(Error::msg(format!("{arg} needs the name of an environment, such as production")));
    }
    if args.first().is_some_and(|command| command.starts_with("credentials:")) {
        args.push(format!("--environment={name}"));
    }
    Ok(Some(Environment::parse(&name)))
}

/// Run a command of an application that has its settings already.
pub async fn run(application: Application, mut args: Vec<String>) -> Result<()> {
    let name = match args.first().map(String::as_str) {
        None => "server".into(),
        Some("-h" | "--help") => return help(application, args.into_iter().nth(1)).await,
        Some(option) if option.starts_with('-') => "server".into(),
        Some(_) => args.remove(0),
    };
    init_logging(&application.config().log, &name);
    if let Some(task) = application.tasks().iter().find(|task| task.name == name).cloned() {
        let run = |app: App| async move {
            let work = async {
                current::add_context("task", task.name.as_str().into());
                (task.run)(app.clone(), args).await.inspect_err(|error| app.report(error, "task"))
            };
            app.scope(work).await
        };
        return in_app(application, run).await;
    }
    let command = command(&name).ok_or_else(|| unknown(&name, application.tasks()))?;
    if command.options.is_some() && args.iter().any(|arg| arg == "-h" || arg == "--help") {
        return help(application, Some(name)).await;
    }
    let args = Args::parse(command, args)?;
    match &command.run {
        Run::Settings(run) => run(application.config(), &args),
        Run::Application(run) => run(application, args).await,
        Run::App(run) => in_app(application, |app| run(app, args)).await,
    }
}

async fn in_app<Fut: Future<Output = Result<()>>>(application: Application, work: impl FnOnce(App) -> Fut) -> Result<()> {
    let app = application.build().await?;
    let outcome = work(app.clone()).await;
    // Jobs in memory would get lost.
    app.jobs().stop().await;
    app.databases().close().await;
    outcome
}

/// What to say about a command that doesn't exist.
fn unknown(name: &str, tasks: &[Task]) -> Error {
    let reason = match name {
        "test" | "t" => "the tests run with `cargo test`".into(),
        "new" => "the command `noolara new` makes applications, and this is one already".into(),
        "console" | "c" | "runner" | "r" => {
            "compiled programs have no console. `generate task` writes a command of your own, and `dbconsole` opens the database".into()
        }
        "assets:precompile" => "there is nothing to do for assets: they are served as they are, with a digest in their address".into(),
        _ => {
            let known = COMMANDS.iter().flat_map(|(_, commands)| commands.iter().map(|command| command.name));
            match similar(name, known.chain(tasks.iter().map(|task| task.name.as_str()))) {
                Some(known) => format!("did you mean `{known}`? `cargo run -- help` lists them all"),
                None => "`cargo run -- help` lists them all".into(),
            }
        }
    };
    Error::msg(format!("there is no command `{name}`: {reason}"))
}

async fn help(application: Application, name: Option<String>) -> Result<()> {
    let tasks = application.tasks();
    let Some(name) = name else {
        println!("{}", overview(tasks));
        return Ok(());
    };
    match (tasks.iter().find(|task| task.name == name), command(&name)) {
        (Some(task), _) => println!("Usage: cargo run -- {name} ...\n\n{}", task.about),
        (None, Some(Command { name: "generate" | "destroy", .. })) => println!("{}", crate::generators::help()),
        (None, Some(command)) => println!("{}", explain(command)),
        (None, None) => return Err(unknown(&name, tasks)),
    }
    Ok(())
}

fn overview(tasks: &[Task]) -> String {
    let mut text = String::from("Usage: cargo run -- COMMAND [arguments]\n");
    let sections = COMMANDS.iter().map(|(title, commands)| {
        let named = commands.iter().map(|command| {
            let short = if command.short.is_empty() { String::new() } else { format!(", {}", command.short) };
            (format!("{}{short} {}", command.name, command.arguments), command.about)
        });
        (*title, named.collect::<Vec<_>>())
    });
    let own = tasks.iter().map(|task| (task.name.clone(), task.about.as_str())).collect::<Vec<_>>();
    for (title, commands) in sections.chain([("Of this application", own)]).filter(|(_, commands)| !commands.is_empty()) {
        text.push_str(&format!("\n{title}\n"));
        for (command, about) in commands {
            text.push_str(&format!("  {:<37} {about}\n", command.trim_end()));
        }
    }
    text.push_str("\n`help COMMAND` says more about one of them. `-e production` runs it in another environment, and");
    text.push_str("\nRUST_LOG=debug shows what happens, with all statements that go to the database.");
    text
}

fn explain(command: &Command) -> String {
    let options = command.options.unwrap_or_default();
    let options_here = if options.is_empty() { "" } else { " [options]" };
    let arguments = if command.arguments.is_empty() { String::new() } else { format!(" {}", command.arguments) };
    let mut text = format!("Usage: cargo run -- {}{arguments}{options_here}\n\n{}\n", command.name, command.about);
    for (at, option) in options.iter().enumerate() {
        let names = format!("{}, {} {}", option.short, option.long, option.value);
        text.push_str(&format!("{}  {:<28} {}\n", if at == 0 { "\n" } else { "" }, names.trim_end(), option.about));
    }
    text.truncate(text.trim_end().len());
    text
}

/// Commands that go on for a while log as the settings say. The others have something to say
/// themselves, and all their statements would be in the way.
fn init_logging(settings: &LogConfig, command: &str) {
    let goes_on = matches!(command, "server" | "s" | "jobs:work");
    let mut filter = match settings.level.as_str() {
        "debug" | "trace" if !goes_on => "info".to_string(),
        level => level.to_string(),
    };
    if matches!(filter.as_str(), "info" | "debug" | "trace") {
        // What goes on inside of the libraries is rarely of interest.
        filter.push_str(",actix_server=warn,actix_http=info,actix_web=info,mio=info,hyper=info,sqlx=warn");
    }
    let shows_id = settings.request_id;
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter))
        .format(move |line, record| {
            let style = line.default_level_style(record.level());
            write!(line, "[{style}{:<5}{style:#}] ", record.level())?;
            if let Some(id) = current::id().filter(|_| shows_id) {
                write!(line, "[{id}] ")?;
            }
            writeln!(line, "{}", record.args())
        })
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_have_names_of_their_own() {
        let mut names: Vec<&str> = COMMANDS.iter().flat_map(|(_, commands)| commands.iter()).flat_map(|c| [c.name, c.short]).collect();
        names.retain(|name| !name.is_empty());
        let count = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), count);
        for (_, commands) in COMMANDS {
            for command in *commands {
                assert!(command.about.len() <= 75, "{} is too long", command.name);
                let options = command.options.unwrap_or_default();
                assert!(options.iter().all(|option| option.short.len() == 2 && option.long.starts_with("--")), "{}", command.name);
            }
        }
    }

    #[test]
    fn environments() {
        let find = |line: &str| {
            let mut args: Vec<String> = line.split_whitespace().map(String::from).collect();
            let env = environment_in(&mut args).map_err(|e| e.to_string())?;
            Ok::<_, String>((env.map(|env| env.as_str()), args.join(" ")))
        };
        assert_eq!(find("db:migrate -e test VERSION=0").unwrap(), (Some("test"), "db:migrate VERSION=0".into()));
        assert_eq!(find("--environment=prod").unwrap(), (Some("production"), String::new()));
        assert_eq!(find("db:seed NOOLARA_ENV=staging").unwrap(), (Some("staging"), "db:seed".into()));
        assert_eq!(find("credentials:edit -e test").unwrap(), (Some("test"), "credentials:edit --environment=test".into()));
        assert_eq!(find("routes").unwrap(), (None, "routes".into()));
        assert_eq!(find("dbconsole -- -e x").unwrap(), (None, "dbconsole -- -e x".into()));
        assert!(find("routes -e").unwrap_err().contains("needs the name of an environment"));
    }

    #[test]
    fn helps() {
        let task =
            Task { name: "news:send".into(), about: "Send the news".into(), run: std::sync::Arc::new(|_, _| Box::pin(async { Ok(()) })) };
        let text = overview(std::slice::from_ref(&task));
        assert!(text.contains("\n  server, s                             Start the web server, as without any command\n"), "{text}");
        assert!(text.contains("\n  db:migrate [VERSION=x]                Run the migrations"), "{text}");
        assert!(text.contains("\nOf this application\n  news:send                             Send the news\n"), "{text}");
        assert!(!overview(&[]).contains("Of this application"));
        let expected = "Usage: cargo run -- server [options]\n\nStart the web server, as without any command\n\n  \
                        -p, --port PORT              Listen here instead of at server.port\n  \
                        -b, --binding HOST           Listen at this address instead of server.host";
        assert_eq!(explain(command("s").unwrap()), expected);

        let hint = |name: &str| unknown(name, std::slice::from_ref(&task)).to_string();
        assert_eq!(hint("db:migrat"), "there is no command `db:migrat`: did you mean `db:migrate`? `cargo run -- help` lists them all");
        assert!(hint("news:sent").contains("did you mean `news:send`?"));
        assert!(hint("test").contains("cargo test"));
        assert_eq!(hint("sing"), "there is no command `sing`: `cargo run -- help` lists them all");
    }
}
