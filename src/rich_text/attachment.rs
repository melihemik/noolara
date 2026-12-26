//! What stands in a text for a file, a record or an image of another site.

use super::embeds::{Embed, Embedded, Key};
use crate::app::App;
use crate::record::GlobalId;
use crate::storage::Blob;
use crate::support::html::{Element, Node, is_harmless_url, write};
use serde_json::{Map, Value as Json};

/// `<action-text-attachment gid="gid://blog/User/1"></action-text-attachment>`, without content of
/// its own.
pub(super) const TAG: &str = "action-text-attachment";

/// The purpose of tokens for records that become part of a text.
pub(super) const ATTACHABLE: &str = "attachable";

/// The attributes that attachments have, and what the editor calls them.
const ATTRIBUTES: [(&str, &str); 11] = [
    ("content-type", "contentType"),
    ("url", "url"),
    ("href", "href"),
    ("filename", "filename"),
    ("filesize", "filesize"),
    ("width", "width"),
    ("height", "height"),
    ("previewable", "previewable"),
    ("presentation", "presentation"),
    ("caption", "caption"),
    ("content", "content"),
];

/// Where the text comes from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Origin {
    /// It was stored, so the names of records in it have been verified.
    Database,
    /// Everybody can write such a name.
    Outside,
}

/// Give all attachments the form in which they are stored.
pub(super) fn canonical(nodes: Vec<Node>, origin: Origin) -> Vec<Node> {
    let canonical = |node| match node {
        Node::Element(element) => Node::Element(canonical_element(element, origin)),
        other => other,
    };
    nodes.into_iter().map(canonical).collect()
}

fn canonical_element(mut element: Element, origin: Origin) -> Element {
    if let Some(details) = element.get("data-trix-attachment") {
        return of_editor(&details, &element.get("data-trix-attributes").unwrap_or_default());
    }
    if element.name == TAG {
        let mut attachment = Element::new(TAG);
        let has_name = origin == Origin::Database && element.get("gid").is_some();
        let name = if has_name { "gid" } else { "sgid" };
        for name in [name].into_iter().chain(ATTRIBUTES.map(|(name, _)| name)) {
            copy(&element, &mut attachment, name);
        }
        return attachment;
    }
    element.children = canonical(std::mem::take(&mut element.children), origin);
    if gallery(&element).is_some() {
        let mut gallery = Element::new("div");
        gallery.children = element.children;
        return gallery;
    }
    element
}

fn copy(from: &Element, to: &mut Element, name: &str) {
    if let Some(value) = from.get(name).filter(|value| !value.is_empty()) {
        to.set(name, &value);
    }
}

/// The editor describes an attachment with JSON in two attributes.
fn of_editor(details: &str, looks: &str) -> Element {
    let read = |json: &str| serde_json::from_str::<Map<String, Json>>(json).unwrap_or_default();
    let (details, looks) = (read(details), read(looks));
    let mut attachment = Element::new(TAG);
    for (name, known_as) in [("sgid", "sgid")].into_iter().chain(ATTRIBUTES) {
        let value = match details.get(known_as).or_else(|| looks.get(known_as)) {
            Some(Json::String(text)) => text.clone(),
            Some(value @ (Json::Number(_) | Json::Bool(_))) => value.to_string(),
            _ => continue,
        };
        if !value.is_empty() {
            attachment.set(name, &value);
        }
    }
    attachment
}

/// The attachments that are shown side by side, if that's all there is in a `div`.
pub(super) fn gallery(element: &Element) -> Option<Vec<&Element>> {
    if element.name != "div" {
        return None;
    }
    let mut attachments = Vec::new();
    for node in &element.children {
        match node {
            Node::Text(text) if text.trim().is_empty() => {}
            Node::Element(child) if child.name == TAG && child.get("presentation").as_deref() == Some("gallery") => attachments.push(child),
            _ => return None,
        }
    }
    (attachments.len() > 1).then_some(attachments)
}

/// Change the attachments in some HTML.
pub(super) fn replace(nodes: &mut [Node], change: &mut impl FnMut(&mut Element)) {
    for node in nodes {
        match node {
            Node::Element(element) if element.name == TAG => change(element),
            Node::Element(element) => replace(&mut element.children, change),
            _ => {}
        }
    }
}

