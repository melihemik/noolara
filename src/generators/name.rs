//! What things are called.

use crate::error::{Error, Result};
use crate::support::{camelize, humanize, pluralize, singularize, underscore};

/// Words that the compiler has reserved.
const KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate", "do", "dyn", "else", "enum", "extern",
    "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv",
    "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof", "unsafe", "unsized", "use",
    "virtual", "where", "while", "yield",
];

/// Those that not even `r#` makes a name of.
const NEVER: &[&str] = &["crate", "self", "super"];

/// Types that generated code uses itself.
const TAKEN: &[&str] = &[
    "Box",
    "BelongsTo",
    "Clone",
    "Context",
    "Controller",
    "DateTime",
    "Debug",
    "Decimal",
    "Default",
    "Err",
    "Error",
    "HasMany",
    "HasManyAttached",
    "HasOne",
    "HasOneAttached",
    "Id",
    "Migration",
    "Model",
    "NaiveDate",
    "NaiveTime",
    "None",
    "Ok",
    "Option",
    "Params",
    "Record",
    "Resource",
    "Response",
    "Result",
    "Schema",
    "Self",
    "Serialize",
    "Some",
    "String",
    "Utc",
    "Uuid",
    "Vec",
];

/// Whether generated code uses a type of this name for something else.
pub(super) fn is_taken(class: &str) -> bool {
    TAKEN.contains(&class)
}

pub(super) fn is_keyword(word: &str) -> bool {
    KEYWORDS.contains(&word)
}

/// A name as it's written in Rust: `r#type`.
pub(super) fn identifier(name: &str) -> String {
    if is_keyword(name) { format!("r#{name}") } else { name.to_string() }
}

/// `Blog Post`, `blog-post` and `BlogPost` as `blog_post`, if that can be the name of something.
pub(super) fn checked(given: &str) -> Result<String> {
    let name = underscore(given.trim()).replace(' ', "_");
    let is_fine = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !NEVER.contains(&name.as_str());
    if is_fine {
        return Ok(name);
    }
    let better = crate::support::transliterate(given);
    let hint = if better != given && checked(&better).is_ok() { format!(", for example {better:?}") } else { String::new() };
    Err(Error::msg(format!("{given:?} can't be a name: use the letters a-z, digits and _{hint}")))
}

/// `admin/blog_posts`, however it's written: `Admin::BlogPosts`, `admin/blog-post`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Name {
    pub namespace: Vec<String>,
    /// The last part, as it was given: singular or plural.
    pub given: String,
}

impl Name {
    pub fn parse(given: &str) -> Result<Name> {
        let mut parts = given.replace("::", "/").split('/').map(checked).collect::<Result<Vec<_>>>()?;
        let given = parts.pop().unwrap_or_default();
        Ok(Name { namespace: parts, given })
    }

    /// The same without `_controller` in the end.
    pub fn without(mut self, suffix: &str) -> Name {
        if let Some(name) = self.given.strip_suffix(suffix).and_then(|name| name.strip_suffix('_')).filter(|name| !name.is_empty()) {
            self.given = name.to_string();
        }
        self
    }

    /// `blog_post`
    pub fn one(&self) -> String {
        singularize(&self.given)
    }

    /// `blog_posts`
    pub fn many(&self) -> String {
        pluralize(&self.one())
    }

    /// `BlogPost`
    pub fn class(&self) -> String {
        camelize(&self.one())
    }

    /// `Blog post`
    pub fn human(&self) -> String {
        humanize(&self.one())
    }

    /// `Blog posts`
    pub fn humans(&self) -> String {
        humanize(&self.many())
    }

    /// `admin/blog_posts` if `last` is `blog_posts`.
    pub fn path(&self, last: &str) -> String {
        self.joined("/", last)
    }

    /// `admin_blog_posts`
    pub fn prefixed(&self, last: &str) -> String {
        self.joined("_", last)
    }

    /// `admin::BlogPosts`
    pub fn qualified(&self, last: &str) -> String {
        self.joined("::", last)
    }

    fn joined(&self, separator: &str, last: &str) -> String {
        self.namespace.iter().map(String::as_str).chain([last]).collect::<Vec<_>>().join(separator)
    }

    /// Models have no namespaces, and some names would get in the way of generated code.
    pub fn check_model(&self) -> Result<()> {
        let class = self.class();
        if is_taken(&class) {
            return Err(Error::msg(format!(
                "a model can't be called {class}, because the code around it uses another one; try `{class}Item`"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for given in ["admin/blog_post", "Admin::BlogPost", "admin/blog-posts", "admin/BlogPosts"] {
            let name = Name::parse(given).unwrap();
            assert_eq!((name.one(), name.many(), name.class()), ("blog_post".into(), "blog_posts".into(), "BlogPost".into()));
            assert_eq!((name.path("x"), name.prefixed("x"), name.qualified("X")), ("admin/x".into(), "admin_x".into(), "admin::X".into()));
            assert_eq!((name.human(), name.humans()), ("Blog post".into(), "Blog posts".into()));
        }
        assert_eq!(Name::parse("PostsController").unwrap().without("controller").given, "posts");
        assert_eq!(Name::parse("controller").unwrap().without("controller").given, "controller");
        assert_eq!(Name::parse("news").unwrap().one(), Name::parse("news").unwrap().many());
        assert_eq!((identifier("type"), identifier("title")), ("r#type".into(), "title".into()));
        assert!(Name::parse("Error").unwrap().check_model().is_err() && Name::parse("order").unwrap().check_model().is_ok());
        for wrong in ["", "1post", "po$t", "a//b", "self", "post!"] {
            assert!(Name::parse(wrong).is_err(), "{wrong}");
        }
        assert!(Name::parse("Ürün").unwrap_err().to_string().ends_with("for example \"Urun\""));
    }
}
