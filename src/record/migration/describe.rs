//! Reading the tables of a database: the operations that would make them again.

use super::column::{ColumnDef, ColumnType};
use super::constraint::{CheckDef, Deferrable, ExclusionDef, ForeignKeyDef, OnDelete, Reference, UniqueDef};
use super::definition::{ColumnSql, Definition};
use super::index::{IndexDef, index_name};
use super::literal::{bare, default, quoted};
use super::native::Native;
use super::schema::Op;
use super::table::{AddedColumn, TableBuilder};
use super::{Migration, Schema};
use crate::error::Result;
use crate::record::columns::split;
use crate::record::db::lexer::{is, mentions, source, tokens, unquoted};
use crate::record::db::{Db, Dialect, ForeignKeyInfo, FromRow, IndexInfo, TableDefinition};
use std::collections::{BTreeMap, BTreeSet};

/// What is in a database.
#[derive(Debug, Default)]
pub(super) struct Description {
    pub ops: Vec<Op>,
    /// What can't be described: `the policy ...`.
    pub missing: Vec<String>,
}

/// The names of what migrations have added to a table.
#[derive(Debug, Default)]
struct Parts {
    columns: BTreeSet<String>,
    /// Indexes, checks and foreign keys.
    others: BTreeSet<String>,
}

/// What is in the tables that some migrations make, once all of them have run.
fn made_by(migrations: &[&dyn Migration], d: Dialect) -> BTreeMap<String, Parts> {
    fn add(tables: &mut BTreeMap<String, Parts>, table: &str, column: &ColumnDef) {
        let (parts, added) = (tables.entry(table.into()).or_default(), AddedColumn::new(table, column));
        parts.columns.extend(added.columns.into_iter().map(|column| column.name));
        parts.others.extend(added.index.map(|index| index.name));
        parts.others.extend(added.foreign_key.map(|key| key.usual_name()));
    }
    let mut tables = BTreeMap::new();
    for migration in migrations {
        let mut schema = Schema::new();
        migration.up(&mut schema);
        for op in Op::for_dialect(schema.ops, d) {
            match op {
                Op::CreateTable(table) => {
                    table.columns.iter().for_each(|column| add(&mut tables, &table.name, column));
                    let others = &mut tables.entry(table.name).or_default().others;
                    others.extend(table.indexes.into_iter().map(|index| index.name));
                    others.extend(table.checks.into_iter().map(|check| check.name));
                }
                Op::AddColumn(table, column) => add(&mut tables, &table, &column),
                Op::AddIndex(index) => drop(tables.entry(index.table).or_default().others.insert(index.name)),
                Op::RemoveIndex(index) => drop(tables.entry(index.table).or_default().others.remove(&index.name)),
                Op::DropTable(name, _) => drop(tables.remove(&name)),
                _ => {}
            }
        }
    }
    tables
}

/// Describe what the migrations of an application have made, without the tables of the framework.
/// Those only appear with what the application has added to them.
pub(super) async fn describe(db: &Db, framework: &[&dyn Migration]) -> Result<Description> {
    let d = db.dialect();
    let of_framework = made_by(framework, d);
    let others = db.other_definitions().await?;
    let mut names = db.tables().await?;
    names.retain(|name| name != "schema_migrations" && !others.hidden.contains(name));
    // Functions that take rows can only be made when there are tables.
    let (later, before): (Vec<String>, Vec<String>) =
        others.before.into_iter().partition(|sql| names.iter().any(|name| mentions(sql, name, d)));
    let execute = |sql: String| Op::Execute(sql, None);

    let mut description = Description { missing: others.missing, ..Default::default() };
    let (mut added, mut keys, mut other_keys) = (Vec::new(), Vec::new(), Vec::new());
    let known = Known { options: usual_options(db).await?, enums: others.enums.iter().map(|(name, _)| name.clone()).collect() };
    description.ops.extend(others.extensions.into_iter().map(|name| Op::Native(Native::EnableExtension(name))));
    description.ops.extend(others.enums.into_iter().map(|(name, values)| Op::Native(Native::CreateEnum(name, values))));
    description.ops.extend(before.into_iter().map(execute));
    for name in &names {
        let mut table = Table::read(db, name, &known).await?;
        if let Some(known) = of_framework.get(name) {
            table.keys.retain(|key| !known.others.contains(&key.usual_name()));
            match beyond(table.ops, known) {
                Some(ops) => added.extend(ops),
                None => description.missing.push(format!("what is different in the table {name}")),
            }
        } else {
            description.ops.append(&mut table.ops);
        }
        keys.append(&mut table.keys);
        other_keys.append(&mut table.other_keys);
    }
    description.ops.append(&mut added);
    keys.sort_by(|a, b| (&a.table, &a.column, &a.references.table).cmp(&(&b.table, &b.column, &b.references.table)));
    description.ops.extend(keys.into_iter().map(Op::AddForeignKey));
    description.ops.extend(other_keys.into_iter().chain(later).chain(others.after).map(execute));
    Ok(description)
}

