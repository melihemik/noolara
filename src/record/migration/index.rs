//! Indexes.

use super::constraint::limited;
use crate::error::{Error, Result};
use crate::record::db::lexer::{expression_length, source, tokens, unquoted};
use crate::record::db::{Dialect, IndexInfo};

/// `index_posts_on_user_id_and_slug`
pub fn index_name(table: &str, columns: &[&str]) -> String {
    let words = |column: &&str| {
        let expression = column.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|word| !word.is_empty());
        expression.collect::<Vec<_>>().join("_").to_lowercase()
    };
    let columns: Vec<String> = columns.iter().map(words).collect();
    limited(&format!("index_{table}_on_{}", columns.join("_and_")), &format!("idx_on_{}", columns.join("_")))
}

/// An index, with chainable options.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexDef {
    pub table: String,
    /// Columns and expressions: see [`Schema::add_index`](super::Schema::add_index).
    pub columns: Vec<String>,
    pub unique: bool,
    pub name: String,
    /// The condition of a partial index.
    pub filter: Option<String>,
    pub using: Option<String>,
    /// Columns that are only kept in the index.
    pub include: Vec<String>,
    pub nulls_not_distinct: bool,
    pub concurrently: bool,
}

/// MySQL's kinds of indexes, which are part of the statement instead of a method.
const KINDS_OF_MYSQL: [&str; 2] = ["fulltext", "spatial"];

impl IndexDef {
    pub fn new(table: &str, columns: &[&str], unique: bool) -> Self {
        IndexDef {
            table: table.to_string(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
            name: index_name(table, columns),
            filter: None,
            using: None,
            include: Vec::new(),
            nulls_not_distinct: false,
            concurrently: false,
        }
    }

    pub fn unique(&mut self) -> &mut Self {
        self.unique = true;
        self
    }

    /// Another name than `index_posts_on_title`.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.to_string();
        self
    }

    /// Index only some rows (`where: "deleted_at IS NULL"`). MySQL has no such indexes: there it
    /// covers all rows, and a unique one is an error.
    pub fn filter(&mut self, condition: &str) -> &mut Self {
        self.filter = Some(condition.to_string());
        self
    }

    /// The kind of index: `gin` and others on PostgreSQL, `fulltext` and `spatial` on MySQL.
    /// Databases ignore the kinds of the others.
    pub fn using(&mut self, method: &str) -> &mut Self {
        self.using = Some(method.to_string());
        self
    }

    /// Keep further columns in the index, so that PostgreSQL can answer questions about them
    /// without reading the table. Others ignore it.
    pub fn include(&mut self, columns: &[&str]) -> &mut Self {
        self.include = columns.iter().map(|c| c.to_string()).collect();
        self
    }

    /// Let a unique index accept only one row with NULL, on PostgreSQL. The others can't.
    pub fn nulls_not_distinct(&mut self) -> &mut Self {
        self.nulls_not_distinct = true;
        self
    }

    /// Build the index without blocking writes, on PostgreSQL. Needs a migration with
    /// [`transactional`](super::Migration::transactional) turned off.
    pub fn concurrently(&mut self) -> &mut Self {
        self.concurrently = true;
        self
    }

