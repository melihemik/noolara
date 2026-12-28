//! `generate task`

use super::Run;
use super::name::{checked, identifier};
use crate::error::{Error, Result};
use crate::support::humanize;
use minijinja::context;

pub(super) fn task(run: &Run) -> Result<()> {
    let name = run.plain_name()?.given;
    let mut tasks = run.rest().iter().map(|task| checked(task)).collect::<Result<Vec<_>>>()?;
    if run.files.is_undoing() {
        let source = run.files.read(&format!("src/tasks/{name}.rs"));
        let functions = source.lines().filter_map(|line| line.strip_prefix("pub async fn ")?.split_once('('));
        tasks.extend(functions.map(|(function, _)| function.trim_start_matches("r#").to_string()));
    } else if tasks.is_empty() {
        return Err(Error::msg(format!("which tasks? For example: generate task {name} send clean")));
    }
    let named: Vec<_> = tasks.iter().map(|task| context! { name => task, function => identifier(task) }).collect();
    let group = run.scoped(":", &name);
    run.create(&format!("src/tasks/{name}.rs"), "task/task.rs", context! { name, group, tasks => named })?;
    run.files.declare("src/tasks/mod.rs", &[&format!("mod {};", identifier(&name))])?;
    for task in &tasks {
        let about = humanize(&format!("{task}_{name}"));
        let registration = format!(".task(\"{group}:{task}\", \"{about}\", {}::{})", identifier(&name), identifier(task));
        run.files.insert("src/tasks/mod.rs", "// noolara:tasks", &registration)?;
    }
    Ok(())
}
