//! `#[validates(...)]`

use crate::attributes as attr;
use crate::model::{Field, Model};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::meta::ParseNestedMeta;
use syn::{Expr, ExprLit, Ident, Lit, LitStr, Result};

/// The content of one `#[validates(...)]`: validations and when they run.
#[derive(Default)]
pub struct Validations {
    rules: Vec<Rule>,
    on: Vec<String>,
    /// Methods that have to return this value.
    conditions: Vec<(Ident, bool)>,
    allow_blank: bool,
}

struct Rule {
    kind: Kind,
    message: Option<String>,
}

enum Kind {
    Presence,
    Absence,
    Acceptance,
    Confirmation,
    Email,
    Length { min: Option<usize>, max: Option<usize>, is: Option<usize> },
    Numericality { limits: Vec<(&'static str, f64)>, flags: Vec<&'static str> },
    Comparison(Vec<(&'static str, Expr)>),
    Format(String),
    Inclusion(Vec<String>),
    Exclusion(Vec<String>),
    Uniqueness { scope: Vec<String>, case_sensitive: bool },
    ContentType(Vec<String>),
    Size { min: Option<u64>, max: Option<u64> },
}

const COMPARISONS: [&str; 6] = ["greater_than", "greater_than_or_equal_to", "less_than", "less_than_or_equal_to", "equal_to", "other_than"];

fn known(names: &[&'static str], name: &str) -> Option<&'static str> {
    names.iter().find(|n| **n == name).copied()
}

impl Rule {
    fn parse(meta: &ParseNestedMeta) -> Result<Rule> {
        let mut message = None;
        // Every validation has a `message`; `read` is asked about the other options.
        let mut options = |expected: &str, read: &mut dyn FnMut(&str, &ParseNestedMeta) -> Result<bool>| {
            attr::options(meta, |meta| {
                let name = attr::name(&meta);
                if name == "message" {
                    message = Some(attr::string(&meta)?);
                } else if !read(&name, &meta)? {
                    return Err(attr::unknown(&meta, &format!("{expected}message")));
                }
                Ok(())
            })
        };
        let kind = match attr::name(meta).as_str() {
            simple @ ("presence" | "absence" | "acceptance" | "confirmation" | "email") => {
                options("", &mut |_, _| Ok(false))?;
                match simple {
                    "presence" => Kind::Presence,
                    "absence" => Kind::Absence,
                    "acceptance" => Kind::Acceptance,
                    "confirmation" => Kind::Confirmation,
                    _ => Kind::Email,
                }
            }
            "length" => {
                let (mut min, mut max, mut is) = (None, None, None);
                options("min, max, is or ", &mut |name, meta| {
                    match name {
                        "min" | "minimum" => min = Some(attr::integer(meta)?),
                        "max" | "maximum" => max = Some(attr::integer(meta)?),
                        "is" => is = Some(attr::integer(meta)?),
                        _ => return Ok(false),
                    }
                    Ok(true)
                })?;
                Kind::Length { min, max, is }
            }
            "numericality" => {
                let (mut limits, mut flags) = (Vec::new(), Vec::new());
                options("only_integer, odd, even, greater_than, ... or ", &mut |name, meta| {
                    if let Some(flag) = known(&["only_integer", "odd", "even"], name) {
                        flags.push(flag);
                    } else if let Some(limit) = known(&COMPARISONS, name) {
                        limits.push((limit, attr::number(meta)?));
                    } else {
                        return Ok(false);
                    }
                    Ok(true)
                })?;
                Kind::Numericality { limits, flags }
            }
            "comparison" => {
                let mut limits = Vec::new();
                options("greater_than, less_than_or_equal_to, ... or ", &mut |name, meta| {
                    let Some(limit) = known(&COMPARISONS, name) else { return Ok(false) };
                    limits.push((limit, meta.value()?.parse()?));
                    Ok(true)
                })?;
                if limits.is_empty() {
                    return Err(meta.error("compare with what? For example `comparison(greater_than = \"starts_at\")`"));
                }
                Kind::Comparison(limits)
            }
            "format" => {
                let mut pattern = None;
                options("with or ", &mut |name, meta| {
                    if name != "with" {
                        return Ok(false);
                    }
                    let literal: LitStr = meta.value()?.parse()?;
                    if let Err(message) = check_pattern(&literal.value()) {
                        return attr::error(literal.span(), message);
                    }
                    pattern = Some(literal.value());
                    Ok(true)
                })?;
                Kind::Format(pattern.ok_or_else(|| meta.error("`format` needs a pattern: `format(with = \"^[a-z]+$\")`"))?)
            }
            set @ ("inclusion" | "exclusion") => {
                let mut values = None;
                options("in or ", &mut |name, meta| {
                    if name != "in" && name != "within" {
                        return Ok(false);
                    }
                    values = Some(attr::list(meta)?);
                    Ok(true)
                })?;
                let values = values.ok_or_else(|| meta.error(format!("`{set}` needs a list: `{set}(in = [\"a\", \"b\"])`")))?;
                if set == "inclusion" { Kind::Inclusion(values) } else { Kind::Exclusion(values) }
            }
            "uniqueness" => {
                let (mut scope, mut case_sensitive) = (Vec::new(), true);
                options("scope, case_sensitive or ", &mut |name, meta| {
                    match name {
                        "scope" => scope = attr::list(meta)?,
                        "case_sensitive" => case_sensitive = attr::boolean(meta)?,
                        _ => return Ok(false),
                    }
                    Ok(true)
                })?;
                Kind::Uniqueness { scope, case_sensitive }
            }
            "content_type" => {
                let mut types = None;
                options("in or ", &mut |name, meta| {
                    if name != "in" && name != "with" {
                        return Ok(false);
                    }
                    let list = attr::list(meta)?;
                    if let Some(other) = list.iter().find(|kind| kind.split('/').filter(|part| !part.is_empty()).count() != 2) {
                        return Err(meta.error(format!("{other:?} is no content type, those look like \"image/png\" or \"image/*\"")));
                    }
                    types = Some(list);
                    Ok(true)
                })?;
                Kind::ContentType(types.ok_or_else(|| meta.error("`content_type` needs a list: `content_type(in = [\"image/*\"])`"))?)
            }
            "size" => {
                let (mut min, mut max) = (None, None);
                options("min, max or ", &mut |name, meta| {
                    match name {
                        "min" | "minimum" => min = Some(attr::bytes(meta)?),
                        "max" | "maximum" => max = Some(attr::bytes(meta)?),
                        _ => return Ok(false),
                    }
                    Ok(true)
                })?;
                if min.is_none() && max.is_none() {
                    return Err(meta.error("`size` needs a limit: `size(max = \"5 MB\")`"));
                }
                Kind::Size { min, max }
            }
            other => return Err(meta.error(format!("unknown validation `{other}`"))),
        };
        Ok(Rule { kind, message })
    }

    /// The code that adds errors for the field's `value`; nothing for `uniqueness`.
    fn check(&self, model: &Model, field: &Field) -> Result<TokenStream> {
        let v = quote!(::noolara::record::validations);
        let name = &field.name;
        let message = attr::option(&self.message);
        Ok(match &self.kind {
            Kind::Presence => quote!(#v::presence(errors, #name, value, #message);),
            Kind::Absence => quote!(#v::absence(errors, #name, value, #message);),
            Kind::Acceptance => quote!(#v::acceptance(errors, #name, value, #message);),
            Kind::Confirmation => {
                let confirmation = format_ident!("{}_confirmation", field.name);
                if !model.fields.iter().any(|f| f.ident == confirmation) {
                    let message = format!("`confirmation` needs a field `{confirmation}`, usually with #[model(attribute)]");
                    return attr::error(field.ident.span(), message);
                }
                quote!(#v::confirmation(errors, #name, value, &self.#confirmation, #message);)
            }
            Kind::Email => check_format(name, quote!(#v::EMAIL_REGEX), message),
            Kind::Format(pattern) => check_format(name, quote!(#pattern), message),
            Kind::Length { min, max, is } => {
                let (min, max, is) = (attr::option(min), attr::option(max), attr::option(is));
                quote!(#v::length(errors, #name, value, &#v::LengthOptions { min: #min, max: #max, is: #is, message: #message });)
            }
            Kind::Numericality { limits, flags } => {
                let limits = limits.iter().map(|(name, limit)| {
                    let name = format_ident!("{name}");
                    quote!(#name: ::core::option::Option::Some(#limit),)
                });
                let flags = flags.iter().map(|flag| {
                    let flag = format_ident!("{flag}");
                    quote!(#flag: true,)
                });
                quote! {
                    #v::numericality(errors, #name, value, &#v::NumericalityOptions {
                        #(#limits)* #(#flags)* message: #message, ..::core::default::Default::default()
                    });
                }
            }
            Kind::Comparison(limits) => {
                let checks = limits.iter().map(|(kind, other)| {
                    let other = match other {
                        Expr::Lit(ExprLit { lit: Lit::Str(name), .. }) => {
                            let Some(other) = model.fields.iter().find(|f| f.name == name.value()) else {
                                return attr::error(name.span(), format!("{} has no field `{}`", model.name, name.value()));
                            };
                            let other = &other.ident;
                            quote!(&self.#other)
                        }
                        other => quote!(&(#other)),
                    };
                    Ok(quote!(#v::comparison(errors, #name, #kind, value, #other, #message);))
                });
                checks.collect::<Result<TokenStream>>()?
            }
            Kind::Inclusion(values) => quote!(#v::inclusion(errors, #name, value, &[#(#values),*], #message);),
            Kind::Exclusion(values) => quote!(#v::exclusion(errors, #name, value, &[#(#values),*], #message);),
            Kind::ContentType(types) => quote!(#v::content_type(errors, #name, value, &[#(#types),*], #message);),
            Kind::Size { min, max } => {
                let (min, max) = (attr::option(min), attr::option(max));
                quote!(#v::size(errors, #name, value, #min, #max, #message);)
            }
            Kind::Uniqueness { .. } => TokenStream::new(),
        })
    }

    fn uniqueness(&self, model: &Model, field: &Field) -> Result<Option<TokenStream>> {
        let Kind::Uniqueness { scope, case_sensitive } = &self.kind else { return Ok(None) };
        if !field.is_column() {
            return attr::error(field.ident.span(), "only what is in a column can be unique");
        }
        for column in scope {
            if model.column(column).is_none() {
                return attr::error(field.ident.span(), format!("{} has no column `{column}` for the scope", model.name));
            }
        }
        let (name, column, message) = (&field.name, &field.column, attr::option(&self.message));
        Ok(Some(quote! {
            rules.push(::noolara::record::UniquenessRule {
                attribute: #name, column: #column, scope: &[#(#scope),*], case_sensitive: #case_sensitive, message: #message,
            });
        }))
    }
}

impl Validations {
    pub fn parse(attribute: &syn::Attribute) -> Result<Validations> {
        let mut group = Validations::default();
        attribute.parse_nested_meta(|meta| {
            match attr::name(&meta).as_str() {
                "on" => group.on = attr::list(&meta)?,
                "allow_blank" | "allow_nil" => group.allow_blank = true,
                name @ ("if" | "unless") => {
                    let method: LitStr = meta.value()?.parse()?;
                    group.conditions.push((method.parse()?, name == "if"));
                }
                _ => group.rules.push(Rule::parse(&meta)?),
            }
            Ok(())
        })?;
        Ok(group)
    }

    /// Whether the stored files of a field matter, and not just new ones.
    pub fn is_about_all_files(&self) -> bool {
        self.rules.iter().any(|rule| matches!(rule.kind, Kind::Presence | Kind::Absence | Kind::Length { .. }))
    }

    /// Whether case matters, for each `uniqueness`.
    pub fn uniqueness_cases(&self) -> impl Iterator<Item = bool> {
        self.rules.iter().filter_map(|rule| match rule.kind {
            Kind::Uniqueness { case_sensitive, .. } => Some(case_sensitive),
            _ => None,
        })
    }

    /// The code runs only when the conditions of the group hold.
    fn guard(&self, field: &Field, context: TokenStream, code: TokenStream) -> TokenStream {
        let ident = &field.ident;
        let contexts = &self.on;
        let on = (!contexts.is_empty()).then(|| quote!([#(#contexts),*].contains(&#context)));
        let conditions =
            self.conditions.iter().map(|(method, wanted)| if *wanted { quote!(self.#method()) } else { quote!(!self.#method()) });
        let blank = self.allow_blank.then(|| quote!(!::noolara::support::Blank::is_blank(&self.#ident)));
        let all: Vec<TokenStream> = on.into_iter().chain(conditions).chain(blank).collect();
        if all.is_empty() { quote!({ #code }) } else { quote!(if #(#all)&&* { #code }) }
    }

    /// The body of `run_declared_validations` for this field.
    pub fn checks(&self, model: &Model, field: &Field) -> Result<TokenStream> {
        let checks = self.rules.iter().map(|rule| rule.check(model, field)).collect::<Result<TokenStream>>()?;
        if checks.is_empty() {
            return Ok(checks);
        }
        let ident = &field.ident;
        Ok(self.guard(field, quote!(errors.context()), quote!(let value = &self.#ident; #checks)))
    }

    /// The body of `uniqueness_rules` for this field.
    pub fn uniqueness(&self, model: &Model, field: &Field) -> Result<TokenStream> {
        let rules = self.rules.iter().filter_map(|rule| rule.uniqueness(model, field).transpose()).collect::<Result<TokenStream>>()?;
        Ok(if rules.is_empty() { rules } else { self.guard(field, quote!(context), rules) })
    }
}

fn check_format(name: &str, pattern: TokenStream, message: TokenStream) -> TokenStream {
    quote! {{
        static PATTERN: ::std::sync::OnceLock<::noolara::regex::Regex> = ::std::sync::OnceLock::new();
        let pattern = PATTERN.get_or_init(|| ::noolara::regex::Regex::new(#pattern).expect("a valid pattern in #[validates]"));
        ::noolara::record::validations::format(errors, #name, value, pattern, #message);
    }}
}

/// Catch the most common mistake in a pattern at compile time.
fn check_pattern(pattern: &str) -> core::result::Result<(), &'static str> {
    let (mut depth, mut escaped, mut in_class) = (0, false, false);
    for c in pattern.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            ']' => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '(' => depth += 1,
            ')' if depth == 0 => return Err("this `)` closes nothing"),
            ')' => depth -= 1,
            _ => {}
        }
    }
    if depth > 0 { Err("a `(` is never closed") } else { Ok(()) }
}
