//! Path patterns: `/posts/:id`, `/files/*path`, `(/:locale)/about`, `/@:name`.

use crate::http::url;
use regex::Regex;
use std::fmt::Write;

/// Stands for an encoded slash (`%2F`) in a path, which doesn't separate segments.
const SLASH: char = '\u{FDD0}';

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Text(String),
    /// `:name`, up to the next `/` or `.`.
    Param(String),
    /// `*name`, with slashes.
    Glob(String),
    /// `(...)`, which may be left out.
    Optional(Vec<Part>),
}

/// A parsed path pattern.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Pattern {
    parts: Vec<Part>,
}

/// Values for the dynamic parts of a pattern.
pub(crate) type PathParams = Vec<(String, String)>;

impl Pattern {
    pub fn parse(pattern: &str) -> Result<Pattern, String> {
        let mut rest = pattern.trim_end_matches('/');
        let parsed = Pattern { parts: parse(&mut rest, false)? };
        let mut names = parsed.params();
        names.sort_unstable();
        match names.windows(2).find(|pair| pair[0] == pair[1]) {
            Some(twice) => Err(format!("`{}` appears twice", twice[0])),
            None => Ok(parsed),
        }
    }

    /// The names of all dynamic parts, in order.
    pub fn params(&self) -> Vec<&str> {
        let mut names = Vec::new();
        collect(&self.parts, true, &mut names);
        names
    }

    /// The names of those that can't be left out.
    pub fn required_params(&self) -> Vec<&str> {
        let mut names = Vec::new();
        collect(&self.parts, false, &mut names);
        names
    }

    /// The segments that are always the same.
    pub fn fixed_segments(&self) -> impl Iterator<Item = &str> {
        let texts = self.parts.iter().filter_map(|part| if let Part::Text(text) = part { Some(text.as_str()) } else { None });
        texts.flat_map(|text| text.split('/')).filter(|segment| !segment.is_empty())
    }

    /// Whether there are only such segments.
    pub fn is_fixed(&self) -> bool {
        self.parts.iter().all(|part| matches!(part, Part::Text(_)))
    }

    /// The path with these values: optional parts whose values are missing are left out, and
    /// `Err` names a missing value that isn't optional.
    pub fn build(&self, value: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
        let mut path = String::new();
        write_parts(&self.parts, value, &mut path)?;
        let path = path.trim_end_matches('/');
        Ok(if path.starts_with('/') { path.to_string() } else { format!("/{path}") })
    }

    /// Compile into something that recognizes paths.
    pub fn matcher(&self, constraints: &[(String, String)]) -> Result<Matcher, String> {
        let known = self.params();
        if let Some((name, _)) = constraints.iter().find(|(name, _)| !known.contains(&name.as_str())) {
            return Err(format!("there is no `:{name}` to constrain"));
        }
        let mut names = Vec::new();
        let mut source = String::from("^");
        regex_of(&self.parts, constraints, &mut names, &mut source);
        if names.iter().all(|name| name != "format") {
            let _ = write!(source, r"(?:\.(?P<p{}>[^/.]+))?", names.len());
            names.push("format".into());
        }
        source.push('$');
        let regex = Regex::new(&source).map_err(|e| e.to_string())?;
        let prefix = match self.parts.first() {
            Some(Part::Text(text)) => text.trim_end_matches('/').to_string(),
            _ => String::new(),
        };
        Ok(Matcher { regex, names, prefix })
    }
}

fn parse(rest: &mut &str, nested: bool) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let flush = |text: &mut String, parts: &mut Vec<Part>| {
        if !text.is_empty() {
            parts.push(Part::Text(url::decode(&std::mem::take(text)).into_owned()));
        }
    };
    while let Some(c) = rest.chars().next() {
        *rest = &rest[c.len_utf8()..];
        match c {
            ':' | '*' => {
                let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len());
                let name = &rest[..end];
                if name.starts_with(|c: char| c.is_ascii_digit()) || (name.is_empty() && c == ':') {
                    return Err("a `:` must be followed by a name".into());
                }
                *rest = &rest[end..];
                flush(&mut text, &mut parts);
                let name = if name.is_empty() { "path".to_string() } else { name.to_string() };
                parts.push(if c == ':' { Part::Param(name) } else { Part::Glob(name) });
            }
            '(' => {
                flush(&mut text, &mut parts);
                parts.push(Part::Optional(parse(rest, true)?));
            }
            ')' if nested => {
                flush(&mut text, &mut parts);
                return Ok(parts);
            }
            ')' => return Err("`)` without `(`".into()),
            c => text.push(c),
        }
    }
    if nested {
        return Err("`(` without `)`".into());
    }
    flush(&mut text, &mut parts);
    Ok(parts)
}

