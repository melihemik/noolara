//! Links and the URLs in them.

use super::super::engine::{RenderState, Services};
use super::super::tags::{Attributes, block, element, error, hidden_input, html_of, is_nothing, safe, text_of};
use super::super::value::{Struct, Unloaded};
use crate::app::App;
use crate::http::url;
use crate::routing::PathArgs;
use crate::storage::FileValue;
use minijinja::value::{Kwargs, Rest, Value, ValueKind, from_args};
use minijinja::{Environment, Error, State};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use std::sync::Arc;

/// What stays as it is in `mailto:` links.
const ENCODED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~').remove(b'@').remove(b',').remove(b'+');

pub(super) fn register(env: &mut Environment<'static>, services: &Arc<Services>) {
    env.add_function("url_for", url_for);
    env.add_function("back_url", back_url);
    env.add_function("current_page", current_page);
    env.add_function("link_to", link_to);
    env.add_function("link_to_if", |state: &State, condition: Value, args: Rest<Value>| link_unless(state, !condition.is_true(), &args));
    env.add_function("link_to_unless", |state: &State, condition: Value, args: Rest<Value>| link_unless(state, condition.is_true(), &args));
    env.add_function("link_to_unless_current", |state: &State, args: Rest<Value>| {
        let (positional, _): (&[Value], Kwargs) = from_args(&args)?;
        let is_current = positional.last().map(|target| current_page(state, target.clone())).transpose()?.unwrap_or_default();
        link_unless(state, is_current, &args)
    });
    env.add_function("button_to", button_to);
    env.add_function("mail_to", mail_to);
    env.add_function("phone_to", |state: &State, args: Rest<Value>| contact_link(state, "tel", &args));
    env.add_function("sms_to", |state: &State, args: Rest<Value>| contact_link(state, "sms", &args));
    env.add_filter("to_param", |value: Value| param_of(&value));
    env.add_function("direct_uploads_url", |state: &State, kwargs: Kwargs| -> Result<String, Error> {
        let service: Option<String> = kwargs.get("service")?;
        kwargs.assert_all_used()?;
        direct_uploads_url(&*RenderState::of(state)?, service.as_deref())
    });

    // post_path(post), posts_url(page=2)
    for name in services.routes.names() {
        for (suffix, is_url) in [("path", false), ("url", true)] {
            let route = name.clone();
            env.add_function(format!("{name}_{suffix}"), move |state: &State, args: Rest<Value>| {
                route_helper(state, &route, is_url, &args)
            });
        }
    }
}

/// Where scripts announce the files that they want to send to a service.
pub(super) fn direct_uploads_url(page: &RenderState, service: Option<&str>) -> Result<String, Error> {
    let app = App::current().map_err(|e| error(e.to_string()))?;
    app.storage().direct_uploads_url(service).map(|url| page.reachable(url)).map_err(|e| error(e.to_string()))
}

/// Where files are that scripts have just sent, with `:signed_id` and `:filename`.
pub(super) fn file_url_template(page: &RenderState) -> Result<String, Error> {
    let app = App::current().map_err(|e| error(e.to_string()))?;
    Ok(page.reachable(app.storage().url_template()))
}

/// What stands for a value in a path: the `to_param` of a record.
pub(super) fn param_of(value: &Value) -> Result<String, Error> {
    if let Some(record) = Struct::of(value) {
        return record.param().ok_or_else(|| error(format!("a new {} has no address yet, because it isn't saved", record.model())));
    }
    if value.kind() == ValueKind::Map {
        let id = value.get_attr("id").unwrap_or_default();
        return if is_nothing(&id) { Err(error(format!("{value} has no id for the path"))) } else { Ok(id.to_string()) };
    }
    Ok(text_of(value))
}

/// Named arguments for the query string: `tags=["a", "b"]` is `tags[]=a&tags[]=b`.
fn flatten(name: &str, value: &Value, named: &mut Vec<(String, String)>) -> Result<(), Error> {
    match value.kind() {
        _ if is_nothing(value) => {}
        ValueKind::Seq | ValueKind::Iterable => {
            for item in value.try_iter()? {
                flatten(&format!("{name}[]"), &item, named)?;
            }
        }
        ValueKind::Map if Struct::of(value).is_none() && is_nothing(&value.get_attr("id")?) => {
            for key in value.try_iter()? {
                flatten(&format!("{name}[{key}]"), &value.get_item(&key)?, named)?;
            }
        }
        _ => named.push((name.to_string(), param_of(value)?)),
    }
    Ok(())
}

fn build(page: &RenderState, route: &str, positional: Vec<String>, named: Vec<(String, String)>) -> Result<String, Error> {
    let defaults = page.request.as_ref().map(|c| c.path_defaults()).unwrap_or_default();
    page.services.routes.build_path(route, &PathArgs { positional, named, defaults }).map_err(|e| error(e.to_string()))
}

