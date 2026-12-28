//! Changes to the files of an application, all of which can be taken back: `destroy` runs a
//! generator with [`Files`] that undo what it does.

use crate::error::{Error, Result};
use regex::Regex;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

/// What to do with a file that is there already, but with other content.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum OnConflict {
    Ask,
    Skip,
    Overwrite,
}

pub(super) struct Files {
    root: PathBuf,
    /// The engine that this is, if it isn't an application.
    engine: Option<String>,
    undoes: bool,
    /// Only say what would be done.
    pretends: bool,
    on_conflict: Cell<OnConflict>,
}

impl Files {
    pub fn new(root: &Path, on_conflict: OnConflict) -> Files {
        Files { root: root.to_path_buf(), engine: None, undoes: false, pretends: false, on_conflict: Cell::new(on_conflict) }
    }

    /// Those of an engine, see [`Files::place`].
    pub fn of_engine(self, engine: Option<&str>) -> Files {
        Files { engine: engine.map(String::from), ..self }
    }

    pub fn undoing(self, undoes: bool) -> Files {
        Files { undoes, ..self }
    }

    pub fn pretending(self, pretends: bool) -> Files {
        Files { pretends, ..self }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn is_undoing(&self) -> bool {
        self.undoes
    }

    /// Where a file is. In an engine, `app/views/posts/show.html` is
    /// `app/views/shop/posts/show.html`, because the application has one of this name too.
    pub fn place(&self, path: &str) -> String {
        const SHARED: [&str; 6] =
            ["app/views/layouts", "app/views", "app/javascript", "app/assets/stylesheets", "app/assets/images", "tests/fixtures"];
        let rest = |dir: &str| Some(path.strip_prefix(dir)?).filter(|rest| rest.is_empty() || rest.starts_with('/'));
        let place =
            self.engine.iter().find_map(|engine| SHARED.iter().find_map(|dir| rest(dir).map(|rest| format!("{dir}/{engine}{rest}"))));
        place.unwrap_or_else(|| path.to_string())
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(self.place(path))
    }

    pub fn exists(&self, path: &str) -> bool {
        self.path(path).exists()
    }

    /// The content of a file, or nothing if there is none.
    pub fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.path(path)).unwrap_or_default()
    }

    /// The names of the files in a directory.
    pub fn names_in(&self, dir: &str) -> Vec<String> {
        let entries = std::fs::read_dir(self.path(dir)).into_iter().flatten().flatten();
        let mut names: Vec<String> = entries.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// Write a file.
    pub fn create(&self, path: &str, content: &str) -> Result<()> {
        if self.undoes {
            return self.delete(path);
        }
        let content = self.formatted(path, content);
        match std::fs::read(self.path(path)) {
            Err(_) => {
                self.say("create", path);
                self.write(path, &content)
            }
            Ok(existing) if existing == content.as_bytes() => {
                self.say("identical", path);
                Ok(())
            }
            Ok(_) => {
                self.say("conflict", path);
                if !self.may_overwrite(path)? {
                    self.say("skip", path);
                    return Ok(());
                }
                self.say("force", path);
                self.write(path, &content)
            }
        }
    }

    /// One line about what was done to a file.
    fn say(&self, status: &str, path: &str) {
        say(status, &self.place(path));
    }

    fn by_hand(&self, path: &str, reason: &str, text: &str) {
        self.say("warning", &format!("{path} {reason}. Please add this yourself:"));
        println!("\n{}", indented(text, "    "));
    }

    fn may_overwrite(&self, path: &str) -> Result<bool> {
        let is_asking = self.on_conflict.get() == OnConflict::Ask && !self.pretends;
        if !is_asking || !std::io::stdin().is_terminal() {
            return Ok(self.on_conflict.get() == OnConflict::Overwrite);
        }
        loop {
            print!("      Overwrite {}? [y]es, [n]o, [a]ll, [q]uit: ", self.place(path));
            std::io::stdout().flush()?;
            let mut answer = String::new();
            if std::io::stdin().read_line(&mut answer)? == 0 {
                return Ok(false);
            }
            match answer.trim().to_lowercase().as_str() {
                "y" | "yes" | "" => return Ok(true),
                "n" | "no" => return Ok(false),
                "a" | "all" => {
                    self.on_conflict.set(OnConflict::Overwrite);
                    return Ok(true);
                }
                "q" | "quit" => return Err(Error::msg("stopped; what was written until now stays")),
                _ => {}
            }
        }
    }

    fn write(&self, path: &str, content: &str) -> Result<()> {
        if self.pretends {
            return Ok(());
        }
        let path = self.path(path);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, content).map_err(|e| Error::msg(format!("{}: {e}", path.display())))
    }

    /// Delete a file, and the directories that are empty then.
    fn delete(&self, path: &str) -> Result<()> {
        if !self.exists(path) {
            return Ok(());
        }
        self.say("remove", path);
        if self.pretends {
            return Ok(());
        }
        let path = self.path(path);
        std::fs::remove_file(&path)?;
        for dir in path.ancestors().skip(1).take_while(|dir| *dir != self.root) {
            // Fails if something is in there.
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
        }
        Ok(())
    }

    /// Replace the content of a file that was there before.
    fn change(&self, path: &str, status: &str, old: &str, new: String) -> Result<()> {
        // Whoever formats their code differently finds no other changes.
        let new = if self.formatted(path, old) == old { self.formatted(path, &new) } else { new };
        if new == old {
            self.say("identical", path);
            return Ok(());
        }
        self.say(status, path);
        self.write(path, &new)
    }

    /// Put a statement in front of the line with a comment such as `// noolara:routes`.
    pub fn insert(&self, path: &str, marker: &str, statement: &str) -> Result<()> {
        let content = self.read(path);
        let head = head_of(statement);
        if self.undoes {
            return match without(&content, head) {
                Some(new) => self.change(path, "remove", &content, new),
                None => Ok(()),
            };
        }
        if find(&content, head).is_some() {
            self.say("identical", path);
            return Ok(());
        }
        match insert_before(&content, marker, statement) {
            Some(new) => self.change(path, "insert", &content, new),
            None => {
                self.by_hand(path, &format!("has no line `{marker}` anymore"), statement);
                Ok(())
            }
        }
    }

    /// The same inside of blocks such as `r.namespace("admin", |r| { ... });`, which are added
    /// where they are missing.
    pub fn insert_nested(&self, path: &str, marker: &str, blocks: &[String], statement: &str) -> Result<()> {
        let content = self.read(path);
        let mut place = 0..content.len();
        let mut missing = blocks;
        while let Some((block, rest)) = missing.split_first() {
            let Some(found) = find(&content[place.clone()], head_of(block)) else { break };
            let start = place.start + found.start;
            let Some(body) = body_of(&content, start) else { break };
            (place, missing) = (body, rest);
        }
        if missing.len() == blocks.len() || self.undoes {
            if self.undoes {
                self.insert(path, marker, statement)?;
                return blocks.iter().rev().try_for_each(|block| self.remove_empty(path, block));
            }
            return self.insert(path, marker, &nested(blocks, statement));
        }
        if find(&content[place.clone()], head_of(statement)).is_some() {
            self.say("identical", path);
            return Ok(());
        }
        let line = content[..place.end].rfind('\n').map_or(0, |end| end + 1);
        let closing = &content[line..place.end];
        let indent = format!("{}    ", &closing[..closing.len() - closing.trim_start().len()]);
        let new = if line >= place.start {
            format!("{}{}{}", &content[..line], indented(&nested(missing, statement), &indent), &content[line..])
        } else {
            // `|r| {}`
            format!("{}\n{}{}", &content[..place.end], indented(&nested(missing, statement), ""), &content[place.end..])
        };
        self.change(path, "insert", &content, new)
    }

    /// Remove a block that has nothing in it.
    fn remove_empty(&self, path: &str, block: &str) -> Result<()> {
        let content = self.read(path);
        let start = find(&content, head_of(block)).map(|found| found.start);
        match start.and_then(|start| body_of(&content, start)) {
            Some(body) if content[body.clone()].trim().is_empty() => match without(&content, head_of(block)) {
                Some(new) => self.change(path, "remove", &content, new),
                None => Ok(()),
            },
            _ => Ok(()),
        }
    }

    /// Change a piece of a file, which is an error of its own if someone else has changed it.
    pub fn replace(&self, path: &str, from: &str, to: &str) -> Result<()> {
        let content = self.read(path);
        let (from, to) = if self.undoes { (to, from) } else { (from, to) };
        if find(&content, to).is_some() && (find(&content, from).is_none() || to.contains(from)) {
            self.say("identical", path);
            return Ok(());
        }
        match find(&content, from) {
            Some(found) => {
                let new = format!("{}{}{}", &content[..found.start], to.trim_end(), &content[found.end..]);
                self.change(path, "change", &content, new)
            }
            None if self.undoes => Ok(()),
            None => {
                self.by_hand(path, "was changed", to);
                Ok(())
            }
        }
    }

    /// Put a section at the end of a file.
    pub fn append(&self, path: &str, section: &str) -> Result<()> {
        let content = self.read(path);
        match find(&content, section) {
            Some(own) if self.undoes => {
                let (before, after) = (content[..own.start].trim_end(), content[own.end..].trim());
                let new = [before, after].iter().filter(|part| !part.is_empty()).map(|part| format!("{part}\n")).collect::<Vec<_>>();
                self.change(path, "remove", &content, new.join("\n"))
            }
            Some(_) => {
                self.say("identical", path);
                Ok(())
            }
            None if self.undoes => Ok(()),
            None => self.change(path, "insert", &content, format!("{}\n\n{section}", content.trim_end())),
        }
    }

    /// The lines of a field in a struct, with its attributes.
    pub fn field(&self, path: &str, class: &str, name: &str) -> Option<String> {
        let content = self.read(path);
        let body = body_of(&content, find(&content, &format!("pub struct {class} {{"))?.start)?;
        lines_of(&content, &body, name).map(|lines| content[lines].to_string())
    }

    /// Add a field to a struct, before `created_at`, and import the model that its type is about.
    /// Says whether there is something new.
    pub fn add_field(&self, path: &str, class: &str, name: &str, field: &str, model: &str) -> Result<bool> {
        let content = self.read(path);
        let body = find(&content, &format!("pub struct {class} {{")).and_then(|found| body_of(&content, found.start));
        let Some(body) = body else {
            if !self.undoes {
                self.by_hand(path, &format!("has no struct {class}"), field);
            }
            return Ok(false);
        };
        let own = lines_of(&content, &body, name);
        if self.undoes {
            // Nobody else has anything to do with a field of another type.
            let Some(own) = own.filter(|own| content[own.clone()].contains(&format!("<{model}>"))) else { return Ok(false) };
            let new = format!("{}{}", &content[..own.start], &content[own.end..]);
            self.change(path, "remove", &content, import(&new, model, words(&new, model) > 1))?;
            return Ok(true);
        }
        if own.is_some() {
            self.say("identical", path);
            return Ok(false);
        }
        let at = lines_of(&content, &body, "created_at").map_or(body.end, |line| line.start);
        let new = format!("{}{}{}", &content[..at], indented(field, "    "), &content[at..]);
        self.change(path, "insert", &content, import(&new, model, true))?;
        Ok(true)
    }

    /// Copy functions from `source` to the end of a block such as `impl PagesController {`, or
    /// else of the file.
    pub fn add_functions(&self, path: &str, block: Option<&str>, source: &str, names: &[String]) -> Result<()> {
        let old = self.read(path);
        let mut content = old.clone();
        for name in names {
            let own = function(&content, name);
            if self.undoes {
                content = own.map(|own| without_function(&content, own)).unwrap_or(content);
                continue;
            }
            let Some(code) = function(source, name).filter(|_| own.is_none()).map(|code| &source[code]) else { continue };
            let end = match block {
                None => Some(content.len()),
                Some(block) => find(&content, block).and_then(|found| body_of(&content, found.start)).map(|body| body.end),
            };
            match end {
                Some(end) => content.insert_str(end, &format!("\n{code}")),
                None => content.push_str(&format!("\n{}\n{code}}}\n", block.unwrap_or_default())),
            }
        }
        self.change(path, if self.undoes { "remove" } else { "insert" }, &old, content)
    }

    /// Lines such as `mod post;` and `pub use post::Post;`, or `import "channels"` in a script,
    /// each where the others of its kind are.
    pub fn declare(&self, path: &str, lines: &[&str]) -> Result<()> {
        let content = self.read(path);
        let is_there = |line: &str| content.lines().any(|other| other.trim() == line);
        if self.undoes {
            let keeps = |line: &&str| !lines.contains(&line.trim());
            if !lines.iter().any(|line| is_there(line)) {
                return Ok(());
            }
            let new = tidy(&content.lines().filter(keeps).collect::<Vec<_>>().join("\n"));
            return if new.trim().is_empty() { self.delete(path) } else { self.change(path, "remove", &content, new) };
        }
        let new: Vec<&&str> = lines.iter().filter(|line| !is_there(line)).collect();
        if new.is_empty() {
            self.say("identical", path);
            return Ok(());
        }
        let changed = new.iter().fold(content.clone(), |content, line| declare_in(&content, line));
        if self.exists(path) {
            return self.change(path, "insert", &content, changed);
        }
        self.say("create", path);
        self.write(path, &self.formatted(path, &changed))
    }

    /// Rust code as `rustfmt` writes it in this application, if it's installed.
    fn formatted(&self, path: &str, content: &str) -> String {
        if !path.ends_with(".rs") {
            return content.to_string();
        }
        let dir = if self.root.is_dir() { self.root.as_path() } else { Path::new(".") };
        rustfmt(dir, content).unwrap_or_else(|| content.to_string())
    }
}