fn collect<'a>(parts: &'a [Part], optional: bool, names: &mut Vec<&'a str>) {
    for part in parts {
        match part {
            Part::Param(name) | Part::Glob(name) => names.push(name),
            Part::Optional(parts) if optional => collect(parts, optional, names),
            Part::Optional(_) | Part::Text(_) => {}
        }
    }
}

fn write_parts(parts: &[Part], value: &dyn Fn(&str) -> Option<String>, path: &mut String) -> Result<(), String> {
    for part in parts {
        match part {
            Part::Text(text) => path.push_str(&url::encode(&text.replace('%', "%25"))),
            Part::Param(name) => path.push_str(&url::encode_segment(&value(name).ok_or(name)?)),
            Part::Glob(name) => {
                // No empty segments: `//host` at the start of a URL would be another site.
                let value = value(name).ok_or(name)?;
                let segments: Vec<String> = value.split('/').filter(|s| !s.is_empty()).map(url::encode_segment).collect();
                path.push_str(&segments.join("/"));
            }
            Part::Optional(parts) => {
                let mut names = Vec::new();
                collect(parts, false, &mut names);
                let mut optional = String::new();
                if !names.is_empty() && write_parts(parts, value, &mut optional).is_ok() {
                    path.push_str(&optional);
                }
            }
        }
    }
    Ok(())
}

fn regex_of(parts: &[Part], constraints: &[(String, String)], names: &mut Vec<String>, source: &mut String) {
    for part in parts {
        match part {
            Part::Text(text) => source.push_str(&regex::escape(text)),
            Part::Param(name) | Part::Glob(name) => {
                let any = if matches!(part, Part::Param(_)) { "[^/.]+" } else { ".+" };
                let pattern = constraints.iter().rev().find(|(constrained, _)| constrained == name).map_or(any, |(_, pattern)| pattern);
                let _ = write!(source, "(?P<p{}>{pattern})", names.len());
                names.push(name.clone());
            }
            Part::Optional(parts) => {
                source.push_str("(?:");
                regex_of(parts, constraints, names, source);
                source.push_str(")?");
            }
        }
    }
}

/// Without the anchors that people are used to write: constraints match a whole value anyway.
pub(crate) fn unanchored(regex: &str) -> &str {
    let regex = regex.strip_prefix('^').or_else(|| regex.strip_prefix(r"\A")).unwrap_or(regex);
    match regex.strip_suffix('$') {
        Some(rest) if !rest.ends_with('\\') => rest,
        _ => regex.strip_suffix(r"\z").unwrap_or(regex),
    }
}

/// Recognizes the paths of a pattern.
#[derive(Debug, Clone)]
pub(crate) struct Matcher {
    regex: Regex,
    names: Vec<String>,
    /// What every path starts with, to skip most routes quickly.
    prefix: String,
}

impl Matcher {
    pub fn matches(&self, path: &Path) -> Option<PathParams> {
        if !path.0.starts_with(&self.prefix) {
            return None;
        }
        let found = self.regex.captures(&path.0)?;
        let value = |(i, name): (usize, &String)| {
            let value = found.name(&format!("p{i}"))?;
            Some((name.clone(), value.as_str().replace(SLASH, "/")))
        };
        Some(self.names.iter().enumerate().filter_map(value).collect())
    }
}

/// A request path, decoded and without empty segments: the root is empty.
pub(crate) struct Path(String);

impl Path {
    pub fn new(raw: &str) -> Path {
        let mut path = String::with_capacity(raw.len());
        for segment in raw.split('/').filter(|segment| !segment.is_empty()) {
            path.push('/');
            path.push_str(&url::decode(segment).replace('/', &SLASH.to_string()));
        }
        Path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, constraints: &[(&str, &str)], path: &str) -> Option<Vec<(String, String)>> {
        let constraints: Vec<(String, String)> = constraints.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        Pattern::parse(pattern).unwrap().matcher(&constraints).unwrap().matches(&Path::new(path))
    }

    fn found(pairs: &[(&str, &str)]) -> Option<Vec<(String, String)>> {
        Some(pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect())
    }