/// Put HTML of the app in the place of the elements that have some.
pub(super) fn render<E>(nodes: Vec<Node>, html_of: &mut impl FnMut(&mut Element) -> Result<Option<String>, E>) -> Result<Vec<Node>, E> {
    let mut rendered = Vec::with_capacity(nodes.len());
    for node in nodes {
        rendered.push(match node {
            Node::Element(mut element) => match html_of(&mut element)? {
                Some(html) => Node::Html(html),
                None => {
                    element.children = render(std::mem::take(&mut element.children), html_of)?;
                    Node::Element(element)
                }
            },
            other => other,
        });
    }
    Ok(rendered)
}

/// All attachments, in the order of the text.
pub(super) fn all(nodes: Vec<Node>) -> Vec<Element> {
    let mut attachments = Vec::new();
    for node in nodes {
        match node {
            Node::Element(element) if element.name == TAG => attachments.push(element),
            Node::Element(element) => attachments.extend(all(element.children)),
            _ => {}
        }
    }
    attachments
}

/// An attachment for something that is known. What a browser has said about a file doesn't matter
/// anymore.
pub(super) fn settled(app: &App, key: &Key, embed: &Embed, before: &Element) -> Element {
    let mut attachment = Element::new(TAG);
    attachment.set("gid", &GlobalId::new(app, &key.model, &key.id).to_string());
    match embed {
        Embed::File(blob) => {
            attachment.set("content-type", &blob.content_type);
            attachment.set("filename", &blob.filename);
            attachment.set("filesize", &blob.byte_size.to_string());
            for (name, pixels) in [("width", blob.width()), ("height", blob.height())] {
                if let Some(pixels) = pixels {
                    attachment.set(name, &pixels.to_string());
                }
            }
        }
        Embed::Record(_) => {}
        Embed::Missing => ["content-type", "filename", "filesize"].iter().for_each(|name| copy(before, &mut attachment, name)),
    }
    ["presentation", "caption"].iter().for_each(|name| copy(before, &mut attachment, name));
    attachment
}

