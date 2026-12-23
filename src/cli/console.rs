//! `dbconsole`: the program that comes with the database, connected to the one of the application.
//! What comes after the name is for that program: `dbconsole -- -c "SELECT 1"`, except for
//! `--database animals` at the start, which is for another database than the main one.

use super::args::Args;
use crate::app::databases::PRIMARY;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::http::url::decode;
use crate::record::db::{Dialect, sqlite_path};
use std::process::Command;

pub(super) fn open(config: &Config, args: &Args) -> Result<()> {
    let (database, rest) = split(&args.all);
    let mut command = command(&config.database_of(database)?.url)?;
    command.args(rest);
    let program = command.get_program().to_string_lossy().into_owned();
    let error = start(command);
    match error.kind() {
        std::io::ErrorKind::NotFound => Err(Error::msg(format!("the program {program} is not installed"))),
        _ => Err(Error::msg(format!("can't start {program}: {error}"))),
    }
}

/// The name of the database, and what is for the program.
fn split(args: &[String]) -> (&str, &[String]) {
    const OPTION: &str = "--database";
    let (name, rest) = match args {
        [option, name, rest @ ..] if option == OPTION => (name.as_str(), rest),
        [first, rest @ ..] if first.starts_with(OPTION) && first[OPTION.len()..].starts_with('=') => (&first[OPTION.len() + 1..], rest),
        rest => (PRIMARY, rest),
    };
    (name, if rest.first().is_some_and(|arg| arg == "--") { &rest[1..] } else { rest })
}

/// It takes the place of this process, so that Ctrl-C is for the console alone.
#[cfg(unix)]
fn start(mut command: Command) -> std::io::Error {
    std::os::unix::process::CommandExt::exec(&mut command)
}

#[cfg(not(unix))]
fn start(mut command: Command) -> std::io::Error {
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(e) => e,
    }
}

/// Others on this computer can read the arguments of a program, so the password is not among them.
fn command(url: &str) -> Result<Command> {
    let dialect = Dialect::from_url(url)?;
    if dialect == Dialect::Sqlite {
        let path = sqlite_path(url).ok_or_else(|| Error::msg("a database in memory belongs to one process only"))?;
        let mut command = Command::new("sqlite3");
        command.arg("-header").arg(path);
        return Ok(command);
    }
    let server =
        Server::parse(url).ok_or_else(|| Error::Config(format!("database.url: can't read {}", crate::record::db::redact_url(url))))?;
    let (program, variable) = if dialect == Dialect::Postgres { ("psql", "PGPASSWORD") } else { ("mysql", "MYSQL_PWD") };
    let mut command = Command::new(program);
    let (host, port, user) = if dialect == Dialect::Postgres { ("-h", "-p", "-U") } else { ("-h", "-P", "-u") };
    for (option, value) in [(host, &server.host), (port, &server.port), (user, &server.user)] {
        if let Some(value) = value {
            command.arg(option).arg(value);
        }
    }
    if let Some(password) = &server.password {
        command.env(variable, password);
    }
    command.arg(server.name);
    Ok(command)
}

/// The parts of `postgres://user:password@host:port/name`.
#[derive(Debug, PartialEq)]
struct Server {
    host: Option<String>,
    port: Option<String>,
    user: Option<String>,
    password: Option<String>,
    name: String,
}

impl Server {
    fn parse(url: &str) -> Option<Server> {
        let rest = url.split_once("://")?.1;
        let rest = rest.split(['?', '#']).next()?;
        let (server, name) = rest.split_once('/')?;
        let (account, address) = server.rsplit_once('@').map_or((None, server), |(account, address)| (Some(account), address));
        let (user, password) = match account.map(|account| account.split_once(':').unwrap_or((account, ""))) {
            Some((user, password)) => (user, password),
            None => ("", ""),
        };
        // [::1]:5432
        let (host, port) = match address.rsplit_once(':').filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit())) {
            Some((host, port)) => (host, port),
            None => (address, ""),
        };
        let given = |text: &str| Some(decode(text).into_owned()).filter(|text| !text.is_empty());
        Some(Server {
            host: given(host.trim_matches(['[', ']'])),
            port: given(port),
            user: given(user),
            password: given(password),
            name: given(name)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(url: &str) -> String {
        let command = command(url).unwrap();
        let words = command.get_args().map(|arg| arg.to_string_lossy().into_owned());
        let env = command.get_envs().map(|(name, value)| format!("{}={} ", name.display(), value.unwrap_or_default().display()));
        env.chain([command.get_program().to_string_lossy().into_owned()]).collect::<String>() + " " + &words.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn programs() {
        assert_eq!(line("sqlite://storage/development.sqlite3?mode=rwc"), "sqlite3 -header storage/development.sqlite3");
        let expected = "PGPASSWORD=se@cret psql -h db.example.com -p 5433 -U ada blog";
        assert_eq!(line("postgres://ada:se%40cret@db.example.com:5433/blog?sslmode=require"), expected);
        assert_eq!(line("postgresql://localhost/blog"), "psql -h localhost blog");
        assert_eq!(line("mysql://root@[::1]:3306/blog"), "mysql -h ::1 -P 3306 -u root blog");
        assert!(command("sqlite::memory:").is_err() && command("postgres://localhost").is_err());
    }

    #[test]
    fn whose_arguments() {
        for (line, name, rest) in [
            ("", PRIMARY, ""),
            ("-- -c x", PRIMARY, "-c x"),
            ("-c x", PRIMARY, "-c x"),
            ("--database animals", "animals", ""),
            ("--database=animals -- -c --database", "animals", "-c --database"),
        ] {
            let args: Vec<String> = line.split_whitespace().map(String::from).collect();
            let (database, others) = split(&args);
            assert_eq!((database, others.join(" ").as_str()), (name, rest), "{line}");
        }
    }
}
