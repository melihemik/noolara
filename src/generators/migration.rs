//! `generate migration`

use super::Run;
use super::field::{Field, parse_all};
use super::name::checked;
use crate::error::{Error, Result};
use crate::support::{camelize, pluralize, singularize, underscore};
use minijinja::context;

/// The directory for the migrations: `src/db/migrate`, or `src/db/animals_migrate` for the
/// database `animals`.
fn dir(run: &Run) -> String {
    format!("src/db/{}", module_of(run.database()))
}

fn module_of(database: Option<&str>) -> String {
    database.map_or("migrate".into(), |name| format!("{}_migrate", underscore(name)))
}

const SCHEMA: &str = "src/db/schema.rs";

pub(super) fn migration(run: &Run) -> Result<()> {
    let given = run.plain_name()?.given;
    let table =
        given.strip_prefix("create_").filter(|table| !table.starts_with("join_table")).map(|table| table_of(run, table)).transpose()?;
    // `CreatePost` makes a table with the name `posts` as well.
    let name = table.as_ref().map_or(given, |table| format!("create_{table}"));
    if run.files.is_undoing() {
        return write(run, &name, Vec::new());
    }
    if let Some(existing) = find(run, &name) {
        return Err(Error::msg(format!("there is a migration with this name already: {}/{existing}.rs", dir(run))));
    }
    if let Some(tables) = name.strip_prefix("create_join_table") {
        let given = if run.rest().is_empty() {
            tables.split('_').filter(|part| !part.is_empty()).map(String::from).collect()
        } else {
            run.rest().to_vec()
        };
        let [a, b] = &given[..] else {
            return Err(Error::msg("which two tables? For example: generate migration CreateJoinTablePostsTags posts tags"));
        };
        return write(run, &name, join_table(run, a, b)?);
    }
    let mut fields = parse_all(run.rest())?;
    super::model::find_parents(run, &mut fields, None)?;
    if let Some(table) = table {
        return create_table(run, &table, &fields);
    }
    for field in fields.iter().filter(|field| !field.has_column()) {
        let declaration = field.declaration().pop().unwrap_or_default();
        run.hint(format!("{} has no column. All it needs is `{declaration}` in the model.", field.name));
    }
    let columns = fields.iter().filter(|field| field.has_column());
    let lines = if let Some((_, table)) = name.strip_prefix("add_").and_then(|rest| rest.rsplit_once("_to_")) {
        let table = table_of(run, table)?;
        columns.map(|field| add_column(&table, field)).collect()
    } else if let Some((_, table)) = name.strip_prefix("remove_").and_then(|rest| rest.rsplit_once("_from_")) {
        let table = table_of(run, table)?;
        columns.map(|field| remove_column(&table, field)).collect()
    } else if !fields.is_empty() {
        return Err(Error::msg(format!(
            "what should happen to these fields? Names such as Add{0}ToPosts, Remove{0}FromPosts and CreatePosts say it",
            camelize(&fields[0].name)
        )));
    } else {
        Vec::new()
    };
    write(run, &name, lines)
}

/// `Post` and `posts` are both about the table `posts`. In an engine it's `shop_posts`, which can
/// be said as well.
fn table_of(run: &Run, name: &str) -> Result<String> {
    let table = pluralize(&singularize(&checked(name)?));
    let has_prefix = run.engine().is_some_and(|engine| table.strip_prefix(engine).is_some_and(|rest| rest.starts_with('_')));
    Ok(if has_prefix { table } else { run.scoped("_", &table) })
}

/// A table that says which records of two others belong together.
fn join_table(run: &Run, a: &str, b: &str) -> Result<Vec<String>> {
    let mut tables = [table_of(run, a)?, table_of(run, b)?];
    let Some(engine) = run.engine() else {
        let [a, b] = tables;
        return Ok(vec![format!("s.create_join_table(\"{a}\", \"{b}\");")]);
    };
    // The keys have names without that of the engine: `category_id`, as models know them.
    tables.sort();
    let names = tables.each_ref().map(|table| singularize(&table[engine.len() + 1..]));
    let mut lines = vec![format!("s.create_table(\"{}\", |t| {{", tables.join("_")), "t.without_id();".into()];
    lines.extend(names.iter().zip(&tables).map(|(name, table)| format!("t.references(\"{name}\").foreign_key(\"{table}\").not_null();")));
    lines.push(format!("t.index(&[\"{}_id\", \"{}_id\"], true);", names[0], names[1]));
    lines.push("});".into());
    Ok(lines)
}

fn add_column(table: &str, field: &Field) -> String {
    let options = field.column_options();
    if field.is_reference() {
        return format!("s.add_reference(\"{table}\", \"{}\"){options};", field.name);
    }
    format!("s.add_column(\"{table}\", \"{}\", {}){options};", field.column(), field.column_type())
}

