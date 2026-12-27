//! What a keyboard sends.

use serde_json::{Value, json};

/// Messages for the tab, see [`Tab::press`](super::tab::Tab::press).
pub(super) type Events = Vec<(&'static str, Value)>;

/// Keys with a name, and the number that old scripts know them by.
const NAMED: [(&str, u32); 14] = [
    ("Enter", 13),
    ("Tab", 9),
    ("Escape", 27),
    ("Backspace", 8),
    ("Delete", 46),
    ("Insert", 45),
    ("ArrowLeft", 37),
    ("ArrowUp", 38),
    ("ArrowRight", 39),
    ("ArrowDown", 40),
    ("Home", 36),
    ("End", 35),
    ("PageUp", 33),
    ("PageDown", 34),
];

const MODIFIERS: [(&str, u32, u32); 4] = [("Alt", 1, 18), ("Control", 2, 17), ("Meta", 4, 91), ("Shift", 8, 16)];

/// Nobody wants to wait for more than this to be typed. What comes before it is pasted.
const TYPED: usize = 200;

/// Write a text, key by key, so that scripts hear about it as if a person did it.
pub(super) fn typing(text: &str) -> Events {
    let start = text.char_indices().rev().nth(TYPED - 1).map_or(0, |(start, _)| start);
    let (pasted, typed) = text.split_at(start);
    let mut events: Events = if pasted.is_empty() { Vec::new() } else { vec![("Input.insertText", json!({ "text": pasted }))] };
    for c in typed.replace("\r\n", "\n").chars() {
        match c {
            '\n' => events.extend(named("Enter", 13, 0)),
            '\t' => events.extend(named("Tab", 9, 0)),
            ' '..='~' => events.extend(character(c, 0)),
            // Most keyboards don't have a key for it.
            _ => events.push(("Input.insertText", json!({ "text": c.to_string() }))),
        }
    }
    events
}

/// Press a key, maybe while others are held down: `Enter`, `a`, `Control+Shift+ArrowLeft`.
pub(super) fn shortcut(keys: &str) -> Result<Events, String> {
    let (held, key) = match keys.strip_suffix('+') {
        // The key can be a plus itself.
        Some(held) if held.is_empty() || held.ends_with('+') => (held, "+"),
        _ => keys.rsplit_once('+').unwrap_or(("", keys)),
    };
    let (mut before, mut after, mut modifiers) = (Events::new(), Events::new(), 0);
    for name in held.split('+').filter(|name| !name.is_empty()) {
        let known = MODIFIERS.iter().find(|(known, _, _)| *known == name);
        let (_, bit, number) = known.ok_or_else(|| format!("{name:?} can't be held down, only Alt, Control, Meta and Shift"))?;
        modifiers |= bit;
        before.push(event("rawKeyDown", name, &format!("{name}Left"), *number, modifiers));
        after.insert(0, event("keyUp", name, &format!("{name}Left"), *number, modifiers & !bit));
    }
    let mut characters = key.chars();
    let pressed = match (NAMED.iter().find(|(known, _)| *known == key), characters.next(), characters.next()) {
        (Some((name, number)), ..) => named(name, *number, modifiers),
        _ if key == "Space" => character(' ', modifiers),
        (None, Some(c @ ' '..='~'), None) => character(c, modifiers),
        (None, Some('F'), Some('1'..='9')) if key[1..].parse::<u32>().is_ok_and(|number| number <= 12) => {
            named(key, 111 + key[1..].parse::<u32>().unwrap_or_default(), modifiers)
        }
        _ => return Err(format!("there is no key {key:?}")),
    };
    before.extend(pressed);
    before.extend(after);
    Ok(before)
}

fn event(kind: &str, key: &str, code: &str, number: u32, modifiers: u32) -> (&'static str, Value) {
    let event = json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": number, "modifiers": modifiers });
    ("Input.dispatchKeyEvent", event)
}

fn named(name: &str, number: u32, modifiers: u32) -> Events {
    let mut down = event("rawKeyDown", name, name, number, modifiers);
    if name == "Enter" {
        // This one also writes something.
        down.1["type"] = "keyDown".into();
        down.1["text"] = "\r".into();
    }
    vec![down, event("keyUp", name, name, number, modifiers)]
}

fn character(c: char, modifiers: u32) -> Events {
    let upper = c.to_ascii_uppercase();
    let (code, number) = match upper {
        'A'..='Z' => (format!("Key{upper}"), u32::from(upper)),
        '0'..='9' => (format!("Digit{upper}"), u32::from(upper)),
        ' ' => ("Space".to_string(), 32),
        _ => (String::new(), 0),
    };
    let key = c.to_string();
    let mut down = event("keyDown", &key, &code, number, modifiers);
    // With these it's a command, and nothing is written.
    if modifiers & !8 == 0 {
        down.1["text"] = key.as_str().into();
    } else if upper == 'A' {
        // Some systems leave it to the browser's menu.
        down.1["commands"] = json!(["selectAll"]);
    }
    vec![down, event("keyUp", &key, &code, number, modifiers)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(events: &Events) -> String {
        let write = |(method, params): &(&str, Value)| match *method {
            "Input.insertText" => format!("paste {}", params["text"]),
            _ => {
                let direction = if params["type"] == "keyUp" { "-" } else { "+" };
                let text = params["text"].as_str().map_or(String::new(), |text| format!("={text:?}"));
                format!("{direction}{}{text}", params["key"].as_str().unwrap())
            }
        };
        events.iter().map(write).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn texts() {
        assert_eq!(summary(&typing("aB\nç")), r#"+a="a" -a +B="B" -B +Enter="\r" -Enter paste "ç""#);
        assert_eq!(typing(""), []);
        let long = format!("{}{}", "ç".repeat(1_000), "x".repeat(TYPED));
        let events = typing(&long);
        assert_eq!((events.len(), events[0].1["text"].as_str().unwrap().chars().count()), (1 + 2 * TYPED, 1_000));
    }

    #[test]
    fn shortcuts() {
        let check = |keys: &str, expected: &str| assert_eq!(summary(&shortcut(keys).unwrap()), expected, "{keys}");
        check("Enter", r#"+Enter="\r" -Enter"#);
        check("Control+a", "+Control +a -a -Control");
        check("Control+Shift+ArrowLeft", "+Control +Shift +ArrowLeft -ArrowLeft -Shift -Control");
        check("Shift+x", r#"+Shift +x="x" -x -Shift"#);
        check("+", r#"++="+" -+"#);
        check("Control++", "+Control ++ -+ -Control");
        check("Space", r#"+ =" " - "#);
        check("F11", "+F11 -F11");
        assert_eq!(shortcut("F1").unwrap()[0].1["windowsVirtualKeyCode"], 112);
        for unknown in ["Return", "Ctrl+a", "", "F13", "Control+", "a+b"] {
            assert!(shortcut(unknown).is_err(), "{unknown}");
        }
    }
}
