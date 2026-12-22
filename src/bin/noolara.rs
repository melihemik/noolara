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

/// `noolara new APP_PATH` with `--name=value` or `--name value` options.
fn parse_new(args: &[String]) -> noolara::Result<(PathBuf, NewOptions)> {
    let mut path = None;
    let mut options = NewOptions::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            if path.replace(PathBuf::from(arg)).is_some() {
                return Err(noolara::Error::msg(format!("unexpected argument `{arg}`\n\n{USAGE}")));
            }
            continue;
        }
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (arg.as_str(), args.next().cloned()),
        };
        let value = value.filter(|v| !v.is_empty()).ok_or_else(|| noolara::Error::msg(format!("{name} needs a value")))?;
        match name {
            "--database" | "-d" => options.database = value,
            "--git" => options.noolara_git = value,
            "--path" => {
                let absolute = std::fs::canonicalize(&value).map_err(|e| noolara::Error::msg(format!("--path {value}: {e}")))?;
                options.noolara_path = Some(absolute.display().to_string());
            }
            _ => return Err(noolara::Error::msg(format!("unknown option `{name}`\n\n{USAGE}"))),
        }
    }
    Ok((path.ok_or_else(|| noolara::Error::msg("usage: noolara new APP_PATH"))?, options))
}

fn run(args: &[String]) -> noolara::Result<()> {
    let Some(command) = args.first() else {
        println!("{USAGE}");
        return Ok(());
    };
    match command.as_str() {
        "new" => {
            let (path, options) = parse_new(&args[1..])?;
            generators::new_app(&path, &options)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &str) -> noolara::Result<(PathBuf, NewOptions)> {
        parse_new(&args.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn options_of_new() {
        let (path, options) = parse("blog -d postgresql --git=https://example.com/noolara").unwrap();
        assert_eq!((path, options.database.as_str()), (PathBuf::from("blog"), "postgresql"));
        assert_eq!((options.noolara_git.as_str(), options.noolara_path), ("https://example.com/noolara", None));
        assert!(parse("--path . blog").unwrap().1.noolara_path.unwrap().starts_with('/'));
        for wrong in ["", "blog --databse mysql", "blog shop", "blog --path", "blog --path=/does/not/exist"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }
}
