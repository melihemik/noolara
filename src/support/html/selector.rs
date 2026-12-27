//! CSS selectors: finding the elements of a tree that are like this.

use super::tree::{Element, Node};

/// What an element has to be like: one of these.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Selector(Vec<Path>);

/// `ul.tags > li`: what an element has to be like, and what leads to it.
#[derive(Debug, Clone, PartialEq)]
struct Path {
    tests: Vec<Test>,
    /// From the nearest one to the farthest.
    before: Vec<(Relation, Vec<Test>)>,
}

/// How an element leads to another one.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Relation {
    /// `a b`: the other one is somewhere in it.
    Around,
    /// `a > b`
    Parent,
    /// `a + b`: the other one comes right after it.
    Previous,
    /// `a ~ b`
    Earlier,
}

#[derive(Debug, Clone, PartialEq)]
enum Test {
    Tag(String),
    Attribute {
        name: String,
        operator: Operator,
        value: String,
        ignores_case: bool,
    },
    /// `:nth-child(2n + 1)` and all those like it: the position is a multiple of the step after the start.
    Position {
        step: i64,
        start: i64,
        is_from_end: bool,
        is_of_tag: bool,
    },
    Is(Selector),
    Not(Selector),
    /// The paths start with the element itself.
    Has(Selector),
    Scope,
    Root,
    Empty,
    Checked,
    Disabled,
    Enabled,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Operator {
    /// `[a]`
    Exists,
    /// `[a=b]`
    Equals,
    /// `[a~=b]`: one of its words, as with `.b`.
    Word,
    /// `[a|=b]`: that, or something that begins with it and a hyphen.
    Language,
    /// `[a^=b]`
    Start,
    /// `[a$=b]`
    End,
    /// `[a*=b]`
    Contains,
}

/// An element, and where it is.
#[derive(Clone, Copy)]
struct Place<'p, 't> {
    element: &'t Element,
    siblings: &'t [Node],
    index: usize,
    parent: Option<&'p Place<'p, 't>>,
}

impl<'p, 't> Place<'p, 't> {
    fn sibling(&self, index: usize) -> Option<Place<'p, 't>> {
        let Node::Element(element) = &self.siblings[index] else { return None };
        Some(Place { element, index, ..*self })
    }

    /// The elements before this one, from the nearest one on.
    fn before(&self) -> impl Iterator<Item = Place<'p, 't>> {
        let place = *self;
        (0..self.index).rev().filter_map(move |index| place.sibling(index))
    }

    fn after(&self) -> impl Iterator<Item = Place<'p, 't>> {
        let place = *self;
        (self.index + 1..self.siblings.len()).filter_map(move |index| place.sibling(index))
    }

    fn parents(&self) -> impl Iterator<Item = &'p Place<'p, 't>> {
        std::iter::successors(self.parent, |place| place.parent)
    }

    /// Go through this element and all those in it, in the order in which they are written.
    fn visit(&self, visitor: &mut dyn FnMut(&Place<'_, 't>)) {
        visitor(self);
        visit(&self.element.children, Some(self), visitor);
    }
}

fn visit<'t>(nodes: &'t [Node], parent: Option<&Place<'_, 't>>, visitor: &mut dyn FnMut(&Place<'_, 't>)) {
    for (index, node) in nodes.iter().enumerate() {
        if let Node::Element(element) = node {
            Place { element, siblings: nodes, index, parent }.visit(visitor);
        }
    }
}

impl Selector {
    /// Read a selector, or say what is wrong with it.
    pub fn parse(css: &str) -> Result<Selector, String> {
        let mut reader = Reader { rest: css };
        let selector = reader.selector(false).and_then(|selector| match reader.rest.chars().next() {
            None => Ok(selector),
            Some(c) => Err(format!("there is a {c:?} too many")),
        });
        selector.map_err(|problem| format!("{css:?} isn't a selector: {problem}"))
    }

