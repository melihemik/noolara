//! `generate model`

use super::Run;
use super::field::{Field, Key, parse_all};
use super::migration::create_table;
use super::name::{Name, identifier, is_taken};
use super::rich_text::has_editor;
use crate::error::{Error, Result};
use crate::support::{camelize, humanize, pluralize, tableize};
use minijinja::context;

const MODELS: &str = "src/models/mod.rs";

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
        fields.iter().try_for_each(|field| check_choice(run, &name, field))?;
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
        let table = run.scoped("_", &tableize(&class));
        if run.has("migration") {
            create_table(run, &table, &self.fields)?;
        }
        let mut parents: Vec<String> =
            self.fields.iter().flat_map(Field::parents).map(camelize).filter(|parent| *parent != class).collect();
        parents.sort();
        parents.dedup();
        let choice = |field: &Field| {
            let models = field.parents().into_iter().map(camelize).collect::<Vec<_>>();
            Some(context! { name => field.choice()?, field => field.name, models })
        };
        let choices: Vec<_> = self.fields.iter().filter_map(choice).collect();
        let values = context! {
            class,
            parents,
            choices,
            id_type => if self.has_uuids(run) { "Id<Uuid>" } else { "Id" },
            lines => self.fields.iter().flat_map(Field::declaration).collect::<Vec<_>>(),
            has_timestamps => run.has("timestamps"),
        };
        run.create(&format!("src/models/{file}.rs"), "model/model.rs", values)?;
        let mut exports = vec![format!("mod {file};"), format!("pub use {file}::{class};")];
        exports.extend(self.fields.iter().filter_map(Field::choice).map(|choice| format!("pub use {file}::{choice};")));
        if run.files.is_undoing() {
            // Whoever takes it back doesn't have to know the fields.
            let own = format!("pub use {file}::");
            exports.extend(run.files.read(MODELS).lines().filter(|line| line.starts_with(&own)).map(String::from));
        }
        run.files.declare(MODELS, &exports.iter().map(String::as_str).collect::<Vec<_>>())?;
        if run.has("fixture") {
            let fixtures: Vec<_> = ["one", "two"]
                .into_iter()
                .map(|label| context! { label, lines => self.fields.iter().flat_map(|field| field.fixture(label)).collect::<Vec<_>>() })
                .collect();
            let place = run.database().map(|name| format!("{name}/")).unwrap_or_default() + &tableize(&class);
            run.create(&format!("tests/fixtures/{place}.yml"), "model/fixtures.yml", context! { class, table, fixtures })?;
        }
        for other in run.files.names_in("src/models").iter().filter_map(|name| name.strip_suffix(".rs")).filter(|other| **other != file) {
            let path = format!("src/models/{other}.rs");
            let model = run.files.read(&path);
            if run.files.is_undoing() {
                // Its parents have none of these anymore.
                for name in fields_with(&model, &class) {
                    run.files.add_field(&path, &camelize(other), &name, "", &class)?;
                }
            } else {
                // They were there before their parent.
                let key = if self.has_uuids(run) { "Uuid" } else { "i64" };
                for reference in references_to(&model, &class) {
                    tell_parent(run, &file, other, &reference)?;
                    if ![key, "String"].contains(&reference.key.as_str()) {
                        let Reference { name, key: other, .. } = &reference;
                        run.hint(format!(
                            "`{name}_id` in {path} is {other}, but the keys of {class} are {key}: change its type, and its column too."
                        ));
                    }
                }
            }
        }
        for field in self.fields.iter().filter(|_| !run.files.is_undoing()) {
            let reference = Reference {
                name: field.name.clone(),
                key: field.rust_type().into(),
                is_polymorphic: field.is_polymorphic,
                is_unique: field.is_unique,
            };
            for parent in field.parents().into_iter().filter(|parent| camelize(parent) != class) {
                tell_parent(run, parent, &file, &reference)?;
            }
        }
        Ok(())
    }
}

/// The enum with the models of a polymorphic association has a name that nothing else can have.
fn check_choice(run: &Run, model: &Name, field: &Field) -> Result<()> {
    let Some(choice) = field.choice().filter(|_| !run.files.is_undoing()) else { return Ok(()) };
    let wrong = |what: &str| Err(Error::msg(format!("`{}`: its models would be in an enum {choice}, but {what}", field.name)));
    if choice == model.class() || field.parents().into_iter().any(|parent| camelize(parent) == choice) {
        return wrong("that is one of the models");
    }
    if is_taken(&choice) {
        return wrong("the code around it uses another one");
    }
    let own = format!("pub use {}::", model.one());
    let is_other = |line: &str| line.starts_with("pub use ") && line.ends_with(&format!("::{choice};")) && !line.starts_with(&own);
    match run.files.read(MODELS).lines().find(|line| is_other(line)) {
        Some(line) => wrong(&format!("there is one already in {MODELS}: {line}")),
        None => Ok(()),
    }
}

