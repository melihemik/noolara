//! The templates of the generators. An application can have its own in `lib/templates`.

use crate::error::{Error, Result};
use minijinja::syntax::SyntaxConfig;
use minijinja::{AutoEscape, Environment, UndefinedBehavior, Value, context};
use std::path::Path;

macro_rules! templates {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("templates/", $path, ".tt")))),*]
    };
}

pub(super) use templates;

/// Where each one is, without the extension `.tt`, and what it says.
pub(super) const TEMPLATES: &[(&str, &str)] = templates![
    "app/src/db/migrate/mod.rs",
    "app/src/db/schema.rs",
    "authentication/authentication.rs",
    "authentication/connection.rs",
    "authentication/passwords_controller.rs",
    "authentication/passwords_edit.html",
    "authentication/passwords_mailer.rs",
    "authentication/passwords_new.html",
    "authentication/registrations_controller.rs",
    "authentication/registrations_new.html",
    "authentication/reset.html",
    "authentication/reset.text",
    "authentication/session.rs",
    "authentication/sessions_controller.rs",
    "authentication/sessions_new.html",
    "authentication/test.rs",
    "authentication/user.rs",
    "authentication/users.yml",
    "channel/channel.js",
    "channel/channel.rs",
    "channel/consumer.js",
    "controller/controller.rs",
    "controller/test.rs",
    "controller/view.html",
    "integration_test/test.rs",
    "job/job.rs",
    "mailbox/mailbox.rs",
    "mailbox/mod.rs",
    "mailbox/test.rs",
    "mailer/mailer.rs",
    "mailer/view.html",
    "mailer/view.text",
    "migration/create_table.rs",
    "migration/migration.rs",
    "model/fixtures.yml",
    "model/model.rs",
    "rich_text/rich_text.css",
    "scaffold/_form.html",
    "scaffold/_record.html",
    "scaffold/api_controller.rs",
    "scaffold/api_test.rs",
    "scaffold/controller.rs",
    "scaffold/edit.html",
    "scaffold/index.html",
    "scaffold/new.html",
    "scaffold/show.html",
    "scaffold/system_test.rs",
    "scaffold/test.rs",
    "stimulus/controller.js",
    "system_test/main.rs",
    "system_test/test.rs",
    "task/task.rs",
];

/// `<%= title %>`, `<% if is_published %>` and `<%# a remark %>`.
fn environment() -> Result<Environment<'static>> {
    let syntax = SyntaxConfig::builder()
        .block_delimiters("<%", "%>")
        .variable_delimiters("<%=", "%>")
        .comment_delimiters("<%#", "%>")
        .build()
        .map_err(|e| Error::msg(e.to_string()))?;
    let mut env = Environment::new();
    env.set_syntax(syntax);
    env.set_auto_escape_callback(|_| AutoEscape::None);
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_keep_trailing_newline(true);
    env.set_trim_blocks(true);
    env.set_lstrip_blocks(true);
    Ok(env)
}

/// What all templates know about where they are. Those of an engine are in `shop/`, as are its
/// scripts, and its tests find it at `/shop`.
pub(super) fn of_engine(engine: Option<&str>) -> Value {
    let (prefix, mount) = engine.map(|engine| (format!("{engine}/"), format!("/{engine}"))).unwrap_or_default();
    context! { engine, prefix, mount }
}

/// Fill in a template of an application that is at `root`.
pub(super) fn render(root: &Path, name: &str, values: Value) -> Result<String> {
    let own = std::fs::read_to_string(root.join(format!("lib/templates/{name}.tt"))).ok();
    let source = match TEMPLATES.iter().find(|(known, _)| *known == name) {
        _ if own.is_some() => own.unwrap_or_default(),
        Some((_, source)) => source.to_string(),
        None => return Err(Error::msg(format!("there is no template {name}"))),
    };
    fill(name, &source, values)
}

pub(super) fn fill(name: &str, source: &str, values: Value) -> Result<String> {
    let text = environment()?.render_named_str(name, source, values);
    text.map_err(|e| Error::msg(format!("the template {name} of the generator doesn't work: {e:#}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax() {
        let source =
            "<%# nothing %>\n<% for name in names %>\n  <%= name %>: {{ <%= name %>.x }}<% if name == 'b' %>!<% endif %>\n\n<% endfor %>\n";
        let text = fill("x", source, context! { names => ["a", "b"] }).unwrap();
        assert_eq!(text, "  a: {{ a.x }}\n  b: {{ b.x }}!\n");
        assert!(fill("x", "<%= missing %>", context! {}).is_err());
    }

    #[test]
    fn own_templates() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("lib/templates/job")).unwrap();
        std::fs::write(dir.path().join("lib/templates/job/job.rs.tt"), "// <%= class %>\n").unwrap();
        assert_eq!(render(dir.path(), "job/job.rs", context! { class => "AJob" }).unwrap(), "// AJob\n");
        assert!(render(dir.path(), "job/other.rs", context! {}).is_err());
    }

    #[test]
    fn all_files_are_known() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/generators/templates");
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let mut known = TEMPLATES.iter().chain(super::super::app::FILES).chain(super::super::app::ENGINE_FILES);
                    assert!(known.any(|(known, _)| format!("{known}.tt") == name), "{name}");
                }
            }
        }
    }
}
