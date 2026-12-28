//! Reading the options of attributes.

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Error, Expr, ExprLit, Lit, LitInt, LitStr, Result, UnOp};

/// The option's name, `if` and `in` included.
pub fn name(meta: &ParseNestedMeta) -> String {
    meta.path.get_ident().map(|ident| ident.to_string().trim_start_matches("r#").to_string()).unwrap_or_default()
}

/// `name = "text"`
pub fn string(meta: &ParseNestedMeta) -> Result<String> {
    Ok(meta.value()?.parse::<LitStr>()?.value())
}

/// `name` or `name = "text"`
pub fn optional_string(meta: &ParseNestedMeta) -> Result<Option<String>> {
    if meta.input.peek(syn::Token![=]) { string(meta).map(Some) } else { Ok(None) }
}

/// `name = "user_id"`, or `name = "store_id, sku"` for several columns together.
pub fn columns(meta: &ParseNestedMeta) -> Result<String> {
    let text = meta.value()?.parse::<LitStr>()?;
    let list = text.value();
    let columns: Vec<&str> = list.split(',').map(str::trim).collect();
    if columns.iter().any(|column| column.is_empty()) {
        return Err(Error::new(text.span(), "expected a column, or several such as \"store_id, sku\""));
    }
    Ok(columns.join(", "))
}

/// Each of [`columns`].
pub fn each_column(columns: &str) -> impl Iterator<Item = &str> {
    columns.split(", ")
}

/// `name = 5`
pub fn integer(meta: &ParseNestedMeta) -> Result<usize> {
    meta.value()?.parse::<LitInt>()?.base10_parse()
}

/// `name = 1024` or `name = "5 MB"`
pub fn bytes(meta: &ParseNestedMeta) -> Result<u64> {
    match meta.value()?.parse()? {
        Lit::Int(bytes) => bytes.base10_parse(),
        Lit::Str(size) => {
            let text = size.value();
            let (number, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(text.len()));
            let power = ["B", "KB", "MB", "GB", "TB"].iter().position(|known| unit.trim().eq_ignore_ascii_case(known));
            match (number.parse::<f64>(), power) {
                (Ok(number), Some(power)) => Ok((number * 1024f64.powi(power as i32)) as u64),
                _ => Err(Error::new(size.span(), "expected a size such as \"5 MB\"")),
            }
        }
        other => Err(Error::new(other.span(), "expected a number of bytes, or a size such as \"5 MB\"")),
    }
}

/// `name = -1.5`
pub fn number(meta: &ParseNestedMeta) -> Result<f64> {
    fn value(e: &Expr) -> Result<f64> {
        match e {
            Expr::Lit(ExprLit { lit: Lit::Int(i), .. }) => i.base10_parse(),
            Expr::Lit(ExprLit { lit: Lit::Float(f), .. }) => f.base10_parse(),
            Expr::Unary(u) if matches!(u.op, UnOp::Neg(_)) => Ok(-value(&u.expr)?),
            other => Err(Error::new(other.span(), "expected a number")),
        }
    }
    value(&meta.value()?.parse()?)
}

/// `name = true`
pub fn boolean(meta: &ParseNestedMeta) -> Result<bool> {
    Ok(meta.value()?.parse::<syn::LitBool>()?.value)
}

/// `name = ["a", 1]` or a single `name = "a"`
pub fn list(meta: &ParseNestedMeta) -> Result<Vec<String>> {
    fn item(e: &Expr) -> Result<String> {
        match e {
            Expr::Lit(ExprLit { lit: Lit::Str(s), .. }) => Ok(s.value()),
            Expr::Lit(ExprLit { lit: Lit::Int(i), .. }) => Ok(i.base10_digits().to_string()),
            Expr::Lit(ExprLit { lit: Lit::Bool(b), .. }) => Ok(b.value.to_string()),
            other => Err(Error::new(other.span(), "expected a string, an integer or a boolean")),
        }
    }
    match meta.value()?.parse()? {
        Expr::Array(array) => array.elems.iter().map(item).collect(),
        single => Ok(vec![item(&single)?]),
    }
}

/// The options in parentheses, if there are any: `name(option, ...)`.
pub fn options(meta: &ParseNestedMeta, logic: impl FnMut(ParseNestedMeta) -> Result<()>) -> Result<()> {
    if meta.input.peek(syn::token::Paren) { meta.parse_nested_meta(logic) } else { Ok(()) }
}

/// The options of an attribute that may also stand alone: `#[secure_token]`.
pub fn attribute(attr: &syn::Attribute, logic: impl FnMut(ParseNestedMeta) -> Result<()>) -> Result<()> {
    if matches!(attr.meta, syn::Meta::Path(_)) { Ok(()) } else { attr.parse_nested_meta(logic) }
}

pub fn unknown(meta: &ParseNestedMeta, expected: &str) -> Error {
    meta.error(format!("unknown option `{}`; expected {expected}", name(meta)))
}

pub fn error<T>(span: Span, message: impl std::fmt::Display) -> Result<T> {
    Err(Error::new(span, message))
}

/// `Some(value)` or `None`, as code.
pub fn option<T: quote::ToTokens>(value: &Option<T>) -> TokenStream {
    match value {
        Some(value) => quote!(::core::option::Option::Some(#value)),
        None => quote!(::core::option::Option::None),
    }
}