    /// The elements among these, and in them, that are like this.
    pub fn find<'t>(&self, nodes: &'t [Node]) -> Vec<&'t Element> {
        let mut found = Vec::new();
        visit(nodes, None, &mut |place| self.collect(place, None, &mut found));
        found
    }

    /// The elements in this one that are like this. It can be a part of the selector itself.
    pub fn find_in<'t>(&self, element: &'t Element) -> Vec<&'t Element> {
        let mut found = Vec::new();
        let place = Place { element, siblings: &[], index: 0, parent: None };
        visit(&element.children, Some(&place), &mut |place| self.collect(place, Some(element), &mut found));
        found
    }

    fn collect<'t>(&self, place: &Place<'_, 't>, scope: Option<&Element>, found: &mut Vec<&'t Element>) {
        if self.matches(place, scope) {
            found.push(place.element);
        }
    }

    fn matches(&self, place: &Place<'_, '_>, scope: Option<&Element>) -> bool {
        self.0.iter().any(|path| all_hold(&path.tests, place, scope) && is_led_to(place, &path.before, scope))
    }
}

/// Whether there is a way through these elements to this one.
fn is_led_to(place: &Place<'_, '_>, before: &[(Relation, Vec<Test>)], scope: Option<&Element>) -> bool {
    let Some(((relation, tests), before)) = before.split_first() else { return true };
    let is_way = |place: &Place<'_, '_>| all_hold(tests, place, scope) && is_led_to(place, before, scope);
    match relation {
        Relation::Around => place.parents().any(is_way),
        Relation::Parent => place.parent.is_some_and(is_way),
        Relation::Previous => place.before().next().is_some_and(|place| is_way(&place)),
        Relation::Earlier => place.before().any(|place| is_way(&place)),
    }
}

fn all_hold(tests: &[Test], place: &Place<'_, '_>, scope: Option<&Element>) -> bool {
    tests.iter().all(|test| test.holds(place, scope))
}

impl Test {
    fn holds(&self, place: &Place<'_, '_>, scope: Option<&Element>) -> bool {
        let element = place.element;
        let has = |name: &str| element.get(name).is_some();
        match self {
            Test::Tag(name) => element.name == *name,
            Test::Attribute { name, operator, value, ignores_case: false } => {
                element.get(name).is_some_and(|actual| operator.holds(&actual, value))
            }
            Test::Attribute { name, operator, value, ignores_case: true } => {
                element.get(name).is_some_and(|actual| operator.holds(&actual.to_lowercase(), &value.to_lowercase()))
            }
            Test::Position { step, start, is_from_end, is_of_tag } => {
                let is_one = |other: &Place<'_, '_>| !is_of_tag || other.element.name == element.name;
                let others = if *is_from_end { place.after().filter(is_one).count() } else { place.before().filter(is_one).count() };
                let distance = others as i64 + 1 - start;
                if *step == 0 { distance == 0 } else { distance % step == 0 && distance / step >= 0 }
            }
            Test::Is(selector) => selector.matches(place, scope),
            Test::Not(selector) => !selector.matches(place, scope),
            Test::Has(selector) => {
                let mut is_there = false;
                let mut look = |other: &Place<'_, '_>| is_there = is_there || selector.matches(other, Some(element));
                visit(&element.children, Some(place), &mut look);
                place.after().for_each(|sibling| sibling.visit(&mut look));
                is_there
            }
            Test::Scope => scope.map_or(place.parent.is_none(), |scope| std::ptr::eq(scope, element)),
            Test::Root => place.parent.is_none(),
            Test::Empty => element.children.is_empty(),
            Test::Checked => match element.name.as_str() {
                "option" => has("selected"),
                "input" => has("checked"),
                _ => false,
            },
            Test::Disabled => is_disabled(place) == Some(true),
            Test::Enabled => is_disabled(place) == Some(false),
        }
    }
}

/// Whether people can't use a part of a form. Others are neither disabled nor enabled.
fn is_disabled(place: &Place<'_, '_>) -> Option<bool> {
    let is_one_of = |names: &[&str], place: &Place<'_, '_>| names.contains(&place.element.name.as_str());
    let is_part = is_one_of(&["button", "fieldset", "input", "optgroup", "option", "select", "textarea"], place);
    let disables = |other: &Place<'_, '_>| is_one_of(&["fieldset", "optgroup", "select"], other) && other.element.get("disabled").is_some();
    is_part.then(|| place.element.get("disabled").is_some() || place.parents().any(disables))
}

impl Operator {
    fn holds(self, actual: &str, value: &str) -> bool {
        match self {
            Operator::Exists => true,
            Operator::Equals => actual == value,
            Operator::Word => actual.split_ascii_whitespace().any(|word| word == value),
            Operator::Language => actual.strip_prefix(value).is_some_and(|rest| rest.is_empty() || rest.starts_with('-')),
            _ if value.is_empty() => false,
            Operator::Start => actual.starts_with(value),
            Operator::End => actual.ends_with(value),
            Operator::Contains => actual.contains(value),
        }
    }
}

struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    fn next(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn take(&mut self, length: usize) -> &'a str {
        let (taken, rest) = self.rest.split_at(length);
        self.rest = rest;
        taken
    }

    fn skip(&mut self, text: &str) -> bool {
        let rest = self.rest.strip_prefix(text);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    fn skip_spaces(&mut self) -> bool {
        let rest = self.rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let is_space = rest.len() < self.rest.len();
        self.rest = rest;
        is_space
    }

    fn expect(&mut self, text: &str) -> Result<(), String> {
        match self.next() {
            _ if self.skip(text) => Ok(()),
            Some(c) => Err(format!("there is a {c:?} where a {text:?} has to be")),
            None => Err(format!("a {text:?} is missing at the end")),
        }
    }

    /// Paths with commas between them. Relative ones start at an element that is already known.
    fn selector(&mut self, is_relative: bool) -> Result<Selector, String> {
        let mut paths = Vec::new();
        loop {
            self.skip_spaces();
            paths.push(self.path(is_relative)?);
            if !self.skip(",") {
                return Ok(Selector(paths));
            }
        }
    }

    fn path(&mut self, is_relative: bool) -> Result<Path, String> {
        let mut before = Vec::new();
        if is_relative {
            before.push((self.relation().unwrap_or(Relation::Around), vec![Test::Scope]));
        }
        loop {
            let tests = self.tests()?;
            let is_space = self.skip_spaces();
            let relation = match self.relation() {
                Some(relation) => relation,
                None if matches!(self.next(), None | Some(',' | ')')) => {
                    before.reverse();
                    return Ok(Path { tests, before });
                }
                None if is_space => Relation::Around,
                None => return Err(format!("nobody knows what {:?} means there", self.next().unwrap_or_default())),
            };
            before.push((relation, tests));
        }
    }

    fn relation(&mut self) -> Option<Relation> {
        let relation = match self.next()? {
            '>' => Relation::Parent,
            '+' => Relation::Previous,
            '~' => Relation::Earlier,
            _ => return None,
        };
        self.take(1);
        self.skip_spaces();
        Some(relation)
    }

    /// What there is to know about a single element: `li.done:first-child`.
    fn tests(&mut self) -> Result<Vec<Test>, String> {
        let mut tests = Vec::new();
        let is_any = self.skip("*");
        if !is_any && self.next().is_some_and(starts_name) {
            tests.push(Test::Tag(self.name()?.to_ascii_lowercase()));
        }
        loop {
            let test = match self.next() {
                Some('#') => self.shorthand("id", Operator::Equals)?,
                Some('.') => self.shorthand("class", Operator::Word)?,
                Some('[') => self.attribute()?,
                Some(':') => self.pseudo_class()?,
                Some(c) if tests.is_empty() && !is_any => return Err(format!("there is a {c:?} where an element has to be")),
                None if tests.is_empty() && !is_any => return Err("an element is missing at the end".into()),
                _ => return Ok(tests),
            };
            tests.push(test);
        }
    }

    /// `#id` and `.class`
    fn shorthand(&mut self, attribute: &str, operator: Operator) -> Result<Test, String> {
        self.take(1);
        let value = self.name()?;
        Ok(Test::Attribute { name: attribute.into(), operator, value, ignores_case: false })
    }

    fn attribute(&mut self) -> Result<Test, String> {
        self.take(1);
        self.skip_spaces();
        let name = self.name()?.to_ascii_lowercase();
        self.skip_spaces();
        let operators = [
            ("=", Operator::Equals),
            ("~=", Operator::Word),
            ("|=", Operator::Language),
            ("^=", Operator::Start),
            ("$=", Operator::End),
            ("*=", Operator::Contains),
        ];
        let Some((_, operator)) = operators.into_iter().find(|(sign, _)| self.skip(sign)) else {
            self.expect("]")?;
            return Ok(Test::Attribute { name, operator: Operator::Exists, value: String::new(), ignores_case: false });
        };
        self.skip_spaces();
        let value = match self.next() {
            Some(quote @ ('"' | '\'')) => self.string(quote)?,
            _ => self.name().map_err(|problem| format!("{problem} (values can be in quotes)"))?,
        };
        self.skip_spaces();
        let ignores_case = self.skip("i") || self.skip("I");
        self.skip_spaces();
        self.expect("]").map_err(|problem| format!("{problem} (values can be in quotes)"))?;
        Ok(Test::Attribute { name, operator, value, ignores_case })
    }

    fn pseudo_class(&mut self) -> Result<Test, String> {
        self.take(1);
        if self.next() == Some(':') {
            return Err("only browsers know about \"::\"".into());
        }
        let name = self.name()?.to_ascii_lowercase();
        let position = |step, start, is_from_end| Test::Position { step, start, is_from_end, is_of_tag: name.ends_with("-of-type") };
        let both_ends = || Selector(vec![Path { tests: vec![position(0, 1, false), position(0, 1, true)], before: Vec::new() }]);
        let test = match name.as_str() {
            "first-child" | "first-of-type" => position(0, 1, false),
            "last-child" | "last-of-type" => position(0, 1, true),
            "only-child" | "only-of-type" => Test::Is(both_ends()),
            "scope" => Test::Scope,
            "root" => Test::Root,
            "empty" => Test::Empty,
            "checked" => Test::Checked,
            "disabled" => Test::Disabled,
            "enabled" => Test::Enabled,
            "is" | "where" | "not" | "has" => {
                self.expect("(")?;
                let selector = self.selector(name == "has")?;
                self.expect(")")?;
                match name.as_str() {
                    "not" => Test::Not(selector),
                    "has" => Test::Has(selector),
                    _ => Test::Is(selector),
                }
            }
            "nth-child" | "nth-of-type" | "nth-last-child" | "nth-last-of-type" => {
                self.expect("(")?;
                let length = self.rest.find(')').ok_or("a \")\" is missing at the end")?;
                let text = self.take(length);
                self.take(1);
                let (step, start) = parse_position(text).ok_or_else(|| format!("{text:?} isn't a position"))?;
                position(step, start, name.contains("-last-"))
            }
            _ => return Err(format!("\":{name}\" isn't known here")),
        };
        Ok(test)
    }

    /// `nav-item`, or `md\:flex` with a character that would mean something else otherwise.
    fn name(&mut self) -> Result<String, String> {
        let mut name = String::new();
        while let Some(c) = self.next() {
            if c == '\\' {
                name.push(self.escaped()?);
            } else if starts_name(c) || (c.is_ascii_digit() && !matches!(name.as_str(), "" | "-")) {
                name.push(c);
                self.take(c.len_utf8());
            } else {
                break;
            }
        }
        match self.next() {
            _ if !matches!(name.as_str(), "" | "-") => Ok(name),
            Some(c) if c.is_ascii_digit() => {
                Err(format!("names don't start with a digit such as {c:?}, but it can be written as [id=\"{c}…\"]"))
            }
            Some(c) => Err(format!("there is a {c:?} where a name has to be")),
            None => Err("a name is missing at the end".into()),
        }
    }

    fn string(&mut self, quote: char) -> Result<String, String> {
        self.take(1);
        let mut text = String::new();
        loop {
            match self.next() {
                Some('\\') => text.push(self.escaped()?),
                Some(c) => {
                    self.take(c.len_utf8());
                    if c == quote {
                        return Ok(text);
                    }
                    text.push(c);
                }
                None => return Err(format!("a {quote:?} is missing at the end")),
            }
        }
    }

    /// `\:` is a colon, and so is `\3a `.
    fn escaped(&mut self) -> Result<char, String> {
        self.take(1);
        let digits = self.rest.bytes().take(6).take_while(u8::is_ascii_hexdigit).count();
        if digits > 0 {
            let code = u32::from_str_radix(self.take(digits), 16).unwrap_or_default();
            if self.next().is_some_and(|c| c.is_ascii_whitespace()) {
                self.take(1);
            }
            return Ok(char::from_u32(code).filter(|c| *c != '\0').unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        let c = self.next().ok_or("there is nothing after the backslash")?;
        self.take(c.len_utf8());
        Ok(c)
    }
}

fn starts_name(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '_' | '-' | '\\') || !c.is_ascii()
}

/// `2n + 1` as step and start.
fn parse_position(text: &str) -> Option<(i64, i64)> {
    let text = text.split_ascii_whitespace().collect::<String>().to_ascii_lowercase();
    let number = |text: &str| text.parse::<i32>().ok().map(i64::from);
    match text.split_once('n') {
        _ if text == "odd" => Some((2, 1)),
        _ if text == "even" => Some((2, 0)),
        None => Some((0, number(&text)?)),
        Some((step, start)) => {
            let step = match step {
                "" | "+" => 1,
                "-" => -1,
                step => number(step)?,
            };
            Some((step, if start.is_empty() { 0 } else { number(start)? }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tree::parse_page;
    use super::*;

    const PAGE: &str = r##"
        <html lang="en-US"><body>
          <nav><a href="/" class="logo nav-item">Home</a> <a href="/posts" class="nav-item">Posts</a></nav>
          <ul id="posts"><li id="post_1" class="post draft">One <b></b></li><li id="post_2" class="post">Two <i>2</i></li><li id="post_3">Three</li></ul>
          <form action="/posts">
            <input name="post[title]" value='He said "hi"' required>
            <input type="checkbox" name="public" checked><input type="checkbox" name="pinned">
            <select name="tag" disabled><option selected>a<option>b</select>
            <fieldset disabled><button class="md:flex 2xl">Save</button></fieldset>
          </form>
          <p>Text</p>
        </body></html>"##;

    /// What tells the elements for a selector apart.
    fn find(css: &str) -> Vec<String> {
        let selector = Selector::parse(css).unwrap_or_else(|problem| panic!("{problem}"));
        let page = parse_page(PAGE);
        let name = |element: &&Element| {
            let attribute = ["id", "name", "href"].into_iter().find_map(|name| element.get(name));
            attribute.unwrap_or_else(|| element.name.clone())
        };
        selector.find(&page).iter().map(name).collect()
    }

    #[test]
    fn single_elements() {
        assert_eq!(find("LI"), ["post_1", "post_2", "post_3"]);
        assert_eq!(find("li.post"), ["post_1", "post_2"]);
        assert_eq!(find(".draft.post#post_1"), ["post_1"]);
        assert_eq!(find("#post_3 , nav,p"), ["nav", "post_3", "p"]);
        assert_eq!(find("*").len(), 21);
        assert_eq!(find("*.logo"), ["/"]);
        assert_eq!(find(r".md\:flex.\32xl"), ["button"]);
        assert_eq!(find(r".md\3a flex"), ["button"]);
        assert_eq!(find("table"), [""; 0]);
    }

    #[test]
    fn attributes() {
        assert_eq!(find("[required]"), ["post[title]"]);
        assert_eq!(find("input[name='post[title]']"), ["post[title]"]);
        assert_eq!(find(r#"[ value = "He said \"hi\"" ]"#), ["post[title]"]);
        assert_eq!(find("a[href^=\"/p\"]"), ["/posts"]);
        assert_eq!(find("[name$='ed'], [name*=bl]"), ["public", "pinned"]);
        assert_eq!(find("[class~=nav-item]"), ["/", "/posts"]);
        assert_eq!(find("[lang|=en]"), ["html"]);
        assert_eq!(find("[lang='EN-us' i]"), ["html"]);
        assert_eq!(find("[lang='EN-us']"), [""; 0]);
        assert_eq!(find("[name^=''], [name$=''], [name*=''], [class~='']"), [""; 0]);
    }

    #[test]
    fn relations() {
        assert_eq!(find("body li"), ["post_1", "post_2", "post_3"]);
        assert_eq!(find("body > li"), [""; 0]);
        assert_eq!(find("html>body>ul>li.post"), ["post_1", "post_2"]);
        assert_eq!(find(".draft + li"), ["post_2"]);
        assert_eq!(find(".draft ~ li"), ["post_2", "post_3"]);
        assert_eq!(find("nav ~ p, nav + p"), ["p"]);
        // The nearest one isn't always the right one.
        assert_eq!(find("body > * option"), ["option", "option"]);
        assert_eq!(find("form > select > option + option"), ["option"]);
    }

    #[test]
    fn positions() {
        assert_eq!(find("li:first-child"), ["post_1"]);
        assert_eq!(find("li:last-child"), ["post_3"]);
        assert_eq!(find("li:nth-child(2)"), ["post_2"]);
        assert_eq!(find("li:nth-child(odd)"), ["post_1", "post_3"]);
        assert_eq!(find("li:nth-child( 2n + 1 )"), ["post_1", "post_3"]);
        assert_eq!(find("li:nth-child(even)"), ["post_2"]);
        assert_eq!(find("li:nth-child(-n+2)"), ["post_1", "post_2"]);
        assert_eq!(find("li:nth-child(n+2)"), ["post_2", "post_3"]);
        assert_eq!(find("li:nth-last-child(1)"), ["post_3"]);
        assert_eq!(find("li:nth-child(0)"), [""; 0]);
        assert_eq!(find("input:first-of-type, input:last-of-type"), ["post[title]", "pinned"]);
        assert_eq!(find("select:first-child"), [""; 0]);
        assert_eq!(find("select:only-of-type, button:only-child"), ["tag", "button"]);
        assert_eq!(find("input:nth-of-type(2)"), ["public"]);
        assert_eq!(find("input:nth-last-of-type(2)"), ["public"]);
    }

    #[test]
    fn states() {
        assert_eq!(find("b:empty, i:empty"), ["b"]);
        assert_eq!(find(":root"), ["html"]);
        assert_eq!(find(":checked"), ["public", "option"]);
        assert_eq!(find("form :disabled"), ["tag", "option", "option", "fieldset", "button"]);
        assert_eq!(find("form :enabled"), ["post[title]", "public", "pinned"]);
    }

    #[test]
    fn others() {
        assert_eq!(find("li:not(.post)"), ["post_3"]);
        assert_eq!(find("li:not(.draft, :last-child)"), ["post_2"]);
        assert_eq!(find(":is(ol, ul) > li:where(.draft)"), ["post_1"]);
        assert_eq!(find("li:has(i)"), ["post_2"]);
        assert_eq!(find("body > :has(> .post)"), ["posts"]);
        assert_eq!(find("body > :has(form button)"), [""; 0]);
        assert_eq!(find("body:has(form button)"), ["body"]);
        assert_eq!(find("li:has(+ li > i), li:has(~ #post_3)"), ["post_1", "post_2"]);
        assert_eq!(find("li:not(:has(*))"), ["post_3"]);
    }

    #[test]
    fn parts() {
        let page = parse_page("<ul><li>a<ul><li>b</li></ul></li></ul>");
        let count = |css: &str| {
            let Node::Element(list) = &page[0] else { panic!("{page:?}") };
            Selector::parse(css).unwrap().find_in(list).len()
        };
        assert_eq!((count("li"), count("ul"), count("ul > li"), count(":scope > li"), count("ul ul > li")), (2, 1, 2, 1, 1));
    }

    #[test]
    fn mistakes() {
        let problem =
            |css: &str| Selector::parse(css).unwrap_err().strip_prefix(&format!("{css:?} isn't a selector: ")).unwrap().to_string();
        assert_eq!(problem(""), "an element is missing at the end");
        assert_eq!(problem("ul >"), "an element is missing at the end");
        assert_eq!(problem("ul,"), "an element is missing at the end");
        assert_eq!(problem("ul > > li"), "there is a '>' where an element has to be");
        assert_eq!(problem("li)"), "there is a ')' too many");
        assert_eq!(problem("li."), "a name is missing at the end");
        assert_eq!(problem("li.$"), "there is a '$' where a name has to be");
        assert_eq!(problem("#1"), "names don't start with a digit such as '1', but it can be written as [id=\"1…\"]");
        assert_eq!(problem("li%"), "nobody knows what '%' means there");
        assert_eq!(problem("[a"), "a \"]\" is missing at the end");
        assert_eq!(problem("[name=post[title]]"), "there is a '[' where a \"]\" has to be (values can be in quotes)");
        assert_eq!(problem("[a=/b]"), "there is a '/' where a name has to be (values can be in quotes)");
        assert_eq!(problem("[a='b]"), "a '\\'' is missing at the end");
        assert_eq!(problem("a:hover"), "\":hover\" isn't known here");
        assert_eq!(problem("a::before"), "only browsers know about \"::\"");
        assert_eq!(problem("li:nth-child(x)"), "\"x\" isn't a position");
        assert_eq!(problem("li:nth-child(2"), "a \")\" is missing at the end");
        assert_eq!(problem("li:not"), "a \"(\" is missing at the end");
        assert_eq!(problem("li:not(a"), "a \")\" is missing at the end");
        assert_eq!(problem("a\\"), "there is nothing after the backslash");
    }
}
