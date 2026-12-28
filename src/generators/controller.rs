//! `generate controller`

use super::Run;
use super::files::functions_in;
use super::name::{Name, checked, is_keyword};
use crate::error::{Error, Result};
use crate::support::{camelize, humanize};
use minijinja::context;

pub(super) fn controller(run: &Run) -> Result<()> {
    let name = run.name()?.without("controller");
    let mut actions = run.rest().iter().map(|action| checked(action)).collect::<Result<Vec<_>>>()?;
    if let Some(action) = actions.iter().find(|action| is_keyword(action)) {
        return Err(Error::msg(format!("an action can't be called {action}, because that means something else in Rust")));
    }
    let class = format!("{}Controller", camelize(&name.given));
    let qualified = name.qualified(&class);
    let (file, views) = (file_of(&name), format!("app/views/{}", name.path(&name.given)));
    let block = format!("impl {class} {{");
    let existing = functions_in(&run.files.read(&file), Some(&block));

    // Actions can be added to a controller that is there already, and be taken from it again.
    let undoes = run.files.is_undoing();
    let is_part = match undoes {
        true => !actions.is_empty() && !existing.iter().all(|action| actions.contains(action)),
        false => run.files.exists(&file),
    };
    if undoes && !is_part {
        let views = run.files.names_in(&views);
        actions.extend(views.iter().filter_map(|view| view.strip_suffix(".html").map(String::from)));
        route(run, &name, &[], &format!("r.controller::<{qualified}>(|r| {{}});"))?;
    }

    let url = format!("/{}", name.path(&name.given));
    let is_api = run.has("api");
    let values = context! { class, actions, url, is_api };
    if is_part {
        let source = if undoes { String::new() } else { run.render("controller/controller.rs", values.clone())? };
        run.files.add_functions(&file, Some(&block), &source, &actions)?;
    } else {
        run.create(&file, "controller/controller.rs", values.clone())?;
        declare(run, &name, &class)?;
    }
    for action in actions.iter().filter(|_| !is_api) {
        let path = format!("{views}/{action}.html");
        let title = humanize(&name.given);
        let place = run.files.place(&path);
        run.create(&path, "controller/view.html", context! { class, action, path => place, title, human => humanize(action) })?;
    }
    let surrounding = [format!("r.controller::<{qualified}>(|r| {{")];
    for action in &actions {
        let base = &name.given;
        let statement = format!("r.get(\"/{base}/{action}\", {qualified}::{action}).name(\"{base}_{action}\");");
        route(run, &name, &surrounding, &statement)?;
    }
    let tests = format!("{}_controller", name.prefixed(&name.given));
    if actions.is_empty() && !undoes { Ok(()) } else { run.tests(&tests, "controller/test.rs", values, &actions) }
}

fn file_of(name: &Name) -> String {
    format!("src/controllers/{}_controller.rs", name.path(&name.given))
}

/// Make the controller known to the modules above it.
pub(super) fn declare(run: &Run, name: &Name, class: &str) -> Result<()> {
    let module = format!("{}_controller", name.given);
    let mut dirs = vec![String::from("src/controllers")];
    for part in &name.namespace {
        dirs.push(format!("{}/{part}", dirs[dirs.len() - 1]));
    }
    let innermost = format!("{}/mod.rs", dirs[dirs.len() - 1]);
    run.files.declare(&innermost, &[&format!("mod {module};"), &format!("pub use {module}::{class};")])?;
    for (dir, part) in dirs.iter().zip(&name.namespace).rev() {
        // Others may still be in there.
        if !run.files.is_undoing() || !run.files.exists(&format!("{dir}/{part}/mod.rs")) {
            run.files.declare(&format!("{dir}/mod.rs"), &[&format!("pub mod {part};")])?;
        }
    }
    Ok(())
}

/// Add to the routes, in the namespace of the controller and further blocks.
pub(super) fn route(run: &Run, name: &Name, blocks: &[String], statement: &str) -> Result<()> {
    if !run.has("routes") {
        return Ok(());
    }
    let namespaces = name.namespace.iter().map(|part| format!("r.namespace(\"{part}\", |r| {{"));
    let blocks: Vec<String> = namespaces.chain(blocks.iter().cloned()).collect();
    run.files.insert_nested("src/routes.rs", "// noolara:routes", &blocks, statement)
}
