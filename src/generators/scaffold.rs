//! `generate scaffold`, `scaffold_controller` and `resource`

use super::Run;
use super::controller::{declare, route};
use super::model::Blueprint;
use super::name::Name;
use super::rich_text::ensure_editor;
use super::system_test;
use crate::error::Result;
use crate::support::camelize;
use minijinja::context;

pub(super) fn scaffold(run: &Run) -> Result<()> {
    let blueprint = Blueprint::parse(run)?;
    blueprint.write(run)?;
    write_controller(run, &blueprint)
}

pub(super) fn scaffold_controller(run: &Run) -> Result<()> {
    write_controller(run, &Blueprint::parse(run)?)
}

/// The controller has the name of the model in the plural.
fn controller_of(blueprint: &Blueprint) -> (Name, String) {
    let name = Name { given: blueprint.name.many(), ..blueprint.name.clone() };
    let class = format!("{}Controller", camelize(&name.given));
    (name, class)
}

pub(super) fn resource(run: &Run) -> Result<()> {
    let blueprint = Blueprint::parse(run)?;
    blueprint.write(run)?;
    let (name, class) = controller_of(&blueprint);
    let file = format!("src/controllers/{}_controller.rs", name.path(&name.given));
    let url = format!("/{}", name.path(&name.given));
    run.create(&file, "controller/controller.rs", context! { class, url, is_resource => true, is_api => true, actions => [(); 0] })?;
    declare(run, &name, &class)?;
    route(run, &name, &[], &format!("r.resources::<{}>(\"{}\");", name.qualified(&class), name.given))
}

fn write_controller(run: &Run, blueprint: &Blueprint) -> Result<()> {
    let (name, class) = controller_of(blueprint);
    let (one, many) = (blueprint.name.one(), blueprint.name.many());
    let is_api = run.has("api");
    let (db, test_db) = match run.database() {
        None => ("c.db()?".to_string(), "client.db()".to_string()),
        Some(name) => (format!("c.db_of(\"{name}\")?"), format!("client.app().db_of(\"{name}\").unwrap()")),
    };
    // What isn't in the table has to be loaded.
    let includes: Vec<&str> = blueprint.fields.iter().filter(|field| !field.has_column()).map(|field| field.name.as_str()).collect();
    let human = blueprint.name.human();
    let humans = blueprint.name.humans();
    let values = context! {
        controller => class,
        class => blueprint.name.class(),
        one, many, human, humans, db, test_db,
        lower => lowercase(&human),
        lowers => lowercase(&humans),
        namespace => blueprint.name.namespace,
        // The names of the routes: `admin_post`, and `news_index` where there is no plural.
        route => name.prefixed(&one),
        routes => if one == many { name.prefixed(&format!("{many}_index")) } else { name.prefixed(&many) },
        url => format!("/{}", name.path(&many)),
        library => run.library(),
        fields => blueprint.fields.iter().map(|field| field.to_value(&one)).collect::<Vec<_>>(),
        params => blueprint.fields.iter().flat_map(|field| field.params()).collect::<Vec<_>>(),
        includes => includes.join(", "),
        has_uuids => blueprint.has_uuids(run),
        has_parents => blueprint.fields.iter().any(|field| field.is_reference()),
        // Each parent can only have one, and those of the fixtures have theirs.
        is_exclusive => blueprint.fields.iter().any(|field| field.is_reference() && field.is_unique),
    };
    let file = format!("src/controllers/{}_controller.rs", name.path(&many));
    run.create(&file, if is_api { "scaffold/api_controller.rs" } else { "scaffold/controller.rs" }, values.clone())?;
    declare(run, &name, &class)?;
    let qualified = name.qualified(&class);
    let options = if is_api { ".except(&[\"new\", \"edit\"])" } else { "" };
    route(run, &name, &[], &format!("r.resources::<{qualified}>(\"{many}\"){options};"))?;
    for view in ["index", "show", "new", "edit", "_form"].iter().filter(|_| !is_api) {
        run.create(&format!("app/views/{}/{view}.html", name.path(&many)), &format!("scaffold/{view}.html"), values.clone())?;
    }
    if !is_api {
        run.create(&format!("app/views/{}/_{one}.html", name.path(&many)), "scaffold/_record.html", values.clone())?;
        if blueprint.fields.iter().any(|field| field.is_rich_text()) {
            ensure_editor(run)?;
        }
    }
    let test = if is_api { "scaffold/api_test.rs" } else { "scaffold/test.rs" };
    run.test(&format!("{}_controller", name.prefixed(&many)), test, values.clone())?;
    if run.files.is_undoing() || (run.has("system-test") && !is_api) {
        system_test::add(run, &name.prefixed(&many), "scaffold/system_test.rs", values)?;
    }
    Ok(())
}

/// `Blog post` in the middle of a sentence.
fn lowercase(human: &str) -> String {
    let mut chars = human.chars();
    chars.next().map_or_else(String::new, |first| first.to_lowercase().chain(chars).collect())
}
