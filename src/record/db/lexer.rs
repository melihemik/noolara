//! Taking a piece of SQL apart.

use super::Dialect;
use std::ops::Range;

/// If a string, quoted identifier, comment or dollar-quoted body starts at `pos`, return the
/// position just after it.
pub(crate) fn skip_opaque(sql: &str, pos: usize, dialect: Dialect) -> Option<usize> {
    let bytes = sql.as_bytes();
    let rest = &sql[pos..];
    if let Some(length) = comment(rest, dialect) {
        return Some(pos + length);
    }
    match bytes[pos] {
        quote @ (b'\'' | b'"' | b'`') => {
            let mut i = pos + 1;
            while i < bytes.len() {
                // Only MySQL treats a backslash inside a string as an escape.
                if bytes[i] == b'\\' && dialect == Dialect::MySql && quote != b'`' {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    // A doubled quote continues the string; two adjacent strings look the same.
                    return Some(i + 1);
                }
                i += 1;
            }
            Some(bytes.len())
        }
        b'$' if dialect == Dialect::Postgres => {
            let end = rest[1..].find('$')? + 1;
            let tag = &rest[..=end];
            if !tag[1..end].chars().all(|c| c.is_alphanumeric() || c == '_') || tag[1..end].starts_with(|c: char| c.is_ascii_digit()) {
                return None;
            }
            rest[tag.len()..].find(tag).map(|n| pos + tag.len() + n + tag.len())
        }
        _ => None,
    }
}

/// The position after what starts at `pos`: one of the things that [`skip_opaque`] knows, or a
/// character.
pub(crate) fn step(sql: &str, pos: usize, dialect: Dialect) -> usize {
    skip_opaque(sql, pos, dialect).unwrap_or_else(|| pos + sql[pos..].chars().next().map_or(1, char::len_utf8))
}

/// How long the comment at the start is, if there is one.
pub(crate) fn comment(sql: &str, dialect: Dialect) -> Option<usize> {
    let bytes = sql.as_bytes();
    let is_line = match bytes {
        [b'#', ..] => dialect == Dialect::MySql,
        // In MySQL `5--1` is 6.
        [b'-', b'-', next, ..] => dialect != Dialect::MySql || next.is_ascii_whitespace() || next.is_ascii_control(),
        [b'-', b'-'] => true,
        _ => false,
    };
    if is_line {
        return Some(sql.find('\n').map_or(sql.len(), |end| end + 1));
    }
    if !sql.starts_with("/*") {
        return None;
    }
    let (mut pos, mut depth) = (2, 1);
    while pos < bytes.len() && depth > 0 {
        pos += match &bytes[pos..] {
            [b'*', b'/', ..] => {
                depth -= 1;
                2
            }
            // Only PostgreSQL knows comments inside of comments.
            [b'/', b'*', ..] if dialect == Dialect::Postgres => {
                depth += 1;
                2
            }
            _ => 1,
        };
    }
    Some(pos)
}

/// The words, names, strings and groups in parentheses of a piece of SQL.
///
/// What MySQL puts in `/*!80023 INVISIBLE */` looks like a comment to others only.
pub(crate) fn tokens(sql: &str, dialect: Dialect) -> Vec<&str> {
    let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.');
    let mut tokens = Vec::new();
    let mut pos = 0;
    while pos < sql.len() {
        let rest = &sql[pos..];
        let first = rest.chars().next().unwrap_or(' ');
        if first.is_whitespace() {
            pos += first.len_utf8();
            continue;
        }
        if let Some(end) = skip_opaque(sql, pos, dialect) {
            let is_hint = dialect == Dialect::MySql && rest.starts_with("/*!");
            if is_hint || comment(rest, dialect).is_none() {
                tokens.push(&sql[pos..end]);
            }
            pos = end;
            continue;
        }
        let length = match first {
            '(' => group(sql, pos, dialect) - pos,
            '[' => rest.find(']').map_or(rest.len(), |end| end + 1),
            c if is_word(c) => rest.find(|c| !is_word(c)).unwrap_or(rest.len()),
            c => c.len_utf8(),
        };
        tokens.push(&sql[pos..pos + length]);
        pos += length;
    }
    tokens
}

