//! `generate integration_test`

use super::Run;
use crate::error::Result;
use minijinja::context;

pub(super) fn integration_test(run: &Run) -> Result<()> {
    let name = run.plain_name()?.without("test").given;
    run.test(&name, "integration_test/test.rs", context! { name })
}
