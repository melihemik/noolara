//! The variables of every template that is rendered for a request.

use crate::controller::Context;
use minijinja::context;
use minijinja::value::{Enumerator, Object, Value};
use std::sync::Arc;

/// They are worked out when a template asks for them: most pages need few, and a flash message
/// that nobody has seen is kept for the next page.
pub(super) struct Globals {
    c: Context,
}

const NAMES: [&str; 13] = [
    "flash",
    "notice",
    "alert",
    "params",
    "request",
    "controller_name",
    "action_name",
    "current_path",
    "locale",
    "env",
    "app_name",
    "session",
    "format",
];

impl Globals {
    pub fn new(c: Context) -> Self {
        Globals { c }
    }

    fn request(&self) -> Value {
        let request = self.c.request();
        context! {
            method => request.method,
            path => request.path,
            fullpath => request.fullpath(),
            url => request.url(),
            base_url => request.base_url(),
            host => request.host,
            scheme => request.scheme,
            xhr => request.is_xhr(),
            user_agent => request.user_agent(),
            remote_ip => request.remote_ip,
            request_id => self.c.request_id(),
        }
    }
}

impl std::fmt::Debug for Globals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<globals>")
    }
}

impl Object for Globals {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let c = &self.c;
        let key = key.as_str()?;
        Some(match key {
            "flash" => Value::from_serialize(c.flash_messages()),
            "notice" | "alert" => Value::from(c.flash_get(key)),
            "params" => Value::from_serialize(c.params()),
            "session" => Value::from_serialize(c.session()),
            "request" => self.request(),
            "controller_name" => c.controller_name().into(),
            "action_name" => c.action_name().into(),
            "current_path" => c.path().into(),
            "locale" => c.locale().into(),
            "format" => c.format().extension().into(),
            "env" => c.config().env.as_str().into(),
            "app_name" => c.config().app_name.as_str().into(),
            _ => return c.state().assigns.get(key).map(Value::from_serialize),
        })
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        let mut names: Vec<Value> = NAMES.iter().map(|name| Value::from(*name)).collect();
        names.extend(self.c.state().assigns.keys().map(|name| Value::from(name.as_str())));
        Enumerator::Values(names)
    }
}
