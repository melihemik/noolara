//! String inflections, modelled after `ActiveSupport::Inflector`.
//!
//! ```
//! use noolara::support::inflector::*;
//! assert_eq!(pluralize("person"), "people");
//! assert_eq!(singularize("categories"), "category");
//! assert_eq!(camelize("blog_post"), "BlogPost");
//! assert_eq!(underscore("BlogPost"), "blog_post");
//! assert_eq!(tableize("BlogPost"), "blog_posts");
//! assert_eq!(classify("blog_posts"), "BlogPost");
//! assert_eq!(humanize("author_id"), "Author");
//! assert_eq!(titleize("man from the boondocks"), "Man From The Boondocks");
//! assert_eq!(parameterize("Donald E. Knuth"), "donald-e-knuth");
//! assert_eq!(ordinalize(22), "22nd");
//! ```

use regex::Regex;
use std::sync::{OnceLock, RwLock};

struct Rule {
    pattern: Regex,
    replacement: String,
}

struct Inflections {
    plurals: Vec<Rule>,
    singulars: Vec<Rule>,
    uncountables: Vec<String>,
    /// (singular, plural)
    irregulars: Vec<(String, String)>,
    acronyms: Vec<String>,
}

fn rule(pattern: &str, replacement: &str) -> Rule {
    Rule {
        pattern: Regex::new(&format!("(?i){pattern}")).expect("valid inflection regex"),
        replacement: replacement.to_string(),
    }
}

impl Inflections {
    fn defaults() -> Self {
        // Rules are applied in reverse order of definition (last defined wins),
        // exactly like ActiveSupport's inflections.rb.
        let plurals = vec![
            rule("$", "s"),
            rule("s$", "s"),
            rule("^(ax|test)is$", "${1}es"),
            rule("(octop|vir)us$", "${1}i"),
            rule("(octop|vir)i$", "${1}i"),
            rule("(alias|status)$", "${1}es"),
            rule("(bu)s$", "${1}ses"),
            rule("(buffal|tomat)o$", "${1}oes"),
            rule("([ti])um$", "${1}a"),
            rule("([ti])a$", "${1}a"),
            rule("sis$", "ses"),
            rule("(?:([^f])fe|([lr])f)$", "${1}${2}ves"),
            rule("(hive)$", "${1}s"),
            rule("([^aeiouy]|qu)y$", "${1}ies"),
            rule("(x|ch|ss|sh)$", "${1}es"),
            rule("(matr|vert|ind)(?:ix|ex)$", "${1}ices"),
            rule("^(m|l)ouse$", "${1}ice"),
            rule("^(m|l)ice$", "${1}ice"),
            rule("^(ox)$", "${1}en"),
            rule("^(oxen)$", "${1}"),
            rule("(quiz)$", "${1}zes"),
        ];
        let singulars = vec![
            rule("s$", ""),
            rule("(ss)$", "${1}"),
            rule("(n)ews$", "${1}ews"),
            rule("([ti])a$", "${1}um"),
            rule("((a)naly|(b)a|(d)iagno|(p)arenthe|(p)rogno|(s)ynop|(t)he)(sis|ses)$", "${1}sis"),
            rule("(^analy)(sis|ses)$", "${1}sis"),
            rule("([^f])ves$", "${1}fe"),
            rule("(hive)s$", "${1}"),
            rule("(tive)s$", "${1}"),
            rule("([lr])ves$", "${1}f"),
            rule("([^aeiouy]|qu)ies$", "${1}y"),
            rule("(s)eries$", "${1}eries"),
            rule("(m)ovies$", "${1}ovie"),
            rule("(x|ch|ss|sh)es$", "${1}"),
            rule("^(m|l)ice$", "${1}ouse"),
            rule("(bus)(es)?$", "${1}"),
            rule("(o)es$", "${1}"),
            rule("(shoe)s$", "${1}"),
            rule("(cris|test)(is|es)$", "${1}is"),
            rule("^(a)x[ie]s$", "${1}xis"),
            rule("(octop|vir)(us|i)$", "${1}us"),
            rule("(alias|status)(es)?$", "${1}"),
            rule("^(ox)en", "${1}"),
            rule("(vert|ind)ices$", "${1}ex"),
            rule("(matr)ices$", "${1}ix"),
            rule("(quiz)zes$", "${1}"),
            rule("(database)s$", "${1}"),
        ];
        let irregulars = [
            ("person", "people"),
            ("man", "men"),
            ("child", "children"),
            ("sex", "sexes"),
            ("move", "moves"),
            ("zombie", "zombies"),
        ]
        .iter()
        .map(|(s, p)| (s.to_string(), p.to_string()))
        .collect();
        let uncountables = [
            "equipment", "information", "rice", "money", "species", "series", "fish", "sheep",
            "jeans", "police",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        Inflections {
            plurals,
            singulars,
            uncountables,
            irregulars,
            acronyms: Vec::new(),
        }
    }
}

fn inflections() -> &'static RwLock<Inflections> {
    static INFLECTIONS: OnceLock<RwLock<Inflections>> = OnceLock::new();
    INFLECTIONS.get_or_init(|| RwLock::new(Inflections::defaults()))
}

