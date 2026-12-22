//! Turbo: frames, streams and what the page tells it.

use super::super::engine::RenderState;
use super::super::tags::{Attributes, block, element, error, html_of, is_nothing, safe, text_of, void_element};
use super::super::turbo::{Target, id_of, stream_tag};
use super::super::value::Struct;
use super::capture::render;
use minijinja::value::{Kwargs, Object, ObjectRepr, Rest, Value, ValueKind, from_args};
use minijinja::{Environment, Error, ErrorKind, State};
use std::sync::Arc;

pub(super) fn register(env: &mut Environment<'static>) {
    env.add_global("turbo_stream", Value::from_object(Streams));
    env.add_function("turbo_stream_from", turbo_stream_from);
    env.add_function("turbo_frame_tag", turbo_frame_tag);
    env.add_function("turbo_refreshes_with", turbo_refreshes_with);
    env.add_function("turbo_exempts_page_from_cache", || turbo_meta("cache-control", "no-cache"));
    env.add_function("turbo_exempts_page_from_preview", || turbo_meta("cache-control", "no-preview"));
    env.add_function("turbo_page_requires_reload", || turbo_meta("visit-control", "reload"));
    env.add_function("dom_id", |record: Value, prefix: Option<String>| dom_id(&record, prefix.as_deref()));
    env.add_function("dom_class", |record: Value, prefix: Option<String>| {
        let model = model_of(&record);
        prefix.map(|prefix| format!("{prefix}_{model}")).unwrap_or(model)
    });
}

fn model_of(record: &Value) -> String {
    Struct::of(record).map_or_else(|| "record".into(), |record| record.model())
}

/// The id of a record's element: `post_7`, `new_post`, or `edit_post_7` with a prefix.
pub(super) fn dom_id(record: &Value, prefix: Option<&str>) -> Result<String, Error> {
    let id = match Struct::of(record) {
        Some(record) => record.id().cloned(),
        None if record.kind() == ValueKind::Map => record.get_attr("id").ok().filter(|id| !is_nothing(id)),
        None => return Err(error(format!("dom_id needs a record, not {}", record.kind()))),
    };
    Ok(id_of(&model_of(record), id.map(|id| id.to_string()).as_deref(), prefix))
}

/// An id is itself, and a record has the one of [`dom_id`]. Several parts are joined.
fn id_for(parts: &[Value], separator: &str) -> Result<String, Error> {
    let ids = parts.iter().map(|part| if part.kind() == ValueKind::Map { dom_id(part, None) } else { Ok(text_of(part)) });
    let id = ids.collect::<Result<Vec<_>, _>>()?.join(separator);
    if id.is_empty() { Err(error("an id or a record is missing")) } else { Ok(id) }
}

/// `turbo_stream_from(post, "comments")`: the page changes when something is broadcast to the
/// stream `post_7:comments`.
fn turbo_stream_from(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (parts, kwargs): (&[Value], Kwargs) = from_args(&args)?;
    let stream = id_for(parts, ":")?;
    let signed = RenderState::of(state)?.services.stream_signer.generate(&stream).map_err(|e| error(e.to_string()))?;
    let source = Attributes::new([("channel", "Turbo::StreamsChannel"), ("signed-stream-name", signed.as_str())]).with(&kwargs, &[])?;
    Ok(safe(element("turbo-cable-stream-source", &source, "")))
}

/// `{% call turbo_frame_tag(post) %}...{% endcall %}`, or one that loads itself:
/// `turbo_frame_tag("comments", src=post_comments_path(post), loading="lazy")`.
fn turbo_frame_tag(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (parts, kwargs): (&[Value], Kwargs) = from_args(&args)?;
    let mut frame = Attributes::new([("id", id_for(parts, "_")?)]).with(&kwargs, &["src"])?;
    if let Some(src) = kwargs.get::<Option<Value>>("src")? {
        frame.set("src", &super::urls::url_of(&*RenderState::of(state)?, &src)?.into())?;
    }
    Ok(safe(element("turbo-frame", &frame, &block(state, &kwargs, &[])?.unwrap_or_default())))
}

