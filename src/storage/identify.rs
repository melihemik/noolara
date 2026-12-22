//! What a file really is, judging by its first bytes. Neither its name nor the browser that sent
//! it can be trusted.

use crate::http::mime_for_extension;

/// How much of a file is needed for that. Photos may begin with a preview and a colour profile.
pub(super) const HEAD: usize = 256 * 1024;

const UNKNOWN: &str = "application/octet-stream";
const ZIP: &str = "application/zip";
const OLE: &str = "application/x-ole-storage";

/// Where a format has which bytes.
const SIGNATURES: &[(usize, &[u8], &str)] = &[
    (0, b"\x89PNG\r\n\x1a\n", "image/png"),
    (0, b"\xff\xd8\xff", "image/jpeg"),
    (0, b"GIF87a", "image/gif"),
    (0, b"GIF89a", "image/gif"),
    (0, b"II*\0", "image/tiff"),
    (0, b"MM\0*", "image/tiff"),
    (0, b"8BPS", "image/vnd.adobe.photoshop"),
    (0, b"\0\0\x01\0", "image/x-icon"),
    (0, b"%PDF-", "application/pdf"),
    (0, b"%!PS", "application/postscript"),
    (0, b"{\\rtf", "application/rtf"),
    (0, b"PK\x03\x04", ZIP),
    (0, b"PK\x05\x06", ZIP),
    (0, b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1", OLE),
    (0, b"\x1f\x8b", "application/gzip"),
    (0, b"BZh", "application/x-bzip2"),
    (0, b"\xfd7zXZ\0", "application/x-xz"),
    (0, b"\x28\xb5\x2f\xfd", "application/zstd"),
    (0, b"7z\xbc\xaf\x27\x1c", "application/x-7z-compressed"),
    (0, b"Rar!\x1a\x07", "application/vnd.rar"),
    (257, b"ustar", "application/x-tar"),
    (0, b"SQLite format 3\0", "application/vnd.sqlite3"),
    (0, b"ID3", "audio/mpeg"),
    (0, b"\xff\xfb", "audio/mpeg"),
    (0, b"\xff\xf3", "audio/mpeg"),
    (0, b"\xff\xf2", "audio/mpeg"),
    (0, b"fLaC", "audio/flac"),
    (0, b"OggS", "audio/ogg"),
    (0, b"MThd", "audio/midi"),
    (0, b"\0\0\x01\xba", "video/mpeg"),
    (0, b"\0\0\x01\xb3", "video/mpeg"),
    (0, b"FLV\x01", "video/x-flv"),
    (0, b"wOFF", "font/woff"),
    (0, b"wOF2", "font/woff2"),
    (0, b"OTTO", "font/otf"),
    (0, b"\0\x01\0\0\0", "font/ttf"),
    (0, b"\0asm", "application/wasm"),
    (0, b"MZ", "application/x-msdownload"),
    (0, b"\x7fELF", "application/x-executable"),
];

/// Files of these types always begin in a certain way, so a file that doesn't isn't one.
const UNMISTAKABLE: [&str; 11] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
    "image/heic",
    "image/bmp",
    "image/tiff",
    "image/x-icon",
    "application/pdf",
    ZIP,
];

/// The content type without parameters, in lower case.
pub(super) fn essence(content_type: &str) -> String {
    content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase()
}

/// The type of a file: what its content says, or else its name, or else the browser.
pub(super) fn content_type(head: &[u8], filename: &str, declared: &str) -> String {
    let extension = filename.rsplit_once('.').map_or("", |(_, extension)| extension);
    let by_name = essence(mime_for_extension(extension));
    if let Some(found) = recognise(head) {
        return if is_kind_of(&by_name, found) { by_name } else { found.to_string() };
    }
    let is_possible = |kind: &String| !matches!(kind.as_str(), "" | UNKNOWN) && !UNMISTAKABLE.contains(&kind.as_str());
    [by_name, essence(declared)].into_iter().find(is_possible).unwrap_or(UNKNOWN.into())
}

/// Whether a format is based on another one, such as those of office programs on zip files.
fn is_kind_of(kind: &str, found: &str) -> bool {
    match found {
        ZIP => kind.contains("openxmlformats") || kind.contains("opendocument") || kind == "application/epub+zip",
        OLE => matches!(kind, "application/msword" | "application/vnd.ms-excel" | "application/vnd.ms-powerpoint"),
        "audio/ogg" => kind == "video/ogg",
        "video/mp4" => matches!(kind, "audio/mp4" | "video/quicktime"),
        "application/xml" => kind.ends_with("+xml") && kind != "image/svg+xml",
        _ => false,
    }
}