fn route_helper(state: &State, route: &str, is_url: bool, args: &[Value]) -> Result<String, Error> {
    let (positional, kwargs): (&[Value], Kwargs) = from_args(args)?;
    let mut named = Vec::new();
    for name in kwargs.args() {
        flatten(name, &kwargs.get::<Value>(name)?, &mut named)?;
    }
    let page = RenderState::of(state)?;
    let path = build(&page, route, positional.iter().map(param_of).collect::<Result<_, _>>()?, named)?;
    Ok(if is_url { page.absolute(path) } else { page.reachable(path) })
}

/// Where something is: a URL is itself, a record has a route of its own, and `["admin", post]`
/// or `[post, "comments"]` has the one that is made up of these names (`url_for`,
/// `polymorphic_path`).
pub(super) fn url_of(page: &RenderState, target: &Value) -> Result<String, Error> {
    Unloaded::check(target)?;
    if let Some(record) = Struct::of(target) {
        return url_of_all(page, &[Value::from_dyn_object(record)]);
    }
    if let Some(file) = FileValue::of(target) {
        return file.url().map(|url| page.reachable(url)).map_err(|e| error(e.to_string()));
    }
    match target.kind() {
        ValueKind::Seq | ValueKind::Iterable => url_of_all(page, &target.try_iter()?.collect::<Vec<_>>()),
        ValueKind::Undefined | ValueKind::None => Err(error("the URL is missing")),
        ValueKind::Map => Err(error(format!("only records and files have a URL of their own, not {target}"))),
        _ => Ok(page.reachable(target.to_string())),
    }
}

fn url_of_all(page: &RenderState, parts: &[Value]) -> Result<String, Error> {
    let mut names = Vec::new();
    let mut args = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        match Struct::of(part) {
            Some(record) if record.id().is_some() => {
                names.push(record.model());
                args.push(record.param().unwrap_or_default());
            }
            Some(record) if i + 1 == parts.len() => {
                let (one, all) = (record.model(), record.plural());
                names.push(if one == all { format!("{all}_index") } else { all });
            }
            Some(_) => return Err(param_of(part).err().unwrap_or_else(|| error("the URL is missing"))),
            None => names.push(text_of(part)),
        }
    }
    build(page, &names.join("_"), args, Vec::new()).map(|path| page.reachable(path))
}

/// `url_for(post)`, `url_for(["admin", post], only_path=false)`
fn url_for(state: &State, target: Value, kwargs: Kwargs) -> Result<String, Error> {
    let page = RenderState::of(state)?;
    let url = url_of(&page, &target)?;
    let only_path = kwargs.get::<Option<bool>>("only_path")?.unwrap_or(true);
    kwargs.assert_all_used()?;
    Ok(if only_path { url } else { page.absolute(url) })
}

/// The page that the visitor comes from, if it is one of this site: `link_to("Back", back_url())`.
fn back_url(state: &State, fallback: Option<String>) -> Result<String, Error> {
    let page = RenderState::of(state)?;
    let referer = page.request.as_ref().and_then(|c| c.request().referer().and_then(|url| c.url_from(url)).map(String::from));
    Ok(referer.or(fallback).unwrap_or_else(|| "/".into()))
}

/// Whether a URL is the one of this page. The query only matters if the URL has one.
fn current_page(state: &State, target: Value) -> Result<bool, Error> {
    let page = RenderState::of(state)?;
    let Some(c) = &page.request else { return Ok(false) };
    let request = c.request();
    let target = url_of(&page, &target)?;
    let target = target.strip_prefix(&page.base_url).unwrap_or(&target);
    let target = target.split('#').next().unwrap_or_default();
    let current = if target.contains('?') { request.fullpath() } else { request.path.clone() };
    let normalized = |path: &str| match path.split_once('?') {
        Some((path, query)) => format!("{}?{query}", path.trim_end_matches('/')),
        None => path.trim_end_matches('/').to_string(),
    };
    Ok(request.is_get() && url::decode(&normalized(target)) == url::decode(&normalized(&current)))
}

/// The content of a link and where it leads: from `link_to(text, url)`, or
/// `{% call link_to(url) %}content{% endcall %}`.
fn text_and_target(state: &State, helper: &str, args: &[Value], kwargs: &Kwargs) -> Result<(String, Value), Error> {
    match (block(state, kwargs, &[])?, args) {
        (Some(content), [target]) => Ok((content, target.clone())),
        (None, [text, target]) => Ok((html_of(text), target.clone())),
        _ => Err(error(format!("{helper} needs a text and a URL, or a URL and content between call and endcall"))),
    }
}

