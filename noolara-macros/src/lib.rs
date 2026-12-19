//! Derive macros for noolara.
//!
//! `#[derive(Model)]` implements `noolara::record::ModelSchema` for a struct with
//! named fields. The struct needs an `id: Option<i64>` field (or a field marked
//! `#[model(primary_key)]`).
//!
//! Struct attributes:
//! * `#[model(table = "people")]` – override the table name (default: `tableize(StructName)`).
//!
//! Field attributes:
//! * `#[model(primary_key)]` – the primary key field (default: `id`).
//! * `#[model(skip)]` – not persisted and not assignable (e.g. preloaded associations).
//! * `#[model(attribute)]` – a virtual attribute: not persisted, but assignable from params.
//! * `#[validates(...)]` – declarative validations: `presence`, `absence`,
//!   `length(min = 1, max = 10, is = 5)`, `numericality(greater_than = 0, only_integer, ...)`,
//!   `format(with = "regex")`, `email`, `inclusion(in = ["a", "b"])`, `exclusion(in = [...])`,
//!   `acceptance`, `confirmation`, `uniqueness(scope = ["user_id"], case_sensitive = false)`,
//!   plus the modifier `allow_blank`. Every validator accepts `message = "..."`.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Expr, ExprLit, Fields, Ident, Lit, LitStr, UnOp, parse_macro_input};

