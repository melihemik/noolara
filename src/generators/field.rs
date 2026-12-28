//! The fields of a model on the command line: `title:string!`, `price:decimal{10,2}`,
//! `user:references`, `email:string:uniq`.

use super::name::{checked, identifier};
use crate::error::{Error, Result};
use crate::support::{camelize, humanize, pluralize, similar, singularize};
use minijinja::value::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Kind {
    String,
    Text,
    Email,
    Integer,
    SmallInt,
    BigInt,
    Float,
    Decimal,
    Boolean,
    DateTime,
    Date,
    Time,
    Binary,
    Json,
    Uuid,
    References,
    Digest,
    Token,
    Attachment,
    Attachments,
    RichText,
}

const KINDS: &[(&str, Kind)] = &[
    ("string", Kind::String),
    ("text", Kind::Text),
    ("email", Kind::Email),
    ("integer", Kind::Integer),
    ("smallint", Kind::SmallInt),
    ("bigint", Kind::BigInt),
    ("float", Kind::Float),
    ("decimal", Kind::Decimal),
    ("boolean", Kind::Boolean),
    ("datetime", Kind::DateTime),
    ("timestamp", Kind::DateTime),
    ("date", Kind::Date),
    ("time", Kind::Time),
    ("binary", Kind::Binary),
    ("json", Kind::Json),
    ("uuid", Kind::Uuid),
    ("references", Kind::References),
    ("belongs_to", Kind::References),
    ("digest", Kind::Digest),
    ("token", Kind::Token),
    ("attachment", Kind::Attachment),
    ("attachments", Kind::Attachments),
    ("rich_text", Kind::RichText),
];

/// What a reference has for a key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Key {
    Number,
    Uuid,
    /// One of several models, some of which have numbers, and others UUIDs.
    Text,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Field {
    pub name: String,
    pub kind: Kind,
    /// `!`: there is always a value.
    pub is_required: bool,
    pub is_indexed: bool,
    pub is_unique: bool,
    /// `{40}` or `{10,2}`
    limits: Vec<u32>,
    /// `{user,team}`: which models a reference can lead to, if its name doesn't say it.
    models: Vec<String>,
    pub is_polymorphic: bool,
    pub key: Key,
    /// The engine that the models belong to: `shop`.
    pub engine: Option<String>,
}

impl Field {
    pub fn parse(spec: &str) -> Result<Field> {
        let wrong = |what: &str| Error::msg(format!("`{spec}`: {what}"));
        let mut parts = spec.split(':');
        let name = checked(parts.next().unwrap_or_default())?;
        if ["id", "created_at", "updated_at"].contains(&name.as_str()) {
            return Err(wrong("every model has this one already"));
        }
        let mut field = Field {
            name,
            kind: Kind::String,
            is_required: false,
            is_indexed: false,
            is_unique: false,
            limits: Vec::new(),
            models: Vec::new(),
            is_polymorphic: false,
            key: Key::Number,
            engine: None,
        };
        let mut words = parts.filter(|word| !word.is_empty()).peekable();
        // `email:uniq` is a string.
        if let Some(ty) = words.next_if(|word| !["index", "uniq", "unique"].contains(word)) {
            let (ty, required) = ty.strip_suffix('!').map_or((ty, false), |ty| (ty, true));
            let (ty, options) = match ty.split_once('{') {
                Some((ty, options)) => (ty, options.strip_suffix('}').ok_or_else(|| wrong("there is no `}`"))?),
                None => (ty, ""),
            };
            let Some((_, kind)) = KINDS.iter().find(|(name, _)| *name == ty) else {
                let names = KINDS.iter().map(|(name, _)| *name);
                let hint = similar(ty, names.clone()).map(|name| format!("; did you mean {name}?")).unwrap_or_default();
                return Err(wrong(&format!("there is no type {ty:?}{hint}\nThere are: {}", names.collect::<Vec<_>>().join(", "))));
            };
            (field.kind, field.is_required) = (*kind, required);
            field.set_options(options).map_err(|what| wrong(&what))?;
        }
        for word in words {
            match word {
                "index" => field.is_indexed = true,
                "uniq" | "unique" => field.is_unique = true,
                other => return Err(wrong(&format!("after the type there can be `index` or `uniq`, but not {other:?}"))),
            }
        }
        if field.kind == Kind::Digest && field.name != "password" {
            return Err(wrong("only `password:digest` is possible"));
        }
        if field.is_file() && (field.is_required || field.is_indexed || field.is_unique) {
            return Err(wrong("files have no column; add `#[validates(presence)]` to the model instead"));
        }
        if field.is_rich_text() && (field.is_indexed || field.is_unique) {
            return Err(wrong("texts with formatting have no column, and nobody looks for a whole one"));
        }
        Ok(field)
    }

