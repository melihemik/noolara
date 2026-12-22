//! Global template functions and filters (Rails view helpers).

use super::engine::{RenderState, Services, exists};
use super::form::{FormBuilder, attrs_from_kwargs};
use crate::routing::PathArgs;
use crate::support::{self, escape_html, time::parse_timestamp};
use minijinja::value::{Kwargs, Rest, Value, ValueKind, from_args};
use minijinja::{Environment, Error, ErrorKind, State, context};
use std::collections::HashMap;
use std::sync::Arc;

fn safe(s: String) -> Value {
    Value::from_safe_string(s)
}

fn err(msg: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidOperation, msg.into())
}

/// Text of a value, escaping it unless it is already marked safe.
fn html_of(v: &Value) -> String {
    if v.is_safe() { v.to_string() } else { escape_html(&v.to_string()) }
}

/// Route helper argument: records (maps with `id`) become their id (`to_param`).
fn route_arg(v: &Value) -> String {
    if v.kind() == ValueKind::Map
        && let Ok(id) = v.get_attr("id")
        && !id.is_undefined()
        && !id.is_none()
    {
        return id.to_string();
    }
    v.to_string()
}

fn to_time(v: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    match v.kind() {
        ValueKind::Number => i64::try_from(v.clone()).ok().and_then(|s| chrono::DateTime::from_timestamp(s, 0)),
        _ => v.as_str().and_then(parse_timestamp),
    }
}

fn to_f64(v: &Value) -> Result<f64, Error> {
    if let Some(s) = v.as_str() {
        return s.trim().parse::<f64>().map_err(|_| err(format!("not a number: {s}")));
    }
    f64::try_from(v.clone()).map_err(|_| err(format!("not a number: {v}")))
}