#[proc_macro_derive(Model, attributes(model, validates))]
pub fn derive_model(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand(input) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

#[derive(Default)]
struct LengthSpec {
    min: Option<usize>,
    max: Option<usize>,
    is: Option<usize>,
    message: Option<String>,
}

#[derive(Default)]
struct NumSpec {
    only_integer: bool,
    gt: Option<f64>,
    gte: Option<f64>,
    lt: Option<f64>,
    lte: Option<f64>,
    eq: Option<f64>,
    ne: Option<f64>,
    odd: bool,
    even: bool,
    message: Option<String>,
}

enum Validation {
    Presence(Option<String>),
    Absence(Option<String>),
    Length(LengthSpec),
    Numericality(NumSpec),
    Format(String, Option<String>),
    Email(Option<String>),
    Inclusion(Vec<String>, Option<String>),
    Exclusion(Vec<String>, Option<String>),
    Acceptance(Option<String>),
    Confirmation(Option<String>),
    Uniqueness { scope: Vec<String>, case_sensitive: bool, message: Option<String> },
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Column,
    Skip,
    Virtual,
}

struct FieldInfo {
    ident: Ident,
    name: String,
    kind: Kind,
    primary_key: bool,
    validations: Vec<Validation>,
    allow_blank: bool,
}

fn expr_f64(e: &Expr) -> syn::Result<f64> {
    match e {
        Expr::Lit(ExprLit { lit: Lit::Int(i), .. }) => i.base10_parse::<f64>(),
        Expr::Lit(ExprLit { lit: Lit::Float(f), .. }) => f.base10_parse::<f64>(),
        Expr::Unary(u) if matches!(u.op, UnOp::Neg(_)) => Ok(-expr_f64(&u.expr)?),
        other => Err(syn::Error::new(other.span(), "expected a number literal")),
    }
}

fn expr_usize(e: &Expr) -> syn::Result<usize> {
    match e {
        Expr::Lit(ExprLit { lit: Lit::Int(i), .. }) => i.base10_parse::<usize>(),
        other => Err(syn::Error::new(other.span(), "expected an integer literal")),
    }
}

fn expr_list(e: &Expr) -> syn::Result<Vec<String>> {
    let Expr::Array(arr) = e else {
        return Err(syn::Error::new(e.span(), "expected a list like [\"a\", \"b\"]"));
    };
    arr.elems
        .iter()
        .map(|el| match el {
            Expr::Lit(ExprLit { lit: Lit::Str(s), .. }) => Ok(s.value()),
            Expr::Lit(ExprLit { lit: Lit::Int(i), .. }) => Ok(i.base10_digits().to_string()),
            Expr::Lit(ExprLit { lit: Lit::Bool(b), .. }) => Ok(b.value.to_string()),
            other => Err(syn::Error::new(other.span(), "expected a string or integer literal")),
        })
        .collect()
}

fn parse_validations(attr: &syn::Attribute, field: &mut FieldInfo) -> syn::Result<()> {
    attr.parse_nested_meta(|meta| {
        let ident = meta.path.get_ident().map(|i| i.to_string()).unwrap_or_default();
        let has_args = meta.input.peek(syn::token::Paren);
        // Parse `name(message = "...")`-style optional message for simple validators.
        let simple_message = |meta: &syn::meta::ParseNestedMeta| -> syn::Result<Option<String>> {
            let mut message = None;
            if meta.input.peek(syn::token::Paren) {
                meta.parse_nested_meta(|m| {
                    if m.path.is_ident("message") {
                        message = Some(m.value()?.parse::<LitStr>()?.value());
                        Ok(())
                    } else {
                        Err(m.error("unknown option (expected `message`)"))
                    }
                })?;
            }
            Ok(message)
        };
        match ident.as_str() {
            "presence" => field.validations.push(Validation::Presence(simple_message(&meta)?)),
            "absence" => field.validations.push(Validation::Absence(simple_message(&meta)?)),
            "email" => field.validations.push(Validation::Email(simple_message(&meta)?)),
            "acceptance" => field.validations.push(Validation::Acceptance(simple_message(&meta)?)),
            "confirmation" => field.validations.push(Validation::Confirmation(simple_message(&meta)?)),
            "allow_blank" | "allow_nil" => field.allow_blank = true,
            "length" => {
                let mut spec = LengthSpec::default();
                meta.parse_nested_meta(|m| {
                    let key = m.path.get_ident().map(|i| i.to_string()).unwrap_or_default();
                    match key.as_str() {
                        "min" | "minimum" => spec.min = Some(expr_usize(&m.value()?.parse()?)?),
                        "max" | "maximum" => spec.max = Some(expr_usize(&m.value()?.parse()?)?),
                        "is" => spec.is = Some(expr_usize(&m.value()?.parse()?)?),
                        "message" => spec.message = Some(m.value()?.parse::<LitStr>()?.value()),
                        _ => return Err(m.error("unknown length option (min, max, is, message)")),
                    }
                    Ok(())
                })?;
                field.validations.push(Validation::Length(spec));
            }
            "numericality" => {
                let mut spec = NumSpec::default();
                if has_args {
                    meta.parse_nested_meta(|m| {
                        let key = m.path.get_ident().map(|i| i.to_string()).unwrap_or_default();
                        match key.as_str() {
                            "only_integer" => spec.only_integer = true,
                            "odd" => spec.odd = true,
                            "even" => spec.even = true,
                            "greater_than" => spec.gt = Some(expr_f64(&m.value()?.parse()?)?),
                            "greater_than_or_equal_to" => spec.gte = Some(expr_f64(&m.value()?.parse()?)?),
                            "less_than" => spec.lt = Some(expr_f64(&m.value()?.parse()?)?),
                            "less_than_or_equal_to" => spec.lte = Some(expr_f64(&m.value()?.parse()?)?),
                            "equal_to" => spec.eq = Some(expr_f64(&m.value()?.parse()?)?),
                            "other_than" => spec.ne = Some(expr_f64(&m.value()?.parse()?)?),
                            "message" => spec.message = Some(m.value()?.parse::<LitStr>()?.value()),
                            _ => return Err(m.error("unknown numericality option")),
                        }
                        Ok(())
                    })?;
                }
                field.validations.push(Validation::Numericality(spec));
            }
            "format" => {
                let mut with = None;
                let mut message = None;
                meta.parse_nested_meta(|m| {
                    if m.path.is_ident("with") {
                        let lit: LitStr = m.value()?.parse()?;
                        if let Err(e) = regex_syntax_check(&lit.value()) {
                            return Err(syn::Error::new(lit.span(), e));
                        }
                        with = Some(lit.value());
                    } else if m.path.is_ident("message") {
                        message = Some(m.value()?.parse::<LitStr>()?.value());
                    } else {
                        return Err(m.error("unknown format option (with, message)"));
                    }
                    Ok(())
                })?;
                let with = with.ok_or_else(|| meta.error("format requires `with = \"regex\"`"))?;
                field.validations.push(Validation::Format(with, message));
            }
            "inclusion" | "exclusion" => {
                let mut list = None;
                let mut message = None;
                meta.parse_nested_meta(|m| {
                    if m.path.is_ident("in") || m.path.is_ident("within") {
                        list = Some(expr_list(&m.value()?.parse()?)?);
                    } else if m.path.is_ident("message") {
                        message = Some(m.value()?.parse::<LitStr>()?.value());
                    } else {
                        return Err(m.error("unknown option (in, message)"));
                    }
                    Ok(())
                })?;
                let list = list.ok_or_else(|| meta.error("requires `in = [...]`"))?;
                if ident == "inclusion" {
                    field.validations.push(Validation::Inclusion(list, message));
                } else {
                    field.validations.push(Validation::Exclusion(list, message));
                }
            }
            "uniqueness" => {
                let mut scope = Vec::new();
                let mut case_sensitive = true;
                let mut message = None;
                if has_args {
                    meta.parse_nested_meta(|m| {
                        if m.path.is_ident("scope") {
                            let e: Expr = m.value()?.parse()?;
                            scope = match &e {
                                Expr::Lit(ExprLit { lit: Lit::Str(s), .. }) => vec![s.value()],
                                _ => expr_list(&e)?,
                            };
                        } else if m.path.is_ident("case_sensitive") {
                            let e: Expr = m.value()?.parse()?;
                            case_sensitive = match e {
                                Expr::Lit(ExprLit { lit: Lit::Bool(b), .. }) => b.value,
                                other => return Err(syn::Error::new(other.span(), "expected true or false")),
                            };
                        } else if m.path.is_ident("message") {
                            message = Some(m.value()?.parse::<LitStr>()?.value());
                        } else {
                            return Err(m.error("unknown uniqueness option (scope, case_sensitive, message)"));
                        }
                        Ok(())
                    })?;
                }
                field.validations.push(Validation::Uniqueness { scope, case_sensitive, message });
            }
            _ => return Err(meta.error(format!("unknown validation `{ident}`"))),
        }
        Ok(())
    })
}

/// Very small sanity check so obviously broken patterns fail at compile time.
fn regex_syntax_check(pattern: &str) -> Result<(), String> {
    let mut depth: i32 = 0;
    let mut escaped = false;
    for c in pattern.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return Err("unbalanced `)` in regex".into());
        }
    }
    if depth != 0 { Err("unbalanced `(` in regex".into()) } else { Ok(()) }
}