/// What there is in the database besides the table that is read.
struct Known {
    /// Those that every table has.
    options: Vec<String>,
    /// The names of the enumerations.
    enums: BTreeSet<String>,
}

/// What MySQL says about every table that nobody has given options.
async fn usual_options(db: &Db) -> Result<Vec<String>> {
    if db.dialect() != Dialect::MySql {
        return Ok(vec![String::new()]);
    }
    let sql = "SELECT @@default_storage_engine, @@character_set_database, @@collation_database";
    let (engine, charset, collation) = <(String, String, String)>::from_row(db.fetch_one(sql, &[]).await?)?;
    let short = format!("ENGINE={engine} DEFAULT CHARSET={charset}");
    // Some versions leave out the collation if it's the usual one for the character set.
    Ok(vec![format!("{short} COLLATE={collation}"), short])
}

/// A table with everything that belongs to it.
struct Table {
    /// One operation that makes the table, and what can only be added to it afterwards.
    ops: Vec<Op>,
    /// These need the other tables.
    keys: Vec<ForeignKeyDef>,
    other_keys: Vec<String>,
}

impl Table {
    async fn read(db: &Db, name: &str, known: &Known) -> Result<Table> {
        let d = db.dialect();
        let definition = db.table_definition(name).await?;
        let keys = if d == Dialect::Sqlite { db.foreign_keys(name).await? } else { Vec::new() };
        let mut indexes = Vec::new();
        for index in db.indexes(name).await? {
            let statement = db.index_statement(&index.name).await?;
            indexes.push((index, statement));
        }
        let reader = Reader::new(name, d, &keys, known);
        Ok(match reader.read(&definition, &indexes) {
            Some(table) => table,
            None => Self::in_sql(name, &definition, &indexes, d, known),
        })
    }

    /// The statement as it is, with what the database keeps apart from it.
    fn in_sql(name: &str, definition: &TableDefinition, indexes: &[(IndexInfo, String)], d: Dialect, known: &Known) -> Table {
        let mut table = Table { ops: Vec::new(), keys: Vec::new(), other_keys: Vec::new() };
        let (mut statement, mut comment) = (definition.statement.clone(), definition.comment.clone());
        if let Some(mut parsed) = Definition::parse(&statement, d).filter(|_| d != Dialect::Sqlite) {
            // The other table might not be there yet.
            let mut reader = Reader::new(name, d, &[], known);
            parsed.constraints.retain(|sql| {
                let is_key = tokens(sql, d).iter().any(|word| word.eq_ignore_ascii_case("FOREIGN"));
                !is_key || reader.constraint(sql).is_none()
            });
            table.keys = reader.keys;
            table.other_keys = reader.other_keys.iter().map(|sql| alter(name, sql, d)).collect();
            let (options, own_comment) = options(&parsed.options, d);
            parsed.options = options;
            comment = comment.or(own_comment);
            let words = tokens(&statement, d);
            let head = words.iter().position(|word| word.starts_with('(')).map(|body| source(&statement, &words[..body]));
            statement = parsed.sql_after(&head.unwrap_or_default());
        }
        table.ops.push(Op::Execute(statement, None));
        let in_statement = |index: &IndexInfo| d == Dialect::MySql || index.constraint;
        table.ops.extend(indexes.iter().filter(|(index, _)| !in_statement(index)).map(|(index, sql)| index_op(name, index, sql, d)));
        table.ops.extend(comment.map(|text| Op::ChangeTableComment(name.into(), None, Some(text))));
        let comments = definition.column_comments.iter();
        table.ops.extend(comments.map(|(column, text)| Op::ChangeColumnComment(name.into(), column.clone(), None, Some(text.clone()))));
        table
    }
}

