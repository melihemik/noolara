//! Tags for stylesheets, scripts, images and what else belongs in the head of a page.

use super::super::engine::RenderState;
use super::super::tags::{Attributes, block, element, error, is_nothing, safe, text_of, void_element};
use super::urls::url_of;
use crate::storage::FileValue;
use minijinja::value::{Kwargs, Rest, Value, ValueKind, from_args};
use minijinja::{Environment, Error, State};

pub(super) fn register(env: &mut Environment<'static>) {
    for (name, extension) in
        [("asset", ""), ("image", ""), ("font", ""), ("video", ""), ("audio", ""), ("stylesheet", ".css"), ("javascript", ".js")]
    {
        env.add_function(format!("{name}_path"), move |state: &State, file: Value| path_of(state, &file, extension));
        env.add_function(format!("{name}_url"), move |state: &State, file: Value| {
            Ok::<_, Error>(RenderState::of(state)?.absolute(path_of(state, &file, extension)?))
        });
    }
    env.add_function("stylesheet_link_tag", stylesheet_link_tag);
    env.add_function("javascript_include_tag", javascript_include_tag);
    env.add_function("javascript_tag", javascript_tag);
    env.add_function("javascript_importmap_tags", javascript_importmap_tags);
    env.add_function("image_tag", image_tag);
    env.add_function("picture_tag", picture_tag);
    env.add_function("video_tag", |state: &State, args: Rest<Value>| media_tag(state, "video", &args));
    env.add_function("audio_tag", |state: &State, args: Rest<Value>| media_tag(state, "audio", &args));
    env.add_function("favicon_link_tag", favicon_link_tag);
    env.add_function("preload_link_tag", preload_link_tag);
    env.add_function("auto_discovery_link_tag", auto_discovery_link_tag);
    env.add_function("csrf_meta_tags", csrf_meta_tags);
    env.add_function("csp_meta_tag", csp_meta_tag);
    env.add_function("csp_nonce", |state: &State| -> Result<String, Error> {
        Ok(RenderState::of(state)?.request.as_ref().map(|c| c.csp_nonce()).unwrap_or_default())
    });
}

fn path_of(state: &State, file: &Value, extension: &str) -> Result<String, Error> {
    if is_nothing(file) {
        return Err(error("the name of the file is missing"));
    }
    if file.as_str().is_none() {
        // An attachment, for example.
        return url_of(state, file);
    }
    let mut name = text_of(file);
    let file_name = name.split(['?', '#']).next().unwrap_or_default();
    if !file_name.ends_with(extension) && !name.contains("://") && !name.starts_with("//") {
        name.push_str(extension);
    }
    let page = RenderState::of(state)?;
    Ok(page.reachable(page.services.assets.path_in(page.engine_of(state.name()), &name)))
}

/// Attributes for a script or style: `nonce=true` is the nonce of the page.
fn with_nonce(state: &State, mut attributes: Attributes, kwargs: &Kwargs) -> Result<Attributes, Error> {
    match kwargs.get::<Option<Value>>("nonce")? {
        Some(nonce) if nonce.kind() == ValueKind::Bool => {
            if let Some(nonce) = RenderState::of(state)?.csp_nonce().filter(|_| nonce.is_true()) {
                attributes.set("nonce", &nonce.into())?;
            }
        }
        Some(nonce) => attributes.set("nonce", &nonce)?,
        None => {}
    }
    attributes.with(kwargs, &["nonce"])
}

/// `stylesheet_link_tag("application", "print", media="all")`: one tag for each.
fn stylesheet_link_tag(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (files, kwargs): (&[Value], Kwargs) = from_args(&args)?;
    let tags = files.iter().map(|file| {
        let link = Attributes::new([("rel", "stylesheet".to_string()), ("href", path_of(state, file, ".css")?)]);
        Ok(void_element("link", &with_nonce(state, link, &kwargs)?))
    });
    Ok(safe(tags.collect::<Result<Vec<_>, Error>>()?.join("\n")))
}

/// `javascript_include_tag("application", defer=true, nonce=true)`
fn javascript_include_tag(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (files, kwargs): (&[Value], Kwargs) = from_args(&args)?;
    let tags = files.iter().map(|file| {
        let script = Attributes::new([("src", path_of(state, file, ".js")?)]);
        Ok(element("script", &with_nonce(state, script, &kwargs)?, ""))
    });
    Ok(safe(tags.collect::<Result<Vec<_>, Error>>()?.join("\n")))
}

