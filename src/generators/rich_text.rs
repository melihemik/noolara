//! `generate rich_text`: the editor, and what the texts look like.

use super::Run;
use crate::error::{Error, Result};
use crate::rich_text::TEMPLATES;
use minijinja::context;

const SCRIPTS: &str = "app/javascript/application.js";
const LAYOUT: &str = "app/views/layouts/application.html";
/// The style sheet of the application. Its rules take precedence, so it's the last one.
const STYLES: &str = "{{ stylesheet_link_tag(\"application\"";

pub(super) fn rich_text(run: &Run) -> Result<()> {
    if !run.files.exists(SCRIPTS) && !run.files.is_undoing() {
        return Err(Error::msg(format!("there is no {SCRIPTS}, so there are no pages for an editor")));
    }
    run.files.declare(SCRIPTS, &["import \"trix\"", "import \"@rails/actiontext\""])?;
    let editor = "{{ stylesheet_link_tag(\"trix\", \"rich_text\", data_turbo_track=\"reload\") }}";
    run.files.replace(LAYOUT, STYLES, &format!("{editor}\n    {STYLES}"))?;
    run.create("app/assets/stylesheets/rich_text.css", "rich_text/rich_text.css", context! {})?;
    if run.engine().is_some() {
        // What files look like in all texts is up to the application.
        return Ok(());
    }
    // Those that are most likely to be changed. The framework has them all.
    for (name, content) in TEMPLATES.iter().filter(|(name, _)| ["rich_text/_text.html", "rich_text/_file.html"].contains(name)) {
        run.files.create(&format!("app/views/{name}"), &String::from_utf8_lossy(content))?;
    }
    Ok(())
}

/// The same for generators of forms with such texts, unless there is an editor already.
pub(super) fn ensure_editor(run: &Run) -> Result<()> {
    if run.files.is_undoing() || !run.files.exists(SCRIPTS) || has_editor(run) { Ok(()) } else { rich_text(run) }
}

pub(super) fn has_editor(run: &Run) -> bool {
    run.files.read(SCRIPTS).lines().any(|line| line.starts_with("import") && line.contains("trix"))
}
