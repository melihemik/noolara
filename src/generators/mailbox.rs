//! `generate mailbox`

use super::Run;
use crate::error::Result;
use crate::support::camelize;
use minijinja::context;

const DIR: &str = "src/mailboxes";
const MODULE: &str = "src/mailboxes/mod.rs";
const HINT: &str = "\
In development, /noolara/mailbox has a form for writing mails to the app. src/mailboxes/mod.rs says
which mailbox gets which mail, and where they come from in production.";

pub(super) fn mailbox(run: &Run) -> Result<()> {
    let name = run.plain_name()?.without("mailbox").given;
    let (class, module) = (format!("{}Mailbox", camelize(&name)), format!("{name}_mailbox"));
    if !run.files.exists(MODULE) {
        run.hint(HINT);
    }
    if !run.files.is_undoing() {
        connect(run)?;
    }
    run.create(&format!("{DIR}/{module}.rs"), "mailbox/mailbox.rs", context! { class, name })?;
    run.files.declare(MODULE, &[&format!("mod {module};"), &format!("pub use {module}::{class};")])?;
    run.files.insert(MODULE, "// noolara:mailboxes", &format!(".mailbox::<{class}>(\"{name}\")"))?;
    run.test(&module, "mailbox/test.rs", context! { class, name })?;
    if run.files.is_undoing() && is_empty(run)? {
        connect(run)?;
    }
    Ok(())
}

/// Most applications get no mails, so new ones know nothing about mailboxes.
fn connect(run: &Run) -> Result<()> {
    if run.files.is_undoing() || !run.files.exists(MODULE) {
        run.create(MODULE, "mailbox/mod.rs", context! {})?;
    }
    run.files.declare("src/lib.rs", &["pub mod mailboxes;"])?;
    let mailers = ".include(mailers::register)";
    run.files.replace("src/lib.rs", mailers, &format!("{mailers}\n        .include(mailboxes::register)"))
}

/// Whether there is no mailbox anymore, and nothing that somebody else has written.
fn is_empty(run: &Run) -> Result<bool> {
    let (module, new) = (run.files.read(MODULE), run.render("mailbox/mod.rs", context! {})?);
    Ok(module.split_whitespace().eq(new.split_whitespace()))
}