/// `{% call javascript_tag(nonce=true) %}alert("Hi"){% endcall %}`
fn javascript_tag(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (script, kwargs): (Option<Value>, Kwargs) = from_args(&args)?;
    let code = match block(state, &kwargs, &[])? {
        Some(code) => code,
        None => script.as_ref().map(text_of).unwrap_or_default(),
    };
    // Nothing in the code may end the tag.
    let code = code.replace("</", "<\\/");
    Ok(safe(element("script", &with_nonce(state, Attributes::default(), &kwargs)?, &code)))
}

/// The modules of `app/javascript` and those of `config/importmap.toml`, and a script that
/// starts with `application.js`. In an engine that is its own `shop/application.js`.
fn javascript_importmap_tags(state: &State, entry: Option<String>) -> Result<Value, Error> {
    let page = RenderState::of(state)?;
    let nonce = page.csp_nonce();
    let script = |kind: &'static str| {
        let mut attributes = Attributes::new([("type", kind)]);
        nonce.iter().for_each(|nonce| attributes.set_default("nonce", nonce));
        attributes
    };
    let modules = page.services.import_map.modules(&page.services.assets);
    let imports: serde_json::Map<_, _> = modules.iter().map(|module| (module.name.clone(), module.url.clone().into())).collect();
    let map = serde_json::json!({ "imports": imports }).to_string().replace("</", "<\\/");
    let mut map_attributes = script("importmap");
    map_attributes.set_default("data-turbo-track", "reload");
    let mut tags = vec![element("script", &map_attributes, &map)];
    let entry = entry.unwrap_or_else(|| "application".into());
    let of = |name: &str| modules.iter().find(|module| module.name == name);
    let own = page.engine_of(state.name()).and_then(|engine| of(&format!("{engine}/{entry}")));
    let (entry, engine) = match own.or_else(|| of(&entry)) {
        Some(module) => (module.name.clone(), module.engine.as_deref()),
        None => (entry, None),
    };
    let mut preloaded: Vec<&str> =
        modules.iter().filter(|module| module.is_preloaded_by(engine)).map(|module| module.url.as_str()).collect();
    preloaded.dedup();
    for url in preloaded {
        let mut link = Attributes::new([("rel", "modulepreload"), ("href", url)]);
        nonce.iter().for_each(|nonce| link.set_default("nonce", nonce));
        tags.push(void_element("link", &link));
    }
    let entry = serde_json::Value::from(entry).to_string().replace("</", "<\\/");
    tags.push(element("script", &script("module"), &format!("import {entry}")));
    Ok(safe(tags.join("\n")))
}

/// `size="16x9"` is short for a width and a height.
fn with_size(mut attributes: Attributes, kwargs: &Kwargs) -> Result<Attributes, Error> {
    if let Some(size) = kwargs.get::<Option<Value>>("size")? {
        let size = size.to_string();
        let (width, height) = size.split_once('x').unwrap_or((&size, &size));
        attributes.set_default("width", width);
        attributes.set_default("height", height);
    }
    Ok(attributes)
}

/// `image_tag("logo.png", alt="Logo", size="200x50")`, with other sizes in
/// `srcset={"logo@2x.png": "2x"}`.
fn image_tag(state: &State, src: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let mut image = with_size(Attributes::new([("src", path_of(state, &src, "")?)]), &kwargs)?;
    if let Some(sources) = kwargs.get::<Option<Value>>("srcset")? {
        let mut list = Vec::new();
        if sources.kind() == ValueKind::Map {
            for file in sources.try_iter()? {
                list.push(format!("{} {}", path_of(state, &file, "")?, sources.get_item(&file)?));
            }
        } else {
            list.push(text_of(&sources));
        }
        image.set_default("srcset", &list.join(", "));
    }
    Ok(safe(void_element("img", &image.with(&kwargs, &["size", "srcset"])?)))
}

/// `picture_tag("cover.avif", "cover.webp", "cover.jpg", image={"alt": "Cover"})`: browsers take
/// the first that they know, and the last is for all others.
fn picture_tag(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (files, kwargs): (&[Value], Kwargs) = from_args(&args)?;
    let last = files.last().ok_or_else(|| error("picture_tag needs at least one file"))?;
    let mut content = String::new();
    for file in &files[..files.len() - 1] {
        content.push_str(&source_tag(state, "srcset", file)?);
    }
    let mut image = Attributes::new([("src", path_of(state, last, "")?)]);
    if let Some(attributes) = kwargs.get::<Option<Value>>("image")? {
        image.set_all(&attributes)?;
    }
    content.push_str(&void_element("img", &image));
    Ok(safe(element("picture", &Attributes::default().with(&kwargs, &["image"])?, &content)))
}

