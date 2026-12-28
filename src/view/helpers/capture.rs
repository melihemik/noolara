//! Pages out of pieces: partials, content for the layout, cached fragments.

use super::super::engine::{RenderState, own_name};
use super::super::tags::{self, block, class_names, error, html_of, is_nothing, safe, text_of};
use super::super::value::{Struct, Unloaded, merge};
use crate::monitoring;
use crate::security::sha256_hex;
use crate::support::escape_html;
use chrono::Duration;
use minijinja::value::{Kwargs, Rest, Value, ValueKind, from_args};
use minijinja::{Environment, Error, ErrorKind, State};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Instant;

pub(super) fn register(env: &mut Environment<'static>) {
    env.add_function("content_for", content_for);
    env.add_function("provide", content_for);
    env.add_function("has_content_for", |state: &State, name: String| -> Result<bool, Error> {
        Ok(RenderState::of(state)?.content_for().get(&name).is_some_and(|content| !content.trim().is_empty()))
    });
    env.add_function("render", render);
    env.add_function("cache", |state: &State, args: Rest<Value>| cache(state, true, &args));
    env.add_function("cache_if", |state: &State, condition: Value, args: Rest<Value>| cache(state, condition.is_true(), &args));
    env.add_function("cache_unless", |state: &State, condition: Value, args: Rest<Value>| cache(state, !condition.is_true(), &args));
    env.add_function("cycle", cycle);
    env.add_function("current_cycle", |state: &State, name: Option<String>| -> Result<Value, Error> {
        let page = RenderState::of(state)?;
        let cycles = page.cycles();
        let cycle = cycles.get(name.as_deref().unwrap_or("default"));
        Ok(cycle.map(|(values, next)| values[(next + values.len() - 1) % values.len()].clone()).unwrap_or_default())
    });
    env.add_function("reset_cycle", |state: &State, name: Option<String>| -> Result<Value, Error> {
        RenderState::of(state)?.cycles().remove(name.as_deref().unwrap_or("default"));
        Ok(safe(""))
    });
    env.add_function("class_names", |values: Rest<Value>| class_names(&values));
    env.add_function("debug", |value: Value| {
        let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
        safe(format!("<pre class=\"debug_dump\">{}</pre>", escape_html(&text)))
    });
}

/// `content_for("sidebar", "...")` adds to it, and `content_for("sidebar")` returns it. With
/// `flush=true` it starts anew.
fn content_for(state: &State, name: String, content: Option<Value>, kwargs: Kwargs) -> Result<Value, Error> {
    let page = RenderState::of(state)?;
    let Some(content) = block(state, &kwargs, &[])?.or_else(|| content.as_ref().map(html_of)) else {
        let content = page.content_for().get(&name).filter(|content| !content.is_empty()).cloned();
        return Ok(content.map_or_else(|| Value::from(()), safe));
    };
    let mut all = page.content_for();
    let whole = all.entry(name).or_default();
    if kwargs.get::<Option<bool>>("flush")?.unwrap_or_default() {
        whole.clear();
    }
    whole.push_str(&content);
    Ok(safe(""))
}

/// A partial that was looked up, and what its variable is called.
struct Partial {
    file: String,
    name: String,
}

/// `render("form")` in `posts/new.html` is `posts/_form.html`, or else `application/_form.html`.
/// The partials of an engine are those that its templates mean first.
fn find(state: &State, page: &RenderState, name: &str) -> Result<Partial, Error> {
    let (dir, base) = name.rsplit_once('/').unwrap_or(("", name));
    let base = base.trim_start_matches('_');
    let current = state.name();
    let here = current.rsplit_once('/').map_or("", |(dir, _)| dir);
    let namespace = here.rsplit_once('/').map_or("", |(namespace, _)| namespace);
    let within = |dir: &str, rest: &str| [dir, rest].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("/");
    let engine = page.engine_of(current);
    let own = |dir: &str| engine.and_then(|engine| own_name(engine, &format!("{dir}/"))).map(|dir| dir.trim_end_matches('/').to_string());
    let dirs: Vec<String> = match (name.contains('/'), engine) {
        (true, None) => vec![dir.into(), within(namespace, dir)],
        (true, Some(_)) => [within(namespace, dir)].into_iter().chain(own(dir)).chain([dir.into()]).collect(),
        (false, _) => [here.into()].into_iter().chain(own("application")).chain(["application".into()]).collect(),
    };
    // A Turbo Stream shows the same partials as the page.
    let extension = current.rsplit_once('.').map_or("html", |(_, extension)| extension);
    let mut looked_for: Vec<String> = Vec::new();
    for dir in dirs {
        for extension in [extension, "html"] {
            let partial = within(&dir, &format!("_{base}"));
            if let Some(file) = page.templates.file(&partial, extension, &page.locale, page.variant.as_deref()) {
                return Ok(Partial { file, name: base.replace('-', "_") });
            }
            let file = format!("{partial}.{extension}");
            if !looked_for.contains(&file) {
                looked_for.push(file);
            }
        }
    }
    let message = format!("app/views/{} for render({name:?})", looked_for.join(" or "));
    Err(Error::new(ErrorKind::TemplateNotFound, message))
}

