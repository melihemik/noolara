//! Code generators: `noolara new`, `generate model/migration/controller/scaffold/
//! mailer/job/channel/authentication`.

use crate::error::{Error, Result};
use crate::support::{camelize, dasherize, humanize, pluralize, singularize, tableize, underscore};
use std::path::{Path, PathBuf};

pub const HELP: &str = "\
Usage: noolara generate <generator> [args]   (alias: g)

  model NAME [field:type[:index|:uniq] ...]       Model + migration
  migration NAME [field:type ...]                 CreateX / AddYToX / RemoveYFromX
  controller NAME [action ...]                    Controller, views and routes
  scaffold NAME [field:type ...]                  Model, migration, RESTful controller, views, routes
  resource NAME [field:type ...]                  Model, migration, empty resource controller, routes
  mailer NAME [method ...]                        Mailer and templates
  job NAME                                        Background job
  channel NAME                                    ActionCable channel
  authentication                                  User model, sign up, sign in and sign out

Field types: string text integer bigint float decimal boolean datetime timestamp
             date time binary json references belongs_to digest (password:digest)
";

// ---------------------------------------------------------------------------
// fields
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub kind: String,
    pub index: bool,
    pub unique: bool,
}

impl Field {
    pub fn parse(spec: &str) -> Result<Field> {
        let mut parts = spec.split(':');
        let name = underscore(parts.next().unwrap_or_default());
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(Error::msg(format!("invalid field name in `{spec}`")));
        }
        let mut kind = parts.next().unwrap_or("string").to_string();
        if kind.is_empty() {
            kind = "string".into();
        }
        let mut f = Field { name, kind, index: false, unique: false };
        for m in parts {
            match m {
                "index" => f.index = true,
                "uniq" | "unique" => {
                    f.index = true;
                    f.unique = true;
                }
                other => return Err(Error::msg(format!("unknown modifier `{other}` in `{spec}`"))),
            }
        }
        const KNOWN: &[&str] = &[
            "string",
            "text",
            "integer",
            "bigint",
            "float",
            "decimal",
            "boolean",
            "datetime",
            "timestamp",
            "date",
            "time",
            "binary",
            "json",
            "references",
            "belongs_to",
            "digest",
            "email",
        ];
        if !KNOWN.contains(&f.kind.as_str()) {
            return Err(Error::msg(format!("unknown field type `{}` (known: {})", f.kind, KNOWN.join(", "))));
        }
        Ok(f)
    }

    fn is_reference(&self) -> bool {
        self.kind == "references" || self.kind == "belongs_to"
    }

    fn is_digest(&self) -> bool {
        self.kind == "digest"
    }

    /// Column name (`user` references -> `user_id`, `password:digest` -> `password_digest`).
    pub fn column(&self) -> String {
        if self.is_reference() {
            format!("{}_id", self.name)
        } else if self.is_digest() {
            format!("{}_digest", self.name)
        } else {
            self.name.clone()
        }
    }

    /// Form attribute (`password` for digests).
    fn form_attr(&self) -> String {
        if self.is_digest() { self.name.clone() } else { self.column() }
    }

    fn rust_type(&self) -> &'static str {
        match self.kind.as_str() {
            "integer" | "bigint" | "references" | "belongs_to" => "Option<i64>",
            "float" | "decimal" => "Option<f64>",
            "boolean" => "bool",
            "datetime" | "timestamp" => "Option<DateTime<Utc>>",
            "date" => "Option<NaiveDate>",
            "json" => "serde_json::Value",
            "binary" => "Vec<u8>",
            "digest" => "Option<String>",
            _ => "String",
        }
    }

    fn column_method(&self) -> &'static str {
        match self.kind.as_str() {
            "text" => "text",
            "integer" => "integer",
            "bigint" => "bigint",
            "float" => "float",
            "decimal" => "decimal",
            "boolean" => "boolean",
            "datetime" | "timestamp" => "datetime",
            "date" => "date",
            "time" => "time",
            "binary" => "binary",
            "json" => "json",
            _ => "string",
        }
    }

    /// `t.string("title")` line for a create_table block.
    fn table_line(&self) -> String {
        if self.is_reference() {
            return format!("t.references(\"{}\").not_null().foreign_key(\"{}\");", self.name, pluralize(&self.name));
        }
        let mut line = format!("t.{}(\"{}\")", self.column_method(), self.column());
        if self.kind == "boolean" {
            line.push_str(".not_null().default(false)");
        }
        if self.unique {
            line.push_str(".unique()");
        } else if self.index {
            line.push_str(".index()");
        }
        line.push(';');
        line
    }

    fn form_input(&self, form: &str) -> String {
        let attr = self.form_attr();
        let input = match self.kind.as_str() {
            "text" | "json" => format!("{form}.text_area('{attr}', rows=4)"),
            "integer" | "bigint" | "references" | "belongs_to" => format!("{form}.number_field('{attr}')"),
            "float" | "decimal" => format!("{form}.number_field('{attr}', step='any')"),
            "boolean" => format!("{form}.check_box('{attr}')"),
            "datetime" | "timestamp" => format!("{form}.datetime_field('{attr}')"),
            "date" => format!("{form}.date_field('{attr}')"),
            "time" => format!("{form}.time_field('{attr}')"),
            "digest" => {
                return format!(
                    "  <div>\n    {{{{ {form}.label('{attr}') }}}}\n    {{{{ {form}.password_field('{attr}') }}}}\n  </div>\n\n  <div>\n    {{{{ {form}.label('{attr}_confirmation') }}}}\n    {{{{ {form}.password_field('{attr}_confirmation') }}}}\n  </div>\n"
                );
            }
            "email" => format!("{form}.email_field('{attr}')"),
            _ if attr.contains("email") => format!("{form}.email_field('{attr}')"),
            _ => format!("{form}.text_field('{attr}')"),
        };
        format!("  <div>\n    {{{{ {form}.label('{attr}') }}}}\n    {{{{ {input} }}}}\n  </div>\n")
    }
}

fn parse_fields(args: &[String]) -> Result<Vec<Field>> {
    args.iter().filter(|a| !a.starts_with("--")).map(|a| Field::parse(a)).collect()
}

// ---------------------------------------------------------------------------
// file helpers
// ---------------------------------------------------------------------------

struct Gen {
    root: PathBuf,
    force: bool,
}

impl Gen {
    fn create(&self, rel: &str, content: &str) -> Result<()> {
        let path = self.root.join(rel);
        if path.exists() && !self.force {
            println!("    identical  {rel} (exists, skipped; use --force to overwrite)");
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, content)?;
        println!("       create  {rel}");
        Ok(())
    }

