//! What the struct says about the model.

use crate::associations::{self, Association};
use crate::attachments::Attachment;
use crate::attributes as attr;
use crate::rich_texts::is_rich_text;
use crate::validations::Validations;
use proc_macro2::Span;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, Ident, Result, Type, Visibility};

pub struct Model {
    pub ident: Ident,
    pub name: String,
    /// What it's called in the database, if not by its name.
    pub alias: Option<String>,
    /// What the names of its table, partials and translations begin with: `shop`.
    pub namespace: Option<String>,
    pub table: Option<String>,
    pub param_key: Option<String>,
    /// The type column and this model's name in it.
    pub inheritance: Option<(String, String)>,
    /// Its column can be a list. Then there is also a field for each of them.
    pub key: Field,
    /// All other fields, in the order of the struct.
    pub fields: Vec<Field>,
}

pub struct Field {
    pub ident: Ident,
    pub vis: Visibility,
    pub ty: Type,
    /// The name without `r#`.
    pub name: String,
    pub column: String,
    pub kind: Kind,
    pub readonly: bool,
    pub protected: bool,
    pub secure_token: Option<usize>,
    pub normalizers: Vec<syn::Expr>,
    pub blank_to_none: bool,
    /// Whether the encryption is deterministic.
    pub encrypted: Option<bool>,
    pub validations: Vec<Validations>,
}

pub enum Kind {
    Column,
    Virtual,
    Skip,
    Association(Box<Association>),
    Attachment(Attachment),
    RichText,
}

impl Field {
    pub fn is_column(&self) -> bool {
        matches!(self.kind, Kind::Column)
    }

    pub fn is_virtual(&self) -> bool {
        matches!(self.kind, Kind::Virtual)
    }

    pub fn is_normalized(&self) -> bool {
        self.blank_to_none || !self.normalizers.is_empty()
    }

    fn parse(field: &syn::Field) -> Result<(Field, bool)> {
        let ident = field.ident.clone().expect("fields have names");
        let name = ident.to_string().trim_start_matches("r#").to_string();
        let mut parsed = Field {
            ident,
            vis: field.vis.clone(),
            ty: field.ty.clone(),
            column: name.clone(),
            name,
            kind: Kind::Column,
            readonly: false,
            protected: false,
            secure_token: None,
            normalizers: Vec::new(),
            blank_to_none: false,
            encrypted: None,
            validations: Vec::new(),
        };
        let mut primary_key = false;
        for attribute in &field.attrs {
            let path = attribute.path();
            if path.is_ident("model") {
                attribute.parse_nested_meta(|meta| {
                    match attr::name(&meta).as_str() {
                        "primary_key" => {
                            primary_key = true;
                            if meta.input.peek(syn::Token![=]) {
                                parsed.column = attr::columns(&meta)?;
                            }
                        }
                        "column" => parsed.column = attr::string(&meta)?,
                        "skip" => parsed.kind = Kind::Skip,
                        "attribute" | "virtual_attribute" => parsed.kind = Kind::Virtual,
                        "readonly" => parsed.readonly = true,
                        "protected" => parsed.protected = true,
                        _ => return Err(attr::unknown(&meta, "primary_key, column, attribute, skip, readonly or protected")),
                    }
                    Ok(())
                })?;
            } else if path.is_ident("validates") {
                parsed.validations.push(Validations::parse(attribute)?);
            } else if path.is_ident("normalizes") {
                parsed.parse_normalizers(attribute)?;
            } else if path.is_ident("encrypts") {
                let mut is_deterministic = false;
                attr::attribute(attribute, |meta| match attr::name(&meta).as_str() {
                    "deterministic" => {
                        is_deterministic = !meta.input.peek(syn::Token![=]) || attr::boolean(&meta)?;
                        Ok(())
                    }
                    _ => Err(attr::unknown(&meta, "deterministic")),
                })?;
                parsed.encrypted = Some(is_deterministic);
            } else if path.is_ident("secure_token") {
                let mut length = 24;
                attr::attribute(attribute, |meta| match attr::name(&meta).as_str() {
                    "length" => {
                        length = attr::integer(&meta)?;
                        if length < 16 { Err(meta.error("a token needs at least 16 characters to be secure")) } else { Ok(()) }
                    }
                    _ => Err(attr::unknown(&meta, "length")),
                })?;
                parsed.secure_token = Some(length);
            }
        }
        if !matches!(parsed.kind, Kind::Skip) {
            if let Some(association) = Association::parse(field)? {
                parsed.kind = Kind::Association(Box::new(association));
            } else if let Some(attachment) = Attachment::parse(field)? {
                parsed.kind = Kind::Attachment(attachment);
            } else if is_rich_text(&field.ty) {
                parsed.kind = Kind::RichText;
            }
        }
        Ok((parsed, primary_key))
    }

