//! Text: shortening, highlighting, cleaning, and names in all their forms.

use super::super::engine::RenderState;
use super::super::tags::{Attributes, element, html_of, is_html, is_nothing, markup_of, safe, text_of};
use super::functions_and_filters;
use crate::rich_text::as_json;
use crate::support::html::escape_once;
use crate::support::{self, Sanitizer, StringExt, escape_html};
use minijinja::filters::tojson;
use minijinja::value::{Kwargs, Value, ValueKind};
use minijinja::{Environment, Error, State};

pub(super) fn register(env: &mut Environment<'static>) {
    functions_and_filters!(env,
        "truncate" => truncate,
        "truncate_words" => truncate_words,
        "simple_format" => simple_format,
        "highlight" => highlight,
        "excerpt" => excerpt,
        "word_wrap" => word_wrap,
        "sanitize" => sanitize,
        "strip_tags" => |html: Value| support::strip_tags(&markup_of(&html)),
        "strip_links" => strip_links,
        "to_sentence" => to_sentence,
        "pluralize" => pluralize,
        "escape_once" => |html: Value| safe(escape_once(&markup_of(&html))),
        // For feeds: `<content type="html">{{ render("post") | forceescape }}</content>`
        "forceescape" => |html: Value| safe(escape_html(&markup_of(&html))),
        "escape_javascript" => |text: Value| safe(escape_javascript(&markup_of(&text))),
        "j" => |text: Value| safe(escape_javascript(&markup_of(&text))),
        "raw" => |html: Value| safe(markup_of(&html)),
        "safe_join" => safe_join,
    );
    env.add_filter("tojson", |value: &Value, indent: Option<Value>, kwargs: Kwargs| as_json(|| tojson(value, indent, kwargs)));
    for (name, change) in FORMS {
        env.add_filter(name, move |word: Value| change(&text_of(&word)));
    }
    env.add_filter("ordinalize", |state: &State, number: i64| -> Result<String, Error> {
        // Other languages have their own way of counting.
        let is_english = RenderState::of(state)?.locale.starts_with("en");
        Ok(if is_english { support::ordinalize(number) } else { format!("{number}.") })
    });
}

type Change = fn(&str) -> String;

const FORMS: [(&str, Change); 11] = [
    ("plural", support::pluralize),
    ("singularize", support::singularize),
    ("humanize", support::humanize),
    ("titleize", support::titleize),
    ("camelize", support::camelize),
    ("underscore", support::underscore),
    ("dasherize", support::dasherize),
    ("parameterize", support::parameterize),
    ("transliterate", support::transliterate),
    ("squish", |text| text.squish()),
    ("upcase_first", |text| text.upcase_first()),
];

/// `title | truncate(20)`, with `separator=" "` only between words, and with `omission="…"` for
/// what is left out.
fn truncate(text: Value, length: Option<usize>, kwargs: Kwargs) -> Result<String, Error> {
    let length = length.or(kwargs.get("length")?).unwrap_or(30);
    let omission = kwargs.get::<Option<String>>("omission")?.unwrap_or_else(|| "...".into());
    let separator: Option<String> = kwargs.get("separator")?;
    kwargs.assert_all_used()?;
    let text = text_of(&text);
    if text.chars().count() <= length {
        return Ok(text);
    }
    let kept: String = text.chars().take(length.saturating_sub(omission.chars().count())).collect();
    // The last word is whole if the separator comes right after it.
    let is_whole = |separator: &String| text[kept.len()..].starts_with(separator.as_str());
    let end = match separator.filter(|separator| !separator.is_empty() && !is_whole(separator)) {
        Some(separator) => kept.rfind(&separator).unwrap_or(kept.len()),
        None => kept.len(),
    };
    Ok(format!("{}{omission}", &kept[..end]))
}

/// `body | truncate_words(20, omission=" …")`
fn truncate_words(text: Value, count: Option<usize>, kwargs: Kwargs) -> Result<String, Error> {
    let omission = kwargs.get::<Option<String>>("omission")?.unwrap_or_else(|| "...".into());
    kwargs.assert_all_used()?;
    let text = text_of(&text);
    let words: Vec<&str> = text.split_whitespace().collect();
    let count = count.unwrap_or(30);
    Ok(if words.len() <= count { text } else { words[..count].join(" ") + &omission })
}