fn rustfmt(dir: &Path, content: &str) -> Option<String> {
    let mut command = Command::new("rustfmt");
    command.args(["--edition", "2024", "--emit", "stdout"]).current_dir(dir);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    // It reads everything before it writes something.
    child.stdin.take()?.write_all(content.as_bytes()).ok()?;
    let output = child.wait_with_output().ok()?;
    let formatted = String::from_utf8(output.stdout).ok()?;
    (output.status.success() && !formatted.is_empty()).then_some(formatted)
}

/// One line about what was done.
pub(super) fn say(status: &str, path: &str) {
    let color = match status {
        "create" | "insert" | "change" | "run" => 32,
        "identical" => 34,
        "skip" | "force" | "warning" => 33,
        _ => 31,
    };
    let is_colorful = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
    if is_colorful {
        println!("\x1b[1;{color}m{status:>12}\x1b[0m  {path}");
    } else {
        println!("{status:>12}  {path}");
    }
}

/// The beginning of a statement, by which it's found again when the rest was changed:
/// `r.resources::<PostsController>("posts"`.
fn head_of(statement: &str) -> &str {
    let statement = statement.trim();
    let open = statement.find('(').map_or(0, |at| at + 1);
    let end = statement[open..].find([',', ')', '{', '|', ';']).map_or(statement.len(), |at| open + at);
    statement[..end].trim_end()
}

