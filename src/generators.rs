//! Code generators (`noolara new`, `generate model/controller/scaffold/...`).

use crate::error::{Error, Result};
use std::path::Path;

pub const HELP: &str = "generators: (in progress)";

pub fn generate(_root: &Path, _args: &[String]) -> Result<()> {
    Err(Error::msg("generators are not available yet"))
}