pub(crate) fn register(env: &mut Environment<'static>, services: &Arc<Services>) {
    let i18n = &services.i18n;

    // ---- route helpers: post_path(post), posts_url(page=2) ------------------
    for name in services.routes.names() {
        for is_url in [false, true] {
            let (services, name) = (services.clone(), name.clone());
            let helper = format!("{name}_{}", if is_url { "url" } else { "path" });
            env.add_function(helper, move |state: &State, args: Rest<Value>| -> Result<Value, Error> {
                let (positional, kwargs): (&[Value], Kwargs) = from_args(&args)?;
                let mut named = Vec::new();
                for key in kwargs.args() {
                    let value: Value = kwargs.get(key)?;
                    if !value.is_none() && !value.is_undefined() {
                        named.push((key.to_string(), route_arg(&value)));
                    }
                }
                let page = RenderState::of(state);
                let request = page.as_ref().and_then(|page| page.request.as_ref());
                let args = PathArgs {
                    positional: positional.iter().map(route_arg).collect(),
                    named,
                    defaults: request.map(|c| c.path_defaults()).unwrap_or_default(),
                };
                let mut path = services.routes.build_path(&name, &args).map_err(|e| err(e.to_string()))?;
                if is_url && path.starts_with('/') {
                    path.insert_str(0, page.as_ref().map_or("", |page| &page.base_url));
                }
                // Segments are encoded already, so that only `&` and the like are left.
                Ok(safe(escape_html(&path)))
            });
        }
    }

    // ---- links & buttons -----------------------------------------------------
    env.add_function("link_to", |text: Value, url: Value, kwargs: Kwargs| -> Result<Value, Error> {
        let method: Option<String> = kwargs.get("method")?;
        let confirm: Option<String> = kwargs.get("confirm")?;
        let mut extra = attrs_from_kwargs(&kwargs, &["method", "confirm"])?;
        if let Some(m) = method {
            extra.push_str(&format!(" data-turbo-method=\"{}\" rel=\"nofollow\"", escape_html(&m)));
        }
        if let Some(c) = confirm {
            extra.push_str(&format!(" data-turbo-confirm=\"{}\"", escape_html(&c)));
        }
        Ok(safe(format!("<a href=\"{}\"{extra}>{}</a>", html_of(&url), html_of(&text))))
    });

    env.add_function("link_to_if", |cond: bool, text: Value, url: Value, kwargs: Kwargs| -> Result<Value, Error> {
        if !cond {
            return Ok(safe(html_of(&text)));
        }
        let extra = attrs_from_kwargs(&kwargs, &[])?;
        Ok(safe(format!("<a href=\"{}\"{extra}>{}</a>", html_of(&url), html_of(&text))))
    });

    env.add_function("button_to", |state: &State, text: Value, url: Value, kwargs: Kwargs| -> Result<Value, Error> {
        let method: String = kwargs.get::<Option<String>>("method")?.unwrap_or_else(|| "post".into());
        let confirm: Option<String> = kwargs.get("confirm")?;
        let form_class: Option<String> = kwargs.get("form_class")?;
        let extra = attrs_from_kwargs(&kwargs, &["method", "confirm", "form_class"])?;
        let token = RenderState::of(state).and_then(|s| s.authenticity_token());
        let mut html = format!(
            "<form class=\"{}\" method=\"post\" action=\"{}\"",
            escape_html(form_class.as_deref().unwrap_or("button_to")),
            html_of(&url)
        );
        if let Some(c) = confirm {
            html.push_str(&format!(" data-turbo-confirm=\"{0}\" onsubmit=\"return confirm('{0}')\"", escape_html(&c.replace('\'', "\\'"))));
        }
        html.push('>');
        if !method.eq_ignore_ascii_case("post") {
            html.push_str(&format!("<input type=\"hidden\" name=\"_method\" value=\"{}\" autocomplete=\"off\">", escape_html(&method)));
        }
        if let Some(t) = token {
            html.push_str(&format!(
                "<input type=\"hidden\" name=\"authenticity_token\" value=\"{}\" autocomplete=\"off\">",
                escape_html(&t)
            ));
        }
        html.push_str(&format!("<button type=\"submit\"{extra}>{}</button></form>", html_of(&text)));
        Ok(safe(html))
    });

    env.add_function("mail_to", |email: String, text: Option<Value>, kwargs: Kwargs| -> Result<Value, Error> {
        let extra = attrs_from_kwargs(&kwargs, &[])?;
        let label = text.map(|t| html_of(&t)).unwrap_or_else(|| escape_html(&email));
        Ok(safe(format!("<a href=\"mailto:{}\"{extra}>{label}</a>", escape_html(&email))))
    });

    env.add_function("current_page", |state: &State, path: String| -> bool {
        state.lookup("current_path").map(|p| p.to_string() == path).unwrap_or(false)
    });

    // ---- forms -----------------------------------------------------------------
    env.add_function("form_with", |state: &State, kwargs: Kwargs| -> Result<Value, Error> {
        let model: Value = kwargs.get::<Option<Value>>("model")?.unwrap_or_else(|| context! {});
        let scope: Option<String> = kwargs.get("scope")?;
        let url: Option<String> = kwargs.get("url")?;
        let method: Option<String> = kwargs.get("method")?;
        let errors: Value = kwargs.get::<Option<Value>>("errors")?.unwrap_or(Value::UNDEFINED);
        let multipart: bool = kwargs.get::<Option<bool>>("multipart")?.unwrap_or(false);
        let model_name: Option<String> = kwargs.get("model_name")?;
        let html_attrs = attrs_from_kwargs(&kwargs, &["model", "scope", "url", "method", "errors", "multipart", "model_name"])?;
        let persisted = model.get_attr("id").map(|v| !v.is_undefined() && !v.is_none()).unwrap_or(false);
        let scope = scope.unwrap_or_default();
        let model_name = model_name.unwrap_or_else(|| support::humanize(&scope));
        let token = RenderState::of(state).and_then(|s| s.authenticity_token());
        Ok(Value::from_object(FormBuilder {
            scope,
            model,
            errors,
            url: url.unwrap_or_default(),
            method: method.unwrap_or_else(|| if persisted { "patch".into() } else { "post".into() }),
            csrf_token: token,
            multipart,
            html_attrs,
            model_name,
        }))
    });

    // The value that `<script nonce="{{ csp_nonce() }}">` needs with a content security policy.
    env.add_function("csp_nonce", |state: &State| -> String {
        let page = RenderState::of(state);
        page.and_then(|page| page.request.as_ref().map(|c| c.csp_nonce())).unwrap_or_default()
    });

    env.add_function("csrf_meta_tags", |state: &State| -> Value {
        match RenderState::of(state).and_then(|s| s.authenticity_token()) {
            Some(t) => safe(format!(
                "<meta name=\"csrf-param\" content=\"authenticity_token\">\n<meta name=\"csrf-token\" content=\"{}\">",
                escape_html(&t)
            )),
            None => safe(String::new()),
        }
    });

    env.add_function("authenticity_token", |state: &State| -> Value {
        Value::from(RenderState::of(state).and_then(|s| s.authenticity_token()).unwrap_or_default())
    });

    env.add_function("hidden_authenticity_token", |state: &State| -> Value {
        match RenderState::of(state).and_then(|s| s.authenticity_token()) {
            Some(t) => {
                safe(format!("<input type=\"hidden\" name=\"authenticity_token\" value=\"{}\" autocomplete=\"off\">", escape_html(&t)))
            }
            None => safe(String::new()),
        }
    });

    // ---- assets ------------------------------------------------------------
    let assets = services.assets.clone();
    env.add_function("asset_path", move |file: String| -> Value { Value::from(assets.path(&file)) });
    let assets = services.assets.clone();
    env.add_function("stylesheet_link_tag", move |args: Rest<Value>| -> Result<Value, Error> {
        asset_tags(&args, ".css", |file, attributes| {
            format!("<link rel=\"stylesheet\" href=\"{}\"{attributes}>", escape_html(&assets.path(file)))
        })
    });
    let assets = services.assets.clone();
    env.add_function("javascript_include_tag", move |args: Rest<Value>| -> Result<Value, Error> {
        asset_tags(&args, ".js", |file, attributes| format!("<script src=\"{}\"{attributes}></script>", escape_html(&assets.path(file))))
    });
    let assets = services.assets.clone();
    env.add_function("image_tag", move |src: String, kwargs: Kwargs| -> Result<Value, Error> {
        let alt: Option<String> = kwargs.get("alt")?;
        let extra = attrs_from_kwargs(&kwargs, &["alt"])?;
        let alt = alt.unwrap_or_else(|| {
            let stem = src.rsplit('/').next().unwrap_or(&src);
            support::humanize(stem.split('.').next().unwrap_or(stem))
        });
        Ok(safe(format!("<img src=\"{}\" alt=\"{}\"{extra}>", escape_html(&assets.path(&src)), escape_html(&alt))))
    });

    // ---- content_for / partials ---------------------------------------------------
    env.add_function("content_for", |state: &State, name: String, value: Option<Value>| -> Result<Value, Error> {
        let rs = RenderState::of(state).ok_or_else(|| err("content_for outside of a render"))?;
        let mut map = rs.content_for.lock().unwrap();
        match value {
            Some(v) => {
                map.entry(name).or_default().push_str(&html_of(&v));
                Ok(safe(String::new()))
            }
            None => Ok(map.get(&name).filter(|s| !s.is_empty()).map(|s| safe(s.clone())).unwrap_or(Value::from(()))),
        }
    });
    env.add_function("provide", |state: &State, name: String, value: Value| -> Result<Value, Error> {
        let rs = RenderState::of(state).ok_or_else(|| err("provide outside of a render"))?;
        rs.content_for.lock().unwrap().insert(name, html_of(&value));
        Ok(safe(String::new()))
    });
    env.add_function("has_content_for", |state: &State, name: String| -> bool {
        RenderState::of(state).map(|rs| rs.content_for.lock().unwrap().get(&name).map(|s| !s.is_empty()).unwrap_or(false)).unwrap_or(false)
    });

    env.add_function("render", |state: &State, name: String, kwargs: Kwargs| -> Result<Value, Error> {
        let (dir, base) = match name.rsplit_once('/') {
            Some((d, b)) => (d.to_string(), b.to_string()),
            None => {
                let current = state.name();
                (current.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default(), name.clone())
            }
        };
        let base = base.trim_start_matches('_').to_string();
        let ext = state.name().split_once('.').map(|(_, e)| e.to_string()).unwrap_or_else(|| "html".into());
        let stem = if dir.is_empty() { format!("_{base}") } else { format!("{dir}/_{base}") };
        let env = state.env();
        let mut candidates = vec![format!("{stem}.{ext}"), format!("{stem}.html")];
        candidates.dedup();
        let mut template_name = None;
        for candidate in &candidates {
            if exists(env, candidate)? {
                template_name = Some(candidate);
                break;
            }
        }
        let template_name = template_name.ok_or_else(|| {
            Error::new(ErrorKind::TemplateNotFound, format!("app/views/{} for render(\"{name}\")", candidates.join(" or ")))
        })?;
        let tmpl = env.get_template(template_name)?;
        let base_ctx = RenderState::of(state).map(|rs| rs.base.lock().unwrap().clone()).unwrap_or(Value::UNDEFINED);
        let mut locals: Vec<(String, Value)> = Vec::new();
        let mut collection = None;
        let mut as_name = base.clone();
        for k in kwargs.args() {
            let v: Value = kwargs.get(k)?;
            match k {
                "collection" => collection = Some(v),
                "as" => as_name = v.to_string(),
                _ => locals.push((k.to_string(), v)),
            }
        }
        let render_one = |extra: Vec<(String, Value)>| -> Result<String, Error> {
            let local_map: HashMap<String, Value> = locals.iter().cloned().chain(extra).collect();
            tmpl.render(minijinja::value::merge_maps([Value::from(local_map), base_ctx.clone()]))
        };
        match collection {
            Some(items) => {
                let mut out = String::new();
                for (i, item) in items.try_iter()?.enumerate() {
                    out.push_str(&render_one(vec![(as_name.clone(), item), (format!("{as_name}_counter"), Value::from(i))])?);
                }
                Ok(safe(out))
            }
            None => Ok(safe(render_one(Vec::new())?)),
        }
    });

    // ---- i18n -----------------------------------------------------------------
    {
        let i18n = i18n.clone();
        env.add_function("t", move |state: &State, key: String, kwargs: Kwargs| -> Result<Value, Error> {
            let locale = RenderState::of(state)
                .map(|s| s.locale.clone())
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| i18n.default_locale().to_string());
            let mut vars: Vec<(String, String)> = Vec::new();
            let mut default = None;
            for k in kwargs.args() {
                let v: Value = kwargs.get(k)?;
                if k == "default" {
                    default = Some(v.to_string());
                } else {
                    vars.push((k.to_string(), v.to_string()));
                }
            }
            // Lazy lookup: ".title" is relative to the current template (posts/index -> posts.index.title).
            let key = if let Some(rest) = key.strip_prefix('.') {
                let t = state.name().split('.').next().unwrap_or("").replace('/', ".").replace("._", ".");
                format!("{t}.{rest}")
            } else {
                key
            };
            let refs: Vec<(&str, &str)> = vars.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            Ok(Value::from(match default {
                Some(d) => i18n.t_or(&locale, &key, &d, &refs),
                None => i18n.t(&locale, &key, &refs),
            }))
        });
    }
    {
        let i18n = i18n.clone();
        env.add_function("l", move |state: &State, value: Value, format: Option<String>| -> Result<Value, Error> {
            let locale = RenderState::of(state).map(|s| s.locale.clone()).unwrap_or_else(|| i18n.default_locale().into());
            let t = to_time(&value).ok_or_else(|| err(format!("cannot localize {value}")))?;
            let format = format.unwrap_or_else(|| "default".into());
            let is_date = value.as_str().map(|s| s.len() == 10).unwrap_or(false);
            Ok(Value::from(if is_date { i18n.localize_date(&locale, &t, &format) } else { i18n.localize(&locale, &t, &format) }))
        });
    }

    // ---- text & number helpers --------------------------------------------------
    env.add_function("time_ago_in_words", |v: Value| -> Result<String, Error> {
        let t = to_time(&v).ok_or_else(|| err(format!("not a time: {v}")))?;
        Ok(support::time_ago_in_words(t))
    });
    env.add_function("distance_of_time_in_words", |a: Value, b: Value| -> Result<String, Error> {
        let (a, b) = (to_time(&a).ok_or_else(|| err("not a time"))?, to_time(&b).ok_or_else(|| err("not a time"))?);
        Ok(support::distance_of_time_in_words(a, b))
    });
    env.add_function("number_to_currency", |n: Value, kwargs: Kwargs| -> Result<String, Error> {
        let unit: String = kwargs.get::<Option<String>>("unit")?.unwrap_or_else(|| "$".into());
        let n = to_f64(&n)?;
        match (kwargs.get::<Option<String>>("delimiter")?, kwargs.get::<Option<String>>("separator")?) {
            (None, None) => Ok(support::number_to_currency(n, &unit)),
            (d, s) => Ok(support::number_to_currency_opts(
                n,
                &unit,
                d.as_deref().unwrap_or(","),
                s.as_deref().unwrap_or("."),
                kwargs.get::<Option<bool>>("unit_after")?.unwrap_or(false),
            )),
        }
    });
    env.add_function("number_with_delimiter", |n: Value| -> Result<String, Error> { Ok(support::number_with_delimiter(to_f64(&n)?)) });
    env.add_function("number_with_precision", |n: Value, precision: Option<usize>| -> Result<String, Error> {
        Ok(support::number_with_precision(to_f64(&n)?, precision.unwrap_or(3)))
    });
    env.add_function("number_to_percentage", |n: Value, precision: Option<usize>| -> Result<String, Error> {
        Ok(support::number_to_percentage(to_f64(&n)?, precision.unwrap_or(1)))
    });
    env.add_function("number_to_human_size", |n: Value| -> Result<String, Error> {
        Ok(support::number_to_human_size(to_f64(&n)?.max(0.0) as u64))
    });
    env.add_function("number_to_human", |n: Value| -> Result<String, Error> { Ok(support::number_to_human(to_f64(&n)?)) });
    env.add_function("pluralize", |count: i64, word: String| -> String { support::pluralize_count(count, &word) });
    env.add_function("simple_format", |text: Value| -> Value { safe(simple_format(&text)) });
    env.add_function("dom_id", |record: Value, prefix: Option<String>| -> String {
        let id = route_arg(&record);
        let name = record
            .get_attr("model_name")
            .ok()
            .filter(|v| !v.is_undefined())
            .map(|v| support::underscore(&v.to_string()))
            .unwrap_or_else(|| "record".into());
        let base = if id.is_empty() || id == "none" { format!("new_{name}") } else { format!("{name}_{id}") };
        match prefix {
            Some(p) => format!("{p}_{base}"),
            None => base,
        }
    });
    env.add_function("cycle", |state: &State, args: Rest<Value>| -> Value {
        let Some(rs) = RenderState::of(state) else { return Value::from(()) };
        if args.is_empty() {
            return Value::from(());
        }
        let key = args.iter().map(|a| a.to_string()).collect::<Vec<_>>().join("|");
        let mut map = rs.cycle.lock().unwrap();
        let i = map.entry(key).or_insert(0);
        let v = args[*i % args.len()].clone();
        *i += 1;
        v
    });
    env.add_function("debug", |v: Value| -> Value {
        let json = serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string());
        safe(format!("<pre class=\"debug_dump\">{}</pre>", escape_html(&json)))
    });
    env.add_function("tag", |name: String, content: Option<Value>, kwargs: Kwargs| -> Result<Value, Error> {
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(err("invalid tag name"));
        }
        let extra = attrs_from_kwargs(&kwargs, &[])?;
        Ok(safe(match content {
            Some(c) => format!("<{name}{extra}>{}</{name}>", html_of(&c)),
            None => format!("<{name}{extra}>"),
        }))
    });
    let services = services.clone();
    env.add_function("turbo_stream_from", move |args: Rest<Value>| -> Result<Value, Error> {
        let parts: Vec<String> = args.iter().map(route_arg).collect();
        let stream = parts.join(":");
        let signed = match services.stream_signer.get() {
            Some(v) => v.generate(&stream).map_err(|e| err(e.to_string()))?,
            None => stream,
        };
        Ok(safe(format!(
            "<turbo-cable-stream-source channel=\"Turbo::StreamsChannel\" signed-stream-name=\"{}\"></turbo-cable-stream-source>",
            escape_html(&signed)
        )))
    });

    // ---- filters ----------------------------------------------------------------
    env.add_filter("truncate", |v: Value, length: Option<usize>, kwargs: Kwargs| -> Result<String, Error> {
        use support::StringExt;
        let omission: String = kwargs.get::<Option<String>>("omission")?.unwrap_or_else(|| "...".into());
        Ok(v.to_string().truncate_with(length.unwrap_or(30), &omission))
    });
    env.add_filter("truncate_words", |v: Value, count: Option<usize>| -> String {
        use support::StringExt;
        v.to_string().truncate_words(count.unwrap_or(30))
    });
    env.add_filter("pluralize", |count: Value, word: String| -> Result<String, Error> {
        Ok(support::pluralize_count(to_f64(&count)? as i64, &word))
    });
    env.add_filter("plural", |word: String| -> String { support::pluralize(&word) });
    env.add_filter("singularize", |word: String| -> String { support::singularize(&word) });
    env.add_filter("humanize", |word: String| -> String { support::humanize(&word) });
    env.add_filter("titleize", |word: String| -> String { support::titleize(&word) });
    env.add_filter("camelize", |word: String| -> String { support::camelize(&word) });
    env.add_filter("underscore", |word: String| -> String { support::underscore(&word) });
    env.add_filter("dasherize", |word: String| -> String { support::dasherize(&word) });
    env.add_filter("parameterize", |word: String| -> String { support::parameterize(&word) });
    env.add_filter("squish", |word: String| -> String {
        use support::StringExt;
        word.squish()
    });
    env.add_filter("strip_tags", |word: String| -> String { support::strip_tags(&word) });
    env.add_filter("simple_format", |text: Value| -> Value { safe(simple_format(&text)) });
    env.add_filter("currency", |n: Value, unit: Option<String>| -> Result<String, Error> {
        Ok(support::number_to_currency(to_f64(&n)?, unit.as_deref().unwrap_or("$")))
    });
    env.add_filter("delimiter", |n: Value| -> Result<String, Error> { Ok(support::number_with_delimiter(to_f64(&n)?)) });
    env.add_filter("human_size", |n: Value| -> Result<String, Error> { Ok(support::number_to_human_size(to_f64(&n)?.max(0.0) as u64)) });
    env.add_filter("time_ago", |v: Value| -> Result<String, Error> {
        let t = to_time(&v).ok_or_else(|| err(format!("not a time: {v}")))?;
        Ok(support::time_ago_in_words(t))
    });
    env.add_filter("strftime", |v: Value, fmt: String| -> Result<String, Error> {
        let t = to_time(&v).ok_or_else(|| err(format!("not a time: {v}")))?;
        Ok(t.format(&fmt).to_string())
    });
    env.add_filter("to_param", |v: Value| -> String { route_arg(&v) });
}

/// One tag for each file: `stylesheet_link_tag("application", "print", media="all")`.
fn asset_tags(args: &[Value], extension: &str, tag: impl Fn(&str, &str) -> String) -> Result<Value, Error> {
    let (names, kwargs): (&[Value], Kwargs) = from_args(args)?;
    let attributes = attrs_from_kwargs(&kwargs, &[])?;
    let tags = names.iter().map(|name| {
        let mut file = name.to_string();
        if !file.ends_with(extension) && !file.contains("://") {
            file.push_str(extension);
        }
        tag(&file, &attributes)
    });
    Ok(safe(tags.collect::<Vec<_>>().join("\n")))
}

fn simple_format(text: &Value) -> String {
    let raw = html_of(text);
    let normalized = raw.replace("\r\n", "\n");
    normalized
        .split("\n\n")
        .filter(|p| !p.trim().is_empty())
        .map(|p| format!("<p>{}</p>", p.trim_matches('\n').replace('\n', "\n<br>")))
        .collect::<Vec<_>>()
        .join("\n\n")
}