/// Where a piece of code is, however its lines are broken.
fn find(content: &str, code: &str) -> Option<std::ops::Range<usize>> {
    let code: Vec<char> = code.chars().filter(|c| !c.is_whitespace()).collect();
    let first = *code.first()?;
    'places: for (start, _) in content.match_indices(first) {
        let is_inside_word = first.is_alphanumeric() && content[..start].ends_with(|c: char| c.is_alphanumeric() || c == '_');
        if is_inside_word {
            continue;
        }
        let mut wanted = code.iter().peekable();
        for (at, c) in content[start..].char_indices() {
            let Some(next) = wanted.peek() else { return Some(start..start + at) };
            if c == **next {
                wanted.next();
            } else if c == ',' && matches!(next, ')' | ']' | '}') {
                // Broken lines end with a comma.
            } else if !c.is_whitespace() {
                continue 'places;
            }
        }
        if wanted.peek().is_none() {
            return Some(start..content.len());
        }
    }
    None
}

/// The place after the bracket that belongs to the one at `open`. Brackets in texts and comments
/// don't count.
fn after_bracket(content: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut chars = content[open..].char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + at + 1);
                }
            }
            '"' => {
                while let Some((_, c)) = chars.next() {
                    match c {
                        '\\' => _ = chars.next(),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '/' if chars.peek().is_some_and(|(_, next)| *next == '/') => while chars.next_if(|(_, c)| *c != '\n').is_some() {},
            _ => {}
        }
    }
    None
}