fn recognise(head: &[u8]) -> Option<&'static str> {
    let has = |at: usize, bytes: &[u8]| head.get(at..).is_some_and(|rest| rest.starts_with(bytes));
    if has(0, b"RIFF") {
        return match head.get(8..12)? {
            b"WEBP" => Some("image/webp"),
            b"WAVE" => Some("audio/wav"),
            b"AVI " => Some("video/x-msvideo"),
            _ => None,
        };
    }
    if has(4, b"ftyp") {
        return Some(match head.get(8..12)? {
            b"avif" | b"avis" => "image/avif",
            b"heic" | b"heix" | b"heim" | b"heis" | b"mif1" | b"msf1" => "image/heic",
            b"M4A " | b"M4B " => "audio/mp4",
            b"qt  " => "video/quicktime",
            _ => "video/mp4",
        });
    }
    if has(0, b"\x1aE\xdf\xa3") {
        let is_webm = head[..head.len().min(64)].windows(4).any(|part| part == b"webm");
        return Some(if is_webm { "video/webm" } else { "video/x-matroska" });
    }
    // Two letters could be anything, so the size of its header has to be right as well.
    if has(0, b"BM") && matches!(head.get(14..18), Some([12 | 40 | 52 | 56 | 64 | 108 | 124, 0, 0, 0])) {
        return Some("image/bmp");
    }
    let known = SIGNATURES.iter().find(|(at, bytes, _)| has(*at, bytes)).map(|(_, _, kind)| *kind);
    known.or_else(|| markup(head))
}

/// HTML, which must not pass for something harmless, and its relatives.
fn markup(head: &[u8]) -> Option<&'static str> {
    let mut text = String::from_utf8_lossy(&head[..head.len().min(4096)]).to_ascii_lowercase();
    while let Some(start) = text.find("<!--") {
        let end = text[start..].find("-->").map_or(text.len(), |length| start + length + 3);
        text.replace_range(start..end, "");
    }
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if text.starts_with("<?xml") || text.starts_with("<!doctype svg") {
        let root = text.split('<').find(|tag| tag.starts_with(|c: char| c.is_ascii_alphabetic()));
        return Some(match root.map(|tag| tag.split(|c: char| !c.is_ascii_alphanumeric() && c != ':').next().unwrap_or_default()) {
            Some("svg" | "svg:svg") => "image/svg+xml",
            Some("html") => "application/xhtml+xml",
            _ => "application/xml",
        });
    }
    if text.starts_with("<svg") {
        return Some("image/svg+xml");
    }
    let tags = ["<!doctype html", "<html", "<head", "<body", "<script", "<iframe", "<title", "<style", "<meta", "<base", "<form", "<h1"];
    tags.iter().any(|tag| text.starts_with(tag)).then_some("text/html")
}

/// Width and height of an image, the way it is shown.
pub(super) fn dimensions(head: &[u8]) -> Option<(u32, u32)> {
    let little = |at: usize, bytes: usize| number(head, at, bytes, false);
    let size = match recognise(head)? {
        "image/png" => (number(head, 16, 4, true)?, number(head, 20, 4, true)?),
        "image/gif" => (little(6, 2)?, little(8, 2)?),
        // The height is negative if the picture begins at the top.
        "image/bmp" => (little(18, 4)?, (little(22, 4)? as i32).unsigned_abs()),
        "image/jpeg" => jpeg(head)?,
        "image/webp" => match head.get(12..16)? {
            b"VP8 " => (little(26, 2)? & 0x3fff, little(28, 2)? & 0x3fff),
            b"VP8L" => {
                let bits = little(21, 4)?;
                ((bits & 0x3fff) + 1, (bits >> 14 & 0x3fff) + 1)
            }
            _ => (little(24, 3)? + 1, little(27, 3)? + 1),
        },
        // There may be parts of the image as well; the largest one is all of it.
        "image/avif" => {
            let boxes = head.windows(4).enumerate().filter(|(_, name)| *name == b"ispe");
            let sizes = boxes.filter_map(|(at, _)| Some((number(head, at + 8, 4, true)?, number(head, at + 12, 4, true)?)));
            sizes.max_by_key(|(width, height)| u64::from(*width) * u64::from(*height))?
        }
        _ => return None,
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
}

/// An unsigned number of up to 4 bytes.
fn number(data: &[u8], at: usize, bytes: usize, is_big_endian: bool) -> Option<u32> {
    let part = data.get(at..at + bytes)?;
    let join = |all: u32, byte: &u8| all << 8 | u32::from(*byte);
    Some(if is_big_endian { part.iter().fold(0, join) } else { part.iter().rev().fold(0, join) })
}

fn jpeg(data: &[u8]) -> Option<(u32, u32)> {
    let (mut at, mut is_turned) = (2, false);
    loop {
        while data.get(at..at + 2)? == b"\xff\xff" {
            at += 1;
        }
        let marker = data[at + 1];
        let length = number(data, at + 2, 2, true)? as usize;
        match marker {
            0xe1 => is_turned |= data.get(at + 4..(at + 2 + length).min(data.len())).and_then(orientation).is_some_and(|way| way >= 5),
            // Tables and extensions aside, these begin the picture.
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                let (height, width) = (number(data, at + 5, 2, true)?, number(data, at + 7, 2, true)?);
                return Some(if is_turned { (height, width) } else { (width, height) });
            }
            0xd9 | 0xda => return None,
            _ => {}
        }
        at += 2 + length;
    }
}

