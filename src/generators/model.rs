//! `generate model`

use super::Run;
use super::field::{Field, parse_all};
use super::migration::create_table;
use super::name::{Name, identifier};
use super::rich_text::has_editor;
use crate::error::{Error, Result};
use crate::support::{camelize, humanize, pluralize, tableize};
use minijinja::context;

/// What a model is called, and what it consists of.
pub(super) struct Blueprint {
    pub name: Name,
    pub fields: Vec<Field>,
}

impl Blueprint {
    pub fn parse(run: &Run) -> Result<Blueprint> {
        let name = run.name()?;
        name.check_model()?;
        let mut fields = parse_all(run.rest())?;
        find_parents(run, &mut fields, Some(&name.class()))?;
        if name.given != name.one() {
            run.hint(format!("The model is called {}, because names of models are singular.", name.class()));
        }
        Ok(Blueprint { name, fields })
    }

    pub fn has_uuids(&self, run: &Run) -> bool {
        run.option("primary-key-type") == "uuid"
    }

    /// The model with its table and fixtures.
    pub fn write(&self, run: &Run) -> Result<()> {
        let (file, class) = (self.name.one(), self.name.class());
        let table = tableize(&class);
        if run.has("migration") {
            create_table(run, &table, &self.fields)?;
        }
        let mut parents: Vec<String> = self.fields.iter().filter_map(Field::parent).filter(|parent| *parent != class).collect();
        parents.sort();
        parents.dedup();
        let values = context! {
            class,
            parents,
            id_type => if self.has_uuids(run) { "Id<Uuid>" } else { "Id" },
            lines => self.fields.iter().flat_map(Field::declaration).collect::<Vec<_>>(),
            has_timestamps => run.has("timestamps"),
        };
        run.create(&format!("src/models/{file}.rs"), "model/model.rs", values)?;
        run.files.declare("src/models/mod.rs", &[&format!("mod {file};"), &format!("pub use {file}::{class};")])?;
        if run.has("fixture") {
            let fixtures: Vec<_> = ["one", "two"]
                .into_iter()
                .map(|label| context! { label, lines => self.fields.iter().flat_map(|field| field.fixture(label)).collect::<Vec<_>>() })
                .collect();
            let place = run.database().map(|name| format!("{name}/")).unwrap_or_default();
            run.create(&format!("tests/fixtures/{place}{table}.yml"), "model/fixtures.yml", context! { class, table, fixtures })?;
        }
        for other in run.files.names_in("src/models").iter().filter_map(|name| name.strip_suffix(".rs")).filter(|other| **other != file) {
            let path = format!("src/models/{other}.rs");
            let model = run.files.read(&path);
            if run.files.is_undoing() {
                // Its parents have none of these anymore.
                for name in fields_with(&model, &class) {
                    run.files.add_field(&path, &camelize(other), &name, "", &class)?;
                }
            } else if model.contains(&format!("pub {file}: BelongsTo<{class}>")) {
                // It was there before its parent.
                let is_only_one = model.contains(&format!("#[validates(uniqueness)]\n    pub {file}_id:"));
                tell_parent(run, &file, other, is_only_one)?;
            }
        }
        for field in self.fields.iter().filter(|_| !run.files.is_undoing()) {
            if field.parent().is_some_and(|parent| parent != class) {
                tell_parent(run, &field.name, &file, field.is_unique)?;
            }
        }
        Ok(())
    }
}

/// The names of fields such as `comments: HasMany<Comment>`.
fn fields_with(model: &str, class: &str) -> Vec<String> {
    let field = |line: &str| {
        let (name, ty) = line.trim().trim_end_matches(',').split_once(": ")?;
        let is_about = ty == format!("HasMany<{class}>") || ty == format!("HasOne<{class}>");
        is_about.then(|| name.trim_start_matches("pub ").trim_start_matches("r#").to_string())
    };
    model.lines().filter_map(field).collect()
}

/// Models know their children too: a post has many comments.
fn tell_parent(run: &Run, parent: &str, child: &str, has_one: bool) -> Result<()> {
    let path = format!("src/models/{parent}.rs");
    if !run.files.exists(&path) {
        return Ok(());
    }
    let (class, parent) = (camelize(child), camelize(parent));
    let (name, kind, ty) = match has_one {
        true => (child.to_string(), "has_one", "HasOne"),
        false => (pluralize(child), "has_many", "HasMany"),
    };
    let field = format!("#[{kind}(dependent = \"destroy\")]\npub {}: {ty}<{class}>,", identifier(&name));
    if run.files.add_field(&path, &parent, &name, &field, &class)? {
        let human = humanize(&name).to_lowercase();
        run.hint(format!("Whoever destroys a {parent} destroys its {human} as well: `dependent` in {path} says so."));
    }
    Ok(())
}

/// Which keys the models have that references are about, and whether they exist.
pub(super) fn find_parents(run: &Run, fields: &mut [Field], class: Option<&str>) -> Result<()> {
    let has_uuids = match run.option("primary-key-type") {
        "uuid" => true,
        "bigint" | "integer" => false,
        other => return Err(Error::msg(format!("--primary-key-type={other} is not possible, only uuid and bigint"))),
    };
    for field in fields.iter_mut().filter(|field| field.is_reference()) {
        let model = run.files.read(&format!("src/models/{}.rs", field.name));
        field.has_uuid = if model.is_empty() { has_uuids } else { model.contains("pub id: Id<Uuid>") };
        if model.is_empty()
            && let Some(parent) = field.parent()
            && Some(parent.as_str()) != class
        {
            run.hint(format!("There is no model {parent} yet: generate model {parent}"));
        }
    }
    Ok(())
}

pub(super) fn model(run: &Run) -> Result<()> {
    run.plain_name()?;
    let blueprint = Blueprint::parse(run)?;
    blueprint.write(run)?;
    if blueprint.fields.iter().any(|field| field.is_rich_text()) && !run.files.is_undoing() && !has_editor(run) {
        run.hint("There is no editor for texts with formatting yet: generate rich_text");
    }
    Ok(())
}