/// What is between the braces of the block that starts at `start`.
fn body_of(content: &str, start: usize) -> Option<std::ops::Range<usize>> {
    let open = start + content[start..].find('{')?;
    Some(open + 1..after_bracket(content, open)? - 1)
}

/// The content without the statement that begins with `head`.
fn without(content: &str, head: &str) -> Option<String> {
    let found = find(content, head)?;
    let open = found.start + content[found.start..].find('(')?;
    let mut end = after_bracket(content, open)?;
    // `r.get(...).name(...)` ends with the last call, but `.job::<A>()` is one of several.
    while !head.starts_with('.') && content[end..].trim_start().starts_with('.') {
        let Some(next) = content[end..].find('(').and_then(|open| after_bracket(content, end + open)) else { break };
        end = next;
    }
    let rest = &content[end..];
    end += rest.len() - rest.trim_start_matches([';', ',']).len();
    let line = content[..found.start].rfind('\n').map_or(0, |at| at + 1);
    let is_alone = content[line..found.start].trim().is_empty();
    // The line break goes as well, if nothing else is in these lines.
    let rest = &content[end..];
    let blank = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    if is_alone && rest[blank..].starts_with('\n') {
        return Some(format!("{}{}", &content[..line], &rest[blank + 1..]));
    }
    Some(format!("{}{}", &content[..found.start], rest))
}

/// The lines of a function, with its comments and attributes.
fn function(content: &str, name: &str) -> Option<std::ops::Range<usize>> {
    let at = find(content, &format!("fn {name}("))?.start;
    let end = body_of(content, at)?.end + 1;
    Some(with_comments(content, at, end))
}

/// The lines of a field in the body of a struct.
fn lines_of(content: &str, body: &std::ops::Range<usize>, field: &str) -> Option<std::ops::Range<usize>> {
    let declares = |line: &str| {
        let name = line.trim_start().trim_start_matches("pub ").trim_start_matches("r#");
        name.strip_prefix(field).is_some_and(|rest| rest.trim_start().starts_with(':'))
    };
    let mut at = body.start;
    for line in content[body.clone()].split_inclusive('\n') {
        if declares(line) {
            return Some(with_comments(content, at, at + line.trim_end().len()));
        }
        at += line.len();
    }
    None
}