/// What there is in a table besides the parts that are known already; `None` if that can't be told.
fn beyond(ops: Vec<Op>, known: &Parts) -> Option<Vec<Op>> {
    let mut added = Vec::new();
    for op in ops {
        let Op::CreateTable(table) = op else { return None };
        let columns = table.columns.into_iter().filter(|column| !known.columns.contains(&column.name));
        added.extend(columns.map(|column| Op::AddColumn(table.name.clone(), column)));
        added.extend(table.indexes.into_iter().filter(|index| !known.others.contains(&index.name)).map(Op::AddIndex));
        added.extend(table.checks.into_iter().filter(|check| !known.others.contains(&check.name)).map(Op::AddCheck));
        added.extend(table.uniques.into_iter().map(Op::AddUnique));
        added.extend(table.exclusions.into_iter().map(Op::AddExclusion));
    }
    Some(added)
}

/// Several columns the way that migrations name them, if they can.
fn listed(columns: Vec<String>) -> Option<String> {
    let list = columns.join(", ");
    (split(&list).len() == columns.len()).then_some(list)
}

fn alter(table: &str, constraint: &str, d: Dialect) -> String {
    format!("ALTER TABLE {} ADD {constraint}", d.quote_ident(table))
}

/// The options of a table without those that aren't about its definition, and MySQL's comment.
fn options(sql: &str, d: Dialect) -> (String, Option<String>) {
    if d != Dialect::MySql {
        return (sql.trim().to_string(), None);
    }
    let words = tokens(sql, d);
    let (mut kept, mut comment, mut at) = (Vec::new(), None, 0);
    while at < words.len() {
        let is_pair = is(words.get(at + 1), "=");
        if is_pair && is(words.get(at), "AUTO_INCREMENT") {
            at += 3;
        } else if is_pair && is(words.get(at), "COMMENT") {
            // A text with quotes in it is more than one word.
            let after = source(sql, &words[at + 2..]);
            let Some((text, rest)) = quoted(&after, d) else { break };
            comment = Some(text);
            let left = tokens(rest, d).len();
            at = words.len() - left;
        } else if is_pair {
            kept.push(words[at..(at + 3).min(words.len())].concat());
            at += 3;
        } else {
            kept.push(words[at].to_string());
            at += 1;
        }
    }
    (kept.join(" "), comment)
}

fn index_op(table: &str, index: &IndexInfo, statement: &str, d: Dialect) -> Op {
    match index_def(table, index, statement, d) {
        Some(index) => Op::AddIndex(index),
        None => Op::Execute(statement.to_string(), None),
    }
}

/// The index in the words of migrations, if they have some for all of it.
fn index_def(table: &str, index: &IndexInfo, statement: &str, d: Dialect) -> Option<IndexDef> {
    let beyond = |word: &&str| ["WITH", "TABLESPACE"].iter().any(|option| word.eq_ignore_ascii_case(option));
    if index.columns.is_empty() || tokens(statement, d).iter().any(beyond) {
        return None;
    }
    let columns: Vec<&str> = index.columns.iter().map(String::as_str).collect();
    let mut new = IndexDef {
        name: index.name.clone(),
        filter: index.filter.clone(),
        using: index.using.clone(),
        include: index.include.clone(),
        nulls_not_distinct: index.nulls_not_distinct,
        ..IndexDef::new(table, &columns, index.unique)
    };
    if d != Dialect::MySql {
        // It has to be the same when it is read again.
        let again = IndexInfo::parse(index.name.clone(), index.unique, &new.sql(d).ok()?, d)?;
        (IndexInfo { constraint: index.constraint, ..again } == *index).then_some(())?;
    }
    if index.name.starts_with("sqlite_autoindex_") {
        // SQLite makes up a name for what is unique in the definition of a table.
        new.name = index_name(table, &columns);
    }
    Some(new)
}