/// How the camera was held, from the Exif data of a photo. From 5 on, it lay on its side.
fn orientation(segment: &[u8]) -> Option<u32> {
    let data = segment.strip_prefix(b"Exif\0\0")?;
    let is_big_endian = data.starts_with(b"MM");
    let read = |at: usize, bytes: usize| number(data, at, bytes, is_big_endian);
    let directory = read(4, 4)? as usize;
    let entries = (0..read(directory, 2)? as usize).map(|i| directory + 2 + 12 * i);
    entries.take_while(|at| *at < data.len()).find(|at| read(*at, 2) == Some(0x0112)).and_then(|at| read(at + 8, 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types() {
        let of = |head: &[u8], name: &str, declared: &str| content_type(head, name, declared);
        let png = b"\x89PNG\r\n\x1a\n...";
        assert_eq!(of(png, "a.png", "image/png"), "image/png");
        assert_eq!(of(png, "a.txt", "text/plain"), "image/png");
        assert_eq!(of(b"PK\x03\x04...", "a.docx", ""), "application/vnd.openxmlformats-officedocument.wordprocessingml.document");
        assert_eq!(of(b"PK\x03\x04...", "a.png", "image/png"), "application/zip");
        assert_eq!(of(b"\0\0\0\x20ftypisom....", "a.mp4", ""), "video/mp4");
        assert_eq!(of(b"\0\0\0\x20ftypavif....", "a", ""), "image/avif");
        assert_eq!(of(b"RIFF....WAVE", "", "audio/x-wav"), "audio/wav");
        assert_eq!(of(b"\x1aE\xdf\xa3.....webm", "", ""), "video/webm");

        // What the content doesn't tell, the name does, and then the browser.
        assert_eq!(of(b"a;b", "a.csv", "application/vnd.ms-excel"), "text/csv");
        assert_eq!(of(b"a", "a.mine", "Application/X-Mine; charset=utf-8"), "application/x-mine");
        assert_eq!(of(b"a", "a", "application/octet-stream"), "application/octet-stream");
        assert_eq!(of(b"BMW", "a.txt", ""), "text/plain");
        // It isn't an image, whatever they say.
        assert_eq!(of(b"nothing", "a.png", "image/png"), "application/octet-stream");
        assert_eq!(of(b"", "a.jpg", "image/jpeg"), "application/octet-stream");

        for (text, kind) in [
            ("\u{feff}\n <!DOCTYPE html><p>", "text/html"),
            ("<!-- a --><!-- b --> <SCRIPT>", "text/html"),
            ("<svg onload=x>", "image/svg+xml"),
            ("<?xml version='1.0'?><!-- <html> --><!DOCTYPE svg><svg>", "image/svg+xml"),
            ("<?xml version='1.0'?><html>", "application/xhtml+xml"),
            ("<?xml version='1.0'?><note>", "application/xml"),
        ] {
            assert_eq!(of(text.as_bytes(), "a.png", "image/png"), kind, "{text}");
        }
        assert_eq!(of(b"<?xml version='1.0'?><feed>", "a.atom", ""), "application/atom+xml");
    }

    #[test]
    fn dimensions_of_images() {
        let png = [&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], &[0, 0, 1, 0, 0, 0, 0, 200]].concat();
        assert_eq!(dimensions(&png), Some((256, 200)));
        assert_eq!(dimensions(b"GIF89a\x0a\0\x14\0"), Some((10, 20)));
        assert_eq!(dimensions(b"RIFF....WEBPVP8X....\0\0\0\0\x63\0\0\x31\0\0"), Some((100, 50)));
        // 300 x 200 without loss: 14 bits for each, less one.
        let bits = (299u32 | 199 << 14).to_le_bytes();
        assert_eq!(dimensions(&[&b"RIFF....WEBPVP8L....\x2f"[..], &bits].concat()), Some((300, 200)));
        assert_eq!(dimensions(b"RIFF....WEBPVP8 ....\0\0\0\x9d\x01\x2a\x40\x01\xf0\0"), Some((320, 240)));

        let frame = [0xff, 0xc2, 0, 17, 8, 0, 100, 1, 0, 3];
        let start = &b"\xff\xd8\xff\xe0\0\x04ab"[..];
        assert_eq!(dimensions(&[start, &frame].concat()), Some((256, 100)));
        let turned = b"\xff\xe1\0\x22Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        assert_eq!(dimensions(&[start, turned, &frame].concat()), Some((100, 256)));

        for broken in [&png[..20], start, &[start, b"\xff\xda\0\x02"].concat(), b"GIF89a\0\0\0\0", b"%PDF-1.4"] {
            assert_eq!(dimensions(broken), None);
        }
    }
}