/// What an attachment turns out to be.
pub(super) enum What<'a> {
    File(&'a Blob),
    Record(&'a Embedded),
    /// HTML that a script has put into the editor.
    Content(String),
    /// An image of another site: its address.
    Image(String),
    /// It's gone, or it never was anything.
    Missing,
    /// Nobody has looked yet.
    Unknown,
}

impl<'a> What<'a> {
    pub fn is(attachment: &Element, embed: Option<&'a Embed>) -> What<'a> {
        if attachment.get("gid").is_some() || attachment.get("sgid").is_some() {
            return match embed {
                Some(Embed::File(blob)) => What::File(blob),
                Some(Embed::Record(record)) => What::Record(record),
                Some(Embed::Missing) => What::Missing,
                None => What::Unknown,
            };
        }
        let content_type = attachment.get("content-type").unwrap_or_default();
        if let Some(content) = attachment.get("content")
            && (content_type.is_empty() || content_type.contains("html"))
        {
            return What::Content(content);
        }
        match attachment.get("url") {
            Some(url) if (content_type == "image" || content_type.starts_with("image/")) && is_harmless_url(&url, true) => What::Image(url),
            _ => What::Missing,
        }
    }
}

/// What the editor wants to know about an attachment, as far as its attributes tell.
pub(super) fn details_of(attachment: &Element) -> Map<String, Json> {
    let mut details = Map::new();
    for (name, known_as) in ATTRIBUTES {
        let Some(value) = attachment.get(name) else { continue };
        let value = match name {
            "filesize" | "width" | "height" => value.parse::<u64>().map_or(Json::Null, Json::from),
            "previewable" => (value == "true").into(),
            _ => value.into(),
        };
        details.insert(known_as.into(), value);
    }
    details
}

/// The attachment as the editor writes it itself. The caption and the presentation belong to its
/// place in the text and not to the attachment.
pub(super) fn for_editor(mut details: Map<String, Json>) -> String {
    let looks: Map<String, Json> =
        ["presentation", "caption"].iter().filter_map(|name| details.shift_remove(*name).map(|value| (name.to_string(), value))).collect();
    // The editor's sanitizer drops attributes with tags.
    let json = |values: Map<String, Json>| Json::Object(values).to_string().replace('<', "\\u003c").replace('>', "\\u003e");
    let mut figure = Element::new("figure");
    figure.set("data-trix-attachment", &json(details));
    if !looks.is_empty() {
        figure.set("data-trix-attributes", &json(looks));
    }
    write(&[Node::Element(figure)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::html::parse;

    fn stored(html: &str, origin: Origin) -> String {
        write(&canonical(parse(html), origin))
    }

    #[test]
    fn what_the_editor_sends() {
        let html = "<div>Hi<br><figure data-trix-attachment=\"{&quot;contentType&quot;:&quot;image/png&quot;,&quot;filename&quot;:&quot;a \
                    &amp; b.png&quot;,&quot;filesize&quot;:1234,&quot;height&quot;:20,&quot;sgid&quot;:&quot;abc--1&quot;,\
                    &quot;previewable&quot;:true,&quot;x&quot;:&quot;y&quot;}\" data-trix-content-type=\"image/png\" \
                    data-trix-attributes=\"{&quot;caption&quot;:&quot;\\&quot;A\\&quot;&quot;,&quot;presentation&quot;:&quot;gallery&quot;}\" \
                    class=\"attachment\"><img src=\"/x\"><figcaption>x</figcaption></figure></div>";
        let expected = "<div>Hi<br><action-text-attachment sgid=\"abc--1\" content-type=\"image/png\" filename=\"a &amp; b.png\" \
                        filesize=\"1234\" height=\"20\" previewable=\"true\" presentation=\"gallery\" \
                        caption=\"&quot;A&quot;\"></action-text-attachment></div>";
        assert_eq!(stored(html, Origin::Outside), expected);
        assert_eq!(stored(expected, Origin::Outside), expected, "nothing changes anymore");
        assert_eq!(stored("<figure data-trix-attachment=\"{\">x</figure>", Origin::Outside), format!("<{TAG}></{TAG}>"));
    }

    #[test]
    fn nobody_can_name_a_record() {
        let html =
            "<action-text-attachment gid=\"gid://blog/User/1\" sgid=\"x\" onclick=\"y\" caption=\"\"><b>1</b></action-text-attachment>";
        assert_eq!(stored(html, Origin::Outside), format!("<{TAG} sgid=\"x\"></{TAG}>"));
        assert_eq!(stored(html, Origin::Database), format!("<{TAG} gid=\"gid://blog/User/1\"></{TAG}>"));
        assert_eq!(stored(&html.replace(" gid", " x"), Origin::Database), format!("<{TAG} sgid=\"x\"></{TAG}>"));
    }

    #[test]
    fn what_the_editor_gets() {
        let html = format!("<{TAG} content-type=\"image\" url=\"/a?b&amp;c\" width=\"20\" height=\"x\" caption=\"&lt;b&gt;\"></{TAG}>");
        let attachment = all(parse(&html)).remove(0);
        let expected = "<figure data-trix-attachment=\"{&quot;contentType&quot;:&quot;image&quot;,\
                        &quot;url&quot;:&quot;/a?b&amp;c&quot;,&quot;width&quot;:20,&quot;height&quot;:null}\" \
                        data-trix-attributes=\"{&quot;caption&quot;:&quot;\\u003cb\\u003e&quot;}\"></figure>";
        assert_eq!(for_editor(details_of(&attachment)), expected);
        assert_eq!(stored(expected, Origin::Outside), html.replace(" height=\"x\"", ""));
    }

    #[test]
    fn galleries() {
        let image = "<action-text-attachment url=\"/a.png\" presentation=\"gallery\"></action-text-attachment>";
        let html = |content: String| format!("<div class=\"attachment-gallery\">{content}</div>");
        assert_eq!(stored(&html(format!("{image}\n{image}")), Origin::Outside), format!("<div>{image}\n{image}</div>"));
        for other in [image.to_string(), format!("{image}{image}x"), format!("{image}{image}<br>")] {
            assert_eq!(stored(&html(other.clone()), Origin::Outside), html(other));
        }
    }
}