/// Goes through a piece of SQL, word by word.
struct Words<'s> {
    sql: &'s str,
    words: Vec<&'s str>,
    d: Dialect,
}

impl<'s> Words<'s> {
    fn new(sql: &'s str, d: Dialect) -> Self {
        let mut words = tokens(sql, d);
        // From the last one to the first, so that they can be taken off the end.
        words.reverse();
        Words { sql, words, d }
    }

    /// Pass over these words if they come next.
    fn eat(&mut self, expected: &str) -> bool {
        let expected: Vec<&str> = expected.split(' ').collect();
        let next = self.words.iter().rev().take(expected.len());
        let comes = self.words.len() >= expected.len() && next.zip(&expected).all(|(word, expected)| word.eq_ignore_ascii_case(expected));
        if comes {
            self.words.truncate(self.words.len() - expected.len());
        }
        comes
    }

    fn name(&mut self) -> Option<String> {
        let word = self.words.pop()?;
        let name = unquoted(word);
        // One of another schema is more than a name.
        (name != word || !word.contains('.')).then_some(name)
    }

    /// What stands in parentheses.
    fn group(&mut self) -> Option<&'s str> {
        let inner = self.words.last()?.strip_prefix('(')?.strip_suffix(')')?;
        self.words.pop();
        Some(inner.trim())
    }

    /// `(a, b)`
    fn names(&mut self) -> Option<Vec<String>> {
        let words = tokens(self.group()?, self.d);
        words.split(|word| *word == ",").map(|item| if let [name] = item { Some(unquoted(name)) } else { None }).collect()
    }

    fn rest(&mut self) -> String {
        let mut words = std::mem::take(&mut self.words);
        words.reverse();
        source(self.sql, &words)
    }

    /// The end, or `None` if there is more.
    fn done(&self) -> Option<()> {
        self.words.is_empty().then_some(())
    }

    fn constraint_name(&mut self) -> Option<String> {
        if self.eat("CONSTRAINT") { self.name() } else { None }
    }

    /// `DEFERRABLE INITIALLY DEFERRED`
    fn deferrable(&mut self) -> Option<Deferrable> {
        let can_wait = !self.eat("NOT DEFERRABLE") && self.eat("DEFERRABLE");
        let waits = self.eat("INITIALLY DEFERRED");
        self.eat("INITIALLY IMMEDIATE");
        can_wait.then_some(if waits { Deferrable::Deferred } else { Deferrable::Immediate })
    }
}

/// Puts a definition into the words of migrations. Whenever it meets something that they don't
/// have, it gives up, so nothing gets lost.
struct Reader<'a> {
    table: TableBuilder,
    d: Dialect,
    /// The columns of the primary key, and the column that the database numbers.
    key: Vec<String>,
    numbered: Option<String>,
    keys: Vec<ForeignKeyDef>,
    other_keys: Vec<String>,
    /// Constraints and indexes that only SQL can describe, and the names of the latter.
    others: Vec<String>,
    other_indexes: Vec<String>,
    known_keys: &'a [ForeignKeyInfo],
    known: &'a Known,
}

impl<'a> Reader<'a> {
    fn new(name: &str, d: Dialect, known_keys: &'a [ForeignKeyInfo], known: &'a Known) -> Self {
        Reader {
            table: TableBuilder::empty(name),
            d,
            key: Vec::new(),
            numbered: None,
            keys: Vec::new(),
            other_keys: Vec::new(),
            others: Vec::new(),
            other_indexes: Vec::new(),
            known_keys,
            known,
        }
    }

