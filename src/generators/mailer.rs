//! `generate mailer`

use super::Run;
use super::name::checked;
use crate::error::Result;
use crate::support::{camelize, humanize};
use minijinja::context;

pub(super) fn mailer(run: &Run) -> Result<()> {
    let name = run.plain_name()?.without("mailer").given;
    let mut mails = run.rest().iter().map(|mail| checked(mail)).collect::<Result<Vec<_>>>()?;
    let (class, module) = (format!("{}Mailer", camelize(&name)), format!("{name}_mailer"));
    if run.files.is_undoing() {
        let views = run.files.names_in(&format!("app/views/{module}"));
        mails.extend(views.iter().filter_map(|view| view.strip_suffix(".html").map(String::from)));
    }
    let named: Vec<_> = mails.iter().map(|mail| context! { name => mail, subject => humanize(mail) }).collect();
    let views = run.scoped("/", &module);
    run.create(&format!("src/mailers/{module}.rs"), "mailer/mailer.rs", context! { class, views, mails => named })?;
    run.files.declare("src/mailers/mod.rs", &[&format!("mod {module};"), &format!("pub use {module}::{class};")])?;
    for mail in &mails {
        for format in ["html", "text"] {
            let path = format!("app/views/{module}/{mail}.{format}");
            run.create(&path, &format!("mailer/view.{format}"), context! { class, mail, path => run.files.place(&path) })?;
        }
        let preview = format!(".mail_preview(\"{views}/{mail}\", |_app| async {{ {class}::{mail}(\"to@example.org\") }})");
        run.files.insert("src/mailers/mod.rs", "// noolara:mailers", &preview)?;
    }
    Ok(())
}