    fn set_options(&mut self, options: &str) -> Result<(), String> {
        for option in options.split([',', '.', '-']).map(str::trim).filter(|option| !option.is_empty()) {
            match (option.parse(), self.kind) {
                (Ok(limit), Kind::String | Kind::Decimal | Kind::Email) => self.limits.push(limit),
                (_, Kind::References) if option == "polymorphic" => self.is_polymorphic = true,
                (_, Kind::References) => {
                    let model = singularize(&checked(option).map_err(|e| e.to_string())?);
                    if self.models.contains(&model) {
                        return Err(format!("{} is there twice", camelize(&model)));
                    }
                    self.models.push(model);
                }
                _ => return Err(format!("{option:?} doesn't fit here; try string{{40}}, decimal{{10,2}} or references{{user,team}}")),
            }
        }
        self.is_polymorphic |= self.models.len() > 1;
        match (self.kind, self.limits.len()) {
            (Kind::Decimal, 1) => Err("a decimal has two numbers, the digits and how many of them come after the point: {10,2}".into()),
            (Kind::String | Kind::Email, 2..) | (_, 3..) => Err("these are too many numbers".into()),
            _ => Ok(()),
        }
    }

    pub fn is_reference(&self) -> bool {
        self.kind == Kind::References
    }

    pub fn is_file(&self) -> bool {
        matches!(self.kind, Kind::Attachment | Kind::Attachments)
    }

    pub fn is_rich_text(&self) -> bool {
        self.kind == Kind::RichText
    }

    /// Files and texts with formatting are in tables of the framework.
    pub fn has_column(&self) -> bool {
        !self.is_file() && !self.is_rich_text()
    }

    /// Whether people can fill it in.
    pub fn is_editable(&self) -> bool {
        !matches!(self.kind, Kind::Token | Kind::Binary)
    }

    /// `user_id` for the reference `user`, `password_digest` for `password:digest`.
    pub fn column(&self) -> String {
        match self.kind {
            Kind::References => format!("{}_id", self.name),
            Kind::Digest => format!("{}_digest", self.name),
            _ => self.name.clone(),
        }
    }

    /// The models that a reference can lead to: `user`. There are none if it can be any.
    pub fn parents(&self) -> Vec<&str> {
        match &self.models[..] {
            _ if !self.is_reference() => Vec::new(),
            [] if self.is_polymorphic => Vec::new(),
            [] => vec![&self.name],
            models => models.iter().map(String::as_str).collect(),
        }
    }

    /// What a model is called in the column with the type: `Post`, or `Shop::Post` in an engine.
    fn stored(&self, model: &str) -> String {
        self.engine.iter().map(String::as_str).chain([model]).map(camelize).collect::<Vec<_>>().join("::")
    }

    /// What a polymorphic association leads to, if the models are known: the enum `Commentable`.
    pub fn choice(&self) -> Option<String> {
        (self.is_polymorphic && !self.models.is_empty()).then(|| camelize(&self.name))
    }

