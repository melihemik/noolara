//! The statements that would make what is in a database again.

use super::lexer::mentions;
use super::{Db, Dialect, FromRow};
use crate::error::Result;

/// A table, as its database describes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TableDefinition {
    /// `CREATE TABLE ...`. Only MySQL mentions the indexes there.
    pub statement: String,
    /// The comment on the table, and those on its columns, unless they are in the statement.
    pub comment: Option<String>,
    pub column_comments: Vec<(String, String)>,
}

/// What there is besides tables.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct OtherDefinitions {
    /// PostgreSQL's extensions, and its enumerations with their values.
    pub extensions: Vec<String>,
    pub enums: Vec<(String, Vec<String>)>,
    /// What else tables can refer to: types, sequences and functions.
    pub before: Vec<String>,
    /// What refers to tables: views and triggers.
    pub after: Vec<String>,
    /// Tables that something else brings with it, such as an extension.
    pub hidden: Vec<String>,
    /// What isn't described at all: `the policy ...`.
    pub missing: Vec<String>,
}

/// Those that others speak of come first.
fn in_order(mut views: Vec<(String, String)>, dialect: Dialect) -> Vec<String> {
    let mut ordered = Vec::new();
    while !views.is_empty() {
        let needs_another = |i: usize| {
            let (_, sql) = &views[i];
            views.iter().enumerate().any(|(other, (name, _))| other != i && mentions(sql, name, dialect))
        };
        let next = (0..views.len()).find(|i| !needs_another(*i)).unwrap_or(0);
        ordered.push(views.remove(next).1);
    }
    ordered
}

/// What PostgreSQL's catalog says about the schema that is used.
const HERE: &str = "quote_ident(current_schema())::regnamespace";

/// PostgreSQL says in which schema a table or function is, even if it's the usual one.
fn without_schema(sql: &str, schema: &str) -> String {
    sql.replacen(&format!(" {schema}."), " ", 1)
}

/// It isn't there because of an extension.
fn own(catalog: &str, object: &str) -> String {
    format!("NOT EXISTS (SELECT 1 FROM pg_depend e WHERE e.classid = '{catalog}'::regclass AND e.objid = {object}.oid AND e.deptype = 'e')")
}

impl Db {
    pub(crate) async fn table_definition(&self, table: &str) -> Result<TableDefinition> {
        let of_statement = |statement| TableDefinition { statement, comment: None, column_comments: Vec::new() };
        match self.dialect() {
            Dialect::Sqlite => {
                let sql = "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?";
                Ok(of_statement(self.scalar(sql, &[table.into()]).await?))
            }
            Dialect::MySql => {
                let row = self.fetch_one(&format!("SHOW CREATE TABLE {}", self.dialect().quote_ident(table)), &[]).await?;
                Ok(of_statement(row.into_values().into_iter().nth(1).unwrap_or_default().to_string()))
            }
            Dialect::Postgres => self.table_definition_of_postgres(table).await,
        }
    }