    /// Insert `text` before the line containing `marker` (once).
    fn inject_before(&self, rel: &str, marker: &str, text: &str) -> Result<()> {
        let path = self.root.join(rel);
        let content = std::fs::read_to_string(&path).map_err(|e| Error::msg(format!("{rel}: {e}")))?;
        if content.contains(text.trim()) {
            return Ok(());
        }
        let Some(pos) = content.find(marker) else {
            println!("      warning  {rel}: marker `{marker}` not found; add this yourself:\n{text}");
            return Ok(());
        };
        let line_start = content[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let mut out = String::with_capacity(content.len() + text.len());
        out.push_str(&content[..line_start]);
        out.push_str(text);
        if !text.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&content[line_start..]);
        std::fs::write(&path, out)?;
        println!("       insert  {rel}");
        Ok(())
    }

    /// Append a line to a file unless it is already there.
    fn append_line(&self, rel: &str, line: &str) -> Result<()> {
        let path = self.root.join(rel);
        let mut content = std::fs::read_to_string(&path).unwrap_or_default();
        if content.lines().any(|l| l.trim() == line.trim()) {
            return Ok(());
        }
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(line);
        content.push('\n');
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, content)?;
        println!("       append  {rel}");
        Ok(())
    }
}

fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("%%{k}%%"), v);
    }
    out
}

fn timestamp() -> String {
    chrono::Utc::now().format("%Y%m%d%H%M%S").to_string()
}

/// Ensure a unique migration version even when generating several in one second.
fn next_version(root: &Path) -> String {
    let mut v: u64 = timestamp().parse().unwrap_or(0);
    let dir = root.join("src/db/migrate");
    let existing: Vec<u64> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_string_lossy().strip_prefix('m').and_then(|s| s.get(..14)).and_then(|s| s.parse().ok()))
                .collect()
        })
        .unwrap_or_default();
    while existing.contains(&v) {
        v += 1;
    }
    v.to_string()
}

// ---------------------------------------------------------------------------
// dispatcher
// ---------------------------------------------------------------------------

/// Run a generator inside an application directory.
pub fn generate(root: &Path, args: &[String]) -> Result<()> {
    let force = args.iter().any(|a| a == "--force" || a == "-f");
    let args: Vec<String> = args.iter().filter(|a| *a != "--force" && *a != "-f").cloned().collect();
    let g = Gen { root: root.to_path_buf(), force };
    let Some(kind) = args.first() else {
        println!("{HELP}");
        return Ok(());
    };
    if !root.join("src/db/migrate/mod.rs").exists() && kind != "help" {
        return Err(Error::msg("not inside a noolara application (src/db/migrate/mod.rs is missing); run `noolara new NAME` first"));
    }
    let name = args.get(1).cloned();
    let rest: Vec<String> = args.iter().skip(2).cloned().collect();
    let need_name = || name.clone().ok_or_else(|| Error::msg(format!("usage: generate {kind} NAME ...")));
    match kind.as_str() {
        "model" => model(&g, &need_name()?, &parse_fields(&rest)?),
        "migration" => migration(&g, &need_name()?, &parse_fields(&rest)?),
        "controller" => controller(&g, &need_name()?, &rest),
        "scaffold" => scaffold(&g, &need_name()?, &parse_fields(&rest)?, true),
        "resource" => scaffold(&g, &need_name()?, &parse_fields(&rest)?, false),
        "mailer" => mailer(&g, &need_name()?, &rest),
        "job" => job(&g, &need_name()?),
        "channel" => channel(&g, &need_name()?),
        "authentication" => authentication(&g),
        "help" => {
            println!("{HELP}");
            Ok(())
        }
        other => Err(Error::msg(format!("unknown generator `{other}`\n\n{HELP}"))),
    }
}

// ---------------------------------------------------------------------------
// migration
// ---------------------------------------------------------------------------

fn register_migration(g: &Gen, module: &str) -> Result<()> {
    g.inject_before("src/db/migrate/mod.rs", "// noolara:modules", &format!("mod {module};\n"))?;
    g.inject_before("src/db/migrate/mod.rs", "// noolara:migrations", &format!("        Box::new({module}::Migration),\n"))
}

fn write_migration(g: &Gen, class: &str, body: &str) -> Result<()> {
    let version = next_version(&g.root);
    let module = format!("m{version}_{}", underscore(class));
    let content = fill(MIGRATION_TEMPLATE, &[("version", &version), ("class", class), ("body", body)]);
    g.create(&format!("src/db/migrate/{module}.rs"), &content)?;
    register_migration(g, &module)
}

const MIGRATION_TEMPLATE: &str = r#"use noolara::prelude::*;

/// %%class%%
pub struct Migration;

impl noolara::record::Migration for Migration {
    fn version(&self) -> &'static str {
        "%%version%%"
    }

    fn name(&self) -> &'static str {
        "%%class%%"
    }

    fn change(&self, s: &mut Schema) {
%%body%%
    }
}
"#;

fn create_table_body(table: &str, fields: &[Field]) -> String {
    let mut body = format!("        s.create_table(\"{table}\", |t| {{\n");
    for f in fields {
        body.push_str(&format!("            {}\n", f.table_line()));
    }
    body.push_str("            t.timestamps();\n        });");
    body
}

