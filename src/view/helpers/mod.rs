//! What templates can call: the functions and filters of every page (`ActionView::Helpers`).

mod assets;
mod capture;
mod date_selects;
mod dates;
mod form;
mod numbers;
mod options;
mod text;
mod translation;
mod turbo;
mod urls;

use super::engine::Services;
use super::tags::Tag;
use super::value::Unloaded;
use minijinja::Environment;
use minijinja::value::Value;

/// Add a function that can also be used as a filter: `truncate(title)` and `title | truncate`.
macro_rules! functions_and_filters {
    ($env:expr, $($name:literal => $function:expr),* $(,)?) => {$(
        $env.add_function($name, $function);
        $env.add_filter($name, $function);
    )*};
}
use functions_and_filters;

pub(super) fn register(env: &mut Environment<'static>) {
    env.add_global("tag", Value::from_object(Tag));
    env.add_global("content_tag", Value::from_object(Tag));
    for name in ["length", "count"] {
        env.add_filter(name, |value: &Value| {
            Unloaded::check(value)?;
            minijinja::filters::length(value)
        });
    }
    assets::register(env);
    capture::register(env);
    dates::register(env);
    form::register(env);
    numbers::register(env);
    text::register(env);
    translation::register(env);
    turbo::register(env);
    urls::register(env);
}

/// Those for the routes of an app: `post_path(post)`.
pub(super) fn register_routes(env: &mut Environment<'static>, services: &Services) {
    urls::register_routes(env, services);
}
