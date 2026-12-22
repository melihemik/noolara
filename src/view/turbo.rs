//! Changes to a page that is open in a browser (Turbo Streams).

use super::tags::Attributes;
use crate::http::{Format, Response};

/// Changes to parts of a page. See `app/views/posts/create.turbo_stream` for templates that do
/// the same with `turbo_stream.append(...)`.
///
/// ```
/// use noolara::view::TurboStream;
/// let html = TurboStream::new().append("messages", "<p>Hi</p>").remove("message_1").to_html();
/// assert!(html.contains(r#"<turbo-stream action="append" target="messages"><template><p>Hi</p></template></turbo-stream>"#));
/// ```
#[derive(Debug, Clone, Default)]
pub struct TurboStream {
    parts: Vec<String>,
}

/// Which elements an action is about.
pub(super) enum Target<'a> {
    Id(&'a str),
    /// All that a CSS selector finds.
    All(&'a str),
    Nothing,
}

/// The tag for one action. Actions that take elements away have no content.
pub(super) fn stream_tag(action: &str, target: &Target, attributes: Attributes, html: Option<&str>) -> String {
    let mut all = Attributes::new([("action", action)]);
    match target {
        Target::Id(id) => all.set_default("target", id),
        Target::All(selector) => all.set_default("targets", selector),
        Target::Nothing => {}
    }
    let content = html.map(|html| format!("<template>{html}</template>")).unwrap_or_default();
    format!("<turbo-stream{all}{attributes}>{content}</turbo-stream>")
}

macro_rules! actions {
    ($($(#[$doc:meta])* $method:ident, $all:ident;)*) => {$(
        $(#[$doc])*
        pub fn $method(self, target: &str, html: &str) -> Self {
            self.action(stringify!($method), Target::Id(target), Some(html))
        }

        #[doc = concat!("[`", stringify!($method), "`](Self::", stringify!($method), ") for all elements that a CSS selector finds.")]
        pub fn $all(self, selector: &str, html: &str) -> Self {
            self.action(stringify!($method), Target::All(selector), Some(html))
        }
    )*};
}

impl TurboStream {
    pub fn new() -> Self {
        Self::default()
    }

    fn action(mut self, action: &str, target: Target, html: Option<&str>) -> Self {
        self.parts.push(stream_tag(action, &target, Attributes::default(), html));
        self
    }

    actions! {
        /// Add to the end of the element with this id.
        append, append_all;
        /// Add to the start of the element.
        prepend, prepend_all;
        /// Put something else in place of the element.
        replace, replace_all;
        /// Change what is in the element.
        update, update_all;
        /// Add in front of the element.
        before, before_all;
        /// Add after the element.
        after, after_all;
    }

    pub fn remove(self, target: &str) -> Self {
        self.action("remove", Target::Id(target), None)
    }

    pub fn remove_all(self, selector: &str) -> Self {
        self.action("remove", Target::All(selector), None)
    }

    /// Have the page load itself again, which keeps what hasn't changed if it has
    /// `{{ turbo_refreshes_with(method="morph") }}` in its head.
    pub fn refresh(self) -> Self {
        self.action("refresh", Target::Nothing, None)
    }

    /// Whether there is nothing to change.
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    pub fn to_html(&self) -> String {
        self.parts.join("\n")
    }

    /// As a response with the content type of Turbo Streams.
    pub fn into_response(self) -> Response {
        Response::html(self.to_html()).with_content_type(Format::TurboStream.mime())
    }
}

impl From<TurboStream> for String {
    fn from(stream: TurboStream) -> String {
        stream.to_html()
    }
}

/// `post_7`, `edit_post_7` or `new_post`
pub(super) fn id_of(model: &str, id: Option<&str>, prefix: Option<&str>) -> String {
    match (prefix, id) {
        (None, Some(id)) => format!("{model}_{id}"),
        (Some(prefix), Some(id)) => format!("{prefix}_{model}_{id}"),
        (prefix, None) => format!("{}_{model}", prefix.unwrap_or("new")),
    }
}