/// How a model refers to another one.
struct Reference {
    /// `commentable`
    name: String,
    /// The type of the column for its key: `i64`
    key: String,
    is_polymorphic: bool,
    /// Whether the other one has no more than one of them.
    is_unique: bool,
}

/// What a model has to do with another one, also as one of several: `Commentable::Post(Post)`.
fn references_to(model: &str, class: &str) -> Vec<Reference> {
    let lines: Vec<&str> = model.lines().map(str::trim).collect();
    let mut choices = Vec::new();
    let mut choice = "";
    for line in &lines {
        if let Some(name) = line.strip_prefix("pub enum ").and_then(|line| line.strip_suffix(" {")) {
            choice = name;
        } else if [format!("{class}({class}),"), format!("{class}(Box<{class}>),")].iter().any(|variant| variant == line) {
            choices.push(choice);
        }
    }
    let reference = |line: &&str| {
        let (name, parent) = line.strip_prefix("pub ")?.strip_suffix(">,")?.split_once(": BelongsTo<")?;
        let (name, is_polymorphic) = (name.trim_start_matches("r#"), choices.contains(&parent));
        if !is_polymorphic && parent != class {
            return None;
        }
        let column = format!("pub {name}_id: ");
        let (at, key) = lines.iter().enumerate().find_map(|(at, line)| Some((at, line.strip_prefix(&column)?.strip_suffix(',')?)))?;
        let is_unique = at > 0 && lines[at - 1].starts_with("#[validates(uniqueness");
        let key = key.strip_prefix("Option<").and_then(|key| key.strip_suffix('>')).unwrap_or(key);
        Some(Reference { name: name.to_string(), key: key.to_string(), is_polymorphic, is_unique })
    };
    lines.iter().filter_map(reference).collect()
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
fn tell_parent(run: &Run, parent: &str, child: &str, reference: &Reference) -> Result<()> {
    let path = format!("src/models/{parent}.rs");
    if !run.files.exists(&path) {
        return Ok(());
    }
    let (name, kind, ty) = match reference.is_unique {
        true => (child.to_string(), "has_one", "HasOne"),
        false => (pluralize(child), "has_many", "HasMany"),
    };
    let key = match &reference.name {
        name if reference.is_polymorphic => format!("as = \"{name}\", "),
        name if name != parent => format!("foreign_key = \"{name}_id\", "),
        _ => String::new(),
    };
    let (class, parent) = (camelize(child), camelize(parent));
    let attribute = format!("#[{kind}({key}dependent = \"destroy\")]");
    let own = run.files.field(&path, &parent, &name);
    if own.is_some_and(|own| {
        if key.is_empty() { own.contains("as = ") || own.contains("foreign_key = ") } else { !own.contains(key.trim_end_matches(", ")) }
    }) {
        let other = &reference.name;
        run.hint(format!("`{name}` in {path} is about another association. The one about `{other}` needs a name of its own: {attribute}"));
        return Ok(());
    }
    let field = format!("{attribute}\npub {}: {ty}<{class}>,", identifier(&name));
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
        field.engine = run.engine().map(String::from);
        let mut keys = Vec::new();
        for parent in field.parents() {
            let (model, parent) = (run.files.read(&format!("src/models/{parent}.rs")), camelize(parent));
            keys.push(if model.is_empty() { has_uuids } else { model.contains("pub id: Id<Uuid>") });
            if model.is_empty() && Some(parent.as_str()) != class {
                let limit = if run.engine().is_some() { ". An engine doesn't know the models of its application" } else { "" };
                run.hint(format!("There is no model {parent} yet: generate model {parent}{limit}"));
            }
        }
        field.key = match &keys[..] {
            keys if keys.contains(&true) && keys.contains(&false) => Key::Text,
            [has_uuid, ..] if *has_uuid => Key::Uuid,
            [] if has_uuids => Key::Uuid,
            _ => Key::Number,
        };
        if keys.is_empty() && class.is_some() {
            let name = &field.name;
            run.hint(format!("If you say which models `{name}` can be, there is an association as well: {name}:references{{user,team}}"));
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