fn remove_column(table: &str, field: &Field) -> String {
    if field.is_reference() {
        return format!("s.remove_reference(\"{table}\", \"{}\"){};", field.name, field.column_options());
    }
    format!("s.remove_column_with_type(\"{table}\", \"{}\", {});", field.column(), field.column_type())
}

pub(super) fn create_table(run: &Run, table: &str, fields: &[Field]) -> Result<()> {
    let mut lines = Vec::new();
    if run.option("primary-key-type") == "uuid" {
        lines.push("t.id(ColumnType::Uuid);".to_string());
    }
    lines.extend(fields.iter().filter_map(Field::table_line));
    if run.has("timestamps") {
        lines.push("t.timestamps();".into());
    }
    save(run, &format!("create_{table}"), "migration/create_table.rs", context! { table, lines })
}

fn write(run: &Run, name: &str, lines: Vec<String>) -> Result<()> {
    save(run, name, "migration/migration.rs", context! { lines })
}

fn save(run: &Run, name: &str, template: &str, values: minijinja::Value) -> Result<()> {
    let class = camelize(name);
    let module = find(run, name).unwrap_or_else(|| format!("m{}_{name}", next_version(run)));
    let dir = dir(run);
    let list = format!("{dir}/mod.rs");
    if !run.files.exists(&list) && !run.files.is_undoing() {
        declare_database(run, &list)?;
    }
    run.create(&format!("{dir}/{module}.rs"), template, context! { class, ..values })?;
    run.files.declare(&list, &[&format!("mod {module};")])?;
    run.files.insert(&list, "// noolara:migrations", &format!("Box::new({module}::{class}),"))?;
    let is_last = run.files.is_undoing() && !run.files.names_in(&dir).iter().any(|file| version_of(file).is_some());
    if is_last { declare_database(run, &list) } else { Ok(()) }
}

/// Make a place for the migrations of another database, or remove it with the last one.
fn declare_database(run: &Run, list: &str) -> Result<()> {
    let Some(name) = run.database() else { return Ok(()) };
    let module = module_of(Some(name));
    run.create(list, "app/src/db/migrate/mod.rs", context! {})?;
    run.files.declare("src/db/mod.rs", &[&format!("pub mod {module};")])?;
    let mut registrations = vec![format!(".migrations_of(\"{name}\", db::{module}::all())")];
    // It has a file with the schema if the main one does.
    if let Some(dialect) = dialect_of(&run.files.read(SCHEMA)) {
        let module = format!("{}_schema", underscore(name));
        run.create(&format!("src/db/{module}.rs"), "app/src/db/schema.rs", context! { dialect })?;
        run.files.declare("src/db/mod.rs", &[&format!("pub mod {module};")])?;
        registrations.push(format!(".schema_of(\"{name}\", db::{module}::define)"));
    }
    if run.files.is_undoing() {
        return registrations.iter().try_for_each(|registration| run.files.insert("src/lib.rs", "", registration));
    }
    let known = run.files.read("src/lib.rs");
    registrations.retain(|registration| !known.contains(registration));
    if !registrations.is_empty() {
        let main = [".schema(db::schema::define)", ".migrations(db::migrate::all())"];
        let main = main.into_iter().find(|main| known.contains(main)).unwrap_or(main[1]);
        run.files.replace("src/lib.rs", main, &format!("{main}\n        {}", registrations.join("\n        ")))?;
    }
    let settings: Option<toml::Table> = run.files.read("config/settings.toml").parse().ok();
    let is_known = settings.is_some_and(|settings| settings.get("databases").is_some_and(|databases| databases.get(name).is_some()));
    if !is_known {
        run.hint(format!(
            "The database needs a section [databases.{name}] in config/settings.toml. It can be empty: then it's next to the main one."
        ));
    }
    Ok(())
}

/// The kind of database that a schema was written for: `Sqlite`.
fn dialect_of(schema: &str) -> Option<&str> {
    let (_, rest) = schema.split_once("s.version(")?;
    rest.split_once("Dialect::")?.1.split(')').next()
}

/// The module of a migration: `m20260102030405_create_posts`.
fn find(run: &Run, name: &str) -> Option<String> {
    let modules = run.files.names_in(&dir(run)).into_iter().filter_map(|file| file.strip_suffix(".rs").map(String::from));
    modules.into_iter().find(|module| version_of(module).is_some_and(|(_, rest)| rest == name))
}

fn version_of(module: &str) -> Option<(u64, &str)> {
    let (version, name) = module.strip_prefix('m')?.split_once('_')?;
    Some((version.parse().ok()?, name))
}

/// The current time, but later than all other migrations.
fn next_version(run: &Run) -> u64 {
    let now = chrono::Utc::now().format("%Y%m%d%H%M%S").to_string().parse().unwrap_or_default();
    let versions =
        run.files.names_in(&dir(run)).into_iter().filter_map(|file| version_of(file.trim_end_matches(".rs")).map(|(version, _)| version));
    versions.max().map_or(now, |last| now.max(last + 1))
}
