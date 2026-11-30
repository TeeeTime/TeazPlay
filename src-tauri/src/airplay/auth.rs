//! RFC 2617 HTTP Digest authentication, used by AirPlay clients for receiver passwords
//! (and for the on-screen code, which is a one-time password shown on this PC).

use md5::{Digest, Md5};
use std::collections::HashMap;

pub const REALM: &str = "raop";

fn md5_hex(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}

/// Parses `Digest key="value", key2=value2, ...`.
pub fn parse_digest(header: &str) -> Option<HashMap<String, String>> {
    let rest = header.trim().strip_prefix("Digest")?.trim_start();
    let mut map = HashMap::new();
    let mut chars = rest.chars().peekable();
    loop {
        while matches!(chars.peek(), Some(c) if c.is_whitespace() || *c == ',') {
            chars.next();
        }
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' {
                break;
            }
            key.push(c);
            chars.next();
        }
        if key.is_empty() || chars.next() != Some('=') {
            break;
        }
        let mut value = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            for c in chars.by_ref() {
                if c == '"' {
                    break;
                }
                value.push(c);
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' {
                    break;
                }
                value.push(c);
                chars.next();
            }
        }
        map.insert(key.trim().to_ascii_lowercase(), value.trim().to_string());
    }
    (!map.is_empty()).then_some(map)
}

/// Verifies a Digest `Authorization` header against `password` and the nonce we issued.
pub fn verify(method: &str, header: &str, password: &str, expected_nonce: Option<&str>) -> bool {
    let Some(p) = parse_digest(header) else {
        return false;
    };
    let get = |k: &str| p.get(k).map(String::as_str).unwrap_or("");
    let (username, realm, nonce, uri, response) = (
        get("username"),
        get("realm"),
        get("nonce"),
        get("uri"),
        get("response"),
    );
    if let Some(expected) = expected_nonce {
        if nonce != expected {
            return false;
        }
    }
    let ha1 = md5_hex(&format!("{username}:{realm}:{password}"));
    let ha2 = md5_hex(&format!("{method}:{uri}"));
    let expected = match p.get("qop") {
        Some(qop) => md5_hex(&format!(
            "{ha1}:{nonce}:{}:{}:{qop}:{ha2}",
            get("nc"),
            get("cnonce")
        )),
        None => md5_hex(&format!("{ha1}:{nonce}:{ha2}")),
    };
    constant_time_eq(
        expected.as_bytes(),
        response.to_ascii_lowercase().as_bytes(),
    )
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn new_nonce() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

pub fn challenge(nonce: &str) -> String {
    format!("Digest realm=\"{REALM}\", nonce=\"{nonce}\"")
}

/// Random 4-digit code for the on-screen code access mode.
pub fn new_code() -> String {
    format!("{:04}", rand::random::<u32>() % 10_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Example from RFC 2617 section 3.5.
    #[test]
    fn rfc2617_example() {
        let header = r#"Digest username="Mufasa", realm="testrealm@host.com", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", uri="/dir/index.html", qop=auth, nc=00000001, cnonce="0a4f113b", response="6629fae49393a05397450978507c4ef1", opaque="5ccc069c403ebaf9f0171e9517f40e41""#;
        assert!(verify("GET", header, "Circle Of Life", None));
        assert!(verify(
            "GET",
            header,
            "Circle Of Life",
            Some("dcd98b7102dd2f0e8b11d0f600bfb0c093")
        ));
        assert!(!verify("GET", header, "wrong", None));
        assert!(!verify("GET", header, "Circle Of Life", Some("othernonce")));
    }

    #[test]
    fn airplay_style_without_qop() {
        let nonce = "abc123";
        let ha1 = md5_hex("AirPlay:raop:1234");
        let ha2 = md5_hex("SETUP:rtsp://192.168.1.2/123");
        let resp = md5_hex(&format!("{ha1}:{nonce}:{ha2}"));
        let header = format!(
            r#"Digest username="AirPlay", realm="raop", nonce="{nonce}", uri="rtsp://192.168.1.2/123", response="{}""#,
            resp.to_uppercase()
        );
        assert!(verify("SETUP", &header, "1234", Some(nonce)));
        assert!(!verify("SETUP", &header, "1235", Some(nonce)));
    }

    #[test]
    fn code_is_four_digits() {
        for _ in 0..100 {
            let c = new_code();
            assert_eq!(c.len(), 4);
            assert!(c.chars().all(|c| c.is_ascii_digit()));
        }
    }
}