/// `link_to("Edit", edit_post_path(post), class="button")`, `link_to(post.title, post)`
fn link_to(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (positional, kwargs): (&[Value], Kwargs) = from_args(&args)?;
    let (content, target) = text_and_target(state, "link_to", positional, &kwargs)?;
    let mut link = Attributes::new([("href", url_of(&*RenderState::of(state)?, &target)?)]).with(&kwargs, &["method", "confirm"])?;
    if let Some(method) = kwargs.get::<Option<String>>("method")? {
        link.set_default("data-turbo-method", &method);
        link.set_default("rel", "nofollow");
    }
    if let Some(question) = kwargs.get::<Option<String>>("confirm")? {
        link.set_default("data-turbo-confirm", &question);
    }
    Ok(safe(element("a", &link, &content)))
}

/// Only the text if the condition is true.
fn link_unless(state: &State, condition: bool, args: &[Value]) -> Result<Value, Error> {
    if !condition {
        return link_to(state, Rest(args.to_vec()));
    }
    let (positional, kwargs): (&[Value], Kwargs) = from_args(args)?;
    text_and_target(state, "link_to", positional, &kwargs).map(|(content, _)| safe(content))
}

/// A form with one button, for what a link must not do: `button_to("Delete", post,
/// method="delete", confirm="Sure?")`.
fn button_to(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (positional, kwargs): (&[Value], Kwargs) = from_args(&args)?;
    let page = RenderState::of(state)?;
    let (content, target) = text_and_target(state, "button_to", positional, &kwargs)?;
    let is_saved = Struct::of(&target).is_some_and(|record| record.id().is_some());
    let method = kwargs.get::<Option<String>>("method")?.unwrap_or_else(|| if is_saved { "patch".into() } else { "post".into() });
    let method = method.to_ascii_lowercase();

    let mut form = Attributes::new([("class", "button_to"), ("method", if method == "get" { "get" } else { "post" })]);
    form.set("action", &url_of(&page, &target)?.into())?;
    if let Some(class) = kwargs.get::<Option<Value>>("form_class")? {
        form.set("class", &class)?;
    }
    if let Some(attributes) = kwargs.get::<Option<Value>>("form")? {
        form.set_all(&attributes)?;
    }
    if let Some(question) = kwargs.get::<Option<String>>("confirm")? {
        form.set_default("data-turbo-confirm", &question);
    }
    let mut fields = String::new();
    if !["get", "post"].contains(&method.as_str()) {
        fields.push_str(&hidden_input("_method", &method));
    }
    let button = Attributes::new([("type", "submit")]).with(&kwargs, &["method", "form_class", "form", "confirm", "params"])?;
    fields.push_str(&element("button", &button, &content));
    if let Some(token) = page.authenticity_token().filter(|_| method != "get") {
        fields.push_str(&hidden_input("authenticity_token", &token));
    }
    if let Some(params) = kwargs.get::<Option<Value>>("params")? {
        let mut named = Vec::new();
        for name in params.try_iter()? {
            flatten(&name.to_string(), &params.get_item(&name)?, &mut named)?;
        }
        named.iter().for_each(|(name, value)| fields.push_str(&hidden_input(name, value)));
    }
    Ok(safe(element("form", &form, &fields)))
}

/// `mail_to("ada@example.com", "Write to Ada", subject="Hi")`
fn mail_to(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    contact_link(state, "mailto", &args)
}

fn contact_link(state: &State, scheme: &str, args: &[Value]) -> Result<Value, Error> {
    const HEADERS: [&str; 6] = ["subject", "body", "cc", "bcc", "reply_to", "country_code"];
    let (positional, kwargs): (&[Value], Kwargs) = from_args(args)?;
    let (address, text) = match positional {
        [address] => (address, address),
        [address, text] => (address, text),
        _ => return Err(error("the link needs an address, and possibly a text")),
    };
    let content = block(state, &kwargs, &[])?.unwrap_or_else(|| html_of(text));
    let encode = |text: &str| utf8_percent_encode(text, ENCODED).to_string();
    let mut query = Vec::new();
    for name in HEADERS.iter().filter(|name| **name != "country_code") {
        if let Some(value) = kwargs.get::<Option<String>>(name)? {
            query.push(format!("{}={}", name.replace('_', "-"), encode(&value)));
        }
    }
    let country = kwargs.get::<Option<Value>>("country_code")?.map(|code| format!("+{code}")).unwrap_or_default();
    let query = if query.is_empty() { String::new() } else { format!("?{}", query.join("&")) };
    let link = Attributes::new([("href", format!("{scheme}:{country}{}{query}", encode(&text_of(address))))]).with(&kwargs, &HEADERS)?;
    Ok(safe(element("a", &link, &content)))
}
