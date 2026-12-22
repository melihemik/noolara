//! The names of streams.

use crate::record::{Model, Record};

/// What a stream can be called after: a text, a record, or several of them.
///
/// ```
/// use noolara::cable::Streamable;
/// use noolara::prelude::*;
/// # #[derive(Model, Clone, Debug, Default)]
/// # struct Post { id: Id, title: String }
/// # impl Model for Post {}
///
/// let post = Post { id: 7.into(), ..Default::default() };
/// assert_eq!("news".stream_name(), "news");
/// assert_eq!((&post).stream_name(), "post_7");
/// // In a template this is `turbo_stream_from(post, "comments")`.
/// assert_eq!((&post, "comments").stream_name(), "post_7:comments");
/// ```
pub trait Streamable {
    fn stream_name(self) -> String;
}

impl Streamable for &str {
    fn stream_name(self) -> String {
        self.to_string()
    }
}

impl Streamable for String {
    fn stream_name(self) -> String {
        self
    }
}

impl Streamable for &String {
    fn stream_name(self) -> String {
        self.clone()
    }
}

impl<M: Model> Streamable for &M {
    fn stream_name(self) -> String {
        self.dom_id()
    }
}

impl<A: Streamable, B: Streamable> Streamable for (A, B) {
    fn stream_name(self) -> String {
        format!("{}:{}", self.0.stream_name(), self.1.stream_name())
    }
}

impl<A: Streamable, B: Streamable, C: Streamable> Streamable for (A, B, C) {
    fn stream_name(self) -> String {
        ((self.0, self.1), self.2).stream_name()
    }
}