/// The end of the group that opens at `start`.
fn group(sql: &str, start: usize, dialect: Dialect) -> usize {
    let (mut pos, mut depth) = (start, 0);
    while pos < sql.len() {
        match sql.as_bytes()[pos] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        pos = step(sql, pos, dialect);
        if depth == 0 {
            return pos;
        }
    }
    sql.len()
}

/// Where a token lies in the text it was cut from.
fn span(whole: &str, token: &str) -> Range<usize> {
    let start = token.as_ptr() as usize - whole.as_ptr() as usize;
    start..start + token.len()
}

/// The text from the first to the last of some tokens, exactly as it was written.
pub(crate) fn source(whole: &str, tokens: &[&str]) -> String {
    match tokens {
        [] => String::new(),
        [first, .., last] => whole[span(whole, first).start..span(whole, last).end].to_string(),
        [only] => only.to_string(),
    }
}

pub(crate) fn unquoted(name: &str) -> String {
    for (open, close) in [('"', '"'), ('`', '`'), ('[', ']')] {
        if let Some(inner) = name.strip_prefix(open).and_then(|name| name.strip_suffix(close)) {
            return inner.replace(&format!("{close}{close}"), &close.to_string());
        }
    }
    name.to_string()
}

/// A text as a part of a value that PostgreSQL has put together from several, such as an array.
pub(crate) fn in_quotes(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

pub(crate) fn is(token: Option<&&str>, keyword: &str) -> bool {
    token.is_some_and(|token| token.eq_ignore_ascii_case(keyword))
}

/// Whether a piece of SQL speaks of a name, also inside of groups.
pub(crate) fn mentions(sql: &str, name: &str, dialect: Dialect) -> bool {
    tokens(sql, dialect).into_iter().any(|token| match token.strip_prefix('(') {
        Some(inner) => mentions(inner.strip_suffix(')').unwrap_or(inner), name, dialect),
        None => unquoted(token).rsplit('.').next().is_some_and(|last| last.eq_ignore_ascii_case(name)),
    })
}

/// How many tokens of something in an index are the thing itself. What follows are its options:
/// `DESC`, `COLLATE "C"`, `gin_trgm_ops`, `NULLS LAST`.
pub(crate) fn expression_length(tokens: &[&str]) -> usize {
    let mut length = tokens.len();
    while length > 1 {
        let (before, last) = (tokens.get(length.wrapping_sub(2)), tokens[length - 1].to_ascii_uppercase());
        length -= match last.as_str() {
            "ASC" | "DESC" => 1,
            "FIRST" | "LAST" if length > 2 && is(before, "NULLS") => 2,
            _ if length > 2 && is(before, "COLLATE") => 2,
            // An operator class, which may have parameters.
            class if class.ends_with("_OPS") => 1,
            group if length > 2 && group.starts_with('(') && before.is_some_and(|class| class.to_ascii_uppercase().ends_with("_OPS")) => 2,
            _ => break,
        };
    }
    length
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_expressions() {
        let speaks_of = |sql: &str, name: &str| mentions(sql, name, Dialect::Postgres);
        assert!(speaks_of("lower(((posts.\"Title\"))::text) DESC", "title") && speaks_of("title", "title"));
        assert!(!speaks_of("lower(subtitle) || 'title' /* title */", "title") && !speaks_of("title.id", "title"));
    }

    #[test]
    fn options_of_indexes() {
        let length = |sql: &str| expression_length(&tokens(sql, Dialect::Postgres));
        assert_eq!((length("title"), length("title DESC NULLS LAST"), length("desc"), length("")), (1, 1, 1, 0));
        assert_eq!((length("lower(a) COLLATE \"C\" text_pattern_ops"), length("path gist_trgm_ops(siglen = 32) asc")), (2, 1));
        assert_eq!((length("a + b DESC"), length("full name")), (3, 2));
    }
}
