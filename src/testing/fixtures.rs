//! Records for tests, from YAML files (`ActiveRecord::FixtureSet`).

use crate::app::App;
use crate::app::databases::PRIMARY;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::record::columns::{self, is_list, split};
use crate::record::db::{ColumnInfo, Db, Dialect, ForeignKeyInfo};
use crate::record::{ColumnType, FromValue, Model, Query, Record, Value};
use crate::security::{password, sha256_hex};
use crate::support::time::{now, today};
use crate::support::{pluralize, similar, singularize, tableize};
use minijinja::value::Kwargs;
use serde_yaml::Value as Yaml;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The records of `tests/fixtures`: what they are called there, and their keys.
///
/// The name of a file is that of a table, and each record has a label:
///
/// ```yaml
/// # tests/fixtures/users.yml
/// ada:
///   name: Ada Lovelace
///   email: $LABEL@example.com
///   password: analytical              # for the column password_digest
///
/// # tests/fixtures/posts.yml
/// first:
///   title: On engines
///   user: ada                         # for the column user_id
///   tags: math, history               # for the table posts_tags
///   published_at: {{ ago(days=3) }}
///
/// # tests/fixtures/comments.yml
/// {% for i in range(20) %}
/// comment_{{ i }}:
///   commentable: first (Post)         # for commentable_id and commentable_type
///   body: Number {{ i }}
/// {% endfor %}
/// ```
///
/// [`TestClient::build`](super::TestClient::build) loads them, and
/// [`TestClient::fixture`](super::TestClient::fixture) finds a record by its label. For the
/// development database there is `cargo run -- db:fixtures:load`.
///
/// * Records without a key get one that is made of the label, so that others can refer to it.
///   `{{ id("ada") }}` is this key, or `{{ uuid("ada") }}` for tables where keys are UUIDs.
/// * `product: widget` also stands for several columns, if there is a foreign key in the database
///   that consists of them.
/// * `created_at` and `updated_at` are the current time if a record doesn't say anything else.
/// * The files are templates. They can use `now()`, `today()`, `ago(days=1, hours=2)`,
///   `from_now(weeks=1)`, `id(label)` and `uuid(label)`.
/// * YAML knows how to repeat things: a record `DEFAULTS: &DEFAULTS` is left out, and others can take
///   what it has with `<<: *DEFAULTS`.
/// * `tests/fixtures/admin/users.yml` is for the table `admin_users`, and
///   `tests/fixtures/shop/products.yml` for `shop_products`, a table of the
///   [engine](crate::app::engine) `shop`. Files in `tests/fixtures/files` are your own.
/// * If there is [another database](crate::record::db#several-databases) called `animals`,
///   `tests/fixtures/animals/dogs.yml` is for its table `dogs`.
#[derive(Debug, Clone, Default)]
pub struct Fixtures {
    /// By the name of the database.
    databases: BTreeMap<String, Arc<Tables>>,
}

/// The labels of all tables in a database that got records.
#[derive(Debug, Default)]
pub(super) struct Tables(HashMap<String, Labels>);

/// The labels of a table in their order, with the keys of the records, and all else that is known
/// about them. If a table has no primary key, the keys are NULL.
#[derive(Debug, Clone, Default)]
struct Labels {
    path: PathBuf,
    keys: Vec<(String, Value)>,
    /// Those of a table come after those of the tables that it refers to.
    rows: Vec<Row>,
}

impl Labels {
    fn key(&self, label: &str) -> Result<&Value> {
        if let Some((_, key)) = self.keys.iter().find(|(known, _)| known == label) {
            return Ok(key);
        }
        let labels: Vec<&str> = self.keys.iter().map(|(label, _)| label.as_str()).collect();
        Err(Error::msg(format!("{} has no {label:?}, only {}", self.path.display(), labels.join(", "))))
    }

