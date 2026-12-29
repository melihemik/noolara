//! Writing operations down as Rust code, for the file with the schema.

use super::column::{ColumnDef, ColumnDefault, ColumnType};
use super::constraint::{CheckDef, Deferrable, ExclusionDef, ForeignKeyDef, OnDelete, Reference, UniqueDef};
use super::index::{IndexDef, index_name};
use super::migrator::engine_of;
use super::native::Native;
use super::schema::Op;
use super::table::TableBuilder;
use crate::error::{Error, Result};
use crate::record::db::Dialect;
use crate::record::value::Value;

/// The file: a function that makes these changes. The versions are the last ones of the application
/// and of its engines.
pub(super) fn file(versions: &[&str], dialect: Dialect, ops: &[Op], missing: &[String]) -> Result<String> {
    let own = versions.iter().find(|version| engine_of(version).is_none()).unwrap_or(&"0");
    let mut body = format!("    s.version({}, Dialect::{dialect:?});\n", text(own));
    for (engine, version) in versions.iter().filter_map(|version| version.rsplit_once('.')) {
        body.push_str(&format!("    s.engine({}, {});\n", text(engine), text(version)));
    }
    for missing in missing {
        body.push_str(&format!("    // Not described here: {}\n", missing.replace(['\n', '\r'], " ")));
    }
    let mut last_is_table = true;
    for op in ops {
        // Tables stand by themselves, and what belongs together stands together.
        let is_table = matches!(op, Op::CreateTable(_));
        if is_table || last_is_table {
            body.push('\n');
        }
        body.push_str(&statement(op)?);
        last_is_table = is_table;
    }
    let is_used = |name: &&str| *name == "Dialect" || body.contains(&format!("({name}::"));
    let names: Vec<&str> = ["Deferrable", "Dialect", "OnDelete"].into_iter().filter(is_used).collect();
    let names = if names.len() > 1 { format!("{{{}}}", names.join(", ")) } else { names.concat() };
    Ok(format!(
        "//! The tables as they are after the last migration, written by `db:migrate`. Change them with a\n\
         //! migration, not here.\n\
         //!\n\
         //! New databases are made from this file, for tests too: that's faster than all migrations.\n\
         \n\
         use noolara::prelude::*;\n\
         use noolara::record::{names};\n\
         \n\
         #[rustfmt::skip]\n\
         pub fn define(s: &mut Schema) {{\n{body}}}\n"
    ))
}

fn statement(op: &Op) -> Result<String> {
    let line = match op {
        Op::CreateTable(table) => return Ok(create_table(table)),
        Op::Native(Native::EnableExtension(name)) => format!("enable_extension({})", text(name)),
        Op::Native(Native::CreateEnum(name, values)) => format!("create_enum({}, {})", text(name), list(values)),
        Op::AddColumn(table, column) => {
            let (item, is_array) = item_of(&column.ty);
            let ty = type_of(item);
            format!("add_column({}, {}, {ty}){is_array}{}", text(table), text(&column.name), options_of(column))
        }
        Op::AddIndex(index) => {
            format!("add_index({}, {}, {}){}", text(&index.table), list(&index.columns), index.unique, index_options(index))
        }
        Op::AddCheck(check) => format!("add_check_constraint({}, {}){}", text(&check.table), text(&check.expression), check_options(check)),
        Op::AddUnique(unique) => {
            format!("add_unique_constraint({}, {}){}", text(&unique.table), list(&unique.columns), unique_options(unique))
        }
        Op::AddExclusion(exclusion) => {
            let options = exclusion_options(exclusion);
            format!("add_exclusion_constraint({}, {}){options}", text(&exclusion.table), text(&exclusion.expression))
        }
        Op::AddForeignKey(key) => add_foreign_key(key),
        Op::ChangeTableComment(table, None, Some(comment)) => {
            format!("change_table_comment({}, None, Some({}))", text(table), text(comment))
        }
        Op::ChangeColumnComment(table, column, None, Some(comment)) => {
            format!("change_column_comment({}, {}, None, Some({}))", text(table), text(column), text(comment))
        }
        Op::Execute(sql, None) => format!("execute({})", text(sql)),
        other => return Err(Error::Migration(format!("a schema has no `{other}`"))),
    };
    Ok(format!("    s.{line};\n"))
}

