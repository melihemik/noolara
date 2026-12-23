//! `generate job`

use super::Run;
use crate::error::Result;
use crate::support::camelize;
use minijinja::context;

pub(super) fn job(run: &Run) -> Result<()> {
    let name = run.plain_name()?.without("job").given;
    let (class, module) = (format!("{}Job", camelize(&name)), format!("{name}_job"));
    let queue = Some(run.option("queue")).filter(|queue| *queue != "default");
    run.create(&format!("src/jobs/{module}.rs"), "job/job.rs", context! { class, queue })?;
    run.files.declare("src/jobs/mod.rs", &[&format!("mod {module};"), &format!("pub use {module}::{class};")])?;
    run.files.insert("src/jobs/mod.rs", "// noolara:jobs", &format!(".job::<{class}>()"))
}