    fn read(mut self, definition: &TableDefinition, indexes: &[(IndexInfo, String)]) -> Option<Table> {
        let d = self.d;
        let sql = &definition.statement;
        let mut words = Words::new(sql, d);
        if !words.eat("CREATE TABLE") {
            return None;
        }
        let parsed = Definition::parse(sql, d)?;
        for column in &parsed.columns {
            self.column(column)?;
        }
        for constraint in &parsed.constraints {
            self.constraint(constraint)?;
        }
        self.primary_key()?;

        let (options, comment) = options(&parsed.options, d);
        self.table.options = Some(options).filter(|options| !self.known.options.iter().any(|usual| usual.eq_ignore_ascii_case(options)));
        self.table.comment = comment.or_else(|| definition.comment.clone());
        for (column, comment) in &definition.column_comments {
            self.table.columns.iter_mut().find(|c| c.name == *column)?.comment = Some(comment.clone());
        }

        let name = self.table.name.clone();
        let mut afterwards = Vec::new();
        // On SQLite, an index stands for what is unique in the definition.
        let is_described = |index: &IndexInfo| index.constraint && d != Dialect::Sqlite || self.other_indexes.contains(&index.name);
        for (index, statement) in indexes.iter().filter(|(index, _)| !is_described(index)) {
            match index_op(&name, index, statement, d) {
                // What is unique twice needs only one index.
                Op::AddIndex(index) if self.table.indexes.iter().any(|other| other.name == index.name) => {}
                Op::AddIndex(index) => self.table.indexes.push(index),
                op => afterwards.push(op),
            }
        }
        self.table.indexes.sort_by(|a, b| a.name.cmp(&b.name));
        let others = self.others.iter().map(|sql| Op::Execute(alter(&name, sql, d), None));
        let ops = [Op::CreateTable(self.table)].into_iter().chain(others).chain(afterwards).collect();
        Some(Table { ops, keys: self.keys, other_keys: self.other_keys.iter().map(|sql| alter(&name, sql, d)).collect() })
    }

    fn column(&mut self, column: &ColumnSql) -> Option<()> {
        let d = self.d;
        let mut new = ColumnDef::new(&column.name, ColumnType::Text);
        let (mut type_name, mut default_sql, mut on_change) = (column.ty.clone(), None, None);
        for clause in column.clauses() {
            let mut words = Words::new(clause, d);
            let name = words.constraint_name();
            if words.eat("NOT NULL") {
                new.null = Some(false);
            } else if words.eat("NULL") || words.eat("UNIQUE") && d == Dialect::Sqlite {
                // The first goes without saying, and the other one is among the indexes.
            } else if words.eat("DEFAULT") {
                default_sql = Some(words.rest());
            } else if words.eat("ON UPDATE") {
                on_change = Some(words.rest());
            } else if words.eat("COLLATE") {
                new.collation = Some(words.name()?);
            } else if words.eat("CHARACTER SET") {
                type_name.push_str(&format!(" CHARACTER SET {}", words.name()?));
            } else if words.eat("COMMENT") {
                let (text, rest) = quoted(clause.get("COMMENT".len()..)?.trim_start(), d)?;
                new.comment = rest.trim().is_empty().then_some(text);
                new.comment.as_ref()?;
                continue;
            } else if words.eat("GENERATED ALWAYS AS") || words.eat("AS") {
                new.generated = Some(bare(words.group()?, d).to_string());
                new.is_virtual = !words.eat("STORED");
                words.eat("VIRTUAL");
            } else if words.eat("PRIMARY KEY") {
                self.key = vec![column.name.clone()];
                self.numbered = words.eat("AUTOINCREMENT").then(|| column.name.clone());
            } else if words.eat("AUTO_INCREMENT") {
                self.numbered = Some(column.name.clone());
            } else if words.eat("CHECK") {
                let expression = words.group()?;
                self.check(name, expression);
            } else if words.eat("REFERENCES") {
                self.foreign_key(name, &column.name, &mut words)?;
            } else {
                return None;
            }
            words.done()?;
        }
        if new.collation.is_some() {
            // It belongs to one character set anyway.
            type_name.clone_from(&column.ty);
        }
        new.ty = self.column_type(&type_name);
        new.default = match on_change {
            Some(sql) => {
                let before = default_sql.map(|sql| bare(&sql, d).to_string()).unwrap_or_else(|| "NULL".into());
                Some(super::ColumnDefault::Sql(format!("{before} ON UPDATE {sql}")))
            }
            None => default_sql.and_then(|sql| default(&sql, &new.ty, &type_name, d)),
        };
        if d == Dialect::Postgres && ["bigserial", "serial"].contains(&column.ty.as_str()) {
            self.numbered = self.numbered.take().or_else(|| Some(column.name.clone()));
        }
        self.table.columns.push(new);
        Some(())
    }

