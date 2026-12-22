//! Which hosts the app answers for, and over which protocol.

use super::App;
use crate::error::{Error, Result};
use crate::http::network::Network;
use crate::http::url::without_port;
use crate::http::{Request, Response};
use crate::support::escape_html;

/// `security.allowed_hosts`
pub(super) struct AllowedHosts(Vec<Rule>);

enum Rule {
    Name(String),
    /// A domain and its subdomains.
    Domain(String),
    Addresses(Network),
}

impl AllowedHosts {
    pub fn parse(hosts: &[String]) -> Result<Self> {
        let parse = |host: &String| {
            let name = host.trim().to_ascii_lowercase();
            if let Some(network) = Network::parse(&name) {
                return Ok(Rule::Addresses(network));
            }
            if !is_valid(&name) && !name.starts_with("*.") {
                return Err(Error::Config(format!("security.allowed_hosts: {host:?} is not a host")));
            }
            Ok(match name.strip_prefix("*.").or(name.strip_prefix('.')) {
                Some(domain) => Rule::Domain(domain.to_string()),
                None => Rule::Name(without_port(&name)),
            })
        };
        hosts.iter().map(parse).collect::<Result<_>>().map(AllowedHosts)
    }

    pub fn allows(&self, host: &str) -> bool {
        let name = without_port(host);
        self.0.is_empty()
            || self.0.iter().any(|rule| match rule {
                Rule::Name(allowed) => name == *allowed,
                Rule::Domain(domain) => name.strip_suffix(domain.as_str()).is_some_and(|rest| rest.is_empty() || rest.ends_with('.')),
                Rule::Addresses(network) => name.parse().is_ok_and(|address| network.contains(address)),
            })
    }
}

/// Whether this can be the name or address of a host, possibly with a port. The host becomes
/// part of URLs, so it must not contain anything else.
fn is_valid(host: &str) -> bool {
    host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._:[]".contains(&b))
}

impl App {
    /// What to answer to a request that came to the wrong host or without encryption.
    pub(super) fn redirect_or_block(&self, request: &Request) -> Option<Response> {
        let security = &self.config().security;
        if !is_valid(&request.host) {
            return Some(Response::text("Bad Request").with_status(400));
        }
        if security.probe_paths.contains(&request.path) {
            return None;
        }
        if !self.is_host_allowed(&request.host) {
            log::warn!("Blocked host: {}", request.host);
            return Some(self.blocked_host(&request.host));
        }
        if security.force_ssl && !request.is_ssl() {
            let host = request.host.strip_suffix(":80").unwrap_or(&request.host);
            // 308 keeps the method.
            let status = if request.is_get() { 301 } else { 308 };
            return Some(Response::redirect(format!("https://{host}{}", request.fullpath())).with_status(status));
        }
        None
    }

    fn blocked_host(&self, host: &str) -> Response {
        if !self.config().security.expose_detailed_errors {
            return Response::text("Forbidden").with_status(403);
        }
        let name = escape_html(&without_port(host));
        let file = format!("config/environments/{}.toml", self.config().env);
        let page = format!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Blocked host</title></head><body style=\"font-family:system-ui,sans-serif\">\
             <h1>Blocked host: {name}</h1><p>To allow requests to this host, add it to <code>{file}</code>:</p>\
             <pre>[security]\nallowed_hosts = [\".localhost\", \"{name}\"]</pre></body></html>"
        );
        Response::html(page).with_status(403)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        let hosts = |list: &[&str]| AllowedHosts::parse(&list.iter().map(|host| host.to_string()).collect::<Vec<_>>());
        let allowed = hosts(&["Example.com", ".noolara.dev", "*.example.org", "10.0.0.0/8", "::1"]).unwrap();
        for host in ["example.com:3000", "api.noolara.dev", "NOOLARA.dev", "a.example.org", "10.1.2.3:80", "[::1]:3000", "example.com."] {
            assert!(allowed.allows(host), "{host}");
        }
        for host in ["evil.com", "evilnoolara.dev", "www.example.com", "11.0.0.1", "", "noolara.dev.evil.com"] {
            assert!(!allowed.allows(host), "{host}");
        }
        assert!(hosts(&[]).unwrap().allows("anything"));
        assert!(hosts(&["https://example.com"]).is_err());
        assert!(!is_valid("a.com/x") && !is_valid("a.com\"") && !is_valid("a@b.com") && is_valid("[::1]:80"));
    }
}
