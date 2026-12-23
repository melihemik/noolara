//! Commands for `cargo run --`. `generate task` adds more.

pub mod posts;

use noolara::prelude::*;

pub fn register(app: Application) -> Application {
    app.task("posts:import", "Make drafts of text files: posts:import ada@example.com notes/*.txt", posts::import)
    // noolara:tasks
}