    /// The type of the attribute: `Option<i64>`.
    pub fn rust_type(&self) -> &'static str {
        match self.kind {
            Kind::String | Kind::Text | Kind::Email | Kind::Token => "String",
            Kind::Integer | Kind::SmallInt | Kind::BigInt => "Option<i64>",
            Kind::Float => "Option<f64>",
            Kind::Decimal => "Option<Decimal>",
            Kind::Boolean => "bool",
            Kind::DateTime => "Option<DateTime<Utc>>",
            Kind::Date => "Option<NaiveDate>",
            Kind::Time => "Option<NaiveTime>",
            Kind::Binary => "Option<Vec<u8>>",
            Kind::Json => "serde_json::Value",
            Kind::Uuid => "Option<Uuid>",
            Kind::References => match self.key {
                Key::Number => "i64",
                Key::Uuid => "Uuid",
                Key::Text => "String",
            },
            Kind::Digest => "Option<String>",
            Kind::Attachment => "HasOneAttached",
            Kind::Attachments => "HasManyAttached",
            Kind::RichText => "HasRichText",
        }
    }

    /// The lines in the struct of the model.
    pub fn declaration(&self) -> Vec<String> {
        let line = |name: &str, ty: &str| format!("pub {}: {ty},", identifier(name));
        let mut lines = Vec::new();
        match self.kind {
            Kind::Digest => {
                let text = "#[serde(skip)]
pub password_digest: String,
/// Isn't saved itself: `password_digest` is made of it.
#[model(attribute)]
#[serde(skip)]
#[validates(presence, on = \"create\")]
#[validates(length(min = 8, max = 72), confirmation, allow_blank)]
pub password: Option<String>,
#[model(attribute)]
#[serde(skip)]
pub password_confirmation: Option<String>,";
                return text.lines().map(String::from).collect();
            }
            Kind::Token => lines.extend(["#[secure_token]".to_string(), "#[serde(skip)]".to_string()]),
            Kind::Binary => lines.push("#[serde(skip)]".into()),
            Kind::References => {
                let type_column = format!("{}_type", self.name);
                if self.is_polymorphic {
                    lines.push(line(&type_column, "String"));
                }
                if self.is_unique {
                    let scope = if self.is_polymorphic { format!("(scope = \"{type_column}\")") } else { String::new() };
                    lines.push(format!("#[validates(uniqueness{scope})]"));
                }
                lines.push(line(&self.column(), self.rust_type()));
                if let Some(choice) = self.choice() {
                    lines.extend(["#[belongs_to(polymorphic)]".into(), line(&self.name, &format!("BelongsTo<{choice}>"))]);
                } else if let [parent] = self.parents()[..] {
                    lines.push(line(&self.name, &format!("BelongsTo<{}>", camelize(parent))));
                }
                return lines;
            }
            _ => {
                let mut validations = Vec::new();
                if self.is_required && !matches!(self.kind, Kind::Boolean) {
                    validations.push("presence".to_string());
                }
                if self.kind == Kind::Email {
                    validations.push("email".into());
                }
                if self.rust_type() == "String" {
                    validations.extend(self.limits.first().map(|limit| format!("length(max = {limit})")));
                }
                if self.is_unique {
                    validations.push("uniqueness".into());
                }
                if !self.is_required && self.kind == Kind::Email {
                    validations.push("allow_blank".into());
                }
                if !validations.is_empty() {
                    lines.push(format!("#[validates({})]", validations.join(", ")));
                }
            }
        }
        lines.push(line(&self.name, self.rust_type()));
        lines
    }

    /// `ColumnType::Decimal(Some((10, 2)))`
    pub fn column_type(&self) -> String {
        let ty = match (self.kind, &self.limits[..]) {
            (Kind::String | Kind::Email, [limit]) => format!("String(Some({limit}))"),
            (Kind::Decimal, [precision, scale]) => format!("Decimal(Some(({precision}, {scale})))"),
            (Kind::Decimal, _) => "Decimal(None)".into(),
            (Kind::Text, _) => "Text".into(),
            (Kind::Integer, _) => "Integer".into(),
            (Kind::SmallInt, _) => "SmallInt".into(),
            (Kind::BigInt, _) => "BigInt".into(),
            (Kind::Float, _) => "Float".into(),
            (Kind::Boolean, _) => "Boolean".into(),
            (Kind::DateTime, _) => "DateTime".into(),
            (Kind::Date, _) => "Date".into(),
            (Kind::Time, _) => "Time".into(),
            (Kind::Binary, _) => "Binary".into(),
            (Kind::Json, _) => "Json".into(),
            (Kind::Uuid, _) => "Uuid".into(),
            _ => "String(None)".into(),
        };
        format!("ColumnType::{ty}")
    }

    /// What comes after the name and the type of a column: `.not_null().unique()`.
    pub fn column_options(&self) -> String {
        let mut options = String::new();
        if self.is_polymorphic {
            options.push_str(".polymorphic()");
        } else if let [parent] = self.parents()[..] {
            let table = self.engine.iter().map(String::as_str).chain([&*pluralize(parent)]).collect::<Vec<_>>().join("_");
            if table != pluralize(&self.name) {
                options.push_str(&format!(".foreign_key(\"{table}\")"));
            }
        }
        match self.key {
            _ if !self.is_reference() => {}
            Key::Number => {}
            Key::Uuid => options.push_str(".of_type(ColumnType::Uuid)"),
            Key::Text => options.push_str(".of_type(ColumnType::String(None))"),
        }
        if self.is_required || matches!(self.kind, Kind::References | Kind::Digest | Kind::Token | Kind::Boolean) {
            options.push_str(".not_null()");
        }
        if self.kind == Kind::Boolean {
            options.push_str(".default(false)");
        }
        if self.is_unique || self.kind == Kind::Token {
            options.push_str(".unique()");
        } else if self.is_indexed && !self.is_reference() {
            options.push_str(".index()");
        }
        options
    }

    /// `t.string("title").not_null();`, unless it has no column.
    pub fn table_line(&self) -> Option<String> {
        if !self.has_column() {
            return None;
        }
        let options = self.column_options();
        let (method, limits) = match (self.kind, &self.limits[..]) {
            (Kind::References, _) => return Some(format!("t.references(\"{}\"){options};", self.name)),
            (Kind::String | Kind::Email, [limit]) => ("string", format!(".limit({limit})")),
            (Kind::Decimal, [precision, scale]) => ("decimal", format!(".precision({precision}, {scale})")),
            (Kind::Text, _) => ("text", String::new()),
            (Kind::Integer, _) => ("integer", String::new()),
            (Kind::SmallInt, _) => ("smallint", String::new()),
            (Kind::BigInt, _) => ("bigint", String::new()),
            (Kind::Float, _) => ("float", String::new()),
            (Kind::Decimal, _) => ("decimal", String::new()),
            (Kind::Boolean, _) => ("boolean", String::new()),
            (Kind::DateTime, _) => ("datetime", String::new()),
            (Kind::Date, _) => ("date", String::new()),
            (Kind::Time, _) => ("time", String::new()),
            (Kind::Binary, _) => ("binary", String::new()),
            (Kind::Json, _) => ("json", String::new()),
            (Kind::Uuid, _) => ("uuid", String::new()),
            _ => ("string", String::new()),
        };
        Some(format!("t.{method}(\"{}\"){limits}{options};", self.column()))
    }

    /// The keys that a form sends, as `permit` wants them.
    pub fn params(&self) -> Vec<String> {
        match self.kind {
            _ if !self.is_editable() => Vec::new(),
            Kind::Digest => vec!["password".into(), "password_confirmation".into()],
            Kind::Attachments => vec![format!("{}[]", self.name)],
            Kind::Json => vec![format!("{}{{}}", self.name), self.name.clone()],
            Kind::References if self.is_polymorphic => vec![format!("{}_type", self.name), self.column()],
            _ => vec![self.column()],
        }
    }

    /// The inputs in a form: what each is for, and how it's written.
    fn inputs(&self) -> Vec<(String, String)> {
        let input = |name: &str, method: &str| (name.to_string(), format!("f.{method}(\"{name}\")"));
        let column = self.column();
        match self.kind {
            _ if !self.is_editable() => Vec::new(),
            Kind::Digest => vec![
                ("password".into(), "f.password_field(\"password\", autocomplete=\"new-password\")".into()),
                ("password_confirmation".into(), "f.password_field(\"password_confirmation\", autocomplete=\"new-password\")".into()),
            ],
            Kind::References => {
                let type_column = format!("{}_type", self.name);
                let ty = match (self.is_polymorphic, self.choice()) {
                    (false, _) => None,
                    (true, None) => Some(input(&type_column, "text_field")),
                    (true, Some(_)) => {
                        let names = self.models.iter().map(|model| format!("\"{}\"", self.stored(model))).collect::<Vec<_>>().join(", ");
                        Some((type_column.clone(), format!("f.select(\"{type_column}\", [{names}])")))
                    }
                };
                let key = input(&column, if self.key == Key::Number { "number_field" } else { "text_field" });
                ty.into_iter().chain([key]).collect()
            }
            Kind::Integer | Kind::SmallInt | Kind::BigInt => vec![input(&column, "number_field")],
            Kind::Float | Kind::Decimal => vec![(column.clone(), format!("f.number_field(\"{column}\", step=\"any\")"))],
            Kind::Text | Kind::Json => vec![(column.clone(), format!("f.text_area(\"{column}\", rows=4)"))],
            Kind::Attachments => vec![(column.clone(), format!("f.file_field(\"{column}\", multiple=true)"))],
            Kind::Attachment => vec![input(&column, "file_field")],
            Kind::RichText => vec![input(&column, "rich_text_area")],
            Kind::Email => vec![input(&column, "email_field")],
            Kind::Boolean => vec![input(&column, "check_box")],
            Kind::DateTime => vec![input(&column, "datetime_field")],
            Kind::Date => vec![input(&column, "date_field")],
            Kind::Time => vec![input(&column, "time_field")],
            _ => vec![input(&column, "text_field")],
        }
    }

    /// A value as in fixtures and forms. Those for unique fields differ by label.
    fn sample(&self, label: &str) -> String {
        match self.kind {
            Kind::Email => format!("{label}@example.com"),
            Kind::String if self.is_unique => format!("MyString {label}"),
            Kind::Text if self.is_unique => format!("MyText {label}"),
            Kind::String => {
                let limit = self.limits.first().map_or(8, |limit| *limit as usize);
                "MyString".chars().take(limit).collect()
            }
            Kind::Text => "MyText".into(),
            Kind::RichText => "<p>MyText</p>".into(),
            Kind::Integer | Kind::SmallInt | Kind::BigInt if self.is_unique => match label {
                "one" => "1".into(),
                "two" => "2".into(),
                _ => "3".into(),
            },
            Kind::Integer | Kind::SmallInt | Kind::BigInt => "1".into(),
            Kind::Float => "1.5".into(),
            Kind::Decimal => "9.99".into(),
            Kind::Boolean => "false".into(),
            Kind::DateTime => "2026-01-02T03:04".into(),
            Kind::Date => "2026-01-02".into(),
            Kind::Time => "03:04".into(),
            Kind::Json => "{}".into(),
            Kind::Digest => "MyPassword".into(),
            _ => String::new(),
        }
    }

    /// The lines in a file with fixtures.
    pub fn fixture(&self, label: &str) -> Vec<String> {
        let sample = self.sample(label);
        let name = &self.name;
        match self.kind {
            Kind::References => match (&self.models[..], self.is_polymorphic) {
                (_, false) => vec![format!("{name}: {label}")],
                ([model, ..], true) => vec![format!("{name}: {label} ({})", self.stored(model))],
                ([], true) => {
                    let id = if self.key == Key::Uuid { "{{ uuid(\"one\") }}" } else { "1" };
                    vec![format!("{name}_type: {}", camelize(name)), format!("{name}_id: {id}")]
                }
            },
            Kind::Token => vec![format!("{name}: {label}_{name}")],
            Kind::Uuid => vec![format!("{name}: {{{{ uuid(\"{label}\") }}}}")],
            Kind::Digest => vec![format!("password: {sample}")],
            Kind::Time | Kind::DateTime => vec![format!("{name}: \"{sample}\"")],
            _ if sample.is_empty() || !self.has_column() => Vec::new(),
            _ => vec![format!("{name}: {sample}")],
        }
    }

    /// What a test sends to create a record: names and values, both as Rust code.
    fn form(&self, record: &str) -> Vec<(String, String)> {
        let sample = format!("{:?}", self.sample("new"));
        match self.kind {
            _ if !self.is_editable() || self.is_file() => Vec::new(),
            Kind::References => {
                let ty = self.is_polymorphic.then(|| format!("{}_type", self.name));
                let ty = ty.map(|ty| (ty.clone(), format!("&{record}.{ty}")));
                let key = format!("&{record}.{}{}", self.column(), if self.key == Key::Text { "" } else { ".to_string()" });
                ty.into_iter().chain([(self.column(), key)]).collect()
            }
            Kind::Digest => vec![("password".into(), sample.clone()), ("password_confirmation".into(), sample)],
            Kind::Uuid => vec![(self.column(), "\"8e5f1c0a-6f5b-4c39-9d7e-0f6f5a9c1b2d\"".into())],
            Kind::Boolean => vec![(self.column(), "\"0\"".into())],
            _ => vec![(self.column(), sample)],
        }
    }

    /// The same for JSON, where numbers and booleans aren't texts.
    fn json(&self, record: &str) -> Vec<(String, String)> {
        let sample = self.sample("new");
        match self.kind {
            Kind::References => {
                let ty = self.is_polymorphic.then(|| format!("{}_type", self.name));
                let ty = ty.map(|ty| (ty.clone(), format!("{record}.{ty}")));
                ty.into_iter().chain([(self.column(), format!("{record}.{}", self.column()))]).collect()
            }
            Kind::Integer | Kind::SmallInt | Kind::BigInt | Kind::Float | Kind::Boolean | Kind::Json => vec![(self.column(), sample)],
            _ => self.form(record),
        }
    }

    /// How somebody fills it in with a browser.
    fn steps(&self, record: &str) -> Vec<String> {
        let step = |(name, code): (String, String)| {
            let label = humanize(name.strip_suffix("_id").unwrap_or(&name));
            match self.kind {
                Kind::Boolean => format!("check({label:?})"),
                Kind::RichText => format!("fill_in_rich_text({label:?}, {code})"),
                Kind::References if self.choice().is_some() && name.ends_with("_type") => format!("select({label:?}, {code})"),
                _ => format!("fill_in({label:?}, {code})"),
            }
        };
        self.form(record).into_iter().map(step).collect()
    }

    /// For templates.
    pub fn to_value(&self, record: &str) -> Value {
        let pairs =
            |pairs: Vec<(String, String)>| pairs.into_iter().map(|(name, code)| minijinja::context! { name, code }).collect::<Vec<_>>();
        minijinja::context! {
            name => self.name,
            column => self.column(),
            human => humanize(&self.name),
            is_file => self.is_file(),
            is_list => self.kind == Kind::Attachments,
            is_rich_text => self.is_rich_text(),
            is_boolean => self.kind == Kind::Boolean,
            is_time => matches!(self.kind, Kind::DateTime | Kind::Date | Kind::Time),
            is_shown => self.is_editable() && self.kind != Kind::Digest,
            inputs => pairs(self.inputs()),
            form => pairs(self.form(record)),
            json => pairs(self.json(record)),
            steps => self.steps(record),
        }
    }
}