fn source_tag(state: &State, attribute: &'static str, file: &Value) -> Result<String, Error> {
    let source = Attributes::new([(attribute, path_of(state, file, "")?), ("type", FileValue::content_type_of(file))]);
    Ok(void_element("source", &source))
}

/// `video_tag("trailer.mp4", controls=true, poster="trailer.jpg")`; with several files the
/// browser chooses.
fn media_tag(state: &State, name: &str, args: &[Value]) -> Result<Value, Error> {
    let (files, kwargs): (&[Value], Kwargs) = from_args(args)?;
    let mut media = with_size(Attributes::default(), &kwargs)?;
    if let Some(poster) = kwargs.get::<Option<Value>>("poster")? {
        media.set_default("poster", &path_of(state, &poster, "")?);
    }
    let mut content = String::new();
    match files {
        [] => return Err(error(format!("{name}_tag needs a file"))),
        [file] => media.set_default("src", &path_of(state, file, "")?),
        files => {
            for file in files {
                content.push_str(&source_tag(state, "src", file)?);
            }
        }
    }
    content.push_str(&block(state, &kwargs, &[])?.unwrap_or_default());
    Ok(safe(element(name, &media.with(&kwargs, &["size", "poster"])?, &content)))
}

/// `favicon_link_tag("favicon.svg")`
fn favicon_link_tag(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (file, kwargs): (Option<Value>, Kwargs) = from_args(&args)?;
    let file = file.unwrap_or_else(|| "/favicon.ico".into());
    let kind = FileValue::content_type_of(&file);
    let link = Attributes::new([("rel", "icon".to_string()), ("href", path_of(state, &file, "")?), ("type", kind)]);
    Ok(safe(void_element("link", &link.with(&kwargs, &[])?)))
}

/// `preload_link_tag("inter.woff2")`: the browser loads the file before it finds out that it
/// needs it.
fn preload_link_tag(state: &State, file: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let kind = FileValue::content_type_of(&file).split(';').next().unwrap_or_default().to_string();
    let purpose = match (kind.as_str(), kind.split('/').next().unwrap_or_default()) {
        ("text/css", _) => "style",
        ("text/javascript" | "application/javascript", _) => "script",
        (_, purpose @ ("font" | "image" | "audio" | "video")) => purpose,
        _ => "fetch",
    };
    let mut link = Attributes::new([
        ("rel", "preload".to_string()),
        ("href", path_of(state, &file, "")?),
        ("as", purpose.to_string()),
        ("type", kind.clone()),
    ]);
    if ["font", "fetch"].contains(&purpose) {
        link.set_default("crossorigin", "anonymous");
    }
    Ok(safe(void_element("link", &with_nonce(state, link, &kwargs)?)))
}

/// `auto_discovery_link_tag("rss", posts_url(format="rss"), title="Posts")`
fn auto_discovery_link_tag(state: &State, kind: String, target: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let mime = match kind.as_str() {
        "rss" => "application/rss+xml",
        "atom" => "application/atom+xml",
        "json" => "application/feed+json",
        other => other,
    };
    let link = Attributes::new([
        ("rel", "alternate".to_string()),
        ("type", mime.to_string()),
        ("title", kind.to_uppercase()),
        ("href", url_of(state, &target)?),
    ]);
    Ok(safe(void_element("link", &link.with(&kwargs, &[])?)))
}

fn meta(name: &str, content: &str) -> String {
    void_element("meta", &Attributes::new([("name", name), ("content", content)]))
}

/// The token that Turbo sends with forms and links that change something.
fn csrf_meta_tags(state: &State) -> Result<Value, Error> {
    let token = RenderState::of(state)?.authenticity_token();
    Ok(safe(token.map(|token| [meta("csrf-param", "authenticity_token"), meta("csrf-token", &token)].join("\n")).unwrap_or_default()))
}

/// The nonce, which Turbo gives to the scripts of pages that it loads.
fn csp_meta_tag(state: &State) -> Result<Value, Error> {
    Ok(safe(RenderState::of(state)?.csp_nonce().map(|nonce| meta("csp-nonce", &nonce)).unwrap_or_default()))
}