    /// PostgreSQL only describes the parts of a table.
    async fn table_definition_of_postgres(&self, table: &str) -> Result<TableDefinition> {
        let named = [table.into()];
        let relation = "to_regclass(quote_ident(current_schema()) || '.' || quote_ident(?))";
        let sql = format!(
            "SELECT a.attname::text, \
             '\"' || replace(a.attname, '\"', '\"\"') || '\" ' || CASE WHEN numbered.is THEN \
                 CASE a.atttypid WHEN 'int8'::regtype THEN 'bigserial' WHEN 'int4'::regtype THEN 'serial' ELSE 'smallserial' END \
                 ELSE format_type(a.atttypid, a.atttypmod) END \
             || COALESCE((SELECT ' COLLATE ' || quote_ident(c.collname) FROM pg_collation c JOIN pg_type t ON t.oid = a.atttypid \
                 WHERE c.oid = a.attcollation AND c.oid <> t.typcollation), '') \
             || CASE WHEN a.attgenerated <> '' THEN ' GENERATED ALWAYS AS (' || pg_get_expr(d.adbin, d.adrelid) || ')' \
                     || CASE a.attgenerated WHEN 's' THEN ' STORED' ELSE ' VIRTUAL' END \
                 WHEN a.attidentity <> '' THEN ' GENERATED ' || CASE a.attidentity WHEN 'a' THEN 'ALWAYS' ELSE 'BY DEFAULT' END \
                     || ' AS IDENTITY' \
                 WHEN numbered.is OR d.adbin IS NULL THEN '' \
                 ELSE ' DEFAULT (' || pg_get_expr(d.adbin, d.adrelid) || ')' END \
             || CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END, \
             col_description(a.attrelid, a.attnum) \
             FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             CROSS JOIN LATERAL (SELECT a.attidentity = '' AND pg_get_expr(d.adbin, d.adrelid) LIKE 'nextval(%' AND EXISTS ( \
                 SELECT 1 FROM pg_depend p JOIN pg_class s ON s.oid = p.objid AND s.relkind = 'S' \
                 WHERE p.classid = 'pg_class'::regclass AND p.refobjid = a.attrelid AND p.refobjsubid = a.attnum AND p.deptype = 'a' \
             ) AS is) numbered \
             WHERE a.attrelid = {relation} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
        );
        let (mut items, mut column_comments) = (Vec::new(), Vec::new());
        for row in self.fetch_all(&sql, &named).await? {
            let (name, item, comment) = <(String, String, Option<String>)>::from_row(row)?;
            items.push(item);
            column_comments.extend(comment.map(|comment| (name, comment)));
        }
        let sql = format!(
            "SELECT 'CONSTRAINT ' || quote_ident(conname) || ' ' || pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE conrelid = {relation} AND contype IN ('p', 'u', 'x', 'c', 'f') \
             ORDER BY array_position(ARRAY['p', 'u', 'x', 'c', 'f']::\"char\"[], contype), conname"
        );
        for row in self.fetch_all(&sql, &named).await? {
            items.push(String::from_row(row)?);
        }
        let sql = format!(
            "SELECT 'CREATE ' || CASE relpersistence WHEN 'u' THEN 'UNLOGGED ' ELSE '' END || 'TABLE ' || quote_ident(relname), \
             CASE relkind WHEN 'p' THEN ' PARTITION BY ' || pg_get_partkeydef(oid) ELSE '' END \
             || COALESCE(' WITH (' || array_to_string(reloptions, ', ') || ')', ''), \
             obj_description(oid, 'pg_class') FROM pg_class WHERE oid = {relation}"
        );
        let (begin, options, comment) = <(String, String, Option<String>)>::from_row(self.fetch_one(&sql, &named).await?)?;
        Ok(TableDefinition { statement: format!("{begin} (\n  {}\n){options}", items.join(",\n  ")), comment, column_comments })
    }

    /// The statement that makes an index. It's empty where there is none: MySQL describes indexes
    /// with their table, as SQLite does with those of constraints.
    pub(crate) async fn index_statement(&self, name: &str) -> Result<String> {
        let sql = match self.dialect() {
            Dialect::Sqlite => "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?",
            Dialect::Postgres => {
                let sql = "SELECT pg_get_indexdef(to_regclass(schema || '.' || quote_ident(?))), schema \
                           FROM (SELECT quote_ident(current_schema()) AS schema) here";
                let (statement, schema) = <(Option<String>, String)>::from_row(self.fetch_one(sql, &[name.into()]).await?)?;
                return Ok(without_schema(&statement.unwrap_or_default(), &schema));
            }
            Dialect::MySql => return Ok(String::new()),
        };
        Ok(self.scalar::<Option<String>>(sql, &[name.into()]).await?.unwrap_or_default())
    }

    pub(crate) async fn other_definitions(&self) -> Result<OtherDefinitions> {
        match self.dialect() {
            Dialect::Sqlite => {
                let sql = "SELECT sql FROM sqlite_master WHERE type IN ('view', 'trigger') ORDER BY type DESC, rowid";
                Ok(OtherDefinitions { after: self.texts(sql).await?, ..Default::default() })
            }
            Dialect::Postgres => self.other_definitions_of_postgres().await,
            Dialect::MySql => self.other_definitions_of_mysql().await,
        }
    }

    /// The first column of the rows.
    pub(super) async fn texts(&self, sql: &str) -> Result<Vec<String>> {
        self.fetch_all(sql, &[]).await?.into_iter().map(String::from_row).collect()
    }