/// The partial of a record: `posts/_post.html`. Those of an engine are in `shop/products`.
fn find_for(state: &State, page: &RenderState, record: &Value) -> Result<Partial, Error> {
    let Some(model) = Struct::of(record) else {
        return Err(error(format!("render needs the name of a partial or a record, not {}", record.kind())));
    };
    let name = format!("{}/{}", model.plural(), model.model());
    match model.namespace.map(|namespace| find(state, page, &format!("{namespace}/{name}"))) {
        Some(Ok(partial)) => Ok(partial),
        missing => find(state, page, &name).map_err(|e| missing.and_then(Result::err).unwrap_or(e)),
    }
}

const OPTIONS: [&str; 8] = ["caller", "collection", "object", "as", "spacer_template", "layout", "cached", "locals"];

/// Render a partial. Its variables are the named arguments, and those that the page was rendered
/// with.
///
/// * `render("form", post=post)`
/// * `render(post)`: `posts/_post.html` with the variable `post`
/// * `render(posts)`, `render("row", collection=posts, as="post", spacer_template="line")`
/// * `{% call render("box") %}...{% endcall %}`: the partial shows the block with `{{ content }}`
pub(super) fn render(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (what, kwargs): (Value, Kwargs) = from_args(&args)?;
    let page = RenderState::of(state)?;
    let mut locals: Vec<(String, Value)> = Vec::new();
    for name in kwargs.args().filter(|name| !OPTIONS.contains(name)) {
        locals.push((name.to_string(), kwargs.get(name)?));
    }
    if let Some(content) = block(state, &kwargs, &[])? {
        locals.extend(["content", "yield"].map(|name| (name.to_string(), safe(content.clone()))));
    }
    let more: Option<Value> = kwargs.get("locals")?;
    let object: Option<Value> = kwargs.get("object")?;
    let mut collection: Option<Value> = kwargs.get("collection")?;
    let name = what.as_str();
    if name.is_none() && Struct::of(&what).is_none() {
        if is_nothing(&what) {
            return Err(error("there is nothing to render: the name of the partial or the record is missing"));
        }
        collection = Some(what.clone());
    }
    let layout = kwargs.get::<Option<String>>("layout")?.map(|name| find(state, &page, &name)).transpose()?;
    let variable: Option<String> = kwargs.get("as")?;

    let render_one = |partial: &Partial, item: Vec<(String, Value)>| -> Result<String, Error> {
        let own: Value = locals.iter().cloned().chain(item).collect();
        let variables = merge([own, more.clone().unwrap_or_default()]);
        let html = page.render_template(&partial.file, variables.clone())?;
        let Some(layout) = &layout else { return Ok(html) };
        let content = safe(html);
        page.render_template(&layout.file, merge([crate::context! { content => content, r#yield => content }, variables]))
    };
    let variable_of = |partial: &Partial| variable.clone().unwrap_or_else(|| partial.name.clone());

    let Some(collection) = collection else {
        let partial = name.map_or_else(|| find_for(state, &page, &what), |name| find(state, &page, name))?;
        let object = object.or_else(|| name.is_none().then(|| what.clone()));
        let item = object.map(|object| (variable_of(&partial), object)).into_iter().collect();
        let started = Instant::now();
        let html = render_one(&partial, item);
        let problem = html.as_ref().err().map(|problem| crate::Error::msg(problem.to_string()));
        monitoring::publish("render_partial.view", started, problem.as_ref(), || json!({ "template": partial.file }));
        return html.map(safe);
    };

    Unloaded::check(&collection)?;
    let items = if is_nothing(&collection) { Vec::new() } else { collection.try_iter()?.collect::<Vec<_>>() };
    let named = name.map(|name| find(state, &page, name)).transpose()?;
    let spacer = kwargs.get::<Option<String>>("spacer_template")?.map(|name| find(state, &page, &name)).transpose()?;
    let is_cached = kwargs.get::<Option<bool>>("cached")?.unwrap_or_default();
    let (size, started) = (items.len(), Instant::now());
    let (mut pieces, mut files) = (Vec::with_capacity(size), BTreeSet::new());
    for (index, item) in items.into_iter().enumerate() {
        let own;
        let partial = match &named {
            Some(partial) => partial,
            None => {
                own = find_for(state, &page, &item)?;
                &own
            }
        };
        if !files.contains(&partial.file) {
            files.insert(partial.file.clone());
        }
        let variable = variable_of(partial);
        let iteration = crate::context! { index, size, first => index == 0, last => index + 1 == size };
        let key = is_cached.then(|| {
            // The same record may look different elsewhere, with other arguments.
            let arguments = locals.iter().flat_map(|(name, value)| [name.as_str().into(), value.clone()]);
            fragment_key(&page, &partial.file, &std::iter::once(item.clone()).chain(arguments).collect::<Vec<_>>())
        });
        let variables = vec![(format!("{variable}_counter"), index.into()), (format!("{variable}_iteration"), iteration), (variable, item)];
        pieces.push(cached(&page, key.transpose()?, None, || render_one(partial, variables))?);
    }
    let between = match spacer {
        Some(spacer) if size > 1 => page.render_template(&spacer.file, locals.iter().cloned().collect())?,
        _ => String::new(),
    };
    if size > 0 {
        let template = files.into_iter().collect::<Vec<_>>().join(", ");
        monitoring::publish("render_collection.view", started, None, || json!({ "template": template, "count": size }));
    }
    Ok(safe(pieces.join(&between)))
}

fn cached(
    page: &RenderState,
    key: Option<String>,
    expires_in: Option<Duration>,
    make: impl FnOnce() -> Result<String, Error>,
) -> Result<String, Error> {
    let (Some(key), Some(fragments)) = (key, &page.services.fragments) else { return make() };
    let (started, kept) = (Instant::now(), fragments.get(&key));
    monitoring::publish("read_fragment.view", started, None, || json!({ "key": key, "hit": kept.is_some() }));
    if let Some(html) = kept {
        return Ok(html.to_string());
    }
    let html = make()?;
    fragments.put(key, html.as_str(), expires_in);
    Ok(html)
}

/// The name of a fragment in the cache. It changes with the template, the language and the
/// records that it is about.
fn fragment_key(page: &RenderState, template: &str, keys: &[Value]) -> Result<String, Error> {
    let mut key = format!("views/{template}:{}/{}/{}", page.templates.version(), page.locale, page.zone);
    if page.is_elsewhere {
        // It has URLs where others have paths.
        key.push_str(&format!("@{}", page.base_url));
    }
    if let Some(mount) = page.mount_of(template) {
        // Links lead somewhere else if the engine is mounted twice.
        key.push_str(&format!("/{}", page.services.routes.mounts()[mount].name));
    }
    for part in keys {
        key.push('/');
        key.push_str(&key_of(part)?);
    }
    // Long ones would take more room than most fragments.
    Ok(if key.len() > 250 { format!("views/{template}:{}", sha256_hex(key)) } else { key })
}

fn key_of(value: &Value) -> Result<String, Error> {
    if let Some(record) = Struct::of(value) {
        return Ok(record.cache_key());
    }
    match value.kind() {
        ValueKind::Seq | ValueKind::Iterable => {
            let keys = value.try_iter()?.map(|item| key_of(&item)).collect::<Result<Vec<_>, _>>()?;
            // Two lists must not have the same key: ["a", "b"] and ["a/b"].
            Ok(format!("{}-{}", keys.len(), &sha256_hex(keys.join("\0"))[..32]))
        }
        ValueKind::Map => tags::json(value).map(|text| sha256_hex(text)[..32].to_string()),
        _ => Ok(text_of(value)),
    }
}

/// Keep a part of the page: `{% call cache(post, expires_in=600) %}...{% endcall %}`. It's made
/// anew when the record, a template or the language changes, and after `expires_in` seconds.
///
/// Everything that makes a difference has to be part of the key: `cache(post, current_user.id)`,
/// and `cache("head", post)` if there are two blocks about a post in a template. Forms don't
/// belong into the cache.
fn cache(state: &State, is_on: bool, args: &[Value]) -> Result<Value, Error> {
    let (keys, kwargs): (&[Value], Kwargs) = from_args(args)?;
    let page = RenderState::of(state)?;
    let key = is_on.then(|| fragment_key(&page, state.name(), keys)).transpose()?;
    let expires_in = kwargs.get::<Option<f64>>("expires_in")?.map(|seconds| Duration::milliseconds((seconds * 1000.0) as i64));
    let make = || block(state, &kwargs, &[])?.ok_or_else(|| error("cache needs a block: {% call cache(post) %}...{% endcall %}"));
    cached(&page, key, expires_in, make).map(safe)
}

/// `cycle("odd", "even")`: the next one each time.
fn cycle(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (values, kwargs): (&[Value], Kwargs) = from_args(&args)?;
    if values.is_empty() {
        return Err(error("cycle needs some values"));
    }
    let name = kwargs.get::<Option<String>>("name")?.unwrap_or_else(|| "default".into());
    let page = RenderState::of(state)?;
    let mut cycles = page.cycles();
    let cycle = cycles.entry(name).or_default();
    if cycle.0 != values {
        *cycle = (values.to_vec(), 0);
    }
    let value = cycle.0[cycle.1].clone();
    cycle.1 = (cycle.1 + 1) % values.len();
    Ok(value)
}