/// From the first of the comments and attributes above to the end of the line.
fn with_comments(content: &str, at: usize, end: usize) -> std::ops::Range<usize> {
    let end = end + content[end..].find('\n').map_or(content.len() - end, |line| line + 1);
    let mut start = content[..at].rfind('\n').map_or(0, |line| line + 1);
    while let Some(above) = content[..start].strip_suffix('\n') {
        let line = above.rfind('\n').map_or(0, |line| line + 1);
        if !["//", "#["].iter().any(|mark| above[line..].trim_start().starts_with(mark)) {
            break;
        }
        start = line;
    }
    start..end
}

/// How often a name is in there.
fn words(content: &str, name: &str) -> usize {
    content.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|word| *word == name).count()
}

/// Add a model to `use super::{Post, User};`, or take it out.
fn import(content: &str, model: &str, is_needed: bool) -> String {
    static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^use super::(?:\{([^}]*)\}|(\w+));\n").expect("valid pattern"));
    let found = LINE.captures(content);
    let names = found.as_ref().and_then(|found| found.get(1).or(found.get(2))).map_or("", |names| names.as_str());
    let mut names: BTreeSet<&str> = names.split(',').map(str::trim).filter(|name| !name.is_empty()).collect();
    let is_there = names.contains(model);
    if is_there == is_needed {
        return content.to_string();
    }
    if is_needed {
        names.insert(model)
    } else {
        names.remove(model)
    };
    let line = match names.iter().copied().collect::<Vec<_>>()[..] {
        [] => String::new(),
        [name] => format!("use super::{name};\n"),
        ref names => format!("use super::{{{}}};\n", names.join(", ")),
    };
    let place = match found {
        Some(found) => found.get(0).map_or(0..0, |line| line.range()),
        None => {
            let first = if content.starts_with("use ") { Some(0) } else { content.find("\nuse ").map(|at| at + 1) };
            first.unwrap_or(0)..first.unwrap_or(0)
        }
    };
    format!("{}{line}{}", &content[..place.start], &content[place.end..])
}

/// The names of the functions in a block such as `impl PagesController {`, or else in the file.
pub(super) fn functions_in(content: &str, block: Option<&str>) -> Vec<String> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*(?:pub\s+)?(?:async\s+)?fn\s+(\w+)").expect("valid pattern"));
    let body = match block {
        None => Some(0..content.len()),
        Some(block) => find(content, block).and_then(|found| body_of(content, found.start)),
    };
    let body = &content[body.unwrap_or(0..0)];
    NAME.captures_iter(body).map(|found| found[1].to_string()).collect()
}

/// Take a function out, and the empty line that kept it apart from the others.
fn without_function(content: &str, function: std::ops::Range<usize>) -> String {
    let (before, mut after) = (&content[..function.start], &content[function.end..]);
    if let Some(before) = before.strip_suffix("\n\n") {
        return format!("{before}\n{after}");
    }
    after = after.strip_prefix('\n').unwrap_or(after);
    format!("{before}{after}")
}

fn insert_before(content: &str, marker: &str, text: &str) -> Option<String> {
    let at = content.lines().position(|line| line.trim() == marker)?;
    let start: usize = content.split_inclusive('\n').take(at).map(str::len).sum();
    let line = &content[start..];
    let indent = &line[..line.len() - line.trim_start().len()];
    Some(format!("{}{}{}", &content[..start], indented(text, indent), line))
}

fn nested(blocks: &[String], statement: &str) -> String {
    blocks.iter().rev().fold(statement.trim_end().to_string(), |inner, block| format!("{block}\n{}}});", indented(&inner, "    ")))
}

/// Each line with an indent, and a line break in the end.
fn indented(text: &str, indent: &str) -> String {
    text.trim_end().lines().map(|line| if line.is_empty() { "\n".into() } else { format!("{indent}{line}\n") }).collect()
}

/// One empty line is enough, and there are none at the beginning and the end.
fn tidy(content: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in content.lines() {
        if !(line.trim().is_empty() && lines.last().is_none_or(|last| last.trim().is_empty())) {
            lines.push(line);
        }
    }
    let content = lines.join("\n");
    if content.trim().is_empty() { String::new() } else { content.trim_end().to_string() + "\n" }
}