/// Register a custom plural rule (`pattern` is a regex, case-insensitive).
pub fn add_plural(pattern: &str, replacement: &str) {
    inflections().write().unwrap().plurals.push(rule(pattern, replacement));
}

/// Register a custom singular rule (`pattern` is a regex, case-insensitive).
pub fn add_singular(pattern: &str, replacement: &str) {
    inflections().write().unwrap().singulars.push(rule(pattern, replacement));
}

/// Register an irregular word pair, e.g. `add_irregular("goose", "geese")`.
pub fn add_irregular(singular: &str, plural: &str) {
    inflections()
        .write()
        .unwrap()
        .irregulars
        .push((singular.to_lowercase(), plural.to_lowercase()));
}

/// Mark a word as uncountable, e.g. `add_uncountable("feedback")`.
pub fn add_uncountable(word: &str) {
    inflections().write().unwrap().uncountables.push(word.to_lowercase());
}

/// Register an acronym used by `camelize`/`titleize`, e.g. `add_acronym("API")`.
pub fn add_acronym(word: &str) {
    inflections().write().unwrap().acronyms.push(word.to_string());
}

fn match_case(source: &str, target: &str) -> String {
    let mut chars = source.chars();
    match chars.next() {
        Some(first) if first.is_uppercase() => {
            let mut t = target.chars();
            match t.next() {
                Some(f) => f.to_uppercase().collect::<String>() + t.as_str(),
                None => String::new(),
            }
        }
        _ => target.to_string(),
    }
}

fn apply(word: &str, plural: bool) -> String {
    if word.is_empty() {
        return String::new();
    }
    let inf = inflections().read().unwrap();
    // Only the last "word" of compound identifiers is inflected (blog_post -> blog_posts).
    let split_at = word
        .rfind(|c: char| c == '_' || c == ' ' || c == '-')
        .map(|i| i + 1)
        .unwrap_or(0);
    let (head, tail) = word.split_at(split_at);
    let lower = tail.to_lowercase();
    if inf.uncountables.iter().any(|u| *u == lower) {
        return word.to_string();
    }
    for (singular, pl) in &inf.irregulars {
        if plural && (lower == *singular || lower == *pl) {
            return format!("{head}{}", match_case(tail, pl));
        }
        if !plural && (lower == *pl || lower == *singular) {
            return format!("{head}{}", match_case(tail, singular));
        }
    }
    let rules = if plural { &inf.plurals } else { &inf.singulars };
    for r in rules.iter().rev() {
        if r.pattern.is_match(tail) {
            let replaced = r.pattern.replace(tail, r.replacement.as_str());
            return format!("{head}{replaced}");
        }
    }
    word.to_string()
}

/// `post` -> `posts`, `person` -> `people`.
pub fn pluralize(word: &str) -> String {
    apply(word, true)
}

/// `posts` -> `post`, `people` -> `person`.
pub fn singularize(word: &str) -> String {
    apply(word, false)
}

