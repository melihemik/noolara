//! Commands that look at the code of the application.

use super::args::Args;
use crate::config::Config;
use crate::error::Result;
use regex::Regex;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// What a file is written in, as far as that matters here.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Language {
    Rust,
    JavaScript,
    Css,
    Template,
    /// Settings, translations and the like, which are not counted as code.
    Data,
}

impl Language {
    fn of(path: &Path) -> Option<Language> {
        Some(match path.extension()?.to_str()? {
            "rs" => Language::Rust,
            "js" | "mjs" | "ts" => Language::JavaScript,
            "css" | "scss" => Language::Css,
            "html" | "text" | "xml" => Language::Template,
            "toml" | "yml" | "yaml" | "sql" | "md" => Language::Data,
            _ => return None,
        })
    }

    /// The marks around comments of several lines, and in front of others.
    fn comments(self) -> (&'static [(&'static str, &'static str)], &'static [&'static str]) {
        match self {
            Language::Rust | Language::JavaScript => (&[("/*", "*/")], &["//"]),
            Language::Css => (&[("/*", "*/")], &[]),
            Language::Template => (&[("{#", "#}"), ("<!--", "-->")], &[]),
            Language::Data => (&[], &["#", "--"]),
        }
    }
}

/// The files below a directory, in order, without hidden ones and what others have written.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    let is_ours = |path: &PathBuf| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        !name.starts_with('.') && !matches!(name.as_ref(), "target" | "node_modules" | "vendor")
    };
    let expand = |path: PathBuf| if path.is_dir() { files_below(&path) } else { vec![path] };
    paths.into_iter().filter(is_ours).flat_map(expand).collect()
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Count {
    files: usize,
    lines: usize,
    /// Those that are neither empty nor a comment.
    code: usize,
    types: usize,
    functions: usize,
}

impl std::ops::AddAssign for Count {
    fn add_assign(&mut self, other: Count) {
        self.files += other.files;
        self.lines += other.lines;
        self.code += other.code;
        self.types += other.types;
        self.functions += other.functions;
    }
}

fn count(content: &str, language: Language) -> Count {
    static RUST: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        let types = r"^(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait|union)\s+\w";
        let functions = r#"^(?:pub(?:\([^)]*\))?\s+)?(?:(?:const|async|unsafe|extern(?:\s+"[^"]*")?)\s+)*fn\s+\w"#;
        [types, functions].map(|pattern| Regex::new(pattern).expect("valid pattern"))
    });
    static JAVASCRIPT: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        let types = r"^(?:export\s+)?(?:default\s+)?class\b";
        let functions = r"\bfunction\b|^(?:(?:static|async|get|set)\s+)*#?[\w$]+\([^)]*\)\s*\{|\)\s*=>\s*\{";
        [types, functions].map(|pattern| Regex::new(pattern).expect("valid pattern"))
    });
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:if|for|while|switch|catch)\b").expect("valid pattern"));

    let (around, before) = language.comments();
    let mut count = Count { files: 1, ..Count::default() };
    let mut inside: Option<&str> = None;
    for line in content.lines().map(str::trim) {
        count.lines += 1;
        if let Some(end) = inside {
            if line.contains(end) {
                inside = None;
            }
            continue;
        }
        if line.is_empty() || before.iter().any(|mark| line.starts_with(mark)) {
            continue;
        }
        if let Some((start, end)) = around.iter().find(|(start, _)| line.starts_with(start)) {
            match line[start.len()..].split_once(end) {
                Some((_, rest)) if !rest.trim().is_empty() => {}
                Some(_) => continue,
                None => {
                    inside = Some(end);
                    continue;
                }
            }
        }
        count.code += 1;
        let (types, functions) = match language {
            Language::Rust => (RUST[0].is_match(line), RUST[1].is_match(line)),
            Language::JavaScript => (JAVASCRIPT[0].is_match(line), JAVASCRIPT[1].is_match(line) && !BLOCK.is_match(line)),
            _ => (false, false),
        };
        count.types += usize::from(types);
        count.functions += usize::from(functions);
    }
    count
}