/// What kind of line this is, and what it's sorted by.
fn kind_of(line: &str) -> Option<(&'static str, &str)> {
    let line = line.trim_end();
    if line.starts_with("import ") {
        // The order of scripts matters.
        return Some(("import", ""));
    }
    for (start, kind) in [("mod ", "mod"), ("pub mod ", "mod"), ("pub use ", "use")] {
        if let Some(name) = line.strip_prefix(start).and_then(|rest| rest.strip_suffix(';')) {
            return Some((kind, name));
        }
    }
    None
}

/// Add a line where those of its kind are, in alphabetical order.
fn declare_in(content: &str, line: &str) -> String {
    let Some((kind, name)) = kind_of(line) else { return format!("{content}{line}\n") };
    let mut lines: Vec<&str> = content.lines().collect();
    let others = lines.iter().enumerate().filter_map(|(at, line)| kind_of(line).filter(|other| other.0 == kind).map(|other| (at, other.1)));
    let others: Vec<(usize, &str)> = others.collect();
    if let Some((last, _)) = others.last() {
        let next = others.iter().find(|(_, other)| kind != "import" && *other > name);
        // The comments and attributes above the next one are about that one.
        let is_about_next = |line: &&&str| ["// ", "/// ", "#["].iter().any(|start| line.starts_with(start));
        let at = next.map_or(last + 1, |(at, _)| at - lines[..*at].iter().rev().take_while(is_about_next).count());
        lines.insert(at, line);
        return lines.join("\n") + "\n";
    }
    // The first of its kind comes after the modules, or after the comments at the top.
    let last_mod = lines.iter().rposition(|line| kind_of(line).is_some_and(|other| other.0 == "mod"));
    let comments = lines.iter().take_while(|line| line.starts_with("//!") || line.starts_with("#![")).count();
    let at = if kind == "import" { lines.len() } else { last_mod.map_or(comments, |at| at + 1) };
    lines.splice(at..at, ["", line, ""]);
    tidy(&lines.join("\n")).trim_start().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTES: &str = "pub fn draw(r: &mut Router) {
    r.controller::<ApplicationController>(|r| {
        r.controller::<PagesController>(|r| r.root(PagesController::home)); // (the first page

        // noolara:routes
    });
}
";

    fn files(dir: &tempfile::TempDir) -> Files {
        Files::new(dir.path(), OnConflict::Skip)
    }

    #[test]
    fn files_are_created_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(&dir);
        files.create("app/views/posts/index.html", "<h1>Posts</h1>\n").unwrap();
        files.create("src/a.rs", "fn  main( ) { }\n").unwrap();
        assert_eq!(files.read("app/views/posts/index.html"), "<h1>Posts</h1>\n");
        if rustfmt(dir.path(), "fn  main( ) { }").is_some() {
            assert_eq!(files.read("src/a.rs"), "fn main() {}\n");
        }
        // Another content is a conflict.
        files.create("app/views/posts/index.html", "new").unwrap();
        assert_eq!(files.read("app/views/posts/index.html"), "<h1>Posts</h1>\n");
        let forcing = Files::new(dir.path(), OnConflict::Overwrite);
        forcing.create("app/views/posts/index.html", "new").unwrap();
        assert_eq!(files.read("app/views/posts/index.html"), "new");
        let pretending = Files::new(dir.path(), OnConflict::Overwrite).pretending(true);
        pretending.create("app/views/posts/index.html", "newer").unwrap();
        pretending.create("b.txt", "").unwrap();
        assert!(files.read("app/views/posts/index.html") == "new" && !files.exists("b.txt"));

        std::fs::write(dir.path().join("app/views/keep"), "").unwrap();
        let undoing = files.undoing(true);
        undoing.create("app/views/posts/index.html", "").unwrap();
        undoing.create("src/a.rs", "").unwrap();
        undoing.create("src/never.rs", "").unwrap();
        assert!(undoing.exists("app/views/keep") && !undoing.exists("app/views/posts") && !undoing.exists("src"));
    }

    #[test]
    fn statements_are_inserted_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("routes.rs"), ROUTES).unwrap();
        let files = files(&dir);
        let marker = "// noolara:routes";
        let posts = "r.resources::<PostsController>(\"posts\");";
        let blocks = ["r.namespace(\"admin\", |r| {".to_string(), "r.namespace(\"shop\", |r| {".to_string()];
        files.insert("routes.rs", marker, posts).unwrap();
        files.insert("routes.rs", marker, posts).unwrap();
        files.insert_nested("routes.rs", marker, &blocks[..1], "r.resources::<admin::PostsController>(\"posts\");").unwrap();
        files.insert_nested("routes.rs", marker, &blocks, "r.resources::<admin::shop::ItemsController>(\"items\");").unwrap();
        files.insert_nested("routes.rs", marker, &blocks[..1], "r.resources::<admin::UsersController>(\"users\");").unwrap();
        let expected = "pub fn draw(r: &mut Router) {
    r.controller::<ApplicationController>(|r| {
        r.controller::<PagesController>(|r| r.root(PagesController::home)); // (the first page

        r.resources::<PostsController>(\"posts\");
        r.namespace(\"admin\", |r| {
            r.resources::<admin::PostsController>(\"posts\");
            r.namespace(\"shop\", |r| {
                r.resources::<admin::shop::ItemsController>(\"items\");
            });
            r.resources::<admin::UsersController>(\"users\");
        });
        // noolara:routes
    });
}
";
        assert_eq!(files.read("routes.rs"), expected);

        // Whatever was changed about the statement goes with it.
        let new = "r.resources::<PostsController>(\n\"posts\", (\")\"), |r| {\n\n        })\n            .name(\"(x\");";
        let changed = expected.replace(posts, new);
        std::fs::write(dir.path().join("routes.rs"), changed).unwrap();
        let undoing = files.undoing(true);
        undoing.insert("routes.rs", marker, posts).unwrap();
        undoing.insert_nested("routes.rs", marker, &blocks[..1], "r.resources::<admin::PostsController>(\"posts\");").unwrap();
        undoing.insert_nested("routes.rs", marker, &blocks, "r.resources::<admin::shop::ItemsController>(\"items\");").unwrap();
        assert!(undoing.read("routes.rs").contains("admin::Users") && !undoing.read("routes.rs").contains("shop"));
        undoing.insert_nested("routes.rs", marker, &blocks[..1], "r.resources::<admin::UsersController>(\"users\");").unwrap();
        assert_eq!(undoing.read("routes.rs"), ROUTES);
    }

    #[test]
    fn lines_are_declared_in_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mod.rs"), "//! Models.\n\nuse x::y;\n").unwrap();
        let files = files(&dir);
        for name in ["post", "user", "comment", "post"] {
            let class = crate::support::camelize(name);
            files.declare("mod.rs", &[&format!("mod {name};"), &format!("pub use {name}::{class};")]).unwrap();
        }
        let expected = "//! Models.\n\nmod comment;\nmod post;\nmod user;\n\npub use comment::Comment;\npub use post::Post;\npub use user::User;\n\nuse x::y;\n";
        // rustfmt has nothing to do.
        assert_eq!(files.read("mod.rs"), expected);
        files.declare("new/mod.rs", &["mod a;", "pub use a::A;"]).unwrap();
        assert_eq!(files.read("new/mod.rs"), "mod a;\n\npub use a::A;\n");
        std::fs::write(dir.path().join("main.rs"), "mod a;\n// For c.\n#[cfg(test)]\nmod c;\n").unwrap();
        files.declare("main.rs", &["mod b;", "mod d;"]).unwrap();
        assert_eq!(files.read("main.rs"), "mod a;\nmod b;\n// For c.\n#[cfg(test)]\nmod c;\nmod d;\n");
        std::fs::write(dir.path().join("application.js"), "// Start\nimport \"a\"\nimport \"controllers\"\n\nstart()\n").unwrap();
        files.declare("application.js", &["import \"channels\""]).unwrap();
        assert_eq!(files.read("application.js"), "// Start\nimport \"a\"\nimport \"controllers\"\nimport \"channels\"\n\nstart()\n");

        let undoing = files.undoing(true);
        undoing.declare("mod.rs", &["mod post;", "pub use post::Post;"]).unwrap();
        assert_eq!(undoing.read("mod.rs"), expected.replace("mod post;\n", "").replace("pub use post::Post;\n", ""));
        undoing.declare("new/mod.rs", &["mod a;", "pub use a::A;"]).unwrap();
        assert!(!undoing.exists("new"));
    }

    #[test]
    fn pieces_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "struct A;\n\nimpl X for A {\n}\n").unwrap();
        let files = files(&dir);
        files.replace("a.rs", "impl X for A {}", "impl X for A {\n    fn x() {}\n}\n").unwrap();
        files.replace("a.rs", "impl X for A {}", "impl X for A {\n    fn x() {}\n}\n").unwrap();
        assert_eq!(files.read("a.rs"), "struct A;\n\nimpl X for A {\n    fn x() {}\n}\n");
        files.replace("a.rs", "impl Y for A {}", "").unwrap();
        files.undoing(true).replace("a.rs", "impl X for A {}", "impl X for A {\n    fn x() {}\n}\n").unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("a.rs")).unwrap(), "struct A;\n\nimpl X for A {}\n");
    }

    #[test]
    fn sections_are_appended_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.toml"), "a = 1\n").unwrap();
        let files = files(&dir);
        for section in ["# B\n[b]\nx = 1\n", "[c]\nx = 2\n", "[d]\n", "[c]\nx=2"] {
            files.append("a.toml", section).unwrap();
        }
        assert_eq!(files.read("a.toml"), "a = 1\n\n# B\n[b]\nx = 1\n\n[c]\nx = 2\n\n[d]\n");
        let undoing = files.undoing(true);
        for (section, rest) in [
            ("[c]\nx = 2\n", "a = 1\n\n# B\n[b]\nx = 1\n\n[d]\n"),
            ("[d]\n", "a = 1\n\n# B\n[b]\nx = 1\n"),
            ("[e]", "a = 1\n\n# B\n[b]\nx = 1\n"),
        ] {
            undoing.append("a.toml", section).unwrap();
            assert_eq!(undoing.read("a.toml"), rest, "without {section}");
        }
    }

    #[test]
    fn fields_are_added_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let before = "//! A post.\n\nuse noolara::prelude::*;\n\n#[derive(Model)]\npub struct Post {\n    pub id: Id,\n    pub created_at: DateTime<Utc>,\n}\n";
        std::fs::write(dir.path().join("post.rs"), before).unwrap();
        let files = files(&dir);
        let comments = "#[has_many(dependent = \"destroy\")]\npub comments: HasMany<Comment>,";
        assert!(files.add_field("post.rs", "Post", "comments", comments, "Comment").unwrap());
        assert!(!files.add_field("post.rs", "Post", "comments", comments, "Comment").unwrap());
        let one = files.read("post.rs");
        let expected = "//! A post.\n\nuse super::Comment;\nuse noolara::prelude::*;\n\n#[derive(Model)]\npub struct Post {\n    pub id: Id,\n    #[has_many(dependent = \"destroy\")]\n    pub comments: HasMany<Comment>,\n    pub created_at: DateTime<Utc>,\n}\n";
        assert_eq!(one, expected);
        files.add_field("post.rs", "Post", "author", "pub author: HasOne<Author>,", "Author").unwrap();
        assert!(files.read("post.rs").contains("use super::{Author, Comment};\n"));

        let undoing = files.undoing(true);
        assert!(undoing.add_field("post.rs", "Post", "author", "", "Author").unwrap());
        assert_eq!(undoing.read("post.rs"), one);
        assert!(!undoing.add_field("post.rs", "Post", "comments", "", "Remark").unwrap(), "of another model");
        assert!(undoing.add_field("post.rs", "Post", "comments", "", "Comment").unwrap());
        assert_eq!(undoing.read("post.rs"), before);
    }

    #[test]
    fn functions_are_copied_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let home = "    /// GET /\n    pub async fn home() {\n        a(\"}\")\n    }\n";
        let about = "    /// GET /about\n    #[x]\n    pub async fn about() {}\n";
        let before = format!("struct A;\n\nimpl A {{\n{home}}}\n\nimpl B {{}}\n");
        std::fs::write(dir.path().join("a.txt"), &before).unwrap();
        let files = files(&dir);
        let source = format!("impl A {{\n    fn other() {{}}\n\n{about}}}\n");
        let block = Some("impl A {");
        let names = ["about".to_string(), "home".into()];
        files.add_functions("a.txt", block, &source, &names).unwrap();
        files.add_functions("a.txt", block, &source, &names).unwrap();
        let after = format!("struct A;\n\nimpl A {{\n{home}\n{about}}}\n\nimpl B {{}}\n");
        assert_eq!(files.read("a.txt"), after);
        assert_eq!(functions_in(&after, block), ["home", "about"]);
        files.add_functions("a.txt", Some("impl C {"), &source, &names[..1]).unwrap();
        assert_eq!(files.read("a.txt"), after, "it's there already");

        let undoing = files.undoing(true);
        undoing.add_functions("a.txt", block, "", &names[..1]).unwrap();
        assert_eq!(undoing.read("a.txt"), before);
        std::fs::write(dir.path().join("a.txt"), &after).unwrap();
        undoing.add_functions("a.txt", block, "", &names[1..]).unwrap();
        assert_eq!(undoing.read("a.txt"), format!("struct A;\n\nimpl A {{\n{about}}}\n\nimpl B {{}}\n"));
    }

    #[test]
    fn heads() {
        for (statement, head) in [
            ("r.resources::<PostsController>(\"posts\");", "r.resources::<PostsController>(\"posts\""),
            ("r.controller::<WelcomeController>(|r| {\n});", "r.controller::<WelcomeController>("),
            (".job::<CleanupJob>()", ".job::<CleanupJob>("),
            (".mail_preview(\"user_mailer/welcome\", |_app| async {})", ".mail_preview(\"user_mailer/welcome\""),
            ("Box::new(m1_create_posts::CreatePosts),", "Box::new(m1_create_posts::CreatePosts"),
        ] {
            assert_eq!(head_of(statement), head);
        }
    }
}