    /// The type with this name, in the words of migrations if they have the same.
    fn column_type(&self, name: &str) -> ColumnType {
        if let Some(item) = name.strip_suffix("[]").filter(|_| self.d == Dialect::Postgres) {
            return ColumnType::Array(Box::new(self.column_type(item)));
        }
        let enumeration = unquoted(name);
        if self.known.enums.contains(&enumeration) {
            return ColumnType::Enum(enumeration);
        }
        let compact = |name: &str| name.replace(", ", ",").to_ascii_lowercase();
        let ty = ColumnType::from_database(name, self.d);
        if compact(&ty.shown_by(self.d)) == compact(name) { ty } else { ColumnType::Custom(name.to_string()) }
    }

    /// A constraint that stands by itself, or one of MySQL's indexes.
    fn constraint(&mut self, sql: &str) -> Option<()> {
        let d = self.d;
        let mut words = Words::new(sql, d);
        let name = words.constraint_name();
        if words.eat("PRIMARY KEY") {
            self.key = words.names()?;
            return words.done();
        }
        let is_key = words.eat("FOREIGN KEY");
        let known = if is_key {
            let columns = words.names()?;
            words.eat("REFERENCES").then_some(())?;
            let keys = self.keys.len();
            let key = listed(columns).and_then(|columns| self.foreign_key(name.clone(), &columns, &mut words));
            let is_known = key.and_then(|()| words.done()).is_some();
            if !is_known {
                self.keys.truncate(keys);
            }
            is_known
        } else if words.eat("CHECK") {
            let expression = words.group()?;
            let is_known = words.done().is_some();
            if is_known {
                self.check(name.clone(), expression);
            }
            is_known
        } else if d == Dialect::Postgres && words.eat("UNIQUE") {
            self.unique(name?, &mut words).is_some()
        } else if d == Dialect::Postgres && words.eat("EXCLUDE USING") {
            self.exclusion(name?, &mut words).is_some()
        } else if d == Dialect::Sqlite && words.eat("UNIQUE") {
            words.names().and_then(|_| words.done()).is_some()
        } else if d == Dialect::MySql {
            // Whether it's one or the other is known from the indexes.
            let _ = words.eat("UNIQUE") || words.eat("FULLTEXT") || words.eat("SPATIAL");
            words.eat("KEY").then_some(())?;
            let index = words.name()?;
            words.group()?;
            let is_known = words.done().is_some();
            if !is_known {
                self.other_indexes.push(index);
            }
            is_known
        } else {
            false
        };
        match (known, d) {
            (true, _) => {}
            // It can't add constraints to a table.
            (false, Dialect::Sqlite) => return None,
            (false, _) if is_key => self.other_keys.push(sql.to_string()),
            (false, _) => self.others.push(sql.to_string()),
        }
        Some(())
    }

    /// What follows `UNIQUE`: `NULLS NOT DISTINCT (a, b) DEFERRABLE`.
    fn unique(&mut self, name: String, words: &mut Words) -> Option<()> {
        let nulls_not_distinct = words.eat("NULLS NOT DISTINCT");
        let columns = words.names()?;
        let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
        let deferrable = words.deferrable();
        words.done()?;
        self.table.uniques.push(UniqueDef { name, deferrable, nulls_not_distinct, ..UniqueDef::new(&self.table.name, &columns) });
        Some(())
    }

