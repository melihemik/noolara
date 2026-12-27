//! HTML from other people: taking tags out, and letting only harmless ones through.

mod references;
mod sanitizer;
mod selector;
mod tokens;
mod tree;

pub use references::{escape_html, escape_once};
pub use sanitizer::{Sanitizer, sanitize};

pub(crate) use references::decode;
pub(crate) use sanitizer::is_harmless_url;
pub(crate) use selector::Selector;
pub(crate) use tree::{Element, Node, VOID_TAGS, parse, parse_page, write};

use tokens::{Token, Tokens};

/// The text of some HTML (`strip_tags`). Escape it before it becomes part of a page again, as
/// templates do.
///
/// ```
/// # use noolara::support::strip_tags;
/// assert_eq!(strip_tags("<p>1 &lt; 2 and <b>3 > 2</b></p><script>evil()</script>"), "1 < 2 and 3 > 2");
/// ```
pub fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    for token in Tokens::new(html) {
        if let Token::Text(text) = token {
            out.push_str(&decode(text));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text() {
        assert_eq!(strip_tags("<p>Hello <b>World</b></p>"), "Hello World");
        assert_eq!(strip_tags("1 < 2 <3 & a<b"), "1 < 2 <3 & a");
        assert_eq!(strip_tags("<a title=\"1 > 2\">x</a><!-- > <b> -->y<!DOCTYPE x>z<?php ?>"), "xyz");
        assert_eq!(strip_tags("Caf&eacute; &amp; &#199;ay &#x131;&hellip; &foo;"), "Café & Çay ı… &foo;");
        assert_eq!(strip_tags("a<style>b{}</style><script>c</scripty>d</script >e<title><i>f</i></title>"), "ae<i>f</i>");
        assert_eq!(strip_tags("a<b"), "a");
        assert_eq!(strip_tags("çok <b>güzel</b> <"), "çok güzel <");
    }
}