    /// What a record has in several columns.
    fn values(&self, label: &str, columns: &str) -> Result<Value> {
        self.key(label)?;
        let row = self.keys.iter().zip(&self.rows).find(|((known, _), _)| known == label).map(|(_, row)| row);
        let values = columns::read(columns, |column| value_of(row?, column).cloned());
        values.ok_or_else(|| Error::msg(format!("{}: nobody knows yet what {label:?} has for {columns}", self.path.display())))
    }
}

fn value_of<'r>(row: &'r Row, column: &str) -> Option<&'r Value> {
    row.iter().find(|(name, _)| name == column).map(|(_, value)| value)
}

/// The key of a record that is given none: `ActiveRecord::FixtureSet.identify`.
///
/// ```
/// assert_eq!(noolara::testing::identify("ada"), 225_478_506);
/// ```
pub fn identify(label: &str) -> i64 {
    let mut crc = u32::MAX;
    for byte in label.bytes() {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    i64::from(!crc % ((1 << 30) - 1))
}

/// The same for a column that has this type. Where keys are text, they are the labels.
fn identify_as(label: &str, ty: &ColumnType) -> Value {
    match ty {
        ColumnType::Uuid => {
            let digest = hex::decode(&sha256_hex(label)[..32]).unwrap_or_default();
            Value::Uuid(uuid::Builder::from_random_bytes(digest.try_into().unwrap_or_default()).into_uuid())
        }
        ColumnType::String(_) | ColumnType::Text | ColumnType::Enum(_) | ColumnType::Custom(_) => Value::Text(label.to_string()),
        _ => Value::Int(identify(label)),
    }
}

/// A file with the records of a table.
struct File {
    path: PathBuf,
    table: String,
    records: Vec<Fixture>,
}

struct Fixture {
    label: String,
    fields: Vec<(String, Yaml)>,
}

/// All files of a directory and those below it, except for some directories in it.
fn read_all(dir: &Path, others: &[&str]) -> Result<Vec<File>> {
    fn collect(dir: &Path, others: &[&str], prefix: &str, files: &mut Vec<(PathBuf, String)>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            let is_yaml = path.extension().is_some_and(|extension| extension == "yml" || extension == "yaml");
            if path.is_dir() {
                if !others.contains(&&*name) {
                    collect(&path, &[], &format!("{prefix}{name}_"), files)?;
                }
            } else if is_yaml {
                files.push((path.clone(), format!("{prefix}{name}")));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(dir, others, "", &mut files).map_err(|e| Error::msg(format!("{}: {e}", dir.display())))?;
    files.sort();
    files.into_iter().map(|(path, table)| read(&path).map(|records| File { path, table, records })).collect()
}

fn read(path: &Path) -> Result<Vec<Fixture>> {
    let source = std::fs::read_to_string(path)?;
    let name = path.display().to_string();
    // It names the file and the line itself.
    let text = render(&name, &source).map_err(|e| Error::Template(e.to_string()))?;
    parse(&text).map_err(|e| Error::msg(format!("{name}: {e}")))
}

fn render(name: &str, source: &str) -> std::result::Result<String, minijinja::Error> {
    fn duration(kwargs: &Kwargs) -> std::result::Result<chrono::Duration, minijinja::Error> {
        let units = [("weeks", 604_800.0), ("days", 86_400.0), ("hours", 3600.0), ("minutes", 60.0), ("seconds", 1.0)];
        let mut seconds = 0.0;
        for (unit, length) in units {
            seconds += kwargs.get::<Option<f64>>(unit)?.unwrap_or_default() * length;
        }
        kwargs.assert_all_used()?;
        Ok(chrono::Duration::milliseconds((seconds * 1000.0) as i64))
    }
    let mut env = minijinja::Environment::new();
    env.set_undefined_behavior(minijinja::UndefinedBehavior::Strict);
    env.set_auto_escape_callback(|_| minijinja::AutoEscape::None);
    env.set_trim_blocks(true);
    env.set_lstrip_blocks(true);
    env.add_function("now", || now().to_rfc3339());
    env.add_function("today", || today().to_string());
    env.add_function("ago", |kwargs: Kwargs| duration(&kwargs).map(|duration| (now() - duration).to_rfc3339()));
    env.add_function("from_now", |kwargs: Kwargs| duration(&kwargs).map(|duration| (now() + duration).to_rfc3339()));
    env.add_function("id", |label: &str| identify(label));
    env.add_function("uuid", |label: &str| identify_as(label, &ColumnType::Uuid).to_string());
    env.render_named_str(name, source, ())
}

fn parse(text: &str) -> std::result::Result<Vec<Fixture>, String> {
    let mut yaml: Yaml = serde_yaml::from_str(text).map_err(|e| e.to_string())?;
    yaml.apply_merge().map_err(|e| e.to_string())?;
    let entries = |yaml: Yaml, wrong: String| match yaml {
        Yaml::Null => Ok(Vec::new()),
        Yaml::Mapping(entries) => entries.into_iter().map(|(name, value)| Ok((text_of(&name).ok_or(wrong.clone())?, value))).collect(),
        _ => Err(wrong),
    };
    let mut fixtures = Vec::new();
    for (label, fields) in entries(yaml, "expected a label for each record, and its fields below it".into())? {
        if label != "DEFAULTS" {
            let fields = entries(fields, format!("expected the fields of {label:?} below it"))?;
            fixtures.push(Fixture { label, fields });
        }
    }
    Ok(fixtures)
}

fn text_of(yaml: &Yaml) -> Option<String> {
    match yaml {
        Yaml::String(text) => Some(text.clone()),
        Yaml::Number(number) => Some(number.to_string()),
        Yaml::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

type Row = Vec<(String, Value)>;

/// A table that gets records.
struct Table {
    path: PathBuf,
    name: String,
    columns: Vec<(ColumnInfo, ColumnType)>,
    primary_key: Vec<String>,
    foreign_keys: Vec<ForeignKeyInfo>,
    /// The tables behind fields such as `tags`.
    links: HashMap<String, Link>,
    fixtures: Vec<Fixture>,
}

/// A table that only connects two others.
#[derive(Clone)]
struct Link {
    table: String,
    own: Side,
    other: Side,
}

/// What refers to one of the two.
#[derive(Clone)]
struct Side {
    table: String,
    /// A column of the table in between, or a list of them.
    columns: String,
    /// What they are the same as.
    key: String,
    ty: ColumnType,
}

impl Table {
    async fn find(db: &Db, file: File) -> Result<Table> {
        let File { path, table: name, records: fixtures } = file;
        let columns = typed_columns(db, &name).await?;
        if columns.is_empty() {
            return Err(Error::msg(format!("{}: there is no table `{name}`", path.display())));
        }
        let (primary_key, foreign_keys) = (db.primary_key(&name).await?, db.foreign_keys(&name).await?);
        let mut table = Table { path, name, columns, primary_key, foreign_keys, links: HashMap::new(), fixtures };
        let mut fields: Vec<&String> = table.fixtures.iter().flat_map(|fixture| fixture.fields.iter().map(|(name, _)| name)).collect();
        fields.sort();
        fields.dedup();
        let mut links = HashMap::new();
        for field in fields {
            if table.is_known(field) {
                continue;
            }
            let link = Link::find(db, &table.name, field).await?.ok_or_else(|| table.unknown(field))?;
            links.insert(field.clone(), link);
        }
        table.links = links;
        Ok(table)
    }

    fn column(&self, name: &str) -> Option<&ColumnType> {
        self.columns.iter().find(|(column, _)| column.name == name).map(|(_, ty)| ty)
    }

    fn is_known(&self, field: &str) -> bool {
        let names = [field.to_string(), format!("{field}_id"), format!("{field}_digest")];
        names.iter().any(|name| self.column(name).is_some()) || self.reference(field).is_some()
    }

    /// The foreign key of several columns that a field such as `product` stands for, unless there is
    /// one that only consists of `product_id`.
    fn reference(&self, field: &str) -> Option<&ForeignKeyInfo> {
        let (table, column) = (pluralize(field), format!("{field}_id"));
        let is_there = |key: &ForeignKeyInfo| {
            is_list(&key.column) && key.to_table.strip_suffix(&table).is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('_'))
        };
        self.foreign_keys.iter().find(|key| is_there(key)).filter(|_| !self.foreign_keys.iter().any(|key| key.column == column))
    }

    fn unknown(&self, field: &str) -> Error {
        let hint = similar(field, self.columns.iter().map(|(column, _)| &column.name));
        let hint = hint.map(|name| format!("; did you mean {name:?}?")).unwrap_or_default();
        Error::msg(format!("{}: the table `{}` has no column for {field:?}{hint}", self.path.display(), self.name))
    }

    /// The primary key, if it's one column.
    fn key(&self) -> Option<&(ColumnInfo, ColumnType)> {
        match &self.primary_key[..] {
            [only] => self.columns.iter().find(|(column, _)| column.name == *only),
            _ => None,
        }
    }

    fn labels(&self) -> Result<Labels> {
        let mut labels = Labels { path: self.path.clone(), ..Default::default() };
        for fixture in &self.fixtures {
            let key = match self.key() {
                None => Value::Null,
                Some((column, ty)) => match fixture.fields.iter().find(|(name, _)| *name == column.name) {
                    Some((name, key)) => self.read(fixture, name, key, ty)?,
                    None => identify_as(&fixture.label, ty),
                },
            };
            labels.keys.push((fixture.label.clone(), key));
        }
        Ok(labels)
    }

    fn read(&self, fixture: &Fixture, name: &str, yaml: &Yaml, ty: &ColumnType) -> Result<Value> {
        let value = match yaml {
            Yaml::Null => Value::Null,
            Yaml::Bool(value) => Value::Bool(*value),
            Yaml::Number(number) => number.as_i64().map(Value::Int).or(number.as_f64().map(Value::Float)).unwrap_or_default(),
            Yaml::String(text) => Value::Text(text.replace("$LABEL", &fixture.label)),
            Yaml::Tagged(tagged) => return self.read(fixture, name, &tagged.value, ty),
            list_or_map => Value::Json(serde_json::to_value(list_or_map)?),
        };
        ty.cast(value).map_err(|e| self.problem(fixture, name, e))
    }

    fn problem(&self, fixture: &Fixture, field: &str, error: impl std::fmt::Display) -> Error {
        Error::msg(format!("{}: {field:?} of {:?}: {error}", self.path.display(), fixture.label))
    }

    /// The columns of a record, and what other tables are to say about it.
    fn row(&self, fixture: &Fixture, key: &Value, all: &Tables) -> Result<(Row, Vec<(Link, Row)>)> {
        let (mut row, mut links) = (Row::new(), Vec::new());
        if let Some((column, _)) = self.key() {
            row.push((column.name.clone(), key.clone()));
        }
        for (name, yaml) in &fixture.fields {
            let (reference, digest) = (format!("{name}_id"), format!("{name}_digest"));
            if self.key().is_some_and(|(column, _)| column.name == *name) {
                continue;
            } else if let Some(ty) = self.column(name) {
                row.push((name.clone(), self.read(fixture, name, yaml, ty)?));
            } else if let Some(key) = self.reference(name) {
                let values = text_of(yaml).map(|label| all.values(&key.to_table, label.trim(), &key.to_column)).transpose();
                let values = values.map_err(|e| self.problem(fixture, name, e))?.unwrap_or_default();
                for (column, value) in columns::pairs(&key.column, values)? {
                    // It can be that of another reference, too, such as the store of both.
                    let names = [column, column.strip_suffix("_id").unwrap_or(column)];
                    let is_said = fixture.fields.iter().any(|(field, _)| field != name && names.contains(&field.as_str()));
                    if !is_said && value_of(&row, column).is_none() {
                        row.push((column.to_string(), value));
                    }
                }
            } else if let Some(ty) = self.column(&reference) {
                let Some(label) = text_of(yaml) else {
                    row.push((reference, Value::Null));
                    continue;
                };
                // `first (Post)`
                let (label, model) = match label.strip_suffix(')').and_then(|label| label.split_once(" (")) {
                    Some((label, model)) => (label.trim(), Some(model.trim())),
                    None => (label.trim(), None),
                };
                let of_key = self.foreign_keys.iter().find(|key| key.column == reference).map(|key| key.to_table.clone());
                let table = of_key.unwrap_or_else(|| model.map_or_else(|| pluralize(name), |model| tableize(model).replace('/', "_")));
                // Files and texts belong to records with keys of any kind, and most are numbers.
                let is_for_any = model.is_some() && !all.0.contains_key(&table) && matches!(ty, ColumnType::String(_));
                let key = if is_for_any { Ok(Value::Int(identify(label))) } else { all.key(&table, label, ty) };
                row.push((reference, key.and_then(|key| ty.cast(key)).map_err(|e| self.problem(fixture, name, e))?));
                if let Some(model) = model {
                    row.push((format!("{name}_type"), model.into()));
                }
            } else if self.column(&digest).is_some() {
                let value = text_of(yaml).map(|text| password::hash(&text)).transpose()?;
                row.push((digest, value.map_or(Value::Null, Value::Text)));
            } else if let Some(link) = self.links.get(name) {
                let labels: Vec<String> = match yaml {
                    Yaml::Sequence(items) => items.iter().filter_map(text_of).collect(),
                    other => text_of(other).unwrap_or_default().split(',').map(|label| label.trim().to_string()).collect(),
                };
                for label in labels.iter().filter(|label| !label.is_empty()) {
                    let Side { table, columns, key, ty } = &link.other;
                    let key = if is_list(columns) { all.values(table, label, key) } else { all.key(table, label, ty) };
                    links.push((link, key.map_err(|e| self.problem(fixture, name, e))?));
                }
            }
        }
        // A part of the key can be made of the label, too, but none that refers to something.
        for (name, ty) in self.primary_key.iter().filter_map(|name| Some((name, self.column(name)?))) {
            let is_reference = self.foreign_keys.iter().any(|key| split(&key.column).contains(&name.as_str()));
            if value_of(&row, name).is_none() && !is_reference {
                row.push((name.clone(), identify_as(&fixture.label, ty)));
            }
        }
        for name in ["created_at", "created_on", "updated_at", "updated_on"] {
            if let Some(ty) = self.column(name).filter(|_| !row.iter().any(|(column, _)| column == name)) {
                row.push((name.to_string(), ty.cast(now().into())?));
            }
        }
        let mut others = Vec::new();
        for (link, other) in links {
            let own = if is_list(&link.own.columns) {
                columns::read(&link.own.key, |column| value_of(&row, column).cloned())
            } else {
                Some(key.clone())
            };
            let mut connection = Row::new();
            for (column, value) in
                columns::pairs(&link.own.columns, own.unwrap_or_default())?.into_iter().chain(columns::pairs(&link.other.columns, other)?)
            {
                if value_of(&connection, column).is_none() {
                    connection.push((column.to_string(), value));
                }
            }
            others.push((link.clone(), connection));
        }
        Ok((row, others))
    }

    /// The primary key of a row that is complete.
    fn key_of(&self, row: &Row) -> Value {
        let values = self.primary_key.iter().map(|column| value_of(row, column).cloned().unwrap_or_default());
        Value::Tuple(values.collect())
    }
}

async fn typed_columns(db: &Db, table: &str) -> Result<Vec<(ColumnInfo, ColumnType)>> {
    let typed = |column: ColumnInfo| {
        let ty = ColumnType::from_database(&column.sql_type, db.dialect());
        (column, ty)
    };
    Ok(db.columns(table).await?.into_iter().map(typed).collect())
}

impl Link {
    /// `posts_tags`, for the field `tags` of posts. For the field `categories` in a table of an
    /// engine, `shop_products`, that is `shop_categories_shop_products`.
    async fn find(db: &Db, table: &str, field: &str) -> Result<Option<Link>> {
        let prefixes = table.match_indices('_').map(|(end, _)| &table[..=end]);
        for prefix in [""].into_iter().chain(prefixes) {
            let other = format!("{prefix}{field}");
            let mut names = [table, &other];
            names.sort();
            let name = names.join("_");
            let types = typed_columns(db, &name).await?;
            if types.is_empty() {
                continue;
            }
            let keys = db.foreign_keys(&name).await?;
            let side = |table: &str| {
                let usual = format!("{}_id", singularize(&table[prefix.len()..]));
                let ty = |name: &str| types.iter().find(|(column, _)| column.name == name).map(|(_, ty)| ty.clone());
                let (columns, key, ty) = match ty(&usual) {
                    Some(ty) => (usual, "id".to_string(), ty),
                    None => {
                        let key = keys.iter().find(|key| key.to_table == table)?;
                        (key.column.clone(), key.to_column.clone(), ty(split(&key.column)[0])?)
                    }
                };
                Some(Side { table: table.to_string(), columns, key, ty })
            };
            if let Some((own, other)) = side(table).zip(side(&other)) {
                return Ok(Some(Link { table: name, own, other }));
            }
        }
        Ok(None)
    }
}

/// Tables after those that they refer to, as far as that's possible.
fn parents_first(tables: Vec<Table>) -> Vec<Table> {
    fn visit(name: &str, waiting: &mut Vec<Table>, sorted: &mut Vec<Table>) {
        let Some(position) = waiting.iter().position(|table| table.name == name) else { return };
        let table = waiting.remove(position);
        for key in &table.foreign_keys {
            visit(&key.to_table, waiting, sorted);
        }
        sorted.push(table);
    }
    let (mut waiting, mut sorted) = (tables, Vec::new());
    while let Some(name) = waiting.first().map(|table| table.name.clone()) {
        visit(&name, &mut waiting, &mut sorted);
    }
    sorted
}

/// What is to be done to the database.
struct Plan<'a> {
    table: &'a Table,
    rows: Vec<Row>,
    /// References to rows that aren't there yet when these are inserted.
    late: Vec<String>,
}

impl<'a> Plan<'a> {
    fn of(tables: &'a [Table], index: usize, all: &Tables) -> Result<(Plan<'a>, Vec<(Link, Row)>)> {
        let table = &tables[index];
        let comes_later = |name: &str| tables[index..].iter().any(|table| table.name == name);
        let is_optional = |name: &str| table.columns.iter().any(|(column, _)| column.name == name && column.null);
        let references = table.foreign_keys.iter().filter(|key| comes_later(&key.to_table));
        // Without one of its columns, a reference is none.
        let late = references.filter_map(|key| split(&key.column).into_iter().find(|column| is_optional(column)));
        let late = late.map(String::from).collect();
        let (mut rows, mut links) = (Vec::with_capacity(table.fixtures.len()), Vec::new());
        for (fixture, (_, key)) in table.fixtures.iter().zip(&all.0[&table.name].keys) {
            let (row, others) = table.row(fixture, key, all)?;
            rows.push(row);
            links.extend(others);
        }
        Ok((Plan { table, rows, late }, links))
    }

    /// Remove all rows. No other one may refer to them.
    async fn empty(&self, db: &Db) -> Result<()> {
        Query::<()>::table(&self.table.name).delete_all(db).await.map(|_| ())
    }

    async fn forget_references(&self, db: &Db) -> Result<()> {
        for column in &self.late {
            Query::<()>::table(&self.table.name).where_not_null(column).update_all(db, &[(column, Value::Null)]).await?;
        }
        Ok(())
    }

    async fn insert(&self, db: &Db) -> Result<()> {
        let rows = self.rows.iter().map(|row| row.iter().filter(|(name, _)| !self.late.contains(name)).cloned().collect());
        insert(db, &self.table.name, rows.collect()).await?;
        count_on(db, self.table).await
    }

    async fn add_references(&self, db: &Db) -> Result<()> {
        for row in self.rows.iter().filter(|_| !self.table.primary_key.is_empty()) {
            let late = row.iter().filter(|(name, value)| !value.is_null() && self.late.contains(name));
            let changes: Vec<(&str, Value)> = late.map(|(name, value)| (name.as_str(), value.clone())).collect();
            if !changes.is_empty() {
                let columns = self.table.primary_key.iter();
                let this = Query::<()>::table(&self.table.name);
                let this = columns.fold(this, |this, column| this.where_eq(column, value_of(row, column).cloned().unwrap_or_default()));
                this.update_all(db, &changes).await?;
            }
        }
        Ok(())
    }

    fn blame(&self) -> impl Fn(Error) -> Error {
        let path = self.table.path.display();
        move |e| Error::msg(format!("{path}: {e}"))
    }
}

/// Put records in place of what the tables have. All mistakes in the files are found before
/// anything changes.
async fn replace(db: Db, files: Vec<File>) -> Result<Tables> {
    let mut tables = Vec::with_capacity(files.len());
    for file in files {
        tables.push(Table::find(&db, file).await?);
    }
    let tables = parents_first(tables);
    let mut all = Tables(tables.iter().map(|table| Ok((table.name.clone(), table.labels()?))).collect::<Result<_>>()?);
    let (mut plans, mut links) = (Vec::with_capacity(tables.len()), Vec::new());
    for index in 0..tables.len() {
        let (plan, others) = Plan::of(&tables, index, &all)?;
        if let Some(labels) = all.0.get_mut(&plan.table.name) {
            if plan.table.primary_key.len() > 1 {
                labels.keys.iter_mut().zip(&plan.rows).for_each(|((_, key), row)| *key = plan.table.key_of(row));
            }
            labels.rows.clone_from(&plan.rows);
        }
        plans.push(plan);
        links.extend(others);
    }

    let joins: BTreeSet<&str> = tables.iter().flat_map(|table| table.links.values()).map(|link| link.table.as_str()).collect();
    for join in joins {
        Query::<()>::table(join).delete_all(&db).await?;
    }
    for plan in &plans {
        plan.forget_references(&db).await.map_err(plan.blame())?;
    }
    for plan in plans.iter().rev() {
        plan.empty(&db).await.map_err(plan.blame())?;
    }
    for plan in &plans {
        plan.insert(&db).await.map_err(plan.blame())?;
    }
    for plan in &plans {
        plan.add_references(&db).await.map_err(plan.blame())?;
    }
    for (link, row) in links {
        insert(&db, &link.table, vec![row]).await?;
    }
    Ok(all)
}

/// Those with the same columns together.
async fn insert(db: &Db, table: &str, rows: Vec<Row>) -> Result<()> {
    let columns_of = |row: &Row| row.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
    for rows in rows.chunk_by(|a, b| columns_of(a) == columns_of(b)) {
        let columns = columns_of(&rows[0]);
        let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
        let values: Vec<Vec<Value>> = rows.iter().map(|row| row.iter().map(|(_, value)| value.clone()).collect()).collect();
        Query::<()>::table(table).insert_rows(db, &columns, &values).await?;
    }
    Ok(())
}

/// PostgreSQL has to hear about keys that it hasn't given itself.
async fn count_on(db: &Db, table: &Table) -> Result<()> {
    let Some((column, ColumnType::SmallInt | ColumnType::Integer | ColumnType::BigInt)) = table.key() else { return Ok(()) };
    if db.dialect() != Dialect::Postgres {
        return Ok(());
    }
    let [name, key] = [&table.name, &column.name].map(|name| db.dialect().quote_ident(name));
    let sql = format!("SELECT setval(pg_get_serial_sequence(?, ?)::regclass, MAX({key})) FROM {name} HAVING MAX({key}) > 0");
    db.fetch_all(&sql, &[name.as_str().into(), column.name.as_str().into()]).await.map(|_| ())
}

impl Tables {
    pub async fn load(db: &Db, dir: &Path, others: &[&str]) -> Result<Tables> {
        let files = read_all(dir, others)?;
        if files.is_empty() {
            return Ok(Tables::default());
        }
        Box::pin(db.transaction(|db| replace(db, files))).await
    }

    /// The key of the record that a label in a file stands for.
    fn key(&self, table: &str, label: &str, ty: &ColumnType) -> Result<Value> {
        self.0.get(table).map_or_else(|| Ok(identify_as(label, ty)), |labels| labels.key(label).cloned())
    }

    /// What it has in the columns that others refer to it by.
    fn values(&self, table: &str, label: &str, columns: &str) -> Result<Value> {
        self.0.get(table).ok_or_else(|| Error::msg(format!("there are no fixtures for `{table}`")))?.values(label, columns)
    }
}

impl Fixtures {
    /// Read the files of a directory and put their records into the database, in place of all that
    /// is in these tables.
    pub async fn load(db: &Db, dir: impl AsRef<Path>) -> Result<Fixtures> {
        let mut fixtures = Fixtures::default();
        fixtures.insert(PRIMARY, Tables::load(db, dir.as_ref(), &["files"]).await?.into());
        Ok(fixtures)
    }

    /// Fill all databases of an application from `tests/fixtures`.
    pub(crate) async fn load_all(app: &App) -> Result<Fixtures> {
        let mut fixtures = Fixtures::default();
        for (name, db) in app.databases().all() {
            fixtures.insert(name, Self::load_for(app.config(), name, db).await?);
        }
        Ok(fixtures)
    }

    /// The part of `tests/fixtures` that is for this database.
    pub(super) async fn load_for(config: &Config, name: &str, db: &Db) -> Result<Arc<Tables>> {
        let dir = config.path("tests/fixtures");
        let dir = if name == PRIMARY { dir } else { dir.join(name) };
        if !dir.is_dir() {
            return Ok(Arc::default());
        }
        let others: Vec<&str> = config.databases.keys().map(String::as_str).chain(["files"]).collect();
        Tables::load(db, &dir, if name == PRIMARY { &others } else { &[] }).await.map(Arc::new)
    }

    pub(super) fn insert(&mut self, database: &str, tables: Arc<Tables>) {
        self.databases.insert(database.into(), tables);
    }

    /// The database with this table, and its labels.
    fn labels(&self, table: &str) -> Result<(&str, &Labels)> {
        let primary = self.databases.get_key_value(PRIMARY).into_iter();
        let mut places = primary.chain(&self.databases).filter_map(|(name, tables)| Some((name.as_str(), tables.0.get(table)?)));
        places.next().ok_or_else(|| Error::msg(format!("there are no fixtures for `{table}` (as in tests/fixtures/{table}.yml)")))
    }

    /// The name of the database that a record is in.
    pub(super) fn database_of<M: Model>(&self) -> Result<&str> {
        Ok(self.labels(M::table_name())?.0)
    }

    /// The key of a record: `fixtures.id::<Post>("first")?`.
    pub fn id<M: Model>(&self, label: &str) -> Result<M::Key> {
        let (_, labels) = self.labels(M::table_name())?;
        let is_whole = !is_list(M::primary_key());
        M::Key::from_value(if is_whole { labels.key(label)?.clone() } else { labels.values(label, M::primary_key())? })
    }

    /// The record, as it's in the database now: `fixtures.find::<Post>(&db, "first").await?`.
    pub async fn find<M: Model>(&self, db: &Db, label: &str) -> Result<M> {
        M::unscoped().find(db, self.id::<M>(label)?).await
    }

    /// The tables that got records, and how many.
    pub fn counts(&self) -> Vec<(String, usize)> {
        let mut counts = Vec::new();
        for (database, tables) in &self.databases {
            let place = if database == PRIMARY { String::new() } else { format!("{database}/") };
            counts.extend(tables.0.iter().map(|(table, labels)| (format!("{place}{table}"), labels.keys.len())));
        }
        counts.sort();
        counts
    }
}
