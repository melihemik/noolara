//! `generate job`

use super::Run;
use super::field::{Field, Kind, parse_all};
use super::name::identifier;
use crate::error::{Error, Result};
use crate::support::camelize;
use minijinja::context;

pub(super) fn job(run: &Run) -> Result<()> {
    let name = run.plain_name()?.without("job").given;
    let (class, module) = (format!("{}Job", camelize(&name)), format!("{name}_job"));
    let queue = Some(run.option("queue")).filter(|queue| *queue != "default");
    let fields = parse_all(run.rest())?.into_iter().map(field).collect::<Result<Vec<_>>>()?;
    let values = context! { class, type_name => run.type_name(&class), queue, fields };
    run.create(&format!("src/jobs/{module}.rs"), "job/job.rs", values)?;
    run.files.declare("src/jobs/mod.rs", &[&format!("mod {module};"), &format!("pub use {module}::{class};")])?;
    run.files.insert("src/jobs/mod.rs", "// noolara:jobs", &format!(".job::<{class}>()"))
}

/// `order:references` is `order_id: i64`: jobs look for records when it's their turn.
fn field(field: Field) -> Result<String> {
    if field.is_polymorphic || !field.has_column() || matches!(field.kind, Kind::Digest | Kind::Token) {
        return Err(Error::msg(format!("{} can't be a field of a job; give it the id of the record", field.name)));
    }
    // Unlike a form, whoever enqueues a job has all of it.
    let ty = field.rust_type();
    let ty = ty.strip_prefix("Option<").and_then(|ty| ty.strip_suffix('>')).unwrap_or(ty);
    Ok(format!("pub {}: {ty},", identifier(&field.column())))
}
