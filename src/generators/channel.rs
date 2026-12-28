//! `generate channel`

use super::Run;
use super::name::checked;
use crate::error::Result;
use crate::support::{camelize, camelize_lower};
use minijinja::context;

const SCRIPTS: &str = "app/javascript/channels";

pub(super) fn channel(run: &Run) -> Result<()> {
    let name = run.plain_name()?.without("channel").given;
    let actions = run.rest().iter().map(|action| checked(action)).collect::<Result<Vec<_>>>()?;
    let (class, module) = (format!("{}Channel", camelize(&name)), format!("{name}_channel"));
    let (type_name, stream) = (run.type_name(&class), run.scoped("_", &name));
    run.create(&format!("src/channels/{module}.rs"), "channel/channel.rs", context! { class, type_name, stream, actions })?;
    run.files.declare("src/channels/mod.rs", &[&format!("mod {module};"), &format!("pub use {module}::{class};")])?;
    run.files.insert("src/channels/mod.rs", "// noolara:channels", &format!(".channel::<{class}>()"))?;

    if !run.files.exists("app/javascript") {
        return Ok(());
    }
    let methods: Vec<_> = actions.iter().map(|action| context! { action, method => camelize_lower(action) }).collect();
    run.create(&format!("{SCRIPTS}/{module}.js"), "channel/channel.js", context! { type_name, methods })?;
    let modules = run.scoped("/", "channels");
    run.files.declare(&format!("{SCRIPTS}/index.js"), &[&format!("import \"{modules}/{module}\"")])?;
    // The other channels need these.
    if !run.files.is_undoing() || !run.files.exists(&format!("{SCRIPTS}/index.js")) {
        run.create(&format!("{SCRIPTS}/consumer.js"), "channel/consumer.js", context! {})?;
        run.files.declare("app/javascript/application.js", &[&format!("import \"{modules}\"")])?;
    }
    Ok(())
}