/// `turbo_refreshes_with(method="morph", scroll="preserve")`, for the head of the layout.
fn turbo_refreshes_with(kwargs: Kwargs) -> Result<Value, Error> {
    let method = kwargs.get::<Option<String>>("method")?.unwrap_or_else(|| "replace".into());
    let scroll = kwargs.get::<Option<String>>("scroll")?.unwrap_or_else(|| "reset".into());
    kwargs.assert_all_used()?;
    if !["replace", "morph"].contains(&method.as_str()) || !["reset", "preserve"].contains(&scroll.as_str()) {
        return Err(error("the method is \"replace\" or \"morph\", and scroll is \"reset\" or \"preserve\""));
    }
    Ok(safe(format!("{}\n{}", turbo_meta("refresh-method", &method), turbo_meta("refresh-scroll", &scroll))))
}

fn turbo_meta(name: &str, content: &str) -> Value {
    safe(void_element("meta", &Attributes::new([("name", format!("turbo-{name}")), ("content", content.to_string())])))
}

/// `turbo_stream`, for templates like `posts/create.turbo_stream`:
///
/// ```text
/// {{ turbo_stream.append("posts", post) }}                  {# the partial of the record #}
/// {{ turbo_stream.replace(post, partial="posts/row") }}
/// {% call turbo_stream.update("count") %}{{ posts | length }}{% endcall %}
/// {{ turbo_stream.remove_all(".notice") }}
/// ```
#[derive(Debug)]
struct Streams;

const ACTIONS: [&str; 7] = ["append", "prepend", "replace", "update", "before", "after", "remove"];

impl Object for Streams {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn call_method(self: &Arc<Self>, state: &State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        if method == "action" {
            let (name, rest) = args.split_first().ok_or_else(|| error("turbo_stream.action needs a name"))?;
            return stream(state, &text_of(name), false, rest);
        }
        if method == "refresh" {
            let (kwargs,): (Kwargs,) = from_args(args)?;
            return Ok(safe(stream_tag("refresh", &Target::Nothing, Attributes::default().with(&kwargs, &[])?, None)));
        }
        let (action, is_all) = method.strip_suffix("_all").map_or((method, false), |action| (action, true));
        if ACTIONS.contains(&action) { stream(state, action, is_all, args) } else { Err(ErrorKind::UnknownMethod.into()) }
    }
}

fn stream(state: &State, action: &str, is_all: bool, args: &[Value]) -> Result<Value, Error> {
    let (positional, kwargs): (&[Value], Kwargs) = from_args(args)?;
    let (target, content) = match positional {
        [] => return Err(error(format!("turbo_stream.{action} needs a target"))),
        [target] => (target, None),
        [target, content] => (target, Some(content)),
        _ => return Err(error(format!("turbo_stream.{action} takes a target and its content"))),
    };
    let id = if is_all { text_of(target) } else { id_for(std::slice::from_ref(target), "")? };
    let attributes = Attributes::default().with(&kwargs, &["partial", "locals", "collection", "as"])?;
    let html = if action == "remove" {
        None
    } else if let Some(html) = block(state, &kwargs, &[])? {
        Some(html)
    } else if let Some(partial) = kwargs.get::<Option<Value>>("partial")? {
        let mut options: Vec<(&str, Value)> = Vec::new();
        for name in ["locals", "collection", "as"] {
            if let Some(value) = kwargs.get::<Option<Value>>(name)? {
                options.push((name, value));
            }
        }
        let record = Struct::of(target).filter(|_| !options.iter().any(|(name, _)| *name == "collection"));
        options.extend(record.map(|_| ("object", target.clone())));
        Some(render(state, Rest(vec![partial, Kwargs::from_iter(options).into()]))?.to_string())
    } else {
        match content {
            Some(content) if [ValueKind::Map, ValueKind::Seq, ValueKind::Iterable].contains(&content.kind()) => {
                Some(render(state, Rest(vec![content.clone()]))?.to_string())
            }
            Some(content) => Some(html_of(content)),
            // `turbo_stream.replace(post)` shows the post anew.
            None if Struct::of(target).is_some() => Some(render(state, Rest(vec![target.clone()]))?.to_string()),
            None => Some(String::new()),
        }
    };
    let target = if is_all { Target::All(&id) } else { Target::Id(&id) };
    Ok(safe(stream_tag(action, &target, attributes, html.as_deref())))
}