/// Files belong to the first of these that they are in.
const PARTS: &[(&str, &str)] = &[
    ("Controllers", "src/controllers"),
    ("Models", "src/models"),
    ("Mailers", "src/mailers"),
    ("Mailboxes", "src/mailboxes"),
    ("Jobs", "src/jobs"),
    ("Channels", "src/channels"),
    ("Tasks", "src/tasks"),
    ("Database", "src/db"),
    ("Other Rust code", "src"),
    ("Views", "app/views"),
    ("JavaScript", "app/javascript"),
    ("Styles", "app/assets"),
    ("Tests", "tests"),
];

/// `rails stats`
pub(super) fn stats(config: &Config, _: &Args) -> Result<()> {
    println!("{}", statistics(&config.root));
    Ok(())
}

fn statistics(root: &Path) -> String {
    let mut counts = vec![Count::default(); PARTS.len()];
    for dir in ["src", "app", "tests"] {
        for path in files_below(&root.join(dir)) {
            let part = PARTS.iter().position(|(_, dir)| path.starts_with(root.join(dir)));
            let language = Language::of(&path).filter(|language| *language != Language::Data);
            if let (Some(part), Some(language)) = (part, language) {
                counts[part] += count(&String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()), language);
            }
        }
    }

    let mut text = String::new();
    let mut row = |name: &str, cells: [String; 7]| {
        let [files, lines, code, types, functions, per_type, per_function] = cells;
        let _ = writeln!(text, "{name:<16}{files:>7}{lines:>8}{code:>8}{types:>7}{functions:>11}{per_type:>13}{per_function:>10}");
    };
    row("", ["Files", "Lines", "Code", "Types", "Functions", "Fns per type", "Code/fn"].map(String::from));
    let per = |a: usize, b: usize| a.checked_div(b).map_or(String::new(), |ratio| ratio.to_string());
    let cells = |c: Count| {
        let [files, lines, code, types, functions] = [c.files, c.lines, c.code, c.types, c.functions].map(|count| count.to_string());
        [files, lines, code, types, functions, per(c.functions, c.types), per(c.code, c.functions)]
    };
    let mut total = Count::default();
    for ((name, _), count) in PARTS.iter().zip(&counts).filter(|(_, count)| count.files > 0) {
        row(name, cells(*count));
        total += *count;
    }
    row("Total", cells(total));
    let tests = counts[PARTS.len() - 1].code;
    let code = total.code - tests;
    let ratio = if code == 0 { 0.0 } else { tests as f64 / code as f64 };
    let _ = write!(text, "\nCode: {code} lines, tests: {tests} lines, ratio 1:{ratio:.1}");
    text
}

/// `rails notes`
pub(super) fn notes(config: &Config, args: &Args) -> Result<()> {
    let words = args.option("--annotations").unwrap_or("TODO,FIXME,OPTIMIZE");
    let found = annotations(&config.root, &words.split(',').map(str::trim).filter(|word| !word.is_empty()).collect::<Vec<_>>());
    println!("{}", if found.is_empty() { "There are none.".into() } else { found });
    Ok(())
}

