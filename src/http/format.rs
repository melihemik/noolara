//! Formats of requests and responses, and which of them a client accepts.

use super::mime_for_extension;

/// What a client asks for, by an extension (`/posts/1.json`), the `format` parameter or the
/// `Accept` header.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Format {
    Html,
    Json,
    TurboStream,
    Xml,
    Text,
    Csv,
    /// Whatever there is: `Accept: */*`.
    Any,
    /// Another format, by its extension: `Format::Other("pdf".into())`.
    Other(String),
}

impl Format {
    pub fn from_extension(extension: &str) -> Format {
        match extension.to_ascii_lowercase().as_str() {
            "html" | "htm" => Format::Html,
            "json" => Format::Json,
            "turbo_stream" => Format::TurboStream,
            "xml" => Format::Xml,
            "txt" | "text" => Format::Text,
            "csv" => Format::Csv,
            other => Format::Other(other.to_string()),
        }
    }

    /// The format of a content type, as far as it is known.
    pub fn from_mime(mime: &str) -> Option<Format> {
        let mime = mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        Some(match mime.as_str() {
            "*/*" => Format::Any,
            "text/html" | "application/xhtml+xml" => Format::Html,
            "application/json" | "text/json" | "text/x-json" => Format::Json,
            "text/vnd.turbo-stream.html" => Format::TurboStream,
            "application/xml" | "text/xml" => Format::Xml,
            "text/plain" => Format::Text,
            "text/csv" => Format::Csv,
            "text/javascript" | "application/javascript" => Format::Other("js".into()),
            "text/css" => Format::Other("css".into()),
            "text/calendar" => Format::Other("ics".into()),
            "text/markdown" => Format::Other("md".into()),
            "application/pdf" => Format::Other("pdf".into()),
            "application/zip" => Format::Other("zip".into()),
            "application/atom+xml" => Format::Other("atom".into()),
            "application/rss+xml" => Format::Other("rss".into()),
            other if other.ends_with("+json") => Format::Json,
            _ => return None,
        })
    }

    pub fn extension(&self) -> &str {
        match self {
            Format::Html | Format::Any => "html",
            Format::Json => "json",
            Format::TurboStream => "turbo_stream",
            Format::Xml => "xml",
            Format::Text => "txt",
            Format::Csv => "csv",
            Format::Other(extension) => extension,
        }
    }

    /// The content type to answer with.
    pub fn mime(&self) -> &'static str {
        match self {
            Format::TurboStream => "text/vnd.turbo-stream.html; charset=utf-8",
            other => mime_for_extension(other.extension()),
        }
    }

    /// Whether a response in `other` is an answer to a request for this format.
    pub(crate) fn accepts(&self, other: &Format) -> bool {
        *self == Format::Any || self == other
    }
}

/// The formats of an `Accept` header, the preferred ones first.
pub(crate) fn accepted(header: &str) -> Vec<Format> {
    let mut formats: Vec<(Format, f32)> = Vec::new();
    for item in header.split(',') {
        let quality = item.split(';').skip(1).find_map(|p| p.trim().strip_prefix("q=")?.trim().parse::<f32>().ok()).unwrap_or(1.0);
        if let Some(format) = Format::from_mime(item)
            && quality > 0.0
            && !formats.iter().any(|(known, _)| *known == format)
        {
            formats.push((format, quality));
        }
    }
    formats.sort_by(|(_, a), (_, b)| b.total_cmp(a));
    formats.into_iter().map(|(format, _)| format).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_headers() {
        assert_eq!(accepted("text/vnd.turbo-stream.html, text/html, application/xhtml+xml"), [Format::TurboStream, Format::Html]);
        assert_eq!(accepted("text/html;q=0.5, application/json, image/png, */*;q=0.1"), [Format::Json, Format::Html, Format::Any]);
        assert_eq!(accepted("application/vnd.api+json; charset=utf-8"), [Format::Json]);
        assert_eq!(accepted("text/csv;q=0"), []);
        assert_eq!(accepted(""), []);
        assert_eq!(Format::Text.mime(), "text/plain; charset=utf-8");
        assert_eq!(Format::from_extension("PDF").mime(), "application/pdf");
    }
}
