//! `generate system_test`, and what those of scaffolds have in common with them.

use super::Run;
use crate::error::Result;
use minijinja::{Value, context};

const MAIN: &str = "tests/system/main.rs";

const TARGET: &str = "\
# These tests need a browser, so they only run when somebody asks for them.
[[test]]
name = \"system\"
test = false
";

const WORKFLOW: &str = ".github/workflows/ci.yml";
const TESTS: &str = "- run: cargo test --workspace";
const ALL_TESTS: &str = "\
- run: cargo test --workspace
      - run: cargo test --workspace --test system
      - name: Keep pictures of the pages where something went wrong
        if: failure()
        uses: actions/upload-artifact@v4
        with:
          name: screenshots
          path: tmp/screenshots
          if-no-files-found: ignore
";

const HINT: &str = "\
Run it with `cargo test --test system`, which needs Chrome or Chromium. With SHOW_BROWSER=1 there is
something to see.";

pub(super) fn system_test(run: &Run) -> Result<()> {
    let name = run.plain_name()?.without("test").given;
    add(run, &name, "system_test/test.rs", context! { name })
}

/// Add a file to the tests that use the application in a browser.
pub(super) fn add(run: &Run, module: &str, template: &str, values: Value) -> Result<()> {
    let is_undoing = run.files.is_undoing();
    let is_connected = run.files.exists(MAIN);
    if !is_undoing && !is_connected {
        connect(run)?;
    }
    run.create(&format!("tests/system/{module}.rs"), template, values)?;
    run.files.declare(MAIN, &[&format!("mod {module};")])?;
    if is_undoing && is_connected && run.is_new(MAIN, "system_test/main.rs")? {
        connect(run)?;
    }
    run.hint(HINT);
    Ok(())
}

/// New applications have none of them.
fn connect(run: &Run) -> Result<()> {
    run.create(MAIN, "system_test/main.rs", context! {})?;
    if run.files.is_undoing() || !has_target(run) {
        run.files.append("Cargo.toml", TARGET)?;
    }
    let workflow = run.files.read(WORKFLOW);
    if workflow.lines().map(str::trim).find(|line| line.starts_with(TESTS)) == Some(TESTS) {
        run.files.replace(WORKFLOW, TESTS, ALL_TESTS)?;
    }
    Ok(())
}

fn has_target(run: &Run) -> bool {
    let manifest: toml::Table = run.files.read("Cargo.toml").parse().unwrap_or_default();
    let mut targets = manifest.get("test").and_then(toml::Value::as_array).into_iter().flatten();
    targets.any(|target| target.get("name").and_then(toml::Value::as_str) == Some("system"))
}
