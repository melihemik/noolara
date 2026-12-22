//! ActiveSupport-style helpers: inflections, time arithmetic, `blank?`/`present?`,
//! string and number formatting.

pub mod current;
pub mod inflector;
pub mod number;
pub mod time;

pub use inflector::*;
pub use number::*;
pub use time::*;

/// Ruby's `blank?` / `present?`.
///
/// ```
/// use noolara::support::Blank;
/// assert!("  ".is_blank());
/// assert!(Some("x").is_present());
/// assert!(Vec::<i32>::new().is_blank());
/// assert_eq!("".presence(), None);
/// ```
pub trait Blank {
    fn is_blank(&self) -> bool;

    fn is_present(&self) -> bool {
        !self.is_blank()
    }

    /// `Some(self)` when present, `None` when blank.
    fn presence(&self) -> Option<&Self> {
        if self.is_blank() { None } else { Some(self) }
    }
}

impl Blank for str {
    fn is_blank(&self) -> bool {
        self.trim().is_empty()
    }
}

impl Blank for String {
    fn is_blank(&self) -> bool {
        self.as_str().is_blank()
    }
}

impl<T: Blank + ?Sized> Blank for &T {
    fn is_blank(&self) -> bool {
        (**self).is_blank()
    }
}

impl<T: Blank> Blank for Option<T> {
    fn is_blank(&self) -> bool {
        match self {
            None => true,
            Some(v) => v.is_blank(),
        }
    }
}

impl<T> Blank for Vec<T> {
    fn is_blank(&self) -> bool {
        self.is_empty()
    }
}

impl<T> Blank for [T] {
    fn is_blank(&self) -> bool {
        self.is_empty()
    }
}

impl<K, V, S> Blank for std::collections::HashMap<K, V, S> {
    fn is_blank(&self) -> bool {
        self.is_empty()
    }
}

impl Blank for bool {
    fn is_blank(&self) -> bool {
        !*self
    }
}

impl Blank for serde_json::Value {
    fn is_blank(&self) -> bool {
        match self {
            serde_json::Value::Null => true,
            serde_json::Value::Bool(b) => !b,
            serde_json::Value::String(s) => s.is_blank(),
            serde_json::Value::Array(a) => a.is_empty(),
            serde_json::Value::Object(o) => o.is_empty(),
            serde_json::Value::Number(_) => false,
        }
    }
}

macro_rules! never_blank {
    ($($t:ty),*) => { $(impl Blank for $t { fn is_blank(&self) -> bool { false } })* };
}
never_blank!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64, char);

/// String extensions from ActiveSupport (`truncate`, `squish`, ...).
pub trait StringExt {
    /// Truncate to `length` characters (including the `...` omission).
    fn truncate(&self, length: usize) -> String;
    /// Truncate with a custom omission string.
    fn truncate_with(&self, length: usize, omission: &str) -> String;
    /// Truncate to at most `count` words.
    fn truncate_words(&self, count: usize) -> String;
    /// Collapse all whitespace runs into single spaces and trim.
    fn squish(&self) -> String;
    /// `"hello"` -> `"Hello"`.
    fn upcase_first(&self) -> String;
    /// Remove leading indentation shared by all lines (`<<~` heredoc).
    fn strip_heredoc(&self) -> String;

    /// `"post"` -> `"posts"`
    fn pluralize(&self) -> String;
    /// `"posts"` -> `"post"`
    fn singularize(&self) -> String;
    /// `"blog_post"` -> `"BlogPost"`
    fn camelize(&self) -> String;
    /// `"BlogPost"` -> `"blog_post"`
    fn underscore(&self) -> String;
    /// `"blog_post"` -> `"blog-post"`
    fn dasherize(&self) -> String;
    /// `"author_id"` -> `"Author"`
    fn humanize(&self) -> String;
    /// `"the_blog_post"` -> `"The Blog Post"`
    fn titleize(&self) -> String;
    /// For a URL: `"Çok güzel!"` -> `"cok-guzel"`
    fn parameterize(&self) -> String;
}

macro_rules! inflections {
    ($($method:ident),*) => {$(
        fn $method(&self) -> String {
            inflector::$method(self.as_ref())
        }
    )*};
}