fn create_table(table: &TableBuilder) -> String {
    let mut lines = Vec::new();
    match table.columns.iter().find(|column| column.primary_key) {
        Some(ColumnDef { name, ty: ColumnType::BigInt, comment: None, .. }) if name == "id" => {}
        Some(key) => {
            let (item, is_array) = item_of(&key.ty);
            let (ty, options) = (type_of(item), is_array.to_string() + &options_of(&ColumnDef { null: None, ..key.clone() }));
            let is_id = key.name == "id";
            lines.push(if is_id { format!("id({ty}){options}") } else { format!("primary_key({}, {ty}){options}", text(&key.name)) });
        }
        None if table.primary_key.is_empty() => lines.push("without_id()".into()),
        None => lines.push(format!("primary_key_on({})", list(&table.primary_key))),
    }
    lines.extend(table.options.iter().map(|options| format!("options({})", text(options))));
    lines.extend(table.comment.iter().map(|comment| format!("comment({})", text(comment))));

    let mut columns = table.columns.iter().filter(|column| !column.primary_key).peekable();
    let is_timestamp = |column: &ColumnDef, name: &str| *column == *ColumnDef::new(name, ColumnType::DateTime).not_null();
    while let Some(column) = columns.next() {
        if is_timestamp(column, "created_at") && columns.next_if(|next| is_timestamp(next, "updated_at")).is_some() {
            lines.push("timestamps()".into());
        } else {
            lines.push(define_column(column));
        }
    }
    let index = |index: &IndexDef| format!("index({}, {}){}", list(&index.columns), index.unique, index_options(index));
    lines.extend(table.indexes.iter().map(index));
    lines.extend(table.checks.iter().map(|check| format!("check_constraint({}){}", text(&check.expression), check_options(check))));
    lines.extend(table.uniques.iter().map(|unique| format!("unique_constraint({}){}", list(&unique.columns), unique_options(unique))));
    let exclusion =
        |exclusion: &ExclusionDef| format!("exclusion_constraint({}){}", text(&exclusion.expression), exclusion_options(exclusion));
    lines.extend(table.exclusions.iter().map(exclusion));

    let name = text(&table.name);
    if lines.is_empty() {
        return format!("    s.create_table({name}, |_| {{}});\n");
    }
    let lines: String = lines.into_iter().map(|line| format!("        t.{line};\n")).collect();
    format!("    s.create_table({name}, |t| {{\n{lines}    }});\n")
}

/// `string("title").not_null()`
fn define_column(column: &ColumnDef) -> String {
    let name = text(&column.name);
    let (item, is_array) = item_of(&column.ty);
    let definition = match item {
        ColumnType::String(None) => format!("string({name})"),
        ColumnType::String(Some(limit)) => format!("string({name}).limit({limit})"),
        ColumnType::Text => format!("text({name})"),
        ColumnType::SmallInt => format!("smallint({name})"),
        ColumnType::Integer => format!("integer({name})"),
        ColumnType::BigInt => format!("bigint({name})"),
        ColumnType::Float => format!("float({name})"),
        ColumnType::Decimal(None) => format!("decimal({name})"),
        ColumnType::Decimal(Some((precision, scale))) => format!("decimal({name}).precision({precision}, {scale})"),
        ColumnType::Boolean => format!("boolean({name})"),
        ColumnType::DateTime => format!("datetime({name})"),
        ColumnType::Date => format!("date({name})"),
        ColumnType::Time => format!("time({name})"),
        ColumnType::Binary => format!("binary({name})"),
        ColumnType::Json => format!("json({name})"),
        ColumnType::Uuid => format!("uuid({name})"),
        ColumnType::Enum(enumeration) => format!("enumeration({name}, {})", text(enumeration)),
        other => format!("column({name}, {})", type_of(other)),
    };
    definition + is_array + &options_of(column)
}

/// The type of the values in a column, and what makes it a list of them.
fn item_of(ty: &ColumnType) -> (&ColumnType, &'static str) {
    if let ColumnType::Array(item) = ty { (item, ".array()") } else { (ty, "") }
}

fn type_of(ty: &ColumnType) -> String {
    match ty {
        ColumnType::Custom(name) => text(name),
        ColumnType::Enum(name) => format!("ColumnType::Enum({}.into())", text(name)),
        ColumnType::Array(item) => format!("ColumnType::Array(Box::new({}))", type_of(item)),
        other => format!("ColumnType::{other:?}"),
    }
}