/// Paragraphs and line breaks for text that people have typed. The text is escaped; for HTML of
/// theirs use `body | sanitize | simple_format`.
fn simple_format(text: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let wrapper = kwargs.get::<Option<String>>("wrapper_tag")?.unwrap_or_else(|| "p".into());
    let attributes = Attributes::default().with(&kwargs, &["wrapper_tag"])?;
    let html = if text.is_safe() { text.to_string() } else { escape_html(&text_of(&text)) };
    let html = html.replace("\r\n", "\n");
    let mut paragraphs: Vec<String> = Vec::new();
    let mut is_new = true;
    for line in html.trim_matches('\n').split('\n') {
        if line.trim().is_empty() {
            is_new = true;
        } else if is_new {
            paragraphs.push(line.to_string());
            is_new = false;
        } else if let Some(paragraph) = paragraphs.last_mut() {
            paragraph.push_str("\n<br>");
            paragraph.push_str(line);
        }
    }
    Ok(safe(paragraphs.iter().map(|text| element(&wrapper, &attributes, text)).collect::<Vec<_>>().join("\n\n")))
}

/// The length of the start of a text that is this phrase in capital or small letters.
fn starts_with(text: &str, phrase: &str) -> Option<usize> {
    let mut wanted = phrase.chars().flat_map(char::to_lowercase).peekable();
    for (position, c) in text.char_indices() {
        if wanted.peek().is_none() {
            return Some(position);
        }
        if !c.to_lowercase().all(|c| wanted.next() == Some(c)) {
            return None;
        }
    }
    wanted.peek().is_none().then_some(text.len())
}

/// Where one of the phrases is found first: its start and end.
fn find(text: &str, phrases: &[String]) -> Option<(usize, usize)> {
    text.char_indices().find_map(|(start, _)| {
        let length = phrases.iter().filter_map(|phrase| starts_with(&text[start..], phrase)).max()?;
        Some((start, start + length))
    })
}

/// `highlight(post.body, query)`, or a list of phrases: each in `<mark>`. Another `tag` or `class`
/// is possible.
fn highlight(text: Value, phrases: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let tag = kwargs.get::<Option<String>>("tag")?.unwrap_or_else(|| "mark".into());
    let attributes = Attributes::default().with(&kwargs, &["tag"])?;
    let phrases = match phrases.kind() {
        ValueKind::Seq | ValueKind::Iterable => phrases.try_iter()?.map(|phrase| text_of(&phrase)).collect(),
        _ => vec![text_of(&phrases)],
    };
    let phrases: Vec<String> = phrases.into_iter().filter(|phrase| !phrase.trim().is_empty()).collect();
    if !is_html(&text) {
        return Ok(safe(mark(&text_of(&text), &phrases, |found| element(&tag, &attributes, &escape_html(found)), escape_html)));
    }
    // In HTML only what is between the tags is meant.
    let html = text.to_string();
    let phrases: Vec<String> = phrases.iter().map(|phrase| escape_html(phrase)).collect();
    let mut out = String::new();
    let mut rest = html.as_str();
    while !rest.is_empty() {
        let is_tag = rest.starts_with('<');
        let end = if is_tag { rest.find('>').map(|end| end + 1) } else { rest.find('<') };
        let (part, after) = rest.split_at(end.unwrap_or(rest.len()));
        out.push_str(&if is_tag {
            part.to_string()
        } else {
            mark(part, &phrases, |found| element(&tag, &attributes, found), str::to_string)
        });
        rest = after;
    }
    Ok(safe(out))
}

fn mark(text: &str, phrases: &[String], marked: impl Fn(&str) -> String, plain: impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((start, end)) = find(rest, phrases) {
        out.push_str(&plain(&rest[..start]));
        out.push_str(&marked(&rest[start..end]));
        rest = &rest[end..];
    }
    out + &plain(rest)
}

/// The surroundings of a phrase: `excerpt(post.body, query, radius=50)`. Nothing if it isn't in
/// the text.
fn excerpt(text: Value, phrase: String, kwargs: Kwargs) -> Result<Value, Error> {
    let radius = kwargs.get::<Option<usize>>("radius")?.unwrap_or(100);
    let omission = kwargs.get::<Option<String>>("omission")?.unwrap_or_else(|| "...".into());
    kwargs.assert_all_used()?;
    let text = text_of(&text);
    let Some((start, end)) = find(&text, &[phrase]) else { return Ok(Value::from(())) };
    let from = text[..start].char_indices().rev().nth(radius.saturating_sub(1)).map_or(0, |(position, _)| position);
    let from = if radius == 0 { start } else { from };
    let to = text[end..].char_indices().nth(radius).map_or(text.len(), |(position, _)| end + position);
    let before = if from > 0 { omission.as_str() } else { "" };
    let after = if to < text.len() { omission.as_str() } else { "" };
    Ok(format!("{before}{}{after}", text[from..to].trim()).into())
}

/// Lines of at most 80 characters, or `word_wrap(text, 60, break_sequence="\n> ")`.
fn word_wrap(text: Value, width: Option<usize>, kwargs: Kwargs) -> Result<String, Error> {
    let width = width.or(kwargs.get("line_width")?).unwrap_or(80);
    let separator = kwargs.get::<Option<String>>("break_sequence")?.unwrap_or_else(|| "\n".into());
    kwargs.assert_all_used()?;
    let text = text_of(&text);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    Ok(lines.join(&separator))
}

