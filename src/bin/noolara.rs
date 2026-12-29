//! The `noolara` command: make applications, write code for them, and run their commands from
//! everywhere below their directory.
//!
//! ```text
//! noolara new blog --database=postgresql
//! noolara generate scaffold Post title:string! body:text
//! noolara db:migrate             # the same as `cargo run -- db:migrate`
//! ```

use noolara::config::Config;
use noolara::{cli, generators};
use std::path::Path;
use std::process::{Command, ExitCode};

const HELP: &str = "\
Usage: noolara COMMAND [arguments]

  new PATH [options]             Make an application (`noolara new --help` lists the options)
  generate, g GENERATOR ...      Write code (`noolara generate` lists what there is)
  destroy, d GENERATOR ...       Take back what a generator did
  version                        The version of this command

All other commands are those of the application, as with `cargo run --`:

  dev                            Start the server, and again whenever the code changes
  server, s                      Start the server
  test, t [NAME]                 Run the tests
  help                           List the others, such as routes and db:migrate
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> noolara::Result<ExitCode> {
    let (command, rest) = args.split_first().map_or(("--help", args), |(command, rest)| (command.as_str(), rest));
    let root = Config::find_root();
    let is_inside = is_application(&root);
    match command {
        "new" => generators::new_app(&std::env::current_dir()?, rest)?,
        "generate" | "g" => generators::generate(&root, rest)?,
        "destroy" | "d" => generators::destroy(&root, rest)?,
        "version" | "-v" | "--version" => println!("noolara {}", env!("CARGO_PKG_VERSION")),
        "-h" | "--help" => println!("{HELP}"),
        "help" if !is_inside => println!("{HELP}"),
        _ if !is_inside => {
            return Err(noolara::Error::msg(format!("{command} is for applications, and this isn't the directory of one\n\n{HELP}")));
        }
        "test" | "t" => return cargo(&root, &["test"], rest),
        // The application may have mistakes, so that it can't do this itself.
        "dev" => cli::dev(&root, rest.to_vec())?,
        _ => return cargo(&root, &["run", "--quiet", "--"], args),
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether there is an application in this directory. What is in that of the framework is this
/// command, which would start itself again and again.
fn is_application(root: &Path) -> bool {
    let Ok(manifest) = std::fs::read_to_string(root.join("Cargo.toml")) else { return false };
    let manifest: toml::Table = manifest.parse().unwrap_or_default();
    manifest.get("package").and_then(|package| package.get("name")?.as_str()) != Some(env!("CARGO_PKG_NAME"))
}

fn cargo(root: &Path, command: &[&str], args: &[String]) -> noolara::Result<ExitCode> {
    let status = Command::new("cargo").args(command).args(args).current_dir(root).status()?;
    Ok(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