    /// Refuse what an encrypted column can't do.
    fn check_encryption(&self) -> Result<()> {
        let Some(is_deterministic) = self.encrypted else { return Ok(()) };
        let uniqueness = || self.validations.iter().flat_map(Validations::uniqueness_cases);
        if matches!(self.kind, Kind::RichText) {
            return match is_deterministic {
                true => attr::error(self.ident.span(), "nobody searches for a whole text, so #[encrypts] is enough"),
                false => Ok(()),
            };
        }
        if !self.is_column() {
            return attr::error(self.ident.span(), "#[encrypts] is for fields with a column");
        }
        if !is_deterministic && uniqueness().next().is_some() {
            return attr::error(self.ident.span(), "only what is encrypted deterministically can be unique: #[encrypts(deterministic)]");
        }
        if uniqueness().any(|is_case_sensitive| !is_case_sensitive) {
            let message = "the case can't be ignored in what is encrypted; #[normalizes(downcase)] makes it the same";
            return attr::error(self.ident.span(), message);
        }
        Ok(())
    }

    fn parse_normalizers(&mut self, attribute: &syn::Attribute) -> Result<()> {
        attribute.parse_nested_meta(|meta| {
            let built_in: syn::Expr = match attr::name(&meta).as_str() {
                "strip" => syn::parse_quote!(|text: &str| text.trim().to_string()),
                "squish" => syn::parse_quote!(|text: &str| ::noolara::support::StringExt::squish(&text)),
                "downcase" => syn::parse_quote!(|text: &str| text.to_lowercase()),
                "upcase" => syn::parse_quote!(|text: &str| text.to_uppercase()),
                "with" => meta.value()?.parse()?,
                "blank_to_none" => {
                    self.blank_to_none = true;
                    return Ok(());
                }
                _ => return Err(attr::unknown(&meta, "strip, squish, downcase, upcase, blank_to_none or with")),
            };
            self.normalizers.push(built_in);
            Ok(())
        })
    }
}

/// `help_desk` is `HelpDesk`, and `shop/admin` is `Shop::Admin`.
fn module_name(namespace: &str) -> String {
    let capitalized = |word: &str| {
        let mut letters = word.chars();
        letters.next().into_iter().flat_map(char::to_uppercase).chain(letters).collect::<String>()
    };
    let camelize = |part: &str| part.split('_').filter(|word| !word.is_empty()).map(capitalized).collect::<String>();
    namespace.split('/').map(camelize).collect::<Vec<_>>().join("::")
}

impl Model {
    pub fn parse(input: &DeriveInput) -> Result<Model> {
        if !input.generics.params.is_empty() {
            return attr::error(input.generics.span(), "a model can't be generic");
        }
        let fields = match &input.data {
            Data::Struct(syn::DataStruct { fields: Fields::Named(fields), .. }) => &fields.named,
            _ => return attr::error(input.ident.span(), "a model must be a struct with named fields"),
        };
        let (mut alias, mut namespace, mut table, mut param_key, mut sti, mut type_column) = (None, None, None, None, None, None);
        for attribute in input.attrs.iter().filter(|a| a.path().is_ident("model")) {
            attribute.parse_nested_meta(|meta| {
                match attr::name(&meta).as_str() {
                    "name" => alias = Some(attr::string(&meta)?),
                    "namespace" => namespace = Some(Self::namespace(&meta)?),
                    "table" | "table_name" => table = Some(attr::string(&meta)?),
                    "param_key" => param_key = Some(attr::string(&meta)?),
                    "sti" => sti = Some((attr::string(&meta)?, meta.path.span())),
                    "type_column" => type_column = Some(attr::string(&meta)?),
                    _ => return Err(attr::unknown(&meta, "name, namespace, table, param_key, sti or type_column")),
                }
                Ok(())
            })?;
        }

        let mut key: Option<(Field, bool)> = None;
        let mut others = Vec::new();
        let mut errors: Option<syn::Error> = None;
        for field in fields {
            match Field::parse(field) {
                Ok((field, marked)) => match &key {
                    Some((_, true)) if marked => return attr::error(field.ident.span(), "there is another primary key already"),
                    _ if marked || (field.name == "id" && field.is_column() && key.is_none()) => {
                        others.extend(key.replace((field, marked)).map(|(field, _)| field));
                    }
                    _ => others.push(field),
                },
                Err(e) => match &mut errors {
                    Some(errors) => errors.combine(e),
                    None => errors = Some(e),
                },
            }
        }
        if let Some(errors) = errors {
            return Err(errors);
        }
        let Some((key, _)) = key else {
            return attr::error(input.ident.span(), "a model needs a primary key: `id: Id`, or a field with #[model(primary_key)]");
        };
        let inheritance = match sti {
            Some((name, span)) => Some((Self::type_column(&others, type_column, span)?, name)),
            None => None,
        };
        let name = input.ident.to_string();
        let alias = alias.or_else(|| Some(format!("{}::{name}", module_name(namespace.as_ref()?))));
        let model = Model { ident: input.ident.clone(), name, alias, namespace, table, param_key, inheritance, key, fields: others };
        model.check()?;
        Ok(model)
    }