    async fn other_definitions_of_postgres(&self) -> Result<OtherDefinitions> {
        let (own_type, own_function, own_relation) = (own("pg_type", "t"), own("pg_proc", "p"), own("pg_class", "c"));
        let schema: String = self.scalar("SELECT quote_ident(current_schema())", &[]).await?;
        let here = |sql: &str| without_schema(sql, &schema);
        let mut before = Vec::new();
        let extensions = self.texts("SELECT extname::text FROM pg_extension WHERE extname <> 'plpgsql' ORDER BY oid").await?;
        let enums = format!(
            "SELECT t.typname::text, ARRAY(SELECT l.enumlabel::text FROM pg_enum l WHERE l.enumtypid = t.oid ORDER BY l.enumsortorder) \
             FROM pg_type t WHERE t.typnamespace = {HERE} AND t.typtype = 'e' AND {own_type} ORDER BY t.oid"
        );
        let enums = self.fetch_all(&enums, &[]).await?.into_iter().map(FromRow::from_row).collect::<Result<Vec<_>>>()?;
        let types = format!(
            "SELECT CASE t.typtype \
             WHEN 'c' THEN format('CREATE TYPE %I AS (%s)', t.typname, ( \
                 SELECT string_agg(format('%I %s', a.attname, format_type(a.atttypid, a.atttypmod)), ', ' ORDER BY a.attnum) \
                 FROM pg_attribute a WHERE a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped)) \
             ELSE format('CREATE DOMAIN %I AS %s%s%s%s', t.typname, format_type(t.typbasetype, t.typtypmod), ' DEFAULT ' || t.typdefault, \
                 CASE WHEN t.typnotnull THEN ' NOT NULL' END, ( \
                 SELECT string_agg(format(' CONSTRAINT %I %s', k.conname, pg_get_constraintdef(k.oid)), '' ORDER BY k.oid) \
                 FROM pg_constraint k WHERE k.contypid = t.oid AND k.contype = 'c')) END \
             FROM pg_type t LEFT JOIN pg_class c ON c.oid = t.typrelid \
             WHERE t.typnamespace = {HERE} AND (t.typtype = 'd' OR t.typtype = 'c' AND c.relkind = 'c') AND {own_type} ORDER BY t.oid"
        );
        let sequences = format!(
            "SELECT format('CREATE SEQUENCE %I AS %s START WITH %s INCREMENT BY %s', c.relname, format_type(s.seqtypid, NULL), \
             s.seqstart, s.seqincrement) || CASE WHEN s.seqmin <> 1 THEN ' MINVALUE ' || s.seqmin ELSE '' END \
             || CASE WHEN s.seqmax NOT IN (32767, 2147483647, 9223372036854775807) THEN ' MAXVALUE ' || s.seqmax ELSE '' END \
             || CASE WHEN s.seqcycle THEN ' CYCLE' ELSE '' END \
             FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid WHERE c.relnamespace = {HERE} AND NOT EXISTS ( \
                 SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype IN ('a', 'i', 'e') \
             ) ORDER BY c.oid"
        );
        let functions = format!(
            "SELECT btrim(pg_get_functiondef(p.oid), E'\\n') FROM pg_proc p \
             WHERE p.pronamespace = {HERE} AND p.prokind IN ('f', 'p') AND {own_function} ORDER BY p.oid"
        );
        for sql in [types, sequences, functions] {
            before.extend(self.texts(&sql).await?.iter().map(|sql| here(sql)));
        }
        let views = format!(
            "SELECT c.relname::text, format('CREATE %s %I%s AS %s', CASE c.relkind WHEN 'm' THEN 'MATERIALIZED VIEW' ELSE 'VIEW' END, \
             c.relname, ' WITH (' || array_to_string(c.reloptions, ', ') || ')', btrim(pg_get_viewdef(c.oid), ' ;')) \
             FROM pg_class c WHERE c.relkind IN ('v', 'm') AND c.relnamespace = {HERE} AND {own_relation} ORDER BY c.oid"
        );
        let views = self.fetch_all(&views, &[]).await?.into_iter().map(FromRow::from_row).collect::<Result<Vec<_>>>()?;
        let mut after = in_order(views, Dialect::Postgres);
        let indexes_of_views = format!(
            "SELECT pg_get_indexdef(i.indexrelid) FROM pg_index i JOIN pg_class c ON c.oid = i.indrelid \
             WHERE c.relkind = 'm' AND c.relnamespace = {HERE} AND {own_relation} ORDER BY i.indexrelid"
        );
        let triggers = format!(
            "SELECT pg_get_triggerdef(t.oid) FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
             WHERE NOT t.tgisinternal AND c.relnamespace = {HERE} AND {own_relation} AND NOT c.relispartition ORDER BY t.oid"
        );
        // Where columns that number themselves begin, unless that's at 1.
        let numbers = format!(
            "SELECT format('ALTER SEQUENCE %I START WITH %s INCREMENT BY %s RESTART', c.relname, s.seqstart, s.seqincrement) \
             FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid WHERE c.relnamespace = {HERE} AND (s.seqstart, s.seqincrement) <> (1, 1) \
             AND EXISTS ( \
                 SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype IN ('a', 'i') \
             ) ORDER BY c.oid"
        );
        for sql in [indexes_of_views, triggers, numbers] {
            after.extend(self.texts(&sql).await?.iter().map(|sql| here(sql)));
        }
        let hidden = format!(
            "SELECT c.relname::text FROM pg_class c WHERE c.relnamespace = {HERE} AND c.relkind IN ('r', 'p') \
             AND (c.relispartition OR NOT ({own_relation}))"
        );
        let missing = format!(
            "SELECT CASE c.relkind WHEN 'p' THEN 'the partitions of ' ELSE 'the foreign table ' END || c.relname FROM pg_class c \
             WHERE c.relnamespace = {HERE} AND c.relkind IN ('p', 'f') AND NOT c.relispartition \
             UNION ALL SELECT 'the type ' || t.typname FROM pg_type t WHERE t.typnamespace = {HERE} AND t.typtype = 'r' AND {own_type} \
             UNION ALL SELECT 'the function ' || p.proname FROM pg_proc p \
             WHERE p.pronamespace = {HERE} AND p.prokind IN ('a', 'w') AND {own_function} \
             UNION ALL SELECT 'the row level security of ' || c.relname FROM pg_class c WHERE c.relnamespace = {HERE} AND c.relrowsecurity \
             UNION ALL SELECT format('the rule %s of %s', r.rulename, c.relname) FROM pg_rewrite r JOIN pg_class c ON c.oid = r.ev_class \
             WHERE c.relnamespace = {HERE} AND r.rulename <> '_RETURN' AND {own_relation}"
        );
        let (hidden, missing) = (self.texts(&hidden).await?, self.texts(&missing).await?);
        Ok(OtherDefinitions { extensions, enums, before, after, hidden, missing })
    }

