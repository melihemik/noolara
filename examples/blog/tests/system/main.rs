//! Tests that use the application in a browser, as people do: `cargo test --test system`

mod comments;
mod posts;
// It's for all tests, and has more than these need.
#[allow(dead_code)]
#[path = "../app/support.rs"]
mod support;
mod visitors;