/// Each field can be there only once.
pub(super) fn parse_all(specs: &[String]) -> Result<Vec<Field>> {
    let mut fields: Vec<Field> = Vec::new();
    for spec in specs {
        let field = Field::parse(spec)?;
        if fields.iter().any(|other| other.name == field.name || other.column() == field.column()) {
            return Err(Error::msg(format!("there are two fields with the name {:?}", field.name)));
        }
        fields.push(field);
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(spec: &str) -> Field {
        Field::parse(spec).unwrap()
    }

    #[test]
    fn columns() {
        for (spec, line) in [
            ("title", "t.string(\"title\");"),
            ("title:string!", "t.string(\"title\").not_null();"),
            ("title:string{40}!:uniq", "t.string(\"title\").limit(40).not_null().unique();"),
            ("slug:uniq", "t.string(\"slug\").unique();"),
            ("price:decimal{10,2}", "t.decimal(\"price\").precision(10, 2);"),
            ("price:decimal{8.3}:index", "t.decimal(\"price\").precision(8, 3).index();"),
            ("done:boolean", "t.boolean(\"done\").not_null().default(false);"),
            ("user:references", "t.references(\"user\").not_null();"),
            ("user:belongs_to:uniq", "t.references(\"user\").not_null().unique();"),
            ("owner:references{polymorphic}", "t.references(\"owner\").polymorphic().not_null();"),
            ("owner:references{user,team}:uniq", "t.references(\"owner\").polymorphic().not_null().unique();"),
            ("author:references{user}", "t.references(\"author\").foreign_key(\"users\").not_null();"),
            ("user:references{users}", "t.references(\"user\").not_null();"),
            ("password:digest", "t.string(\"password_digest\").not_null();"),
            ("auth:token", "t.string(\"auth\").not_null().unique();"),
        ] {
            assert_eq!(field(spec).table_line().as_deref(), Some(line), "{spec}");
        }
        assert!(["photos:attachments", "body:rich_text!"].iter().all(|spec| field(spec).table_line().is_none()));
        assert_eq!(field("price:decimal{10,2}").column_type(), "ColumnType::Decimal(Some((10, 2)))");
    }

    #[test]
    fn declarations() {
        for (spec, lines) in [
            ("title:string", vec!["pub title: String,"]),
            ("title:string{40}!:uniq", vec!["#[validates(presence, length(max = 40), uniqueness)]", "pub title: String,"]),
            ("type:string", vec!["pub r#type: String,"]),
            ("email:email", vec!["#[validates(email, allow_blank)]", "pub email: String,"]),
            ("due_on:date!", vec!["#[validates(presence)]", "pub due_on: Option<NaiveDate>,"]),
            ("user:references", vec!["pub user_id: i64,", "pub user: BelongsTo<User>,"]),
            ("author:references{user}", vec!["pub author_id: i64,", "pub author: BelongsTo<User>,"]),
            ("owner:references{polymorphic}", vec!["pub owner_type: String,", "pub owner_id: i64,"]),
            (
                "owner:references{users.Team}:uniq",
                vec![
                    "pub owner_type: String,",
                    "#[validates(uniqueness(scope = \"owner_type\"))]",
                    "pub owner_id: i64,",
                    "#[belongs_to(polymorphic)]",
                    "pub owner: BelongsTo<Owner>,",
                ],
            ),
            ("cover:attachment", vec!["pub cover: HasOneAttached,"]),
            ("body:rich_text", vec!["pub body: HasRichText,"]),
            ("body:rich_text!", vec!["#[validates(presence)]", "pub body: HasRichText,"]),
            ("data:json", vec!["pub data: serde_json::Value,"]),
        ] {
            assert_eq!(field(spec).declaration(), lines, "{spec}");
        }
    }

    #[test]
    fn references_to_several_models() {
        let mut owner = field("owner:references{user,team}");
        assert_eq!((owner.parents(), owner.choice().as_deref()), (vec!["user", "team"], Some("Owner")));
        assert_eq!(owner.fixture("two"), ["owner: two (User)"]);
        let inputs = owner.inputs().into_iter().map(|(_, code)| code).collect::<Vec<_>>();
        assert_eq!(inputs, ["f.select(\"owner_type\", [\"User\", \"Team\"])", "f.number_field(\"owner_id\")"]);
        owner.key = Key::Text;
        assert!(owner.declaration().contains(&"pub owner_id: String,".to_string()));
        assert!(owner.column_options().starts_with(".polymorphic().of_type(ColumnType::String(None))"));
        let anything = field("owner:references{polymorphic}");
        assert!(anything.parents().is_empty() && anything.choice().is_none());
    }

    #[test]
    fn mistakes() {
        for (spec, problem) in [
            ("title:sting", "did you mean string?"),
            ("title:string:unqi", "but not \"unqi\""),
            ("title:string{x}", "\"x\" doesn't fit"),
            ("price:decimal{10}", "two numbers"),
            ("price:decimal{10", "no `}`"),
            ("owner:references{user,users}", "User is there twice"),
            ("owner:references{10}", "can't be a name"),
            ("title:string{user}", "references{user,team}"),
            ("id:integer", "has this one already"),
            ("pin:digest", "only `password:digest`"),
            ("cover:attachment!", "files have no column"),
            ("body:rich_text:uniq", "have no column"),
            ("9lives", "can't be a name"),
        ] {
            let error = Field::parse(spec).unwrap_err().to_string();
            assert!(error.contains(problem), "{spec}: {error}");
        }
        let twice = ["user:references".to_string(), "user_id:integer".into()];
        assert!(parse_all(&twice).is_err());
    }
}