    fn namespace(meta: &syn::meta::ParseNestedMeta) -> Result<String> {
        let namespace = attr::string(meta)?;
        let is_name = |part: &str| {
            let is_allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
            part.starts_with(|c: char| c.is_ascii_lowercase()) && part.chars().all(is_allowed)
        };
        match namespace.split('/').all(is_name) {
            true => Ok(namespace),
            false => Err(meta.error("a namespace is written like `shop` or `help_desk`")),
        }
    }

    fn type_column(fields: &[Field], column: Option<String>, span: Span) -> Result<String> {
        let column = column.unwrap_or_else(|| "type".into());
        match fields.iter().any(|f| f.is_column() && f.column == column) {
            true => Ok(column),
            false if column == "type" => attr::error(span, "a table shared by several models needs a field `r#type: String`"),
            false => attr::error(span, format!("there is no field for the column `{column}`")),
        }
    }

    /// What other tables call it that refer to several models.
    pub fn stored_name(&self) -> &String {
        self.alias.as_ref().unwrap_or(&self.name)
    }

    pub fn columns(&self) -> impl Iterator<Item = &Field> {
        self.fields.iter().filter(|f| f.is_column())
    }

    pub fn column(&self, column: &str) -> Option<&Field> {
        self.columns().find(|f| f.column == column)
    }

    /// The fields for the columns of a key that has several; nothing if it has only one.
    pub fn key_parts(&self) -> Vec<&Field> {
        match attr::each_column(&self.key.column).count() {
            1 => Vec::new(),
            _ => attr::each_column(&self.key.column).filter_map(|column| self.column(column)).collect(),
        }
    }

    /// Virtual fields such as `password`, with their column `password_digest`.
    pub fn passwords(&self) -> impl Iterator<Item = (&Field, &Field)> {
        self.fields.iter().filter(|f| f.is_virtual()).filter_map(|f| Some((f, self.column(&format!("{}_digest", f.name))?)))
    }

    pub fn associations(&self) -> impl Iterator<Item = (&Field, &Association)> {
        self.fields.iter().filter_map(|f| match &f.kind {
            Kind::Association(association) => Some((f, &**association)),
            _ => None,
        })
    }

    /// Whether the number of an association's records is kept in this column. It belongs to the
    /// other side, so saving this model must not write it.
    pub fn is_counter(&self, field: &Field) -> bool {
        field.column.strip_suffix("_count").is_some_and(|name| self.associations().any(|(f, a)| f.name == name && a.is_many()))
    }

    fn check(&self) -> Result<()> {
        if let Some(encrypted) = self.key_parts().into_iter().chain([&self.key]).find(|field| field.encrypted.is_some()) {
            return attr::error(encrypted.ident.span(), "records are found by their key, so it can't be encrypted");
        }
        self.check_key_parts()?;
        for field in &self.fields {
            field.check_encryption()?;
            let text_only = [("normalizes", field.is_normalized()), ("secure_token", field.secure_token.is_some())];
            if let Some((name, _)) = text_only.iter().find(|(_, used)| *used && !field.is_column() && !field.is_virtual()) {
                return attr::error(field.ident.span(), format!("#[{name}] is for fields that hold text"));
            }
        }
        for (field, association) in self.associations() {
            association.check_keys(self, field)?;
            let parent_key = association.parent_key(field);
            if let Some(foreign_key) = parent_key.iter().flat_map(|key| attr::each_column(key)).find(|key| self.column(key).is_none()) {
                let field_of = match parent_key.as_ref().is_some_and(|key| attr::each_column(key).count() > 1) {
                    true => format!("`{foreign_key}` for this part of it (an `Option` if there may be none)"),
                    false => format!("`{foreign_key}: i64` (or `Option<i64>` if there may be none)"),
                };
                return attr::error(field.ident.span(), format!("`{}` needs the foreign key as well: a field {field_of}", field.name));
            }
            if let Some(type_column) = association.parent_type(field)
                && self.column(&type_column).is_none()
            {
                let message = format!(
                    "`{}` needs the name of the model as well: a field `{type_column}: String` (or `Option<String>` if there may be none)",
                    field.name
                );
                return attr::error(field.ident.span(), message);
            }
        }
        Ok(())
    }

    fn check_key_parts(&self) -> Result<()> {
        let columns: Vec<&str> = attr::each_column(&self.key.column).collect();
        if columns.len() == 1 {
            return Ok(());
        }
        let span = self.key.ident.span();
        if let Some(missing) = columns.iter().find(|column| self.column(column).is_none()) {
            return attr::error(span, format!("each column of the key needs a field as well, but there is none for `{missing}`"));
        }
        if let Some(twice) = columns.iter().enumerate().find_map(|(i, column)| columns[..i].contains(column).then_some(column)) {
            return attr::error(span, format!("`{twice}` is in this key twice"));
        }
        if associations::is_option(&self.key.ty) {
            let message = "a key of several columns has a type such as `Id<(i64, String)>`; an `Option` doesn't know what it was before one of them was changed";
            return attr::error(self.key.ty.span(), message);
        }
        Ok(())
    }
}
