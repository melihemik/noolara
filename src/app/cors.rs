//! Requests from the pages of other sites (cross-origin resource sharing).

use crate::config::CorsConfig;
use crate::http::{Request, Response};

/// Whether an origin such as `https://app.example.com` is in a list, whose entries can stand for
/// all subdomains: `https://*.example.com`.
pub(super) fn is_listed<'a>(origin: &str, mut list: impl Iterator<Item = &'a str>) -> bool {
    let origin = origin.trim_end_matches('/').to_ascii_lowercase();
    list.any(|entry| {
        let entry = entry.trim().trim_end_matches('/').to_ascii_lowercase();
        match entry.split_once("*.") {
            Some((scheme, domain)) => {
                let host = origin.strip_prefix(scheme).and_then(|host| host.strip_suffix(domain));
                host.is_some_and(|subdomain| subdomain.len() > 1 && subdomain.ends_with('.'))
            }
            None => !entry.is_empty() && entry == origin,
        }
    })
}

impl CorsConfig {
    fn applies_to(&self, request: &Request) -> bool {
        !self.allow_origin.trim().is_empty()
            && (self.paths.is_empty() || self.paths.iter().any(|path| request.path.starts_with(path.as_str())))
    }

    fn allows_all(&self) -> bool {
        self.allow_origin.split(',').any(|origin| origin.trim() == "*")
    }

    /// The origin of the request, if it's allowed.
    fn allowed_origin<'a>(&self, request: &'a Request) -> Option<&'a str> {
        let origin = request.header("origin")?;
        (self.allows_all() || is_listed(origin, self.allow_origin.split(','))).then_some(origin)
    }
}

/// The answer to the question whether a request would be allowed ("preflight").
pub(super) fn preflight(config: &CorsConfig, request: &Request) -> Option<Response> {
    if request.method != "OPTIONS" || !config.applies_to(request) {
        return None;
    }
    request.header("access-control-request-method")?;
    config.allowed_origin(request)?;
    let mut response = Response::no_content().with_header("access-control-allow-methods", config.allowed_methods.join(", "));
    let headers = match config.allowed_headers.is_empty() {
        true => request.header("access-control-request-headers").unwrap_or_default().to_string(),
        false => config.allowed_headers.join(", "),
    };
    if !headers.is_empty() {
        response.set_header("access-control-allow-headers", headers);
    }
    response.set_header("access-control-max-age", config.max_age.to_string());
    response.add_vary("Access-Control-Request-Method");
    response.add_vary("Access-Control-Request-Headers");
    Some(response)
}

/// Let the other site read the response.
pub(super) fn allow(config: &CorsConfig, request: &Request, response: &mut Response) {
    if !config.applies_to(request) {
        return;
    }
    if config.allows_all() {
        response.set_header("access-control-allow-origin", "*");
    } else {
        // Also without an `Origin`, so that a cache doesn't give this response to a site that asks.
        response.add_vary("Origin");
        let Some(origin) = config.allowed_origin(request) else { return };
        response.set_header("access-control-allow-origin", origin);
        if config.allow_credentials {
            response.set_header("access-control-allow-credentials", "true");
        }
    }
    if !config.expose_headers.is_empty() && request.method != "OPTIONS" {
        response.set_header("access-control-expose-headers", config.expose_headers.join(", "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        let listed = |origin: &str| is_listed(origin, ["https://a.com", " https://*.b.com", ""].into_iter());
        assert!(listed("https://a.com") && listed("https://A.com/") && listed("https://x.b.com") && listed("https://x.y.b.com"));
        assert!(!listed("http://a.com") && !listed("https://b.com") && !listed("https://evilb.com") && !listed("https://.b.com"));
        assert!(!listed("https://a.com:8443") && !listed("null") && !listed(""));
        assert!(!listed("https://b.com.evil.com") && !listed("https://x.b.com.evil.com"));
    }

    #[test]
    fn sharing() {
        let mut config =
            CorsConfig { allow_origin: "https://a.com".into(), allow_credentials: true, paths: vec!["/api/".into()], ..Default::default() };
        let ask = |path: &str, origin: &str| {
            Request::new("OPTIONS", path)
                .with_header("origin", origin)
                .with_header("access-control-request-method", "PUT")
                .with_header("access-control-request-headers", "x-token")
        };
        let request = ask("/api/posts", "https://a.com");
        let mut answer = preflight(&config, &request).unwrap();
        allow(&config, &request, &mut answer);
        assert_eq!((answer.status, answer.header("access-control-allow-headers")), (204, Some("x-token")));
        assert_eq!(answer.header("access-control-allow-origin"), Some("https://a.com"));
        assert_eq!(answer.header("access-control-allow-credentials"), Some("true"));
        assert!(preflight(&config, &ask("/api/posts", "https://b.com")).is_none());
        assert!(preflight(&config, &ask("/posts", "https://a.com")).is_none());

        let response_to = |config: &CorsConfig, origin: &str| {
            let mut response = Response::text("x");
            allow(config, &Request::new("GET", "/api/posts").with_header("origin", origin), &mut response);
            (response.header("access-control-allow-origin").map(String::from), response.header("vary").map(String::from))
        };
        assert_eq!(response_to(&config, "https://b.com"), (None, Some("Origin".into())));
        (config.allow_origin, config.allow_credentials) = ("*".into(), false);
        assert_eq!(response_to(&config, "https://b.com"), (Some("*".into()), None));
        config.allow_origin = String::new();
        assert_eq!(response_to(&config, "https://b.com"), (None, None));
    }
}
