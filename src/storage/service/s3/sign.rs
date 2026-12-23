//! Signatures of requests, as all of Amazon's services want them (Signature Version 4).

use super::keys::Keys;
use crate::security::sha256_hex;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha2::Sha256;
use std::collections::BTreeMap;

/// The names are lowercase.
pub type Headers = BTreeMap<String, String>;

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
/// What stands for the hash of the content if there is none. `Content-MD5` is signed instead.
pub const UNSIGNED: &str = "UNSIGNED-PAYLOAD";
const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
const RESERVED_IN_PATHS: &AsciiSet = &RESERVED.remove(b'/');

/// A text as part of a URL.
pub fn encode(text: &str) -> String {
    utf8_percent_encode(text, RESERVED).to_string()
}

/// The same for a key, whose slashes stay.
pub fn encode_path(key: &str) -> String {
    utf8_percent_encode(key, RESERVED_IN_PATHS).to_string()
}

/// What a signature says about a request.
pub struct Call<'a> {
    pub method: &'a str,
    pub host: &'a str,
    /// Encoded.
    pub path: &'a str,
    /// Not encoded.
    pub query: &'a [(&'a str, &'a str)],
    pub headers: Headers,
}

/// Signs requests to the storage of a region.
pub struct Signer<'a> {
    pub keys: &'a Keys,
    pub region: &'a str,
    pub at: DateTime<Utc>,
}

fn hmac(key: &[u8], text: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("keys can have any length");
    mac.update(text.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// Sorted, as signatures need it.
pub fn write_query<'a>(query: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut query: Vec<_> = query.map(|(name, value)| (encode(name), encode(value))).collect();
    query.sort();
    query.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("&")
}

impl Signer<'_> {
    fn scope(&self) -> String {
        format!("{}/{}/s3/aws4_request", self.at.format("%Y%m%d"), self.region)
    }

    fn time(&self) -> String {
        self.at.format("%Y%m%dT%H%M%SZ").to_string()
    }

    fn sign(&self, method: &str, path: &str, query: &str, headers: &Headers, content: &str) -> String {
        let lines: String = headers.iter().map(|(name, value)| format!("{name}:{value}\n")).collect();
        let request = format!("{method}\n{path}\n{query}\n{lines}\n{}\n{content}", names_of(headers));
        let text = format!("{ALGORITHM}\n{}\n{}\n{}", self.time(), self.scope(), sha256_hex(request));
        let day = self.at.format("%Y%m%d").to_string();
        let key = [&day, self.region, "s3", "aws4_request"]
            .iter()
            .fold(format!("AWS4{}", self.keys.secret).into_bytes(), |key, text| hmac(&key, text));
        hex::encode(hmac(&key, &text))
    }

    /// All headers of a request. `content` is the hash of what it sends, or [`UNSIGNED`].
    pub fn headers(&self, call: Call<'_>, content: &str) -> Headers {
        let Call { method, host, path, query, mut headers } = call;
        headers.insert("host".into(), host.into());
        headers.insert("x-amz-date".into(), self.time());
        headers.insert("x-amz-content-sha256".into(), content.into());
        if let Some(token) = &self.keys.token {
            headers.insert("x-amz-security-token".into(), token.clone());
        }
        let signature = self.sign(method, path, &write_query(query.iter().copied()), &headers, content);
        let (key, scope, names) = (&self.keys.id, self.scope(), names_of(&headers));
        headers.insert("authorization".into(), format!("{ALGORITHM} Credential={key}/{scope},SignedHeaders={names},Signature={signature}"));
        headers.remove("host");
        headers
    }

    /// Path and query of a URL with which anybody can make this request, for so many seconds. It
    /// has to have the same headers.
    pub fn url(&self, call: Call<'_>, seconds: u32) -> String {
        let Call { method, host, path, query, mut headers } = call;
        headers.insert("host".into(), host.into());
        let (credential, time, seconds) = (format!("{}/{}", self.keys.id, self.scope()), self.time(), seconds.to_string());
        let names = names_of(&headers);
        let mut signed = vec![
            ("X-Amz-Algorithm", ALGORITHM),
            ("X-Amz-Credential", &credential),
            ("X-Amz-Date", &time),
            ("X-Amz-Expires", &seconds),
            ("X-Amz-SignedHeaders", &names),
        ];
        signed.extend(self.keys.token.as_deref().map(|token| ("X-Amz-Security-Token", token)));
        let query = write_query(query.iter().copied().chain(signed));
        format!("{path}?{query}&X-Amz-Signature={}", self.sign(method, path, &query, &headers, UNSIGNED))
    }
}

