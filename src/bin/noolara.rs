//! The `noolara` command: create applications and run generators.
//!
//! ```text
//! noolara new blog [--database=postgresql] [--path=../noolara]
//! noolara generate scaffold Post title:string body:text
//! noolara <any app command>      # forwarded to `cargo run --` inside an app
//! ```

use noolara::generators::{self, NewOptions};
use std::path::PathBuf;

const USAGE: &str = "\
noolara — a Rails-inspired web framework for Rust

Usage:
  noolara new APP_PATH [--database=sqlite|postgresql|mysql] [--path=NOOLARA_CHECKOUT] [--git=URL]
  noolara generate|g GENERATOR [args]     (run inside an application)
  noolara COMMAND [args]                  (server, db:migrate, routes, ... run via `cargo run --`)
  noolara version
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match run(&args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn option(args: &[String], name: &str) -> Option<String> {
    let prefix = format!("--{name}=");
    args.iter().find_map(|a| a.strip_prefix(&prefix).map(String::from))
}

fn run(args: &[String]) -> noolara::Result<()> {
    let Some(command) = args.first() else {
        println!("{USAGE}");
        return Ok(());
    };
    match command.as_str() {
        "new" => {
            let path = args.get(1).filter(|a| !a.starts_with("--")).ok_or_else(|| noolara::Error::msg("usage: noolara new APP_PATH"))?;
            let mut opts = NewOptions::default();
            if let Some(db) = option(args, "database").or_else(|| option(args, "d")) {
                opts.database = db;
            }
            if let Some(p) = option(args, "path") {
                let abs = std::fs::canonicalize(&p).map(|p| p.display().to_string()).unwrap_or(p);
                opts.noolara_path = Some(abs);
            }
            if let Some(g) = option(args, "git") {
                opts.noolara_git = g;
            }
            generators::new_app(&PathBuf::from(path), &opts)
        }
        "generate" | "g" => generators::generate(&std::env::current_dir()?, &args[1..]),
        "version" | "-v" | "--version" => {
            println!("noolara {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "help" | "-h" | "--help" => {
            println!("{USAGE}");
            Ok(())
        }
        _ => {
            // Forward app commands (server, db:migrate, routes, ...) to the application binary.
            if !std::path::Path::new("Cargo.toml").exists() {
                return Err(noolara::Error::msg(format!("`{command}` must be run inside a noolara application\n\n{USAGE}")));
            }
            let status = std::process::Command::new("cargo").arg("run").arg("--quiet").arg("--").args(args).status()?;
            if status.success() { Ok(()) } else { Err(noolara::Error::msg(format!("command exited with {status}"))) }
        }
    }
}