impl<S: AsRef<str>> StringExt for S {
    inflections!(pluralize, singularize, camelize, underscore, dasherize, humanize, titleize, parameterize);

    fn truncate(&self, length: usize) -> String {
        self.truncate_with(length, "...")
    }

    fn truncate_with(&self, length: usize, omission: &str) -> String {
        let s = self.as_ref();
        if s.chars().count() <= length {
            return s.to_string();
        }
        let keep = length.saturating_sub(omission.chars().count());
        let mut out: String = s.chars().take(keep).collect();
        out.push_str(omission);
        out
    }

    fn truncate_words(&self, count: usize) -> String {
        let words: Vec<&str> = self.as_ref().split_whitespace().collect();
        if words.len() <= count {
            return words.join(" ");
        }
        format!("{}...", words[..count].join(" "))
    }

    fn squish(&self) -> String {
        self.as_ref().split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn upcase_first(&self) -> String {
        let mut c = self.as_ref().chars();
        match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => String::new(),
        }
    }

    fn strip_heredoc(&self) -> String {
        let s = self.as_ref();
        let indent = s.lines().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
        s.lines().map(|l| l.get(indent..).unwrap_or_else(|| l.trim_start())).collect::<Vec<_>>().join("\n")
    }
}

/// Do something that keeps a processor busy for a while without holding up other requests.
pub(crate) async fn unblock<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> crate::Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|e| crate::Error::msg(format!("a task failed: {e}")))
}

/// Escape a string for safe inclusion in HTML text or attribute values.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Remove HTML tags from a string (`strip_tags`).
pub fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for c in input.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// Generate a cryptographically secure random token of `bytes` length, hex-encoded.
pub fn secure_random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

/// Generate a URL-safe random token (`SecureRandom.urlsafe_base64`).
pub fn secure_random_urlsafe(bytes: usize) -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

/// Generate a random token of letters and digits, without those that look alike
/// (`SecureRandom.base58`). 24 characters are as hard to guess as a UUID.
pub fn secure_random_base58(length: usize) -> String {
    use rand::Rng;
    const LETTERS: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    (0..length).map(|_| LETTERS[rand::rngs::OsRng.gen_range(0..LETTERS.len())] as char).collect()
}

/// The known word that someone who wrote `word` may have meant.
pub(crate) fn similar<'a>(word: &str, known: impl Iterator<Item = &'a String>) -> Option<&'a str> {
    let candidates = known.map(|name| (distance(word, name), name.as_str()));
    candidates.filter(|(distance, name)| *distance <= 2 && *distance * 3 <= name.len()).min().map(|(_, name)| name)
}

/// How many letters were added, left out, replaced or swapped with their neighbor.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    // `rows[i][j]` is the distance between the first `i` letters of `a` and the first `j` of `b`.
    let mut rows = vec![(0..=b.len()).collect::<Vec<usize>>()];
    for i in 1..=a.len() {
        let mut row = vec![i];
        for j in 1..=b.len() {
            let replaced = rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
            let mut best = replaced.min(rows[i - 1][j] + 1).min(row[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            row.push(best);
        }
        rows.push(row);
    }
    rows[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_and_present() {
        assert!("".is_blank());
        assert!(" \n".is_blank());
        assert!("a".is_present());
        assert!(None::<String>.is_blank());
        assert!(Some(String::from("x")).is_present());
        assert!(serde_json::json!({}).is_blank());
        assert!(0.is_present());
    }

    #[test]
    fn string_ext() {
        assert_eq!("Once upon a time in a world far far away".truncate(27), "Once upon a time in a wo...");
        assert_eq!("short".truncate(10), "short");
        assert_eq!("  foo   bar \n baz ".squish(), "foo bar baz");
        assert_eq!("one two three four".truncate_words(2), "one two...");
        assert_eq!("  a\n    b\n  c".strip_heredoc(), "a\n  b\nc");
        assert_eq!(escape_html("<a href=\"x\">&</a>"), "&lt;a href=&quot;x&quot;&gt;&amp;&lt;/a&gt;");
        assert_eq!(strip_tags("<p>Hello <b>World</b></p>"), "Hello World");
        assert_eq!(secure_random_hex(16).len(), 32);
        assert!(secure_random_base58(24).chars().all(|c| c.is_ascii_alphanumeric() && !"0OIl".contains(c)));
    }
}
