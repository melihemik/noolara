//! What statements say about where they come from (`ActiveRecord::QueryLogs`).

use crate::support::current;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;

/// The setting `database.query_tags`.
pub(super) struct Tags {
    /// The name of the application.
    application: String,
    /// Which parts of what is known about a request or job to tell.
    names: Vec<String>,
}

impl Tags {
    pub fn new(application: &str, names: &[String]) -> Self {
        Tags { application: application.into(), names: names.to_vec() }
    }

    /// A comment for the end of a statement: ` /*application='Blog',controller='posts'*/`. Tools for
    /// databases know this form as SQLCommenter.
    pub fn comment(&self) -> Option<String> {
        let encoded = |text: &str| utf8_percent_encode(text, NON_ALPHANUMERIC).to_string();
        let value_of = |name: &str| match current::from_context(name) {
            None if name == "application" => Some(self.application.clone()),
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text),
            Some(other) => Some(other.to_string()),
        };
        let tag = |name: &String| Some(format!("{}='{}'", encoded(name), encoded(&value_of(name)?)));
        let tags: Vec<String> = self.names.iter().filter_map(tag).collect();
        (!tags.is_empty()).then(|| format!(" /*{}*/", tags.join(",")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn comments() {
        let tags = Tags::new("My blog", &["application", "controller", "user_id", "tenant"].map(String::from));
        assert_eq!(tags.comment().unwrap(), " /*application='My%20blog'*/");
        current::scope(async {
            for (key, value) in [("controller", "admin/posts"), ("tenant", "'*/ DROP TABLE posts; --?")] {
                current::add_context(key, value.into());
            }
            current::add_context("user_id", 7.into());
            let expected = " /*application='My%20blog',controller='admin%2Fposts',user%5Fid='7',\
                tenant='%27%2A%2F%20DROP%20TABLE%20posts%3B%20%2D%2D%3F'*/";
            assert_eq!(tags.comment().unwrap(), expected);
        })
        .await;
        assert_eq!(Tags::new("Blog", &["job".into()]).comment(), None, "there is nothing to tell");
    }
}