/// `.not_null().default("draft")`
fn options_of(column: &ColumnDef) -> String {
    let mut options = String::new();
    if column.null == Some(false) {
        options.push_str(".not_null()");
    }
    match &column.default {
        Some(ColumnDefault::Value(value)) => options.push_str(&format!(".default({})", literal(value))),
        Some(ColumnDefault::Sql(sql)) => options.push_str(&format!(".default_sql({})", text(sql))),
        None => {}
    }
    if let Some(expression) = &column.generated {
        let method = if column.is_virtual { "virtual_as" } else { "generated_as" };
        options.push_str(&format!(".{method}({})", text(expression)));
    }
    options.extend(column.collation.iter().map(|name| format!(".collation({})", text(name))));
    options.extend(column.comment.iter().map(|comment| format!(".comment({})", text(comment))));
    options
}

fn index_options(index: &IndexDef) -> String {
    let columns: Vec<&str> = index.columns.iter().map(String::as_str).collect();
    let mut options = String::new();
    options.extend(index.filter.iter().map(|condition| format!(".filter({})", text(condition))));
    options.extend(index.using.iter().map(|method| format!(".using({})", text(method))));
    if !index.include.is_empty() {
        options.push_str(&format!(".include({})", list(&index.include)));
    }
    if index.nulls_not_distinct {
        options.push_str(".nulls_not_distinct()");
    }
    if index.name != index_name(&index.table, &columns) {
        options.push_str(&format!(".name({})", text(&index.name)));
    }
    options
}

fn check_options(check: &CheckDef) -> String {
    let usual = CheckDef::new(&check.table, &check.expression).name;
    if check.name == usual { String::new() } else { format!(".name({})", text(&check.name)) }
}

fn deferrable(when: Option<Deferrable>) -> String {
    when.map(|when| format!(".deferrable(Deferrable::{when:?})")).unwrap_or_default()
}

fn unique_options(unique: &UniqueDef) -> String {
    let columns: Vec<&str> = unique.columns.iter().map(String::as_str).collect();
    let mut options = String::from(if unique.nulls_not_distinct { ".nulls_not_distinct()" } else { "" });
    options.push_str(&deferrable(unique.deferrable));
    if unique.name != UniqueDef::new(&unique.table, &columns).name {
        options.push_str(&format!(".name({})", text(&unique.name)));
    }
    options
}

fn exclusion_options(exclusion: &ExclusionDef) -> String {
    let usual = ExclusionDef::new(&exclusion.table, &exclusion.expression);
    let mut options = String::new();
    if exclusion.using != usual.using {
        options.push_str(&format!(".using({})", text(&exclusion.using)));
    }
    options.extend(exclusion.filter.iter().map(|condition| format!(".filter({})", text(condition))));
    options.push_str(&deferrable(exclusion.deferrable));
    if exclusion.name != usual.name {
        options.push_str(&format!(".name({})", text(&exclusion.name)));
    }
    options
}

fn add_foreign_key(key: &ForeignKeyDef) -> String {
    let Reference { table, column, on_delete, on_update, deferrable: when } = &key.references;
    let mut line = format!("add_foreign_key({}, {})", text(&key.table), text(table));
    if key.column != ForeignKeyDef::new(&key.table, table).column {
        line.push_str(&format!(".column({})", text(&key.column)));
    }
    if column != "id" {
        line.push_str(&format!(".primary_key({})", text(column)));
    }
    let action = |event: &str, action: &Option<OnDelete>| action.map(|action| format!(".{event}(OnDelete::{action:?})"));
    line.extend(action("on_delete", on_delete));
    line.extend(action("on_update", on_update));
    line.push_str(&deferrable(*when));
    line.extend(key.name.iter().map(|name| format!(".name({})", text(name))));
    line
}

/// A value for [`ColumnDef::default`].
fn literal(value: &Value) -> String {
    match value {
        Value::Bool(value) => value.to_string(),
        Value::Int(number) if i32::try_from(*number).is_ok() => number.to_string(),
        Value::Int(number) => format!("{number}_i64"),
        Value::Float(number) => format!("{number:?}"),
        Value::Json(value) => format!("json!({value})"),
        other => text(&other.to_string()),
    }
}

fn list(items: &[String]) -> String {
    format!("&[{}]", items.iter().map(|item| text(item)).collect::<Vec<_>>().join(", "))
}