    pub(super) fn sql(&self, d: Dialect) -> Result<String> {
        if d == Dialect::MySql && self.unique && self.filter.is_some() {
            return Err(Error::Migration(format!("MySQL has no partial indexes, and {} would make all rows unique", self.name)));
        }
        if d != Dialect::Postgres && self.nulls_not_distinct {
            return Err(Error::Migration(format!("{} would accept several rows with NULL, as only PostgreSQL can refuse them", self.name)));
        }
        let on_postgres = |sql: String| if d == Dialect::Postgres { sql } else { String::new() };
        let kind = self.using.as_ref().map(|using| (KINDS_OF_MYSQL.iter().any(|kind| kind.eq_ignore_ascii_case(using)), using));
        let columns: Vec<String> = self.columns.iter().map(|column| Part::parse(column, d).sql(d)).collect();
        let include: Vec<String> = self.include.iter().map(|column| d.quote_ident(column)).collect();
        Ok(format!(
            "CREATE {}{}INDEX {}{} ON {}{} ({}){}{}{}",
            if self.unique { "UNIQUE " } else { "" },
            match kind {
                Some((true, kind)) if d == Dialect::MySql => format!("{} ", kind.to_uppercase()),
                _ => String::new(),
            },
            if self.concurrently { on_postgres("CONCURRENTLY ".into()) } else { String::new() },
            d.quote_ident(&self.name),
            d.quote_ident(&self.table),
            match kind {
                Some((false, method)) => on_postgres(format!(" USING {method}")),
                _ => String::new(),
            },
            columns.join(", "),
            if include.is_empty() { String::new() } else { on_postgres(format!(" INCLUDE ({})", include.join(", "))) },
            if self.nulls_not_distinct { " NULLS NOT DISTINCT" } else { "" },
            self.filter.as_ref().filter(|_| d != Dialect::MySql).map(|filter| format!(" WHERE {filter}")).unwrap_or_default(),
        ))
    }

    pub(super) fn drop_sql(&self, d: Dialect) -> String {
        let name = d.quote_ident(&self.name);
        match d {
            Dialect::MySql => format!("DROP INDEX {name} ON {}", d.quote_ident(&self.table)),
            Dialect::Postgres if self.concurrently => format!("DROP INDEX CONCURRENTLY {name}"),
            _ => format!("DROP INDEX {name}"),
        }
    }

    /// Which of the indexes of the table is meant: the one with the name or, if nobody has said
    /// one, the only one about these columns. It may have been made by somebody else, or before
    /// long names were shortened.
    pub(super) fn find<'i>(&self, indexes: &'i [IndexInfo], d: Dialect) -> Result<Option<&'i IndexInfo>> {
        let columns: Vec<&str> = self.columns.iter().map(String::as_str).collect();
        let named = indexes.iter().find(|index| index.name == self.name);
        if named.is_some_and(|index| index.constraint) {
            return Err(Error::Migration(format!("the index `{}` belongs to a constraint of `{}`: remove that", self.name, self.table)));
        }
        if named.is_some() || self.name != index_name(&self.table, &columns) {
            return Ok(named);
        }
        let about = |options: bool| {
            let same = |a: &String, b: &String| Part::parse(a, d).is_like(&Part::parse(b, d), options);
            let same = move |index: &&IndexInfo| {
                index.columns.len() == self.columns.len() && index.columns.iter().zip(&self.columns).all(|(a, b)| same(a, b))
            };
            indexes.iter().filter(|index| !index.constraint).filter(same).collect::<Vec<_>>()
        };
        let exactly = about(true);
        match if exactly.is_empty() { about(false) } else { exactly }[..] {
            [] => Ok(None),
            [only] => Ok(Some(only)),
            ref several => {
                let names: Vec<String> = several.iter().map(|index| format!("`{}`", index.name)).collect();
                let (table, columns, names) = (&self.table, columns.join(", "), names.join(" and "));
                Err(Error::Migration(format!("`{table}` has several indexes on {columns}: {names}. Say which with `name`")))
            }
        }
    }
}

/// One of the things that an index is about.
#[derive(Debug, PartialEq)]
struct Part {
    /// `title`, `title(10)`, `LOWER(email)` or `(likes + views)`.
    target: String,
    /// `DESC`, `COLLATE "C"`, `gin_trgm_ops`, `NULLS LAST`.
    options: Vec<String>,
}

impl Part {
    fn parse(text: &str, d: Dialect) -> Self {
        let tokens = tokens(text, d);
        let (target, options) = tokens.split_at(expression_length(&tokens));
        match target {
            [_] => {}
            [_, arguments] if arguments.starts_with('(') => {}
            // Whatever this is, it's a name.
            _ => return Part { target: text.trim().to_string(), options: Vec::new() },
        }
        Part { target: source(text, target), options: options.iter().map(|option| option.to_string()).collect() }
    }