    async fn other_definitions_of_mysql(&self) -> Result<OtherDefinitions> {
        let d = Dialect::MySql;
        let database: String = self.scalar("SELECT DATABASE()", &[]).await?;
        // Names contain the database, and what is made belongs to whoever makes it.
        let here = |sql: &str| sql.replace(&format!("{}.", d.quote_ident(&database)), "");
        let mut before = Vec::new();
        let sql =
            "SELECT routine_type, routine_name FROM information_schema.routines WHERE routine_schema = DATABASE() ORDER BY routine_name";
        for row in self.fetch_all(sql, &[]).await? {
            let (kind, name) = <(String, String)>::from_row(row)?;
            let row = self.fetch_one(&format!("SHOW CREATE {kind} {}", d.quote_ident(&name)), &[]).await?;
            let sql = row.into_values().into_iter().nth(2).unwrap_or_default().to_string();
            let body = sql.find(&format!(" {kind} ")).map_or(sql.as_str(), |start| &sql[start..]);
            before.push(format!("CREATE{}", here(body).trim_end_matches([';', '\n', ' '])));
        }
        let sql = "SELECT table_name, view_definition, security_type, check_option FROM information_schema.views \
                   WHERE table_schema = DATABASE() ORDER BY table_name";
        let mut views = Vec::new();
        for row in self.fetch_all(sql, &[]).await? {
            let (name, definition, security, check) = <(String, String, String, String)>::from_row(row)?;
            let security = if security == "INVOKER" { "SQL SECURITY INVOKER " } else { "" };
            let check = if check == "NONE" { String::new() } else { format!(" WITH {check} CHECK OPTION") };
            views.push((name.clone(), format!("CREATE {security}VIEW {} AS {}{check}", d.quote_ident(&name), here(&definition))));
        }
        let mut after = in_order(views, d);
        let sql = "SELECT trigger_name, action_timing, event_manipulation, event_object_table, action_statement \
                   FROM information_schema.triggers WHERE trigger_schema = DATABASE() \
                   ORDER BY event_object_table, action_timing, event_manipulation, action_order";
        for row in self.fetch_all(sql, &[]).await? {
            let (name, time, event, table, statement) = <(String, String, String, String, String)>::from_row(row)?;
            let (name, table) = (d.quote_ident(&name), d.quote_ident(&table));
            after.push(format!("CREATE TRIGGER {name} {time} {event} ON {table} FOR EACH ROW {statement}"));
        }
        let events = "SELECT CONCAT('the event ', event_name) FROM information_schema.events WHERE event_schema = DATABASE()";
        Ok(OtherDefinitions { before, after, missing: self.texts(events).await?, ..Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_of_views() {
        let view = |name: &str, sql: &str| (name.to_string(), sql.to_string());
        let views = vec![view("a", "SELECT 1 FROM b JOIN c"), view("b", "SELECT 2 FROM c"), view("c", "SELECT 3"), view("d", "SELECT 'a'")];
        assert_eq!(in_order(views, Dialect::Postgres), ["SELECT 3", "SELECT 2 FROM c", "SELECT 1 FROM b JOIN c", "SELECT 'a'"]);
        let round = vec![view("a", "SELECT 1 FROM b"), view("b", "SELECT 2 FROM a")];
        assert_eq!(in_order(round, Dialect::Postgres).len(), 2);
    }
}