/// HTML that visitors have written, without what could do harm. Other tags and attributes than the
/// usual ones: `sanitize(body, tags=["b", "i"], attributes=[])`.
fn sanitize(html: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let mut sanitizer = Sanitizer::default();
    sanitizer.tags = kwargs.get::<Option<Vec<String>>>("tags")?.unwrap_or(sanitizer.tags);
    sanitizer.attributes = kwargs.get::<Option<Vec<String>>>("attributes")?.unwrap_or(sanitizer.attributes);
    kwargs.assert_all_used()?;
    Ok(safe(sanitizer.clean(&markup_of(&html))))
}

/// The text of links instead of the links. The rest is cleaned as well.
fn strip_links(html: Value) -> Value {
    let mut sanitizer = Sanitizer::default();
    sanitizer.tags.retain(|tag| tag != "a");
    safe(sanitizer.clean(&markup_of(&html)))
}

/// `names | to_sentence`: "Ada, Grace, and Linus" in the language of the page. HTML in the list
/// stays HTML.
fn to_sentence(state: &State, list: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let page = RenderState::of(state)?;
    let connector = |name: &str, key: &str| -> Result<String, Error> {
        let translated = || page.services.i18n.translate(&page.locale, &format!("support.array.{key}"), &[]);
        Ok(kwargs.get::<Option<String>>(name)?.or_else(translated).unwrap_or_else(|| ", ".into()))
    };
    let words = connector("words_connector", "words_connector")?;
    let two = connector("two_words_connector", "two_words_connector")?;
    let last = connector("last_word_connector", "last_word_connector")?;
    kwargs.assert_all_used()?;
    if is_nothing(&list) {
        return Ok(Value::from(()));
    }
    let items: Vec<Value> = list.try_iter()?.collect();
    let is_html = items.iter().any(Value::is_safe);
    let write = |text: &str| if is_html { escape_html(text) } else { text.to_string() };
    let items: Vec<String> = items.iter().map(|item| if is_html { html_of(item) } else { text_of(item) }).collect();
    let sentence = match items.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [one, other] => format!("{one}{}{other}", write(&two)),
        [first @ .., end] => format!("{}{}{end}", first.join(&write(&words)), write(&last)),
    };
    Ok(if is_html { safe(sentence) } else { sentence.into() })
}

/// `pluralize(3, "comment")`: "3 comments", and `pluralize(3, "ox", plural="oxen")`. In languages
/// other than English the word only changes if the plural is given.
fn pluralize(state: &State, count: Value, word: String, plural: Option<String>, kwargs: Kwargs) -> Result<String, Error> {
    let plural = plural.or(kwargs.get("plural")?);
    kwargs.assert_all_used()?;
    let count = if is_nothing(&count) { "0".to_string() } else { count.to_string() };
    let is_one = count.parse::<f64>().is_ok_and(|number| number == 1.0);
    let is_english = RenderState::of(state).map_or_else(|_| true, |page| page.locale.starts_with("en"));
    let word = match plural {
        _ if is_one => word,
        Some(plural) => plural,
        None if is_english => support::pluralize(&word),
        None => word,
    };
    Ok(format!("{count} {word}"))
}

/// For text in the scripts of a page: `alert("{{ name | j }}")`.
fn escape_javascript(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\'' => out.push_str("\\'"),
            '`' => out.push_str("\\`"),
            '$' => out.push_str("\\$"),
            // Neither the end of the script nor another one.
            '<' => out.push_str("\\u003C"),
            '>' => out.push_str("\\u003E"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04X}", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

/// `safe_join([link, name], ", ")`: joined, with everything escaped that isn't HTML.
fn safe_join(list: Value, separator: Option<Value>) -> Result<Value, Error> {
    let separator = separator.as_ref().map(html_of).unwrap_or_default();
    Ok(safe(list.try_iter()?.map(|item| html_of(&item)).collect::<Vec<_>>().join(&separator)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_in_any_case() {
        assert_eq!(starts_with("Ada Lovelace", "ada"), Some(3));
        assert_eq!(starts_with("ADA", "adam"), None);
        assert_eq!(starts_with("İSTANBUL'da", "İstanbul"), Some("İSTANBUL".len()));
        assert_eq!(starts_with("straße", "STRASSE"), None);
        let phrases = ["na".to_string(), "nana".to_string()];
        assert_eq!(find("banana", &phrases), Some((2, 6)), "the longest one");
        assert_eq!(find("çınar", &["NAR".to_string()]), Some(("çı".len(), "çınar".len())));
    }

    #[test]
    fn scripts() {
        assert_eq!(escape_javascript("</script> \"it's\"\n`$x`"), "\\u003C/script\\u003E \\\"it\\'s\\\"\\n\\`\\$x\\`");
    }
}