/// Pluralize unless `count == 1`: `pluralize_count(2, "post")` -> `"2 posts"`.
pub fn pluralize_count(count: i64, word: &str) -> String {
    if count == 1 {
        format!("{count} {}", singularize(word))
    } else {
        format!("{count} {}", pluralize(word))
    }
}

/// `active_record/errors` -> `ActiveRecord::Errors`, `blog_post` -> `BlogPost`.
pub fn camelize(term: &str) -> String {
    let acronyms = inflections().read().unwrap().acronyms.clone();
    term.split('/')
        .map(|segment| {
            segment
                .split('_')
                .filter(|p| !p.is_empty())
                .map(|part| {
                    if let Some(a) = acronyms.iter().find(|a| a.to_lowercase() == part.to_lowercase()) {
                        return a.clone();
                    }
                    let mut c = part.chars();
                    match c.next() {
                        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("::")
}

/// Like [`camelize`] but with a lowercase first letter: `blog_post` -> `blogPost`.
pub fn camelize_lower(term: &str) -> String {
    let s = camelize(term);
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// `BlogPost` -> `blog_post`, `Admin::UsersController` -> `admin/users_controller`.
pub fn underscore(word: &str) -> String {
    let word = word.replace("::", "/");
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::with_capacity(word.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c.is_uppercase() {
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            let next = chars.get(i + 1).copied();
            let boundary = match prev {
                Some(p) if p.is_lowercase() || p.is_ascii_digit() => true,
                Some(p) if p.is_uppercase() => next.map(|n| n.is_lowercase()).unwrap_or(false),
                _ => false,
            };
            if boundary {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else if c == '-' || c == ' ' {
            out.push('_');
        } else {
            out.push(c);
        }
    }
    out
}

/// `blog_post` -> `blog-post`.
pub fn dasherize(word: &str) -> String {
    word.replace('_', "-")
}

/// `employee_salary` -> `Employee salary`, `author_id` -> `Author`.
pub fn humanize(word: &str) -> String {
    let mut s = underscore(word);
    if let Some(stripped) = s.strip_suffix("_id") {
        s = stripped.to_string();
    }
    let s = s.trim_start_matches('_').replace('_', " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// `man from the boondocks` -> `Man From The Boondocks`.
pub fn titleize(word: &str) -> String {
    humanize(&underscore(word))
        .split(' ')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `BlogPost` -> `blog_posts`.
pub fn tableize(class_name: &str) -> String {
    pluralize(&underscore(class_name))
}

/// `blog_posts` -> `BlogPost`.
pub fn classify(table_name: &str) -> String {
    let base = table_name.rsplit('.').next().unwrap_or(table_name);
    camelize(&singularize(base))
}

/// `Admin::Post` -> `Post`.
pub fn demodulize(path: &str) -> String {
    path.rsplit("::").next().unwrap_or(path).to_string()
}

/// `Admin::Post` -> `Admin`.
pub fn deconstantize(path: &str) -> String {
    match path.rfind("::") {
        Some(i) => path[..i].to_string(),
        None => String::new(),
    }
}

/// `Message` -> `message_id`.
pub fn foreign_key(class_name: &str) -> String {
    format!("{}_id", underscore(&demodulize(class_name)))
}

/// Make a string safe for URLs: `Donald E. Knuth` -> `donald-e-knuth`.
pub fn parameterize(s: &str) -> String {
    parameterize_with(s, "-")
}

/// [`parameterize`] with a custom separator.
pub fn parameterize_with(s: &str, separator: &str) -> String {
    let transliterated = transliterate(s);
    let mut out = String::new();
    let mut pending_sep = false;
    for c in transliterated.chars() {
        if c.is_ascii_alphanumeric() {
            if pending_sep && !out.is_empty() {
                out.push_str(separator);
            }
            pending_sep = false;
            out.push(c.to_ascii_lowercase());
        } else {
            pending_sep = true;
        }
    }
    out
}

/// Replace common non-ASCII latin characters (including Turkish ones) with ASCII approximations.
pub fn transliterate(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ç' => "c".into(),
            'Ç' => "C".into(),
            'ğ' => "g".into(),
            'Ğ' => "G".into(),
            'ı' => "i".into(),
            'İ' => "I".into(),
            'ö' => "o".into(),
            'Ö' => "O".into(),
            'ş' => "s".into(),
            'Ş' => "S".into(),
            'ü' => "u".into(),
            'Ü' => "U".into(),
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => "a".into(),
            'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' => "A".into(),
            'é' | 'è' | 'ê' | 'ë' => "e".into(),
            'É' | 'È' | 'Ê' | 'Ë' => "E".into(),
            'í' | 'ì' | 'î' | 'ï' => "i".into(),
            'Í' | 'Ì' | 'Î' | 'Ï' => "I".into(),
            'ó' | 'ò' | 'ô' | 'õ' | 'ø' => "o".into(),
            'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ø' => "O".into(),
            'ú' | 'ù' | 'û' => "u".into(),
            'Ú' | 'Ù' | 'Û' => "U".into(),
            'ñ' => "n".into(),
            'Ñ' => "N".into(),
            'ß' => "ss".into(),
            'æ' => "ae".into(),
            'Æ' => "AE".into(),
            other => other.to_string(),
        })
        .collect()
}

/// `1` -> `st`, `2` -> `nd`, `11` -> `th`.
pub fn ordinal(n: i64) -> &'static str {
    let abs = n.abs();
    if (11..=13).contains(&(abs % 100)) {
        return "th";
    }
    match abs % 10 {
        1 => "st",
        2 => "nd",
        3 => "rd",
        _ => "th",
    }
}

/// `1` -> `1st`, `22` -> `22nd`.
pub fn ordinalize(n: i64) -> String {
    format!("{n}{}", ordinal(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plurals() {
        for (s, p) in [
            ("post", "posts"),
            ("category", "categories"),
            ("person", "people"),
            ("box", "boxes"),
            ("status", "statuses"),
            ("mouse", "mice"),
            ("octopus", "octopi"),
            ("knife", "knives"),
            ("sheep", "sheep"),
            ("analysis", "analyses"),
            ("query", "queries"),
            ("child", "children"),
            ("blog_post", "blog_posts"),
            ("address", "addresses"),
            ("matrix", "matrices"),
            ("datum", "data"),
            ("quiz", "quizzes"),
        ] {
            assert_eq!(pluralize(s), p, "pluralize {s}");
            assert_eq!(singularize(p), s, "singularize {p}");
        }
        assert_eq!(pluralize("Person"), "People");
        assert_eq!(singularize("news"), "news");
        assert_eq!(pluralize_count(1, "comments"), "1 comment");
        assert_eq!(pluralize_count(3, "comment"), "3 comments");
    }

    #[test]
    fn case_transforms() {
        assert_eq!(camelize("active_record/errors"), "ActiveRecord::Errors");
        assert_eq!(camelize_lower("blog_post"), "blogPost");
        assert_eq!(underscore("ActiveRecord::Errors"), "active_record/errors");
        assert_eq!(underscore("HTMLParser"), "html_parser");
        assert_eq!(underscore("Post2Comment"), "post2_comment");
        assert_eq!(humanize("author_id"), "Author");
        assert_eq!(humanize("employee_salary"), "Employee salary");
        assert_eq!(titleize("x-men: the last stand"), "X Men: The Last Stand");
        assert_eq!(tableize("Person"), "people");
        assert_eq!(classify("people"), "Person");
        assert_eq!(demodulize("Admin::Post"), "Post");
        assert_eq!(deconstantize("Admin::Post"), "Admin");
        assert_eq!(foreign_key("Admin::Post"), "post_id");
        assert_eq!(dasherize("puni_puni"), "puni-puni");
    }

    #[test]
    fn urls_and_numbers() {
        assert_eq!(parameterize("Şişli'de Güzel Bir Gün!"), "sisli-de-guzel-bir-gun");
        assert_eq!(parameterize_with("Hello World", "_"), "hello_world");
        assert_eq!(ordinalize(1), "1st");
        assert_eq!(ordinalize(12), "12th");
        assert_eq!(ordinalize(103), "103rd");
    }
}