    fn sql(&self, d: Dialect) -> String {
        let target = match self.beginning() {
            _ if self.target.starts_with('(') => self.target.clone(),
            Some((column, length)) if d == Dialect::MySql => format!("{}({length})", d.quote_ident(column)),
            Some((column, _)) => d.quote_ident(column),
            None => {
                let sql = d.quote(&self.target);
                // A call with several arguments, for example.
                let is_call = tokens(&self.target, d).len() == 2 && self.target.ends_with(')');
                let sql = if is_call && sql == d.quote_ident(&self.target) { self.target.clone() } else { sql };
                if is_call && d == Dialect::MySql { format!("({sql})") } else { sql }
            }
        };
        [target].into_iter().chain(self.options.iter().cloned()).collect::<Vec<_>>().join(" ")
    }

    /// `body(50)`: the beginning of a long text, which is all that MySQL can index of it.
    fn beginning(&self) -> Option<(&str, u32)> {
        let (column, length) = self.target.strip_suffix(')')?.split_once('(')?;
        length.trim().parse().ok().map(|length| (column.trim(), length)).filter(|(column, _)| !column.is_empty())
    }

    fn is_like(&self, other: &Part, options: bool) -> bool {
        let sorted = |part: &Part| part.options.iter().map(|o| o.to_ascii_uppercase()).filter(|o| o != "ASC").collect::<Vec<_>>();
        unquoted(&self.target).eq_ignore_ascii_case(&unquoted(&other.target)) && (!options || sorted(self) == sorted(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(d: Dialect, columns: &[&str]) -> String {
        let sql = IndexDef::new("t", columns, false).name("i").sql(d).unwrap();
        sql.replace('`', "\"").trim_start_matches("CREATE INDEX \"i\" ON \"t\" ").to_string()
    }

    #[test]
    fn columns_and_expressions() {
        let columns = ["title", "created_at DESC", "LOWER(name)", "(a + b) desc"];
        assert_eq!(sql(Dialect::Postgres, &columns), r#"("title", "created_at" DESC, LOWER("name"), (a + b) desc)"#);
        assert_eq!(sql(Dialect::Sqlite, &columns), sql(Dialect::Postgres, &columns));
        assert_eq!(sql(Dialect::MySql, &columns), r#"("title", "created_at" DESC, (LOWER("name")), (a + b) desc)"#);
        let special = ["body(50)", "title gin_trgm_ops", "name COLLATE \"C\" ASC NULLS LAST", "coalesce(a, b)"];
        assert_eq!(sql(Dialect::MySql, &special[..1]), r#"("body"(50))"#);
        assert_eq!(
            sql(Dialect::Postgres, &special),
            r#"("body", "title" gin_trgm_ops, "name" COLLATE "C" ASC NULLS LAST, coalesce(a, b))"#
        );
        // Names may be strange, but they are only names.
        let names = ["full name", "a\") DROP TABLE users", "order"];
        assert_eq!(sql(Dialect::Postgres, &names), r#"("full name", "a"") DROP TABLE users", "order")"#);
    }

    #[test]
    fn kinds_and_options() {
        let sql = |d: Dialect, change: fn(&mut IndexDef) -> &mut IndexDef| {
            let mut index = IndexDef::new("posts", &["title"], false);
            change(&mut index);
            index.sql(d).map(|sql| sql.replace('`', "\"").replace(" \"index_posts_on_title\" ON \"posts\"", " _"))
        };
        let gin: fn(&mut IndexDef) -> &mut IndexDef = |i| i.using("gin");
        assert_eq!(sql(Dialect::Postgres, gin).unwrap(), r#"CREATE INDEX _ USING gin ("title")"#);
        assert_eq!(sql(Dialect::MySql, gin).unwrap(), r#"CREATE INDEX _ ("title")"#);
        let words: fn(&mut IndexDef) -> &mut IndexDef = |i| i.using("fulltext");
        assert_eq!(sql(Dialect::MySql, words).unwrap(), r#"CREATE FULLTEXT INDEX _ ("title")"#);
        assert_eq!(sql(Dialect::Postgres, words).unwrap(), r#"CREATE INDEX _ ("title")"#);
        let covering: fn(&mut IndexDef) -> &mut IndexDef = |i| i.unique().include(&["body"]).filter("body <> ''");
        assert_eq!(sql(Dialect::Postgres, covering).unwrap(), r#"CREATE UNIQUE INDEX _ ("title") INCLUDE ("body") WHERE body <> ''"#);
        assert_eq!(sql(Dialect::Sqlite, covering).unwrap(), r#"CREATE UNIQUE INDEX _ ("title") WHERE body <> ''"#);
        assert!(sql(Dialect::MySql, covering).unwrap_err().to_string().contains("no partial indexes"));
        let one_null: fn(&mut IndexDef) -> &mut IndexDef = |i| i.unique().nulls_not_distinct();
        assert_eq!(sql(Dialect::Postgres, one_null).unwrap(), r#"CREATE UNIQUE INDEX _ ("title") NULLS NOT DISTINCT"#);
        assert!(sql(Dialect::Sqlite, one_null).unwrap_err().to_string().contains("several rows with NULL"));
    }

    #[test]
    fn long_names_are_shortened() {
        assert_eq!(index_name("posts", &["user_id", "slug"]), "index_posts_on_user_id_and_slug");
        let name = index_name("active_storage_attachments", &["record_type", "record_id", "name"]);
        assert!(name.starts_with("idx_on_record_type_record_id_name_") && name.len() <= 62, "{name}");
        assert_ne!(name, index_name("active_storage_attachment2", &["record_type", "record_id", "name"]));
    }

    #[test]
    fn the_index_that_is_meant() {
        let index = |name: &str, columns: &[&str]| IndexInfo::new(name.into(), false, columns.iter().map(|c| c.to_string()).collect());
        let all = [
            index("index_posts_on_title", &["title"]),
            index("by_title", &["title"]),
            index("newest", &["created_at DESC"]),
            index("oldest", &["created_at"]),
            index("lower", &["lower(email)", "id"]),
            index("a", &["user_id"]),
            index("b", &["user_id"]),
            index("last", &["seen_at DESC"]),
            IndexInfo { constraint: true, ..index("unique_posts_on_slug", &["slug"]) },
        ];
        let find = |columns: &[&str]| {
            let found = IndexDef::new("posts", columns, false).find(&all, Dialect::Postgres);
            found.map(|index| index.map(|index| index.name.clone())).map_err(|e| e.to_string())
        };
        assert_eq!(find(&["title"]).unwrap().as_deref(), Some("index_posts_on_title"));
        assert_eq!(find(&["created_at"]).unwrap().as_deref(), Some("oldest"));
        assert_eq!(find(&["created_at desc"]).unwrap().as_deref(), Some("newest"));
        assert_eq!(find(&["seen_at"]).unwrap().as_deref(), Some("last"));
        assert_eq!(find(&["LOWER(email)", "id"]).unwrap().as_deref(), Some("lower"));
        assert_eq!(find(&["email"]).unwrap(), None);
        assert!(find(&["user_id"]).unwrap_err().contains("several indexes on user_id: `a` and `b`"));
        let named = |name: &str| IndexDef::new("posts", &["title"], false).name(name).clone();
        assert_eq!(named("nobody").find(&all, Dialect::Postgres).unwrap(), None);
        assert_eq!(find(&["slug"]).unwrap(), None);
        let error = named("unique_posts_on_slug").find(&all, Dialect::Postgres).unwrap_err().to_string();
        assert!(error.contains("`unique_posts_on_slug` belongs to a constraint of `posts`"), "{error}");
    }
}
