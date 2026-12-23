//! `generate stimulus`

use super::Run;
use crate::error::Result;
use crate::support::dasherize;
use minijinja::context;

pub(super) fn stimulus(run: &Run) -> Result<()> {
    let name = run.name()?.without("controller");
    let path = name.path(&name.given);
    // `admin/date_picker` is `data-controller="admin--date-picker"`.
    let identifier = dasherize(&path.replace('/', "--"));
    run.create(&format!("app/javascript/controllers/{path}_controller.js"), "stimulus/controller.js", context! { identifier })
}