    #[test]
    fn recognition() {
        assert_eq!(matches("/posts/:id", &[], "/posts/5"), found(&[("id", "5")]));
        assert_eq!(matches("/posts/:id", &[], "//posts//5/"), found(&[("id", "5")]));
        assert_eq!(matches("/posts/:id", &[], "/posts/5.json"), found(&[("id", "5"), ("format", "json")]));
        assert_eq!(matches("/posts/:id", &[], "/posts"), None);
        assert_eq!(matches("/posts/:id", &[], "/posts/5/edit"), None);
        assert_eq!(matches("/files/*path", &[], "/files/a/b%20c.txt"), found(&[("path", "a/b c.txt")]));
        assert_eq!(matches("/files/*path", &[], "/files"), None);
        assert_eq!(matches("/files/*path/edit", &[], "/files/a/b/edit"), found(&[("path", "a/b")]));
        assert_eq!(matches("/@:name", &[], "/@ada"), found(&[("name", "ada")]));
        assert_eq!(matches("/:file.:ext", &[], "/logo.png"), found(&[("file", "logo"), ("ext", "png")]));
        assert_eq!(matches("/", &[], "/"), found(&[]));
        assert_eq!(matches("/", &[], "/x"), None);
    }

    #[test]
    fn optional_parts() {
        let locale = &[("locale", "en|tr")];
        assert_eq!(matches("(/:locale)/", locale, "/"), found(&[]));
        assert_eq!(matches("(/:locale)/", locale, "/tr/"), found(&[("locale", "tr")]));
        assert_eq!(matches("(/:locale)/about", locale, "/about"), found(&[]));
        assert_eq!(matches("(/:locale)/about", locale, "/tr/about"), found(&[("locale", "tr")]));
        assert_eq!(matches("(/:locale)/about", locale, "/de/about"), None);
        let archive = "/posts(/:year(/:month))";
        assert_eq!(matches(archive, &[], "/posts"), found(&[]));
        assert_eq!(matches(archive, &[], "/posts/2026"), found(&[("year", "2026")]));
        assert_eq!(matches(archive, &[], "/posts/2026/12"), found(&[("year", "2026"), ("month", "12")]));
        let archive = Pattern::parse(archive).unwrap();
        assert_eq!((archive.params(), archive.required_params()), (vec!["year", "month"], vec![]));
        assert_eq!(archive.build(&|_| None).unwrap(), "/posts");
        assert_eq!(archive.build(&|name| (name == "year").then(|| "2026".into())).unwrap(), "/posts/2026");
        assert_eq!(archive.build(&|name| (name == "month").then(|| "12".into())).unwrap(), "/posts");
    }

    #[test]
    fn text_in_any_language() {
        assert_eq!(matches("/hakkımızda", &[], "/hakk%C4%B1m%C4%B1zda"), found(&[]));
        assert_eq!(matches("/hakkımızda", &[], "/hakkımızda"), found(&[]));
        assert_eq!(matches("/hakk%C4%B1m%C4%B1zda", &[], "/hakkımızda"), found(&[]));
        assert_eq!(matches("/ara/:q", &[], "/ara/%C3%A7ay"), found(&[("q", "çay")]));
        let page = Pattern::parse("/sayfa ı/:ad").unwrap();
        assert_eq!(page.build(&|_| Some("a/b ç%".into())).unwrap(), "/sayfa%20%C4%B1/a%2Fb%20%C3%A7%25");
    }

    #[test]
    fn encoded_slashes_and_constraints() {
        assert_eq!(matches("/posts/:id", &[], "/posts/a%2Fb"), found(&[("id", "a/b")]));
        assert_eq!(matches("/users/:id", &[("id", r"\d+")], "/users/x"), None);
        assert_eq!(matches("/users/:id", &[("id", r"\d+")], "/users/12.json"), found(&[("id", "12"), ("format", "json")]));
        assert_eq!(matches("/domains/:name", &[("name", "[^/]+")], "/domains/a.com"), found(&[("name", "a.com")]));
        assert_eq!(matches("/posts/:id", &[("id", "(a|b)(c)")], "/posts/bc"), found(&[("id", "bc")]));
        assert_eq!(unanchored(r"^\d+$"), r"\d+");
        assert_eq!(unanchored(r"\A\d+\z"), r"\d+");
        assert_eq!(unanchored(r"a\$"), r"a\$");
        let glob = Pattern::parse("/*path").unwrap();
        assert_eq!(glob.build(&|_| Some("/evil.com/a b".into())).unwrap(), "/evil.com/a%20b");
    }

    #[test]
    fn mistakes() {
        let parse = |pattern| Pattern::parse(pattern).unwrap_err();
        assert_eq!(parse("/a(/b"), "`(` without `)`");
        assert_eq!(parse("/a)"), "`)` without `(`");
        assert_eq!(parse("/:"), "a `:` must be followed by a name");
        assert_eq!(parse("/:id/x/:id"), "`id` appears twice");
        let pattern = Pattern::parse("/posts/:id").unwrap();
        assert_eq!(pattern.matcher(&[("ip".into(), "x".into())]).unwrap_err(), "there is no `:ip` to constrain");
        assert!(pattern.matcher(&[("id".into(), "(".into())]).is_err());
        assert_eq!(pattern.build(&|_| None).unwrap_err(), "id");
    }
}
