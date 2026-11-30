//! Minimal RTSP/HTTP request parser and response writer used by the AirPlay control channel.

use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

pub const SERVER: &str = "AirTunes/220.68";

#[derive(Debug, Clone, Default)]
pub struct Request {
    pub method: String,
    pub uri: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Reads one request. Returns `Ok(None)` on a clean EOF before a request started.
pub async fn read_request<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Option<Request>> {
    let mut line = String::new();
    let mut header_bytes = 0usize;

    // Request line (skip stray empty lines between pipelined requests).
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Ok(None);
        }
        header_bytes += n;
        if header_bytes > MAX_HEADER_BYTES {
            return Err(invalid("request line too long"));
        }
        if !line.trim().is_empty() {
            break;
        }
    }

    let mut parts = line.trim_end().splitn(3, ' ');
    let method = parts.next().unwrap_or_default().to_string();
    let uri = parts
        .next()
        .ok_or_else(|| invalid("missing uri"))?
        .to_string();
    let version = parts.next().unwrap_or("RTSP/1.0").to_string();

    let mut headers = Vec::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "eof in headers",
            ));
        }
        header_bytes += n;
        if header_bytes > MAX_HEADER_BYTES {
            return Err(invalid("headers too long"));
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }

    let mut req = Request {
        method,
        uri,
        version,
        headers,
        body: Vec::new(),
    };

    let len = match req.header("Content-Length") {
        Some(v) => v
            .parse::<usize>()
            .map_err(|_| invalid("bad content-length"))?,
        None => 0,
    };
    if len > MAX_BODY_BYTES {
        return Err(invalid("body too large"));
    }
    if len > 0 {
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).await?;
        req.body = body;
    }
    Ok(Some(req))
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub reason: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Close the control connection after sending this response.
    pub close: bool,
}

impl Response {
    pub fn new(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            headers: Vec::new(),
            body: Vec::new(),
            close: false,
        }
    }

    pub fn ok() -> Self {
        Self::new(200, "OK")
    }

    pub fn bad_request() -> Self {
        Self::new(400, "Bad Request")
    }

    pub fn close(mut self) -> Self {
        self.close = true;
        self
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn body(mut self, content_type: &str, body: Vec<u8>) -> Self {
        self.headers
            .push(("Content-Type".to_string(), content_type.to_string()));
        self.body = body;
        self
    }

    pub fn plist(self, value: &plist::Value) -> Self {
        let mut buf = Vec::new();
        match plist::to_writer_binary(&mut buf, value) {
            Ok(()) => self.body("application/x-apple-binary-plist", buf),
            Err(e) => {
                log::error!("failed to serialize plist: {e}");
                Response::new(500, "Internal Server Error")
            }
        }
    }

    pub fn serialize(&self, version: &str, cseq: Option<&str>) -> Vec<u8> {
        let version = if version.is_empty() {
            "RTSP/1.0"
        } else {
            version
        };
        let mut out = format!("{version} {} {}\r\n", self.status, self.reason);
        if let Some(cseq) = cseq {
            out.push_str(&format!("CSeq: {cseq}\r\n"));
        }
        out.push_str(&format!("Server: {SERVER}\r\n"));
        for (k, v) in &self.headers {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        out.push_str(&format!("Content-Length: {}\r\n\r\n", self.body.len()));
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn parses_request_with_body() {
        let raw = b"POST /pair-setup RTSP/1.0\r\nCSeq: 3\r\nContent-Length: 4\r\nContent-Type: application/octet-stream\r\n\r\nabcdGET /info RTSP/1.0\r\nCSeq: 4\r\n\r\n";
        let mut r = BufReader::new(&raw[..]);
        let req = read_request(&mut r).await.unwrap().unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.uri, "/pair-setup");
        assert_eq!(req.version, "RTSP/1.0");
        assert_eq!(req.header("cseq"), Some("3"));
        assert_eq!(req.body, b"abcd");

        let req2 = read_request(&mut r).await.unwrap().unwrap();
        assert_eq!(req2.method, "GET");
        assert_eq!(req2.uri, "/info");
        assert!(req2.body.is_empty());
        assert!(read_request(&mut r).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rejects_oversized_body() {
        let raw = b"POST /x RTSP/1.0\r\nContent-Length: 999999999\r\n\r\n";
        let mut r = BufReader::new(&raw[..]);
        assert!(read_request(&mut r).await.is_err());
    }

    #[test]
    fn serializes_response() {
        let bytes = Response::ok()
            .header("Public", "SETUP")
            .body("text/plain", b"hi".to_vec())
            .serialize("RTSP/1.0", Some("7"));
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.starts_with("RTSP/1.0 200 OK\r\nCSeq: 7\r\n"));
        assert!(s.contains("Public: SETUP\r\n"));
        assert!(s.ends_with("Content-Length: 2\r\n\r\nhi"));
    }
}
