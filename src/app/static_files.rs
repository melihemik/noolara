//! Files in `public/` and assets (`ActionDispatch::Static`).

use super::App;
use super::assets::requested_file;
use super::files::Content;
use crate::http::{Request, Response, file, mime_for_path};
use crate::security::sha256_hex;
use std::path::{Path, PathBuf};

/// The answer to a request, and for how long it stays the same.
struct Found {
    content: Content,
    cache_control: String,
}

impl App {
    /// Answer with a file, if there is one for this path: `/robots.txt`, `/about` for
    /// `public/about.html`, `/docs` for `public/docs/index.html`, or an asset.
    pub(super) async fn static_file(&self, request: &Request) -> Option<Response> {
        if !request.is_get() || !self.config().server.static_files {
            return None;
        }
        let Found { content, cache_control } = self.find_file(request)?;
        let path = match content {
            Content::File(path) => path,
            Content::BuiltIn(content) => {
                let response = file::send_built_in(request, content, &sha256_hex(content)[..16]);
                return Some(response.with_header("cache-control", cache_control));
            }
        };
        let (encoded, encoding) = compressed(request, &path).unwrap_or((path.clone(), None));
        let mut response = match file::send(request, &encoded).await {
            Ok(response) => response,
            Err(e) => {
                log::error!("{e}");
                return None;
            }
        };
        response.set_header("cache-control", cache_control);
        if let Some(encoding) = encoding
            && response.status == 200
        {
            response.set_header("content-type", mime_for_path(&path.to_string_lossy()));
            response.set_header("content-encoding", encoding);
        }
        if is_compressible(&path) {
            response.add_vary("Accept-Encoding");
        }
        Some(response)
    }

    fn find_file(&self, request: &Request) -> Option<Found> {
        let name = requested_file(&request.path)?;
        let max_age = self.config().server.static_max_age;
        let usual = if max_age == 0 { "no-cache".to_string() } else { format!("public, max-age={max_age}") };
        if let Some(asset) = name.strip_prefix("assets/")
            && let Some(content) = self.assets().content(asset)
        {
            // A version that isn't the current one comes from an older or newer page. The answer
            // must not be kept for that one.
            let version = request.query.strip_prefix("v=");
            let is_current = version.is_some() && version == self.assets().digest(asset).as_deref();
            let cache_control = if is_current { "public, max-age=31536000, immutable".to_string() } else { usual };
            return Some(Found { content, cache_control });
        }
        let public = self.config().path("public");
        let mut candidates = vec![public.join(format!("{name}/index.html"))];
        if name.is_empty() {
            candidates = vec![public.join("index.html")];
        } else {
            candidates.splice(0..0, [public.join(&name), public.join(format!("{name}.html"))]);
        }
        let path = candidates.into_iter().find(|path| path.is_file())?;
        Some(Found { content: Content::File(path), cache_control: usual })
    }
}

/// Whether there could be a compressed version.
fn is_compressible(path: &Path) -> bool {
    let mime = mime_for_path(&path.to_string_lossy());
    mime.starts_with("text/") || ["javascript", "json", "xml", "wasm", "font/ttf", "font/otf"].iter().any(|kind| mime.contains(kind))
}

/// `application.css.br` or `application.css.gz` next to the file, if the client can read it.
fn compressed(request: &Request, path: &Path) -> Option<(PathBuf, Option<&'static str>)> {
    let accepted = request.header("accept-encoding")?;
    if !is_compressible(path) || request.header("range").is_some() {
        return None;
    }
    let accepts = |encoding: &str| {
        accepted.split(',').any(|item| {
            let (name, quality) = item.split_once(';').unwrap_or((item, ""));
            name.trim().eq_ignore_ascii_case(encoding) && !matches!(quality.trim(), "q=0" | "q=0.0" | "q=0.00" | "q=0.000")
        })
    };
    [("br", "br"), ("gzip", "gz")].into_iter().filter(|(encoding, _)| accepts(encoding)).find_map(|(encoding, extension)| {
        let compressed = PathBuf::from(format!("{}.{extension}", path.display()));
        compressed.is_file().then_some((compressed, Some(encoding)))
    })
}
