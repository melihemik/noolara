//! The colors in what the compiler prints.

use crate::support::escape_html;
use std::io::IsTerminal;

/// Whether to use colors for what goes to the terminal.
pub(super) fn are_welcome() -> bool {
    std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
}

/// The text without the codes that change its color.
pub(super) fn remove(text: &str) -> String {
    pieces(text).map(|(_, words)| words).collect()
}

/// The text for a page: `<span class="bold color-1">error</span>`.
pub(super) fn to_html(text: &str) -> String {
    let (mut html, mut is_bold, mut color) = (String::new(), false, None);
    for (code, words) in pieces(text) {
        let mut numbers = code.strip_suffix('m').unwrap_or("1000").split(';').map(|number| number.parse().unwrap_or(0));
        while let Some(number) = numbers.next() {
            match number {
                0 => (is_bold, color) = (false, None),
                1 => is_bold = true,
                22 => is_bold = false,
                // Light colors are told apart by their numbers only.
                30..=37 | 90..=97 => color = Some(number % 10),
                38 if numbers.next() == Some(5) => color = numbers.next().map(|number| number % 8),
                39 => color = None,
                _ => {}
            }
        }
        let classes = [is_bold.then(|| "bold".to_string()), color.map(|color| format!("color-{color}"))];
        let classes = classes.into_iter().flatten().collect::<Vec<_>>().join(" ");
        match (words.is_empty(), classes.is_empty()) {
            (true, _) => {}
            (false, true) => html.push_str(&escape_html(words)),
            (false, false) => html.push_str(&format!("<span class=\"{classes}\">{}</span>", escape_html(words))),
        }
    }
    html
}

/// The parts of a text, each after the code that it begins with: `("1;31m", "error")`.
fn pieces(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.split("\x1b[").enumerate().map(|(at, piece)| {
        let end = piece.find(|c: char| ('@'..='~').contains(&c)).map_or(piece.len(), |end| end + 1);
        piece.split_at(if at == 0 { 0 } else { end })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_of_a_terminal() {
        let text = "\x1b[0m\x1b[1m\x1b[38;5;9merror[E0425]\x1b[0m\x1b[1m: no `<x>`\x1b[0m\n \x1b[94m|\x1b[39m 1\x1b[K";
        assert_eq!(remove(text), "error[E0425]: no `<x>`\n | 1");
        let html = "<span class=\"bold color-1\">error[E0425]</span><span class=\"bold\">: no `&lt;x&gt;`</span>\n \
                    <span class=\"color-4\">|</span> 1";
        assert_eq!(to_html(text), html);
        assert_eq!((remove("plain [text]"), to_html("a & b")), ("plain [text]".into(), "a &amp; b".into()));
    }
}