fn annotations(root: &Path, words: &[&str]) -> String {
    let words = words.iter().map(|word| regex::escape(word)).collect::<Vec<_>>().join("|");
    let pattern = format!(r"(?://[/!]?|#|/\*+|^\s*\*|<!--|--)\s*({words})\b(?:\([^)]*\))?:?\s*(.*?)\s*(?:\*/|#\}}|-->)?\s*$");
    let Ok(pattern) = Regex::new(&pattern) else { return String::new() };
    let mut text = String::new();
    for dir in ["src", "app", "config", "lib", "tests"] {
        for path in files_below(&root.join(dir)) {
            if Language::of(&path).is_none() {
                continue;
            }
            let content = String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned();
            let found = content.lines().enumerate().filter_map(|(at, line)| pattern.captures(line).map(|found| (at + 1, found)));
            let notes: Vec<(usize, String)> = found.map(|(line, found)| (line, format!("[{}] {}", &found[1], &found[2]))).collect();
            let width = notes.last().map_or(0, |(line, _)| line.to_string().len());
            for (at, (line, note)) in notes.iter().enumerate() {
                if at == 0 {
                    let _ = writeln!(
                        text,
                        "{}{}:",
                        if text.is_empty() { "" } else { "\n" },
                        path.strip_prefix(root).unwrap_or(&path).display()
                    );
                }
                let _ = writeln!(text, "  {line:>width$}  {}", note.trim_end());
            }
        }
    }
    text.truncate(text.trim_end().len());
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        dir
    }

    #[test]
    fn code_is_counted() {
        let rust = "//! About\n\n/* long\n   comment */\npub(crate) struct Post {\n    fn_name: u8, // not a function\n}\n\nimpl Post {\n    pub async fn a() {}\n    const fn b() {}\n}\n";
        assert_eq!(count(rust, Language::Rust), Count { files: 1, lines: 12, code: 7, types: 1, functions: 2 });
        let js = "import { Controller } from \"x\"\n\nexport default class extends Controller {\n  // Says hello\n  connect() {\n    if (this.a) {\n    }\n    list.map((a) => {\n    })\n  }\n}\n";
        assert_eq!(count(js, Language::JavaScript), Count { files: 1, lines: 11, code: 9, types: 1, functions: 2 });
        let html = "{# About\n   this #}\n<p>a</p>\n{# one #}\n{# two #}<b>x</b>\n<!--\n<i>\n-->\n";
        assert_eq!(count(html, Language::Template), Count { files: 1, lines: 8, code: 2, ..Default::default() });
        assert_eq!(count("/* a */\nb {\n}\n", Language::Css).code, 2);
    }

    #[test]
    fn statistics_of_an_application() {
        let app = app(&[
            ("src/main.rs", "fn main() {}\n"),
            ("src/models/post.rs", "pub struct Post;\nimpl Post {\n    fn a() {}\n    fn b() {}\n}\n"),
            ("src/models/admin/user.rs", "struct User;\n"),
            ("app/views/posts/index.html", "<p>\n"),
            ("app/javascript/vendor/big.js", "a()\n"),
            ("app/assets/images/a.png", "x"),
            ("tests/fixtures/posts.yml", "one:\n"),
            ("tests/a.rs", "#[test]\nfn a() {\n}\n"),
            ("target/debug/x.rs", "fn x() {}\n"),
        ]);
        let expected = "                  Files   Lines    Code  Types  Functions Fns per type   Code/fn\n\
                        Models                2       6       6      2          2            1         3\n\
                        Other Rust code       1       1       1      0          1                      1\n\
                        Views                 1       1       1      0          0                       \n\
                        Tests                 1       3       3      0          1                      3\n\
                        Total                 5      11      11      2          4            2         2\n\n\
                        Code: 8 lines, tests: 3 lines, ratio 1:0.4";
        assert_eq!(statistics(app.path()), expected);
        assert!(statistics(&app.path().join("nothing")).ends_with("Code: 0 lines, tests: 0 lines, ratio 1:0.0"));
    }

    #[test]
    fn annotations_are_found() {
        let app = app(&[
            ("src/a.rs", "fn a() {} // TODO: say hello\nlet todo = \"TODO\";\n\n\n\n\n\n\n/// FIXME(ada): this is wrong\n/* HACK */\n"),
            ("app/views/a.html", "{# TODO translate #}\n<!-- OPTIMIZE: too many queries -->\n"),
            ("config/settings.toml", "# TODO\n# TODOS are none\n"),
        ]);
        let words = ["TODO", "FIXME", "OPTIMIZE"];
        let expected = "src/a.rs:\n  1  [TODO] say hello\n  9  [FIXME] this is wrong\n\n\
                        app/views/a.html:\n  1  [TODO] translate\n  2  [OPTIMIZE] too many queries\n\n\
                        config/settings.toml:\n  1  [TODO]";
        assert_eq!(annotations(app.path(), &words), expected);
        assert_eq!(annotations(app.path(), &["HACK"]), "src/a.rs:\n  10  [HACK]");
        assert_eq!(annotations(app.path(), &["C++"]), "");
    }
}