fn migration(g: &Gen, name: &str, fields: &[Field]) -> Result<()> {
    let class = camelize(name);
    let snake = underscore(&class);
    let body = if let Some(table) = snake.strip_prefix("create_") {
        create_table_body(table, fields)
    } else if let Some((_, table)) = snake.strip_prefix("add_").and_then(|s| s.rsplit_once("_to_")) {
        fields
            .iter()
            .map(|f| {
                if f.is_reference() {
                    format!("        s.add_reference(\"{table}\", \"{}\");", f.name)
                } else {
                    let mut l = format!(
                        "        s.add_column(\"{table}\", \"{}\", ColumnType::parse(\"{}\").unwrap())",
                        f.column(),
                        f.column_method()
                    );
                    if f.unique {
                        l.push_str(".unique()");
                    } else if f.index {
                        l.push_str(".index()");
                    }
                    l + ";"
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else if let Some((_, table)) = snake.strip_prefix("remove_").and_then(|s| s.rsplit_once("_from_")) {
        fields
            .iter()
            .map(|f| {
                format!(
                    "        s.remove_column_with_type(\"{table}\", \"{}\", ColumnType::parse(\"{}\").unwrap());",
                    f.column(),
                    f.column_method()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        "        // s.add_column(\"table\", \"column\", ColumnType::String);".to_string()
    };
    let body = if body.contains("ColumnType") { body.replace("ColumnType::", "noolara::record::ColumnType::") } else { body };
    write_migration(g, &class, &body)
}

// ---------------------------------------------------------------------------
// model
// ---------------------------------------------------------------------------

fn model_source(class: &str, fields: &[Field]) -> String {
    let mut out = String::from("use noolara::prelude::*;\n\n");
    out.push_str("#[derive(Debug, Clone, Default, Serialize, Deserialize, Model)]\n");
    out.push_str(&format!("pub struct {class} {{\n    pub id: Option<i64>,\n"));
    for f in fields {
        if f.is_reference() {
            out.push_str("    #[validates(presence)]\n");
        }
        if f.is_digest() {
            out.push_str("    #[serde(skip_serializing, default)]\n");
        }
        if f.unique {
            out.push_str("    #[validates(uniqueness)]\n");
        }
        out.push_str(&format!("    pub {}: {},\n", f.column(), f.rust_type()));
    }
    out.push_str("    pub created_at: Option<DateTime<Utc>>,\n    pub updated_at: Option<DateTime<Utc>>,\n}\n\n");
    out.push_str(&format!(
        "impl noolara::record::Model for {class} {{\n    // fn validate(&self, errors: &mut Errors) {{}}\n    // fn before_save(&mut self) -> noolara::Result<()> {{ Ok(()) }}\n}}\n"
    ));
    let refs: Vec<&Field> = fields.iter().filter(|f| f.is_reference()).collect();
    if !refs.is_empty() {
        out.push_str(&format!("\nimpl {class} {{\n"));
        for f in refs {
            let parent = camelize(&f.name);
            out.push_str(&format!(
                "    /// `belongs_to :{0}`\n    pub async fn {0}(&self, db: &Db) -> noolara::Result<Option<super::{1}>> {{\n        self.belongs_to::<super::{1}>(db, self.{0}_id).await\n    }}\n",
                f.name, parent
            ));
        }
        out.push_str("}\n");
    }
    out
}

fn model(g: &Gen, name: &str, fields: &[Field]) -> Result<()> {
    let class = camelize(&singularize(name));
    let file = underscore(&class);
    let table = tableize(&class);
    g.create(&format!("src/models/{file}.rs"), &model_source(&class, fields))?;
    g.append_line("src/models/mod.rs", &format!("pub mod {file};"))?;
    g.append_line("src/models/mod.rs", &format!("pub use {file}::{class};"))?;
    write_migration(g, &format!("Create{}", camelize(&table)), &create_table_body(&table, fields))
}

// ---------------------------------------------------------------------------
// controller
// ---------------------------------------------------------------------------

fn controller(g: &Gen, name: &str, actions: &[String]) -> Result<()> {
    let base = underscore(name.trim_end_matches("Controller").trim_end_matches("_controller"));
    let class = format!("{}Controller", camelize(&base));
    let file = format!("{base}_controller");
    let mut src = format!(
        "use noolara::prelude::*;\n\npub struct {class};\n\nimpl Controller for {class} {{\n    fn controller_name() -> String {{\n        \"{base}\".into()\n    }}\n}}\n"
    );
    let mut routes = String::new();
    for action in actions {
        let action = underscore(action);
        src.push_str(&format!(
            "\npub async fn {action}(c: Context) -> noolara::Result<Response> {{\n    c.render(\"{base}/{action}\", context! {{}})\n}}\n"
        ));
        g.create(
            &format!("app/views/{base}/{action}.html"),
            &format!(
                "{{{{ provide('title', '{} {}') }}}}\n<h1>{class}#{action}</h1>\n<p>Find me in app/views/{base}/{action}.html</p>\n",
                humanize(&base),
                humanize(&action)
            ),
        )?;
        routes.push_str(&format!(
            "        r.get(\"/{}/{}\", controllers::{file}::{action}).name(\"{base}_{action}\");\n",
            dasherize(&base),
            dasherize(&action)
        ));
    }
    g.create(&format!("src/controllers/{file}.rs"), &src)?;
    g.append_line("src/controllers/mod.rs", &format!("pub mod {file};"))?;
    if !routes.is_empty() {
        let block = format!("    r.controller::<controllers::{file}::{class}>(|r| {{\n{routes}    }});\n");
        g.inject_before("src/routes.rs", "// noolara:routes", &block)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// scaffold
// ---------------------------------------------------------------------------

const SCAFFOLD_CONTROLLER: &str = r#"use crate::models::%%Class%%;
use noolara::prelude::*;

pub struct %%Plural%%Controller;

impl Controller for %%Plural%%Controller {}

/// Only allow a list of trusted parameters through.
fn %%singular%%_params(c: &Context) -> noolara::Result<Params> {
    c.params().expect("%%singular%%", %%permit%%)
}

impl Resource for %%Plural%%Controller {
    /// GET /%%plural%%
    async fn index(c: Context) -> noolara::Result<Response> {
        let %%plural%% = %%Class%%::query().order_desc("id").load(c.db()?).await?;
        c.respond_to()
            .html(|| c.render("%%plural%%/index", context! { %%plural%% => &%%plural%% }))
            .json(|| c.json(&%%plural%%))
            .finish()
    }

    /// GET /%%plural%%/:id
    async fn show(c: Context) -> noolara::Result<Response> {
        let %%singular%% = %%Class%%::find(c.db()?, c.id()?).await?;
        c.respond_to()
            .html(|| c.render("%%plural%%/show", context! { %%singular%% => &%%singular%% }))
            .json(|| c.json(&%%singular%%))
            .finish()
    }

    /// GET /%%plural%%/new
    async fn new(c: Context) -> noolara::Result<Response> {
        c.render("%%plural%%/new", context! { %%singular%% => %%Class%%::default() })
    }

    /// GET /%%plural%%/:id/edit
    async fn edit(c: Context) -> noolara::Result<Response> {
        let %%singular%% = %%Class%%::find(c.db()?, c.id()?).await?;
        c.render("%%plural%%/edit", context! { %%singular%% })
    }

    /// POST /%%plural%%
    async fn create(c: Context) -> noolara::Result<Response> {
        let mut %%singular%% = %%Class%%::new_from(&%%singular%%_params(&c)?)?;
        match %%singular%%.save(c.db()?).await {
            Ok(()) => {
                let id = %%singular%%.to_param();
                c.respond_to()
                    .html(|| Ok(c.redirect_to(c.path_for("%%singular%%", &[&id])?).notice("%%Human%% was successfully created.")))
                    .json(|| Ok(c.json(&%%singular%%)?.with_status(201)))
                    .finish()
            }
            Err(Error::RecordInvalid(errors)) => c
                .respond_to()
                .html(|| c.render_status(422, "%%plural%%/new", context! { %%singular%% => &%%singular%%, errors => errors.to_json() }))
                .json(|| Ok(c.json(&errors)?.with_status(422)))
                .finish(),
            Err(e) => Err(e),
        }
    }

    /// PATCH/PUT /%%plural%%/:id
    async fn update(c: Context) -> noolara::Result<Response> {
        let db = c.db()?;
        let mut %%singular%% = %%Class%%::find(db, c.id()?).await?;
        match %%singular%%.update(db, &%%singular%%_params(&c)?).await {
            Ok(()) => {
                let id = %%singular%%.to_param();
                c.respond_to()
                    .html(|| Ok(c.redirect_to(c.path_for("%%singular%%", &[&id])?).notice("%%Human%% was successfully updated.")))
                    .json(|| c.json(&%%singular%%))
                    .finish()
            }
            Err(Error::RecordInvalid(errors)) => c
                .respond_to()
                .html(|| c.render_status(422, "%%plural%%/edit", context! { %%singular%% => &%%singular%%, errors => errors.to_json() }))
                .json(|| Ok(c.json(&errors)?.with_status(422)))
                .finish(),
            Err(e) => Err(e),
        }
    }

    /// DELETE /%%plural%%/:id
    async fn destroy(c: Context) -> noolara::Result<Response> {
        let db = c.db()?;
        let %%singular%% = %%Class%%::find(db, c.id()?).await?;
        %%singular%%.destroy(db).await?;
        c.respond_to()
            .html(|| Ok(c.redirect_to(c.path_for("%%plural%%", &[])?).notice("%%Human%% was successfully destroyed.")))
            .json(|| Ok(Response::no_content()))
            .finish()
    }
}
"#;

const RESOURCE_CONTROLLER: &str = r#"use noolara::prelude::*;

pub struct %%Plural%%Controller;

impl Controller for %%Plural%%Controller {}

impl Resource for %%Plural%%Controller {}
"#;

const SCAFFOLD_TEST: &str = r#"use %%crate%%::models::%%Class%%;
use noolara::prelude::*;
use noolara::testing::TestClient;

async fn client() -> TestClient {
    let config = Config::test(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    TestClient::build(%%crate%%::application_with(config)).await.unwrap()
}

#[tokio::test]
async fn %%plural%%_crud() {
    let client = client().await;
    client.get("/%%plural_path%%").await.assert_ok();
    client.get("/%%plural_path%%/new").await.assert_ok();
    let db = client.app().db().unwrap();
    let %%singular%% = %%Class%%::create(db, %%Class%%::default()).await;
    // Adjust the default record so it passes validations, then extend this test.
    if let Ok(%%singular%%) = %%singular%% {
        let id = %%singular%%.id.unwrap();
        client.get(&format!("/%%plural_path%%/{id}")).await.assert_ok();
        client.delete(&format!("/%%plural_path%%/{id}")).await.assert_redirected_to("/%%plural_path%%");
    }
}
"#;

fn scaffold(g: &Gen, name: &str, fields: &[Field], full: bool) -> Result<()> {
    let class = camelize(&singularize(name));
    let singular = underscore(&class);
    let plural = pluralize(&singular);
    let plural_class = camelize(&plural);
    let human = humanize(&singular);
    model(g, name, fields)?;
    let permit: Vec<String> = fields
        .iter()
        .flat_map(|f| {
            if f.is_digest() {
                vec![format!("\"{}\"", f.name), format!("\"{}_confirmation\"", f.name)]
            } else {
                vec![format!("\"{}\"", f.column())]
            }
        })
        .collect();
    let permit_list = if permit.is_empty() { "&[] as &[&str]".to_string() } else { format!("&[{}]", permit.join(", ")) };
    let crate_name = app_crate_name(&g.root);
    let plural_path = dasherize(&plural);
    let vars: Vec<(&str, &str)> = vec![
        ("Class", &class),
        ("singular", &singular),
        ("plural", &plural),
        ("Plural", &plural_class),
        ("Human", &human),
        ("permit", &permit_list as &str),
        ("crate", &crate_name),
        ("plural_path", &plural_path),
    ];
    let vars: Vec<(&str, &str)> = vars.into_iter().collect();
    let file = format!("{plural}_controller");
    if full {
        g.create(&format!("src/controllers/{file}.rs"), &fill(SCAFFOLD_CONTROLLER, &vars))?;
        scaffold_views(g, &singular, &plural, &human, fields)?;
        g.create(&format!("tests/{plural}.rs"), &fill(SCAFFOLD_TEST, &vars))?;
    } else {
        g.create(&format!("src/controllers/{file}.rs"), &fill(RESOURCE_CONTROLLER, &vars))?;
    }
    g.append_line("src/controllers/mod.rs", &format!("pub mod {file};"))?;
    let route = if plural_path == plural {
        format!("    r.resources::<controllers::{file}::{plural_class}Controller>(\"{plural}\");\n")
    } else {
        format!(
            "    r.resources_with::<controllers::{file}::{plural_class}Controller>(\"{plural}\", ResourceOptions::default().path(\"{plural_path}\"), |_| {{}});\n"
        )
    };
    g.inject_before("src/routes.rs", "// noolara:routes", &route)
}

fn scaffold_views(g: &Gen, singular: &str, plural: &str, human: &str, fields: &[Field]) -> Result<()> {
    let human_plural = humanize(plural);
    let lower = human.to_lowercase();
    let lower_plural = human_plural.to_lowercase();
    g.create(
        &format!("app/views/{plural}/index.html"),
        &format!(
            "{{{{ provide('title', '{human_plural}') }}}}\n\n<h1>{human_plural}</h1>\n\n<div id=\"{plural}\">\n  {{% for {singular} in {plural} %}}\n    {{{{ render('{singular}', {singular}={singular}) }}}}\n    <p>{{{{ link_to('Show this {lower}', {singular}_path({singular})) }}}}</p>\n  {{% else %}}\n    <p>No {lower_plural} yet.</p>\n  {{% endfor %}}\n</div>\n\n{{{{ link_to('New {lower}', new_{singular}_path()) }}}}\n"
        ),
    )?;
    let mut partial = format!("<div id=\"{singular}_{{{{ {singular}.id }}}}\">\n");
    for f in fields.iter().filter(|f| !f.is_digest()) {
        partial.push_str(&format!(
            "  <p>\n    <strong>{}:</strong>\n    {{{{ {singular}.{} }}}}\n  </p>\n\n",
            humanize(&f.column()),
            f.column()
        ));
    }
    partial.push_str("</div>\n");
    g.create(&format!("app/views/{plural}/_{singular}.html"), &partial)?;

    let mut form = format!(
        "{{% set f = form_with(model={singular}, scope='{singular}', url=({singular}_path({singular}) if {singular}.id else {plural}_path()), errors=errors) %}}\n{{{{ f.start() }}}}\n  {{{{ f.error_messages() }}}}\n\n"
    );
    for f in fields {
        form.push_str(&f.form_input("f"));
        form.push('\n');
    }
    form.push_str("  <div>\n    {{ f.submit() }}\n  </div>\n{{ f.end() }}\n");
    g.create(&format!("app/views/{plural}/_form.html"), &form)?;

    g.create(
        &format!("app/views/{plural}/new.html"),
        &format!(
            "{{{{ provide('title', 'New {lower}') }}}}\n\n<h1>New {lower}</h1>\n\n{{{{ render('form', {singular}={singular}, errors=errors) }}}}\n\n<br>\n\n<div>\n  {{{{ link_to('Back to {lower_plural}', {plural}_path()) }}}}\n</div>\n"
        ),
    )?;
    g.create(
        &format!("app/views/{plural}/edit.html"),
        &format!(
            "{{{{ provide('title', 'Editing {lower}') }}}}\n\n<h1>Editing {lower}</h1>\n\n{{{{ render('form', {singular}={singular}, errors=errors) }}}}\n\n<br>\n\n<div>\n  {{{{ link_to('Show this {lower}', {singular}_path({singular})) }}}} |\n  {{{{ link_to('Back to {lower_plural}', {plural}_path()) }}}}\n</div>\n"
        ),
    )?;
    g.create(
        &format!("app/views/{plural}/show.html"),
        &format!(
            "{{{{ provide('title', '{human}') }}}}\n\n{{{{ render('{singular}', {singular}={singular}) }}}}\n\n<div>\n  {{{{ link_to('Edit this {lower}', edit_{singular}_path({singular})) }}}} |\n  {{{{ link_to('Back to {lower_plural}', {plural}_path()) }}}}\n\n  {{{{ button_to('Destroy this {lower}', {singular}_path({singular}), method='delete', confirm='Are you sure?') }}}}\n</div>\n"
        ),
    )
}

fn app_crate_name(root: &Path) -> String {
    std::fs::read_to_string(root.join("Cargo.toml"))
        .ok()
        .and_then(|t| t.parse::<toml::Value>().ok())
        .and_then(|v| v.get("package")?.get("name")?.as_str().map(|s| s.replace('-', "_")))
        .unwrap_or_else(|| "app".into())
}

// ---------------------------------------------------------------------------
// mailer, job, channel
// ---------------------------------------------------------------------------

fn mailer(g: &Gen, name: &str, methods: &[String]) -> Result<()> {
    let base = underscore(name.trim_end_matches("Mailer").trim_end_matches("_mailer"));
    let class = format!("{}Mailer", camelize(&base));
    let file = format!("{base}_mailer");
    let mut src = format!("use noolara::prelude::*;\n\npub struct {class};\n\nimpl {class} {{\n");
    for m in methods {
        let m = underscore(m);
        src.push_str(&format!(
            "    /// Deliver with `app.mailer().deliver_later(&app, {class}::{m}(&app, \"to@example.org\")?).await`.\n    pub fn {m}(app: &App, to: &str) -> noolara::Result<Mail> {{\n        let greeting = \"Hi\";\n        Ok(app.mailer().compose(app, \"{file}/{m}\", context! {{ greeting }})?.to(to).subject(\"{}\"))\n    }}\n\n",
            humanize(&m)
        ));
        g.create(
            &format!("app/views/{file}/{m}.html"),
            &format!("<h1>{class}#{m}</h1>\n\n<p>\n  {{{{ greeting }}}}, find me in app/views/{file}/{m}.html\n</p>\n"),
        )?;
        g.create(
            &format!("app/views/{file}/{m}.text"),
            &format!("{class}#{m}\n\n{{{{ greeting }}}}, find me in app/views/{file}/{m}.text\n"),
        )?;
    }
    src = src.trim_end().to_string() + "\n}\n";
    g.create(&format!("src/mailers/{file}.rs"), &src)?;
    g.append_line("src/mailers/mod.rs", &format!("pub mod {file};"))
}

fn job(g: &Gen, name: &str) -> Result<()> {
    let base = underscore(name.trim_end_matches("Job").trim_end_matches("_job"));
    let class = format!("{}Job", camelize(&base));
    let file = format!("{base}_job");
    g.create(
        &format!("src/jobs/{file}.rs"),
        &format!(
            "use noolara::prelude::*;\n\n/// Enqueue with `app.jobs().perform_later({class} {{ .. }}).await?`.\n#[derive(Debug, Serialize, Deserialize)]\npub struct {class} {{\n    // arguments go here\n}}\n\nimpl Job for {class} {{\n    async fn perform(self, _app: App) -> noolara::Result<()> {{\n        // Do something later\n        Ok(())\n    }}\n}}\n"
        ),
    )?;
    g.append_line("src/jobs/mod.rs", &format!("pub mod {file};"))?;
    g.inject_before("src/jobs/mod.rs", "// noolara:jobs", &format!("        .job::<{file}::{class}>()\n"))
}

fn channel(g: &Gen, name: &str) -> Result<()> {
    let base = underscore(name.trim_end_matches("Channel").trim_end_matches("_channel"));
    let class = format!("{}Channel", camelize(&base));
    let file = format!("{base}_channel");
    g.create(
        &format!("src/channels/{file}.rs"),
        &format!(
            "use noolara::prelude::*;\n\npub struct {class};\n\nimpl Channel for {class} {{\n    async fn subscribed(sub: &mut Subscription) -> noolara::Result<()> {{\n        sub.stream_from(\"{base}\");\n        Ok(())\n    }}\n\n    async fn receive(sub: &Subscription, data: serde_json::Value) -> noolara::Result<()> {{\n        sub.app().cable().broadcast(\"{base}\", &data);\n        Ok(())\n    }}\n}}\n"
        ),
    )?;
    g.create(
        &format!("app/assets/javascripts/channels/{base}_channel.js"),
        &format!(
            "import consumer from \"./consumer\"\n\nconsumer.subscriptions.create(\"{class}\", {{\n  connected() {{}},\n  disconnected() {{}},\n  received(data) {{\n    console.log(\"{class}\", data)\n  }}\n}})\n"
        ),
    )?;
    g.create(
        "app/assets/javascripts/channels/consumer.js",
        "import { createConsumer } from \"https://cdn.jsdelivr.net/npm/@rails/actioncable@8/+esm\"\n\nexport default createConsumer(\"/cable\")\n",
    )?;
    g.append_line("src/channels/mod.rs", &format!("pub mod {file};"))?;
    g.inject_before("src/channels/mod.rs", "// noolara:channels", &format!("        .channel::<{file}::{class}>()\n"))
}

// ---------------------------------------------------------------------------
// authentication
// ---------------------------------------------------------------------------

const AUTH_MODULE: &str = r#"//! Authentication helpers (`include Authentication`).

use crate::models::User;
use noolara::prelude::*;

/// The signed-in user, if any (cached for the request).
pub async fn current_user(c: &Context) -> noolara::Result<Option<User>> {
    if let Some(user) = c.local::<User>() {
        return Ok(Some(user));
    }
    let Some(id) = c.session_get::<i64>("user_id") else { return Ok(None) };
    match User::query().where_eq("id", id).first(c.db()?).await? {
        Some(user) => {
            c.set_local(user.clone());
            c.assign("current_user", &user);
            Ok(Some(user))
        }
        None => Ok(None),
    }
}

/// Use in `before_action`: redirect to the sign-in page unless signed in.
pub async fn require_authentication(c: &Context) -> noolara::Result<User> {
    match current_user(c).await? {
        Some(user) => Ok(user),
        None => {
            c.session_set("return_to_after_authenticating", c.request().fullpath());
            Err(Error::halt(Response::redirect("/session/new").alert("Please sign in.")))
        }
    }
}

pub fn start_session(c: &Context, user: &User) {
    c.reset_session();
    c.session_set("user_id", user.id);
}

pub fn terminate_session(c: &Context) {
    c.reset_session();
}

/// Where to go after signing in.
pub fn after_authentication_url(c: &Context) -> String {
    let url = c.session_remove("return_to_after_authenticating").and_then(|v| v.as_str().map(String::from));
    url.filter(|u| u.starts_with('/') && !u.starts_with("//")).unwrap_or_else(|| "/".into())
}
"#;

const AUTH_USER_MODEL: &str = r#"use noolara::prelude::*;

#[derive(Debug, Clone, Default, Serialize, Deserialize, Model)]
pub struct User {
    pub id: Option<i64>,
    #[validates(presence, email, uniqueness(case_sensitive = false))]
    pub email_address: String,
    #[serde(skip_serializing, default)]
    pub password_digest: Option<String>,
    /// Virtual attributes: `password` sets `password_digest` (has_secure_password).
    #[model(attribute)]
    #[serde(skip)]
    #[validates(confirmation)]
    pub password: Option<String>,
    #[model(attribute)]
    #[serde(skip)]
    pub password_confirmation: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl noolara::record::Model for User {
    fn before_validation(&mut self) {
        self.email_address = self.email_address.trim().to_lowercase();
    }

    fn validate(&self, errors: &mut Errors) {
        if self.password_digest.is_none() {
            errors.add("password", "can't be blank");
        }
        if self.password.as_ref().is_some_and(|p| p.chars().count() < 8) {
            errors.add("password", "is too short (minimum is 8 characters)");
        }
    }
}
"#;

const SESSIONS_CONTROLLER: &str = r#"use crate::controllers::authentication::{after_authentication_url, start_session, terminate_session};
use crate::models::User;
use noolara::prelude::*;

pub struct SessionsController;

impl Controller for SessionsController {}

impl Resource for SessionsController {
    /// GET /session/new
    async fn new(c: Context) -> noolara::Result<Response> {
        c.render("sessions/new", context! {})
    }

    /// POST /session
    async fn create(c: Context) -> noolara::Result<Response> {
        // rate_limit to: 10, within: 3.minutes
        if c.rate_limit(10, 3.minutes()).is_err() {
            return Ok(c.redirect_to("/session/new").alert("Try again later."));
        }
        let email = c.param("email_address").unwrap_or_default().trim().to_lowercase();
        let password = c.param("password").unwrap_or_default();
        let user = User::find_by(c.db()?, "email_address", email).await?;
        match user {
            Some(user) if user.authenticate(&password) => {
                start_session(&c, &user);
                Ok(c.redirect_to(after_authentication_url(&c)))
            }
            _ => Ok(c.redirect_to("/session/new").alert("Try another email address or password.")),
        }
    }

    /// DELETE /session
    async fn destroy(c: Context) -> noolara::Result<Response> {
        terminate_session(&c);
        Ok(c.redirect_to("/session/new").notice("Signed out."))
    }
}
"#;

const REGISTRATIONS_CONTROLLER: &str = r#"use crate::controllers::authentication::start_session;
use crate::models::User;
use noolara::prelude::*;

pub struct RegistrationsController;

impl Controller for RegistrationsController {}

impl Resource for RegistrationsController {
    /// GET /registration/new
    async fn new(c: Context) -> noolara::Result<Response> {
        c.render("registrations/new", context! { user => User::default() })
    }

    /// POST /registration
    async fn create(c: Context) -> noolara::Result<Response> {
        let params = c.params().expect("user", &["email_address", "password", "password_confirmation"])?;
        let mut user = User::new_from(&params)?;
        match user.save(c.db()?).await {
            Ok(()) => {
                start_session(&c, &user);
                Ok(c.redirect_to("/").notice("Welcome! You have signed up successfully."))
            }
            Err(Error::RecordInvalid(errors)) => {
                c.render_status(422, "registrations/new", context! { user => &user, errors => errors.to_json() })
            }
            Err(e) => Err(e),
        }
    }
}
"#;

const SESSIONS_VIEW: &str = r#"{{ provide('title', 'Sign in') }}

<h1>Sign in</h1>

{% set f = form_with(url=session_path()) %}
{{ f.start() }}
  <div>
    {{ f.label('email_address') }}
    {{ f.email_field('email_address', required=true, autofocus=true, autocomplete='username', placeholder='Enter your email address') }}
  </div>

  <div>
    {{ f.label('password') }}
    {{ f.password_field('password', required=true, autocomplete='current-password', placeholder='Enter your password', maxlength=72) }}
  </div>

  <div>
    {{ f.submit('Sign in') }}
  </div>
{{ f.end() }}

<p>{{ link_to('Sign up', new_registration_path()) }}</p>
"#;

const REGISTRATIONS_VIEW: &str = r#"{{ provide('title', 'Sign up') }}

<h1>Sign up</h1>

{% set f = form_with(model=user, scope='user', url=registration_path(), errors=errors) %}
{{ f.start() }}
  {{ f.error_messages() }}

  <div>
    {{ f.label('email_address') }}
    {{ f.email_field('email_address', required=true, autocomplete='username') }}
  </div>

  <div>
    {{ f.label('password') }}
    {{ f.password_field('password', required=true, autocomplete='new-password', maxlength=72) }}
  </div>

  <div>
    {{ f.label('password_confirmation') }}
    {{ f.password_field('password_confirmation', required=true, autocomplete='new-password', maxlength=72) }}
  </div>

  <div>
    {{ f.submit('Sign up') }}
  </div>
{{ f.end() }}

<p>{{ link_to('Sign in', new_session_path()) }}</p>
"#;

fn authentication(g: &Gen) -> Result<()> {
    g.create("src/models/user.rs", AUTH_USER_MODEL)?;
    g.append_line("src/models/mod.rs", "pub mod user;")?;
    g.append_line("src/models/mod.rs", "pub use user::User;")?;
    write_migration(
        g,
        "CreateUsers",
        "        s.create_table(\"users\", |t| {\n            t.string(\"email_address\").not_null().unique();\n            t.string(\"password_digest\").not_null();\n            t.timestamps();\n        });",
    )?;
    g.create("src/controllers/authentication.rs", AUTH_MODULE)?;
    g.create("src/controllers/sessions_controller.rs", SESSIONS_CONTROLLER)?;
    g.create("src/controllers/registrations_controller.rs", REGISTRATIONS_CONTROLLER)?;
    for m in ["authentication", "sessions_controller", "registrations_controller"] {
        g.append_line("src/controllers/mod.rs", &format!("pub mod {m};"))?;
    }
    g.create("app/views/sessions/new.html", SESSIONS_VIEW)?;
    g.create("app/views/registrations/new.html", REGISTRATIONS_VIEW)?;
    g.inject_before(
        "src/routes.rs",
        "// noolara:routes",
        "    r.resource_with::<controllers::sessions_controller::SessionsController>(\"session\", ResourceOptions::default().only(&[\"new\", \"create\", \"destroy\"]), |_| {});\n    r.resource_with::<controllers::registrations_controller::RegistrationsController>(\"registration\", ResourceOptions::default().only(&[\"new\", \"create\"]), |_| {});\n",
    )?;
    println!(
        "\nProtect controllers with:\n\n    impl Controller for PostsController {{\n        async fn before_action(c: &mut Context) -> noolara::Result<()> {{\n            crate::controllers::authentication::require_authentication(c).await.map(|_| ())\n        }}\n    }}\n"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// noolara new
// ---------------------------------------------------------------------------

/// Options for `noolara new`.
#[derive(Debug, Clone)]
pub struct NewOptions {
    /// `sqlite` (default), `postgresql` or `mysql`.
    pub database: String,
    /// Depend on a local checkout of noolara instead of the git repository.
    pub noolara_path: Option<String>,
    pub noolara_git: String,
}

impl Default for NewOptions {
    fn default() -> Self {
        NewOptions { database: "sqlite".into(), noolara_path: None, noolara_git: "https://github.com/melihemik/noolara".into() }
    }
}

/// Create a new application skeleton (`rails new`).
pub fn new_app(dir: &Path, opts: &NewOptions) -> Result<()> {
    let app_name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or_else(|| Error::msg("invalid application path"))?;
    let crate_name = underscore(&app_name).replace('-', "_");
    if crate_name.is_empty() || crate_name.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(Error::msg(format!("invalid application name `{app_name}`")));
    }
    if dir.exists() && std::fs::read_dir(dir)?.next().is_some() {
        return Err(Error::msg(format!("{} already exists and is not empty", dir.display())));
    }
    let g = Gen { root: dir.to_path_buf(), force: false };
    let title = crate::support::titleize(&crate_name);
    let (feature, dev_url, test_url, prod_url) = match opts.database.as_str() {
        "postgresql" | "postgres" | "pg" => (
            "postgres",
            format!("postgres://localhost/{crate_name}_development"),
            format!("postgres://localhost/{crate_name}_test"),
            String::new(),
        ),
        "mysql" | "mariadb" => (
            "mysql",
            format!("mysql://root@localhost/{crate_name}_development"),
            format!("mysql://root@localhost/{crate_name}_test"),
            String::new(),
        ),
        _ => (
            "sqlite",
            "sqlite://db/development.sqlite3".to_string(),
            "sqlite::memory:".to_string(),
            "sqlite://storage/production.sqlite3".to_string(),
        ),
    };
    let noolara_dep = match &opts.noolara_path {
        Some(p) => format!("{{ path = \"{p}\", features = [\"{feature}\"] }}"),
        None => format!("{{ git = \"{}\", features = [\"{feature}\"] }}", opts.noolara_git),
    };
    let vars: Vec<(&str, &str)> = vec![
        ("app", &app_name),
        ("crate", &crate_name),
        ("Title", &title),
        ("noolara", &noolara_dep),
        ("dev_url", &dev_url),
        ("test_url", &test_url),
        ("prod_url", &prod_url),
    ];
    for (path, template) in NEW_APP_FILES {
        g.create(path, &fill(template, &vars))?;
    }
    println!(
        "\nCreated {app_name}. Next steps:\n\n  cd {}\n  cargo run -- db:prepare\n  cargo run\n\nThen open http://localhost:3000",
        dir.display()
    );
    Ok(())
}

const NEW_APP_FILES: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        r#"[package]
name = "%%app%%"
version = "0.1.0"
edition = "2024"

[dependencies]
noolara = %%noolara%%
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
chrono = { version = "0.4", features = ["serde"] }
log = "0.4"

# A standalone workspace, so the app also works inside another one.
[workspace]
"#,
    ),
    (".gitignore", "/target\n/db/*.sqlite3*\n/storage/*\n!/storage/.keep\n/tmp\n/log\n/config/master.key\n"),
    ("storage/.keep", ""),
    ("tmp/.keep", ""),
    (
        "README.md",
        "# %%Title%%\n\nA [noolara](https://github.com/melihemik/noolara) application.\n\n```sh\ncargo run -- db:prepare   # create the database and run migrations\ncargo run                 # start the server on http://localhost:3000\ncargo run -- routes       # list routes\ncargo run -- g scaffold Post title:string body:text\ncargo test\n```\n",
    ),
    (
        "config/settings.toml",
        r#"app_name = "%%Title%%"

[server]
host = "127.0.0.1"
port = 3000

[database]
url = "%%dev_url%%"
pool = 5

[i18n]
default_locale = "en"
available_locales = ["en", "tr"]

[mailer]
default_from = "%%crate%%@example.com"

[jobs]
# async (in-process), inline, database (persistent; run `cargo run -- jobs:work`) or test
adapter = "async"
"#,
    ),
    ("config/environments/development.toml", "[database]\nurl = \"%%dev_url%%\"\nlog_queries = true\n"),
    ("config/environments/test.toml", "[database]\nurl = \"%%test_url%%\"\n"),
    (
        "config/environments/production.toml",
        "# Set SECRET_KEY_BASE and DATABASE_URL in the environment, or use encrypted credentials\n# (`cargo run -- credentials:edit`).\n[server]\nhost = \"0.0.0.0\"\n\n[database]\nurl = \"%%prod_url%%\"\n\n[security]\nforce_ssl = false\nenable_hsts = true\nallowed_hosts = []\n",
    ),
    ("config/locales/en.yml", "en:\n  hello: \"Hello world\"\n"),
    ("config/locales/tr.yml", "tr:\n  hello: \"Merhaba dünya\"\n"),
    (
        "src/lib.rs",
        r#"pub mod channels;
pub mod controllers;
pub mod db;
pub mod jobs;
pub mod mailers;
pub mod models;
pub mod routes;

use noolara::prelude::*;

/// The application, configured for the current environment (`NOOLARA_ENV`).
pub fn application() -> noolara::Result<Application> {
    Ok(application_with(Config::load()?))
}

/// The application with an explicit configuration (used by tests).
pub fn application_with(config: Config) -> Application {
    let app = Application::with_config(config).routes(routes::draw).migrations(db::migrate::all()).seeds(db::seeds::run);
    let app = jobs::register(app);
    channels::register(app)
}
"#,
    ),
    (
        "src/main.rs",
        r#"#[tokio::main]
async fn main() -> noolara::Result<()> {
    %%crate%%::application()?.run().await
}
"#,
    ),
    (
        "src/routes.rs",
        r#"use crate::controllers;
#[allow(unused_imports)]
use noolara::prelude::*;

/// `config/routes.rb` — see `cargo run -- routes`.
pub fn draw(r: &mut Router) {
    r.root(controllers::pages_controller::home).name("root");

    // noolara:routes

    // Reveal health status on /up: 200 when the app boots, 500 otherwise.
    r.health_check("/up");
}
"#,
    ),
    ("src/controllers/mod.rs", "pub mod pages_controller;\n"),
    (
        "src/controllers/pages_controller.rs",
        r#"use noolara::prelude::*;

pub async fn home(c: Context) -> noolara::Result<Response> {
    c.render("pages/home", context! { version => env!("CARGO_PKG_VERSION") })
}
"#,
    ),
    ("src/models/mod.rs", "// Models (`generate model`) are listed here.\n"),
    ("src/mailers/mod.rs", "// Mailers (`generate mailer`) are listed here.\n"),
    (
        "src/jobs/mod.rs",
        r#"use noolara::prelude::*;

/// Register job types (needed by the database adapter's worker).
pub fn register(app: Application) -> Application {
    app
        // noolara:jobs
}
"#,
    ),
    (
        "src/channels/mod.rs",
        r#"use noolara::prelude::*;

/// Register ActionCable channels.
pub fn register(app: Application) -> Application {
    app
        // noolara:channels
}
"#,
    ),
    ("src/db/mod.rs", "pub mod migrate;\npub mod seeds;\n"),
    (
        "src/db/migrate/mod.rs",
        r#"// noolara:modules

/// All migrations, oldest first (`generate migration` keeps this list up to date).
pub fn all() -> Vec<Box<dyn noolara::record::Migration>> {
    vec![
        // noolara:migrations
    ]
}
"#,
    ),
    (
        "src/db/seeds.rs",
        r#"use noolara::prelude::*;

/// `cargo run -- db:seed`
pub async fn run(app: App) -> noolara::Result<()> {
    let _db = app.db();
    // Post::create(db, Post { title: "Hello".into(), ..Default::default() }).await?;
    Ok(())
}
"#,
    ),
    (
        "app/views/layouts/application.html",
        r#"<!DOCTYPE html>
<html lang="{{ locale }}">
  <head>
    <title>{{ content_for('title') or '%%Title%%' }}</title>
    <meta name="viewport" content="width=device-width,initial-scale=1">
    {{ csrf_meta_tags() }}
    {{ stylesheet_link_tag('application') }}
    <script type="module" src="https://cdn.jsdelivr.net/npm/@hotwired/turbo@8/+esm"></script>
    {{ javascript_include_tag('application', type='module') }}
  </head>

  <body>
    {% if notice %}<p class="notice">{{ notice }}</p>{% endif %}
    {% if alert %}<p class="alert">{{ alert }}</p>{% endif %}
    <main>
      {{ content }}
    </main>
  </body>
</html>
"#,
    ),
    ("app/views/layouts/mailer.html", "<!DOCTYPE html>\n<html>\n  <body>\n    {{ content }}\n  </body>\n</html>\n"),
    ("app/views/layouts/mailer.text", "{{ content }}\n"),
    (
        "app/views/pages/home.html",
        r#"{{ provide('title', '%%Title%%') }}
<section class="welcome">
  <h1>Yay! You're on noolara!</h1>
  <p>{{ t('hello') }} — noolara {{ version }}, {{ env }} environment.</p>
  <p>Try <code>cargo run -- generate scaffold Post title:string body:text</code>.</p>
</section>
"#,
    ),
    (
        "app/assets/stylesheets/application.css",
        "/* Application styles */\nbody { font-family: system-ui, sans-serif; max-width: 48rem; margin: 2rem auto; padding: 0 1rem; line-height: 1.5; }\n.notice { color: #166534; }\n.alert, #error_explanation { color: #b91c1c; }\nform div { margin-bottom: 1rem; }\nlabel { display: block; }\n",
    ),
    ("app/assets/javascripts/application.js", "// Entry point for the application's JavaScript.\n"),
    (
        "public/404.html",
        "<!DOCTYPE html>\n<html><head><title>The page you were looking for doesn't exist (404)</title></head>\n<body><h1>The page you were looking for doesn't exist.</h1><p>You may have mistyped the address or the page may have moved.</p></body></html>\n",
    ),
    (
        "public/422.html",
        "<!DOCTYPE html>\n<html><head><title>The change you wanted was rejected (422)</title></head>\n<body><h1>The change you wanted was rejected.</h1><p>Maybe you tried to change something you didn't have access to.</p></body></html>\n",
    ),
    (
        "public/500.html",
        "<!DOCTYPE html>\n<html><head><title>We're sorry, but something went wrong (500)</title></head>\n<body><h1>We're sorry, but something went wrong.</h1></body></html>\n",
    ),
    ("public/robots.txt", "# See https://www.robotstxt.org/robotstxt.html\n"),
    (
        "tests/smoke.rs",
        r#"use noolara::prelude::*;
use noolara::testing::TestClient;

#[tokio::test]
async fn home_page_and_health_check() {
    let config = Config::test(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let client = TestClient::build(%%crate%%::application_with(config)).await.unwrap();
    client.get("/").await.assert_ok().assert_contains("noolara");
    client.get("/up").await.assert_ok();
}
"#,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields() {
        let f = Field::parse("email:string:uniq").unwrap();
        assert!(f.unique && f.index);
        assert_eq!(f.table_line(), "t.string(\"email\").unique();");
        let r = Field::parse("user:references").unwrap();
        assert_eq!(r.column(), "user_id");
        assert_eq!(r.rust_type(), "Option<i64>");
        assert_eq!(Field::parse("password:digest").unwrap().column(), "password_digest");
        assert!(Field::parse("x:wat").is_err());
        assert_eq!(Field::parse("title").unwrap().kind, "string");
    }

    #[test]
    fn new_app_and_generators_write_files() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("blog");
        new_app(&app, &NewOptions { noolara_path: Some("../noolara".into()), ..Default::default() }).unwrap();
        assert!(app.join("src/main.rs").exists());
        let args = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        generate(&app, &args("scaffold Post title:string body:text published:boolean")).unwrap();
        generate(&app, &args("migration AddViewsToPosts views:integer")).unwrap();
        generate(&app, &args("controller Welcome index about")).unwrap();
        generate(&app, &args("job Cleanup")).unwrap();
        generate(&app, &args("mailer User welcome")).unwrap();
        generate(&app, &args("channel Chat")).unwrap();
        generate(&app, &args("authentication")).unwrap();
        let routes = std::fs::read_to_string(app.join("src/routes.rs")).unwrap();
        assert!(routes.contains("r.resources::<controllers::posts_controller::PostsController>(\"posts\");"));
        assert!(routes.contains("welcome_about"));
        let migrations = std::fs::read_to_string(app.join("src/db/migrate/mod.rs")).unwrap();
        assert_eq!(migrations.matches("::Migration),").count(), 3);
        assert!(std::fs::read_to_string(app.join("src/jobs/mod.rs")).unwrap().contains(".job::<cleanup_job::CleanupJob>()"));
        assert!(app.join("app/views/posts/_form.html").exists());
        assert!(std::fs::read_to_string(app.join("src/models/mod.rs")).unwrap().contains("pub use post::Post;"));
    }
}