/// A text as Rust writes it, without `\` where that's possible.
fn text(text: &str) -> String {
    let is_special = |c: char| c.is_control() && c != '\n' && c != '\t';
    if !text.contains(['"', '\\', '\n']) || text.contains(is_special) {
        return format!("{text:?}");
    }
    // The end is a quotation mark with as many signs as nothing in the text has.
    let after_quotes = text.split('"').skip(1).map(|part| part.len() - part.trim_start_matches('#').len());
    let signs = "#".repeat(after_quotes.max().map_or(0, |longest| longest + 1));
    format!("r{signs}\"{text}\"{signs}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Schema;
    use serde_json::json;

    /// The lines between the braces, with each table on one line.
    fn lines(define: impl FnOnce(&mut Schema)) -> Vec<String> {
        let mut schema = Schema::new();
        define(&mut schema);
        let lines = schema.ops.iter().map(|op| statement(op).unwrap());
        lines.map(|line| line.trim().replace("\n        ", " ").replace("\n    ", " ")).collect()
    }

    #[test]
    fn texts() {
        assert_eq!(text("it's"), "\"it's\"");
        assert_eq!(text("a \"b\""), "r#\"a \"b\"\"#");
        assert_eq!(text("a \"## b"), "r###\"a \"## b\"###");
        assert_eq!(text(r"\d+"), r#"r"\d+""#);
        assert_eq!(text("a\nb"), "r\"a\nb\"");
        assert_eq!(text("a\r\nb"), r#""a\r\nb""#);
    }

    #[test]
    fn tables() {
        let lines = lines(|s| {
            s.create_table("users", |_| {});
            s.create_table("posts", |t| {
                t.id(ColumnType::Uuid).default_sql("gen_random_uuid()");
                t.comment("What people write");
                t.string("title").not_null().default("It's \"new\"");
                t.string("slug").limit(80).collation("C");
                t.decimal("price").precision(10, 2).default(1.5);
                t.bigint("views").not_null().default(5_000_000_000i64);
                t.json("tags").not_null().default(json!(["a", 1]));
                t.column("mood", "mood").comment("of the author");
                t.enumeration("other_mood", "Mood").default("good");
                t.string("words").limit(20).array().not_null().default(json!([]));
                t.column("addresses", "inet").array();
                t.string("shout").generated_as("upper(title)");
                t.datetime("created_at").not_null();
                t.datetime("updated_at").not_null();
                t.datetime("deleted_at");
                t.index(&["slug"], true).filter("deleted_at IS NULL");
                t.index(&["title", "views DESC"], false).name("popular");
                t.check_constraint("price > 0");
                t.check_constraint("views >= 0").name("views");
                t.unique_constraint(&["slug", "title"]);
                t.unique_constraint(&["price"]).nulls_not_distinct().deferrable(Deferrable::Deferred).name("price");
                t.exclusion_constraint("price WITH =").using("btree").filter("views > 1").deferrable(Deferrable::Immediate).name("x");
            });
            s.create_table("lines", |t| {
                t.integer("order_id").not_null();
                t.datetime("created_at").not_null();
                t.primary_key_on(&["order_id", "created_at"]);
            });
            s.create_table("countries", |t| {
                t.primary_key("code", ColumnType::String(Some(2)));
                t.options("STRICT");
            });
            s.create_join_table("posts", "tags");
        });
        assert_eq!(lines[0], "s.create_table(\"users\", |_| {});");
        let posts = [
            "s.create_table(\"posts\", |t| {",
            "t.id(ColumnType::Uuid).default_sql(\"gen_random_uuid()\");",
            "t.comment(\"What people write\");",
            "t.string(\"title\").not_null().default(r#\"It's \"new\"\"#);",
            "t.string(\"slug\").limit(80).collation(\"C\");",
            "t.decimal(\"price\").precision(10, 2).default(1.5);",
            "t.bigint(\"views\").not_null().default(5000000000_i64);",
            "t.json(\"tags\").not_null().default(json!([\"a\",1]));",
            "t.column(\"mood\", \"mood\").comment(\"of the author\");",
            "t.enumeration(\"other_mood\", \"Mood\").default(\"good\");",
            "t.string(\"words\").limit(20).array().not_null().default(json!([]));",
            "t.column(\"addresses\", \"inet\").array();",
            "t.string(\"shout\").generated_as(\"upper(title)\");",
            "t.timestamps();",
            "t.datetime(\"deleted_at\");",
            "t.index(&[\"slug\"], true).filter(\"deleted_at IS NULL\");",
            "t.index(&[\"title\", \"views DESC\"], false).name(\"popular\");",
            "t.check_constraint(\"price > 0\");",
            "t.check_constraint(\"views >= 0\").name(\"views\");",
            "t.unique_constraint(&[\"slug\", \"title\"]);",
            "t.unique_constraint(&[\"price\"]).nulls_not_distinct().deferrable(Deferrable::Deferred).name(\"price\");",
            "t.exclusion_constraint(\"price WITH =\").using(\"btree\").filter(\"views > 1\").deferrable(Deferrable::Immediate).name(\"x\");",
            "});",
        ];
        assert_eq!(lines[1], posts.join(" "));
        let columns = "t.integer(\"order_id\").not_null(); t.datetime(\"created_at\").not_null();";
        assert_eq!(lines[2], format!("s.create_table(\"lines\", |t| {{ t.primary_key_on(&[\"order_id\", \"created_at\"]); {columns} }});"));
        assert_eq!(
            lines[3],
            "s.create_table(\"countries\", |t| { t.primary_key(\"code\", ColumnType::String(Some(2))); t.options(\"STRICT\"); });"
        );
        assert!(
            lines[4].starts_with("s.create_table(\"posts_tags\", |t| { t.without_id(); t.bigint(\"post_id\").not_null();"),
            "{}",
            lines[4]
        );
    }

    #[test]
    fn other_statements() {
        let lines = lines(|s| {
            s.add_foreign_key("posts", "users");
            s.add_foreign_key("posts", "users").column("editor_id").on_delete(OnDelete::Nullify).on_update(OnDelete::Cascade).name("x");
            s.add_foreign_key("shops", "countries").primary_key("code").deferrable(Deferrable::Immediate);
            s.add_index("posts", &["LOWER(title)"], true).using("gin").include(&["id"]).nulls_not_distinct();
            s.add_column("posts", "note", ColumnType::Decimal(Some((10, 2)))).not_null().default(0);
            s.add_column("posts", "moods", ColumnType::Enum("mood".into())).array();
            s.add_column("posts", "address", "inet");
            s.add_check_constraint("posts", "note <> ''");
            s.add_unique_constraint("posts", &["note"]);
            s.add_exclusion_constraint("posts", "note WITH =");
            s.enable_extension("citext");
            s.create_enum("mood", &["good", "it's"]);
            s.execute("CREATE VIEW \"a\" AS\n  SELECT 1");
            s.change_column_comment("posts", "note", None, Some("x"));
        });
        let expected = [
            "s.add_foreign_key(\"posts\", \"users\");",
            "s.add_foreign_key(\"posts\", \"users\").column(\"editor_id\").on_delete(OnDelete::Nullify).on_update(OnDelete::Cascade).name(\"x\");",
            "s.add_foreign_key(\"shops\", \"countries\").primary_key(\"code\").deferrable(Deferrable::Immediate);",
            "s.add_index(\"posts\", &[\"LOWER(title)\"], true).using(\"gin\").include(&[\"id\"]).nulls_not_distinct();",
            "s.add_column(\"posts\", \"note\", ColumnType::Decimal(Some((10, 2)))).not_null().default(0);",
            "s.add_column(\"posts\", \"moods\", ColumnType::Enum(\"mood\".into())).array();",
            "s.add_column(\"posts\", \"address\", \"inet\");",
            "s.add_check_constraint(\"posts\", \"note <> ''\");",
            "s.add_unique_constraint(\"posts\", &[\"note\"]);",
            "s.add_exclusion_constraint(\"posts\", \"note WITH =\");",
            "s.enable_extension(\"citext\");",
            "s.create_enum(\"mood\", &[\"good\", \"it's\"]);",
            "s.execute(r#\"CREATE VIEW \"a\" AS\n  SELECT 1\"#);",
            "s.change_column_comment(\"posts\", \"note\", None, Some(\"x\"));",
        ];
        assert_eq!(lines, expected);
        let mut schema = Schema::new();
        schema.drop_table("posts");
        assert!(statement(&schema.ops[0]).unwrap_err().to_string().contains("a schema has no `drop table posts`"));
    }
}