fn names_of(headers: &Headers) -> String {
    headers.keys().map(String::as_str).collect::<Vec<_>>().join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn headers(headers: &[(&str, &str)]) -> Headers {
        headers.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()
    }

    /// The examples in Amazon's documentation of S3.
    #[test]
    fn documented_examples() {
        let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string();
        let keys = Keys { id: "AKIAIOSFODNN7EXAMPLE".into(), secret, token: None, expires_at: None };
        let signer = Signer { keys: &keys, region: "us-east-1", at: "2013-05-24T00:00:00Z".parse().unwrap() };
        let host = "examplebucket.s3.amazonaws.com";
        let hello = "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072";
        let sent = headers(&[("date", "Fri, 24 May 2013 00:00:00 GMT"), ("x-amz-storage-class", "REDUCED_REDUNDANCY")]);
        for (method, path, query, headers, content, signature) in [
            (
                "GET",
                "/test.txt",
                &[][..],
                headers(&[("range", "bytes=0-9")]),
                EMPTY,
                "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
            ),
            ("PUT", "/test%24file.text", &[], sent, hello, "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"),
            ("GET", "/", &[("lifecycle", "")], Headers::new(), EMPTY, "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"),
            (
                "GET",
                "/",
                &[("prefix", "J"), ("max-keys", "2")],
                Headers::new(),
                EMPTY,
                "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7",
            ),
        ] {
            let signed = signer.headers(Call { method, host, path, query, headers }, content);
            assert!(signed["authorization"].ends_with(&format!(",Signature={signature}")), "{path}: {}", signed["authorization"]);
        }
        let url = signer.url(Call { method: "GET", host, path: "/test.txt", query: &[], headers: Headers::new() }, 86400);
        assert!(url.ends_with("&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"), "{url}");
    }

    /// Amazon's library for Python (botocore 1.45.7) has made the same ones.
    #[test]
    fn unusual_characters() {
        let mut keys = Keys {
            id: "AKIDEXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            token: Some("a/session+token==".into()),
            expires_at: None,
        };
        let at = "2026-12-22T09:30:15Z".parse().unwrap();
        let (host, path) = ("files.s3.eu-central-1.amazonaws.com", encode_path("a folder/çay+(1).txt"));
        assert_eq!(path, "a%20folder/%C3%A7ay%2B%281%29.txt");
        let path = format!("/{path}");

        let signer = Signer { keys: &keys, region: "eu-central-1", at };
        let sent = headers(&[("content-md5", "1B2M2Y8AsgTpgAmY7PhCfg=="), ("x-amz-storage-class", "STANDARD_IA")]);
        let part = Call { method: "PUT", host, path: &path, query: &[("uploadId", "x/y="), ("partNumber", "2")], headers: sent };
        let expected = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261222/eu-central-1/s3/aws4_request,\
                        SignedHeaders=content-md5;host;x-amz-content-sha256;x-amz-date;x-amz-security-token;x-amz-storage-class,\
                        Signature=29280f140ca912cb783afb71340670fe2086e4bbff4fe8e818fbccb39845b1dc";
        assert_eq!(signer.headers(part, UNSIGNED)["authorization"], expected);

        let disposition = "inline; filename=\"cay (1).txt\"; filename*=UTF-8''%C3%A7ay";
        let query = [("response-content-type", "text/plain"), ("response-content-disposition", disposition)];
        let url = signer.url(Call { method: "GET", host, path: &path, query: &query, headers: Headers::new() }, 300);
        assert_eq!(
            url,
            "/a%20folder/%C3%A7ay%2B%281%29.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256\
             &X-Amz-Credential=AKIDEXAMPLE%2F20261222%2Feu-central-1%2Fs3%2Faws4_request&X-Amz-Date=20261222T093015Z\
             &X-Amz-Expires=300&X-Amz-Security-Token=a%2Fsession%2Btoken%3D%3D&X-Amz-SignedHeaders=host\
             &response-content-disposition=inline%3B%20filename%3D%22cay%20%281%29.txt%22%3B%20filename%2A%3DUTF-8%27%27%25C3%25A7ay\
             &response-content-type=text%2Fplain&X-Amz-Signature=ad634ea394743750fce08165b017098acfca5c168aa5cfa2e5ac408d946f0ef4"
        );

        keys.token = None;
        let signer = Signer { keys: &keys, region: "eu-central-1", at };
        let sent = headers(&[("content-type", "image/png"), ("content-md5", "1B2M2Y8AsgTpgAmY7PhCfg=="), ("content-length", "12")]);
        let url = signer.url(Call { method: "PUT", host: "127.0.0.1:9000", path: "/files/abc", query: &[], headers: sent }, 60);
        assert_eq!(
            url,
            "/files/abc?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIDEXAMPLE%2F20261222%2Feu-central-1%2Fs3%2Faws4_request\
             &X-Amz-Date=20261222T093015Z&X-Amz-Expires=60&X-Amz-SignedHeaders=content-length%3Bcontent-md5%3Bcontent-type%3Bhost\
             &X-Amz-Signature=ece99f2a302e21a876245c5ffe748c2334bdd7bc2f76502ef35c33e64a0e14b6"
        );
    }
}