    /// What follows `EXCLUDE USING`: `gist (a WITH &&) WHERE (b) DEFERRABLE`.
    fn exclusion(&mut self, name: String, words: &mut Words) -> Option<()> {
        let using = words.name()?;
        let expression = words.group()?;
        let filter = if words.eat("WHERE") { Some(bare(words.group()?, self.d).to_string()) } else { None };
        let deferrable = words.deferrable();
        words.done()?;
        self.table.exclusions.push(ExclusionDef { name, using, filter, deferrable, ..ExclusionDef::new(&self.table.name, expression) });
        Some(())
    }

    fn check(&mut self, name: Option<String>, expression: &str) {
        let mut check = CheckDef::new(&self.table.name, bare(expression, self.d));
        check.name = name.unwrap_or(check.name);
        self.table.checks.push(check);
    }

    /// What follows `REFERENCES`, as far as migrations can say it.
    fn foreign_key(&mut self, name: Option<String>, column: &str, words: &mut Words) -> Option<()> {
        let table = words.name()?;
        let to_column = match words.names() {
            Some(columns) => listed(columns)?,
            // The primary key goes without saying.
            None => self.known_keys.iter().find(|key| key.column.eq_ignore_ascii_case(column) && key.to_table == table)?.to_column.clone(),
        };
        let mut references = Reference::new(&table, &to_column);
        loop {
            let is_delete = words.eat("ON DELETE");
            if !is_delete && !words.eat("ON UPDATE") {
                break;
            }
            let action = if words.eat("CASCADE") {
                Some(OnDelete::Cascade)
            } else if words.eat("SET NULL") {
                Some(OnDelete::Nullify)
            } else if words.eat("RESTRICT") {
                Some(OnDelete::Restrict)
            } else {
                words.eat("NO ACTION").then_some(())?;
                None
            };
            *(if is_delete { &mut references.on_delete } else { &mut references.on_update }) = action;
        }
        references.deferrable = words.deferrable();
        let mut key = ForeignKeyDef { column: column.into(), references, ..ForeignKeyDef::new(&self.table.name, &table) };
        key.name = name.filter(|name| *name != key.usual_name());
        self.keys.push(key);
        Some(())
    }

    /// Say the primary key as `create_table` does.
    fn primary_key(&mut self) -> Option<()> {
        let is_first =
            |table: &TableBuilder, name: &str| table.columns.first().is_some_and(|column| column.name.eq_ignore_ascii_case(name));
        let only = match &self.key[..] {
            [only] if is_first(&self.table, only) => Some(only.clone()),
            _ => None,
        };
        let is_numbered = self.numbered.is_some() && self.numbered == only;
        // Otherwise it's a type like others on PostgreSQL.
        if self.numbered.is_some() && !is_numbered && self.d != Dialect::Postgres {
            return None;
        }
        let first = self.table.columns.first_mut().filter(|_| only.is_some());
        match first {
            Some(column) if is_numbered => {
                column.ty = match (&column.ty, self.d) {
                    (ColumnType::Integer, Dialect::Sqlite) => ColumnType::BigInt,
                    (ColumnType::Integer | ColumnType::BigInt, Dialect::MySql) => column.ty.clone(),
                    (ColumnType::Custom(name), Dialect::Postgres) if name == "bigserial" => ColumnType::BigInt,
                    (ColumnType::Custom(name), Dialect::Postgres) if name == "serial" => ColumnType::Integer,
                    _ => return None,
                };
                if column.generated.is_some() || column.collation.is_some() || column.default.is_some() {
                    return None;
                }
                (column.primary_key, column.null) = (true, None);
            }
            Some(column) if !matches!(column.ty, ColumnType::Integer | ColumnType::BigInt) => {
                (column.primary_key, column.null) = (true, None);
            }
            _ => self.table.primary_key.clone_from(&self.key),
        }
        Some(())
    }
}