fn opt_str(s: &Option<String>) -> TokenStream2 {
    match s {
        Some(v) => quote!(::std::option::Option::Some(#v)),
        None => quote!(::std::option::Option::None),
    }
}

fn opt_usize(v: Option<usize>) -> TokenStream2 {
    match v {
        Some(n) => quote!(::std::option::Option::Some(#n)),
        None => quote!(::std::option::Option::None),
    }
}

fn opt_f64(v: Option<f64>) -> TokenStream2 {
    match v {
        Some(n) => quote!(::std::option::Option::Some(#n)),
        None => quote!(::std::option::Option::None),
    }
}

fn format_check(vpath: &TokenStream2, attr: &str, pat: TokenStream2, message: &Option<String>) -> TokenStream2 {
    let m = opt_str(message);
    quote! {{
        static __RE: ::std::sync::OnceLock<::noolara::regex::Regex> = ::std::sync::OnceLock::new();
        let __re = __RE.get_or_init(|| ::noolara::regex::Regex::new(#pat).expect("invalid regex in #[validates]"));
        #vpath::format(errors, #attr, __v, __re, #m);
    }}
}

fn expand(input: DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(input.generics.span(), "#[derive(Model)] does not support generic structs"));
    }
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(input.span(), "#[derive(Model)] only supports structs"));
    };
    let Fields::Named(named) = &data.fields else {
        return Err(syn::Error::new(input.span(), "#[derive(Model)] requires named fields"));
    };

    let mut table: Option<String> = None;
    for attr in &input.attrs {
        if attr.path().is_ident("model") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("table") || meta.path.is_ident("table_name") {
                    table = Some(meta.value()?.parse::<LitStr>()?.value());
                    Ok(())
                } else {
                    Err(meta.error("unknown model option (expected `table`)"))
                }
            })?;
        }
    }

    let mut fields = Vec::new();
    for f in &named.named {
        let ident = f.ident.clone().expect("named field");
        let mut info = FieldInfo {
            name: ident.to_string().trim_start_matches("r#").to_string(),
            ident,
            kind: Kind::Column,
            primary_key: false,
            validations: Vec::new(),
            allow_blank: false,
        };
        for attr in &f.attrs {
            if attr.path().is_ident("model") {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("skip") {
                        info.kind = Kind::Skip;
                    } else if meta.path.is_ident("attribute") || meta.path.is_ident("virtual_attribute") {
                        info.kind = Kind::Virtual;
                    } else if meta.path.is_ident("primary_key") {
                        info.primary_key = true;
                    } else {
                        return Err(meta.error("unknown field option (skip, attribute, primary_key)"));
                    }
                    Ok(())
                })?;
            } else if attr.path().is_ident("validates") {
                parse_validations(attr, &mut info)?;
            }
        }
        fields.push(info);
    }

    let pk_index = fields
        .iter()
        .position(|f| f.primary_key)
        .or_else(|| fields.iter().position(|f| f.name == "id" && f.kind == Kind::Column))
        .ok_or_else(|| syn::Error::new(input.span(), "a Model needs an `id: Option<i64>` field (or #[model(primary_key)])"))?;
    let pk_ident = fields[pk_index].ident.clone();
    let pk_name = fields[pk_index].name.clone();

    let name_str = name.to_string();
    let table_expr = match &table {
        Some(t) => quote!(#t.to_string()),
        None => quote!(::noolara::support::inflector::tableize(#name_str)),
    };

    let columns: Vec<&FieldInfo> = fields.iter().enumerate().filter(|(i, f)| *i != pk_index && f.kind == Kind::Column).map(|(_, f)| f).collect();
    let col_names: Vec<&str> = columns.iter().map(|f| f.name.as_str()).collect();
    let col_idents: Vec<&Ident> = columns.iter().map(|f| &f.ident).collect();

    let other_inits: Vec<TokenStream2> = fields
        .iter()
        .enumerate()
        .filter(|(i, f)| *i != pk_index && f.kind != Kind::Column)
        .map(|(_, f)| {
            let id = &f.ident;
            quote!(#id: ::std::default::Default::default())
        })
        .collect();

    let has_field = |n: &str| fields.iter().any(|f| f.name == n && f.kind == Kind::Column);
    let has_virtual = |n: &str| fields.iter().any(|f| f.name == n && f.kind == Kind::Virtual);
    let has_digest = has_field("password_digest");

    let protected = ["created_at", "updated_at", "password_digest"];
    let assign_arms: Vec<TokenStream2> = fields
        .iter()
        .enumerate()
        .filter(|(i, f)| {
            *i != pk_index
                && f.kind != Kind::Skip
                && !protected.contains(&f.name.as_str())
                && !(has_digest && f.name == "password")
        })
        .map(|(_, f)| {
            let id = &f.ident;
            let n = &f.name;
            quote!(#n => { self.#id = ::noolara::record::cast_param(value)?; ::std::result::Result::Ok(true) })
        })
        .collect();

    let password_arm = if has_digest {
        let set_virtual = if has_virtual("password") {
            quote!(self.password = ::noolara::record::cast_param(value)?;)
        } else {
            quote!()
        };
        quote! {
            "password" => {
                #set_virtual
                if let ::std::option::Option::Some(s) = value.as_str() {
                    if !s.is_empty() {
                        ::noolara::record::HasSecurePassword::set_password(self, s)?;
                    }
                }
                ::std::result::Result::Ok(true)
            }
        }
    } else {
        quote!()
    };

    let secure_password_impl = if has_digest {
        quote! {
            impl ::noolara::record::HasSecurePassword for #name {
                fn password_digest(&self) -> ::std::option::Option<&str> {
                    ::noolara::record::DigestField::get_digest(&self.password_digest)
                }
                fn set_password_digest(&mut self, digest: ::std::string::String) {
                    ::noolara::record::DigestField::set_digest(&mut self.password_digest, digest)
                }
            }
        }
    } else {
        quote!()
    };

    let mut touch = Vec::new();
    if has_field("created_at") {
        touch.push(quote!(if creating { ::noolara::record::TimestampField::set_timestamp(&mut self.created_at, now); }));
    }
    if has_field("updated_at") {
        touch.push(quote!(::noolara::record::TimestampField::set_timestamp(&mut self.updated_at, now);));
    }

    // Validations
    let mut validation_blocks = Vec::new();
    let mut uniqueness = Vec::new();
    for f in &fields {
        if f.validations.is_empty() {
            continue;
        }
        let id = &f.ident;
        let attr = &f.name;
        let mut checks = Vec::new();
        for v in &f.validations {
            let vpath = quote!(::noolara::record::validations);
            checks.push(match v {
                Validation::Presence(m) => {
                    let m = opt_str(m);
                    quote!(#vpath::presence(errors, #attr, __v, #m);)
                }
                Validation::Absence(m) => {
                    let m = opt_str(m);
                    quote!(#vpath::absence(errors, #attr, __v, #m);)
                }
                Validation::Length(s) => {
                    let (min, max, is, m) = (opt_usize(s.min), opt_usize(s.max), opt_usize(s.is), opt_str(&s.message));
                    quote!(#vpath::length(errors, #attr, __v, &#vpath::LengthOptions { min: #min, max: #max, is: #is, message: #m });)
                }
                Validation::Numericality(s) => {
                    let (oi, odd, even) = (s.only_integer, s.odd, s.even);
                    let (gt, gte, lt, lte, eq, ne) = (opt_f64(s.gt), opt_f64(s.gte), opt_f64(s.lt), opt_f64(s.lte), opt_f64(s.eq), opt_f64(s.ne));
                    let m = opt_str(&s.message);
                    quote!(#vpath::numericality(errors, #attr, __v, &#vpath::NumericalityOptions {
                        only_integer: #oi, greater_than: #gt, greater_than_or_equal_to: #gte,
                        less_than: #lt, less_than_or_equal_to: #lte, equal_to: #eq, other_than: #ne,
                        odd: #odd, even: #even, message: #m,
                    });)
                }
                Validation::Format(pattern, m) => format_check(&vpath, attr, quote!(#pattern), m),
                Validation::Email(m) => format_check(&vpath, attr, quote!(#vpath::EMAIL_REGEX), m),
                Validation::Inclusion(list, m) => {
                    let m = opt_str(m);
                    quote!(#vpath::inclusion(errors, #attr, __v, &[#(#list),*], #m);)
                }
                Validation::Exclusion(list, m) => {
                    let m = opt_str(m);
                    quote!(#vpath::exclusion(errors, #attr, __v, &[#(#list),*], #m);)
                }
                Validation::Acceptance(m) => {
                    let m = opt_str(m);
                    quote!(#vpath::acceptance(errors, #attr, __v, #m);)
                }
                Validation::Confirmation(m) => {
                    let conf = format_ident!("{}_confirmation", f.ident);
                    if !fields.iter().any(|x| x.ident == conf) {
                        return Err(syn::Error::new(
                            f.ident.span(),
                            format!("confirmation requires a `{conf}` field (usually #[model(attribute)])"),
                        ));
                    }
                    let m = opt_str(m);
                    quote!(#vpath::confirmation(errors, #attr, __v, &self.#conf, #m);)
                }
                Validation::Uniqueness { scope, case_sensitive, message } => {
                    let m = opt_str(message);
                    uniqueness.push(quote!(::noolara::record::UniquenessRule {
                        column: #attr, scope: &[#(#scope),*], case_sensitive: #case_sensitive, message: #m,
                    }));
                    quote!()
                }
            });
        }
        let allow_blank = f.allow_blank;
        validation_blocks.push(quote! {{
            let __v = &self.#id;
            if !(#allow_blank && ::noolara::support::Blank::is_blank(__v)) {
                #(#checks)*
            }
        }});
    }

    Ok(quote! {
        impl ::noolara::record::ModelSchema for #name {
            fn model_name() -> &'static str { #name_str }

            fn table_name() -> &'static str {
                static TABLE: ::std::sync::OnceLock<::std::string::String> = ::std::sync::OnceLock::new();
                TABLE.get_or_init(|| #table_expr).as_str()
            }

            fn primary_key() -> &'static str { #pk_name }

            fn column_names() -> &'static [&'static str] { &[#pk_name, #(#col_names),*] }

            fn id(&self) -> ::std::option::Option<i64> { self.#pk_ident }

            fn set_id(&mut self, id: ::std::option::Option<i64>) { self.#pk_ident = id; }

            fn attributes(&self) -> ::std::vec::Vec<(&'static str, ::noolara::record::Value)> {
                vec![#((#col_names, ::noolara::record::ToValue::to_value(&self.#col_idents))),*]
            }

            fn from_row(row: &::noolara::record::Row) -> ::noolara::Result<Self> {
                ::std::result::Result::Ok(Self {
                    #pk_ident: row.get_as(#pk_name)?,
                    #(#col_idents: row.get_as(#col_names)?,)*
                    #(#other_inits,)*
                })
            }

            #[allow(unreachable_code)]
            fn assign_attribute(&mut self, name: &str, value: &::noolara::serde_json::Value) -> ::noolara::Result<bool> {
                match name {
                    #(#assign_arms)*
                    #password_arm
                    _ => ::std::result::Result::Ok(false),
                }
            }

            #[allow(unused_variables)]
            fn run_declared_validations(&self, errors: &mut ::noolara::record::Errors) {
                #(#validation_blocks)*
            }

            fn uniqueness_rules() -> ::std::vec::Vec<::noolara::record::UniquenessRule> {
                vec![#(#uniqueness),*]
            }

            #[allow(unused_variables)]
            fn touch_timestamps(&mut self, now: ::noolara::chrono::DateTime<::noolara::chrono::Utc>, creating: bool) {
                #(#touch)*
            }
        }

        #secure_password_impl
    })
}
