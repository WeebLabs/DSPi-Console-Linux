//! The plain-HTTP side of the hub's port (spec 3.2, 4.2): one request per
//! connection, `Connection: close` on every answer. Port of the Windows
//! `LinkServer` parser and router (the macOS one is SwiftNIO's), with the
//! macOS routes: `/dspi/v1/info`, the `/dspi/v1` upgrade, the web UI.

use base64::Engine;

use super::web;

pub const SUBPROTOCOL: &str = "dspi-link-1";
pub const WS_PATH: &str = "/dspi/v1";
pub const INFO_PATH: &str = "/dspi/v1/info";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestHead {
    pub method: String,
    pub target: String,
    /// HTTP minor version (1 for HTTP/1.1).
    pub minor: u8,
    pub headers: Vec<(String, String)>,
}

impl RequestHead {
    /// Every value of a header, joined as a list (RFC 9110 5.3).
    pub fn header(&self, name: &str) -> Option<String> {
        let values: Vec<&str> = self.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect();
        (!values.is_empty()).then(|| values.join(", "))
    }

    /// How many times a header appears.
    pub fn header_count(&self, name: &str) -> usize {
        self.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).count()
    }

    /// The target without query or fragment.
    pub fn path(&self) -> &str {
        let cut = self.target.find(['?', '#']).unwrap_or(self.target.len());
        &self.target[..cut]
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum HeadResult {
    /// A whole head and how many bytes it took.
    Complete(RequestHead, usize),
    Partial,
    /// A malformed head: answer 400.
    Invalid,
}

/// Parses a request head from what has arrived so far.
pub fn parse_head(buf: &[u8]) -> HeadResult {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    match req.parse(buf) {
        Ok(httparse::Status::Complete(n)) => {
            let (Some(method), Some(target), Some(minor)) = (req.method, req.path, req.version) else {
                return HeadResult::Invalid;
            };
            if !target.starts_with('/') {
                return HeadResult::Invalid;
            }
            let mut out = Vec::with_capacity(req.headers.len());
            for h in req.headers.iter() {
                let Ok(v) = std::str::from_utf8(h.value) else { return HeadResult::Invalid };
                out.push((h.name.to_string(), v.trim().to_string()));
            }
            HeadResult::Complete(RequestHead { method: method.to_string(), target: target.to_string(), minor, headers: out }, n)
        }
        Ok(httparse::Status::Partial) => HeadResult::Partial,
        Err(_) => HeadResult::Invalid,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn plain(status: u16, text: &str) -> Self {
        Response {
            status,
            headers: vec![("Content-Type", "text/plain; charset=utf-8".into())],
            body: format!("{text}\n").into_bytes(),
        }
    }

    pub fn with_header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    /// The bytes on the wire, `Connection: close` included.
    pub fn encode(&self) -> Vec<u8> {
        let mut head = format!("HTTP/1.1 {} {}\r\n", self.status, status_text(self.status));
        for (n, v) in &self.headers {
            head.push_str(&format!("{n}: {v}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", self.body.len()));
        let mut out = head.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

pub fn status_text(status: u16) -> &'static str {
    match status {
        101 => "Switching Protocols",
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        426 => "Upgrade Required",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        _ => "Error",
    }
}

/// What to do with a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    Respond(Response),
    /// Upgrade, answering 101 with this `Sec-WebSocket-Accept`.
    Upgrade { accept: String },
}

/// Whether a comma-separated header holds this token (case-insensitive).
fn has_token(header: Option<String>, token: &str) -> bool {
    header.is_some_and(|h| h.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
}

fn valid_key(key: &str) -> bool {
    base64::engine::general_purpose::STANDARD.decode(key).is_ok_and(|k| k.len() == 16)
}

/// The response for a request head. `info` builds the `/dspi/v1/info` body;
/// `origin_ok` judges a WebSocket `Origin` (`None` when absent).
pub fn route(head: &RequestHead, info: impl FnOnce() -> String, origin_ok: impl FnOnce(Option<&str>) -> bool) -> Route {
    if head.method != "GET" {
        return Route::Respond(Response::plain(405, "Method not allowed.").with_header("Allow", "GET"));
    }
    let path = head.path();
    if path == INFO_PATH {
        // CORS on this route only (spec 3.2), so a page served by another
        // hub can probe this one but cannot read anything else here.
        return Route::Respond(Response {
            status: 200,
            headers: vec![
                ("Content-Type", "application/json".into()),
                ("Access-Control-Allow-Origin", "*".into()),
                ("Cache-Control", "no-cache".into()),
            ],
            body: info().into_bytes(),
        });
    }
    if path == WS_PATH {
        return check_upgrade(head, origin_ok);
    }
    if let Some((body, ty)) = web::file(path) {
        return Route::Respond(Response {
            status: 200,
            headers: vec![("Content-Type", ty.into()), ("Cache-Control", "no-cache".into()), ("X-Content-Type-Options", "nosniff".into())],
            body: body.to_vec(),
        });
    }
    Route::Respond(Response::plain(404, "Not found."))
}

/// RFC 6455 4.2.1 plus the spec's rules (4): the `dspi-link-1` sub-protocol
/// must be requested, and a browser's `Origin` must name this hub.
fn check_upgrade(head: &RequestHead, origin_ok: impl FnOnce(Option<&str>) -> bool) -> Route {
    if head.minor == 0 || !has_token(head.header("Upgrade"), "websocket") || !has_token(head.header("Connection"), "upgrade") {
        return Route::Respond(Response::plain(400, "This is the DSPi Link WebSocket; connect with a WebSocket client."));
    }
    if head.header("Sec-WebSocket-Version").as_deref().map(str::trim) != Some("13") {
        return Route::Respond(Response::plain(426, "Unsupported WebSocket version.").with_header("Sec-WebSocket-Version", "13"));
    }
    let key = match head.header("Sec-WebSocket-Key") {
        Some(k) if head.header_count("Sec-WebSocket-Key") == 1 && valid_key(k.trim()) => k.trim().to_string(),
        _ => return Route::Respond(Response::plain(400, "Missing or malformed Sec-WebSocket-Key.")),
    };
    if !has_token(head.header("Sec-WebSocket-Protocol"), SUBPROTOCOL) {
        return Route::Respond(Response::plain(400, &format!("Request the {SUBPROTOCOL} sub-protocol.")));
    }
    // Two Origin headers are a list, which is refused.
    let origin = head.header("Origin");
    if !origin_ok(origin.as_deref()) {
        log::info!("link server: refused an upgrade from origin {}", origin.unwrap_or_default());
        return Route::Respond(Response::plain(403, "This page may not open a session with this hub."));
    }
    Route::Upgrade { accept: tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes()) }
}

/// The 101 answer.
pub fn switching_protocols(accept: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: {SUBPROTOCOL}\r\n\r\n"
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(text: &str) -> RequestHead {
        match parse_head(text.as_bytes()) {
            HeadResult::Complete(h, _) => h,
            other => panic!("{other:?}"),
        }
    }

    fn upgrade(extra: &str) -> String {
        format!(
            "GET /dspi/v1 HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{extra}\r\n"
        )
    }

    fn status(r: Route) -> u16 {
        match r {
            Route::Respond(r) => r.status,
            Route::Upgrade { .. } => 101,
        }
    }

    #[test]
    fn heads_parse_and_split_at_the_blank_line() {
        let text = "GET /dspi/v1/info?x=1 HTTP/1.1\r\nHost: a\r\nX-A: 1\r\nx-a: 2\r\n\r\nrest";
        let HeadResult::Complete(h, n) = parse_head(text.as_bytes()) else { panic!() };
        assert_eq!(&text[n..], "rest");
        assert_eq!(h.path(), "/dspi/v1/info");
        assert_eq!(h.header("x-a").as_deref(), Some("1, 2"));
        assert_eq!(parse_head(b"GET / HTTP/1.1\r\nHost"), HeadResult::Partial);
        assert_eq!(parse_head(b"GET\x01 / HTTP/1.1\r\n\r\n"), HeadResult::Invalid);
        assert_eq!(parse_head(b"GET http://x/ HTTP/1.1\r\n\r\n"), HeadResult::Invalid);
    }

    #[test]
    fn info_is_json_with_cors() {
        let Route::Respond(r) = route(&head("GET /dspi/v1/info HTTP/1.1\r\n\r\n"), || "{\"a\":1}".into(), |_| true) else { panic!() };
        assert_eq!(r.status, 200);
        assert!(r.headers.contains(&("Access-Control-Allow-Origin", "*".into())));
        assert!(r.headers.contains(&("Content-Type", "application/json".into())));
        assert_eq!(r.body, b"{\"a\":1}");
        let wire = String::from_utf8(r.encode()).unwrap();
        assert!(wire.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(wire.contains("Content-Length: 7\r\nConnection: close\r\n\r\n"));
    }

    #[test]
    fn other_routes() {
        assert_eq!(status(route(&head("GET /dspi/v1 HTTP/1.1\r\n\r\n"), String::new, |_| true)), 400, "no upgrade");
        assert_eq!(status(route(&head("POST /dspi/v1/info HTTP/1.1\r\n\r\n"), String::new, |_| true)), 405);
        assert_eq!(status(route(&head("GET /nope.txt HTTP/1.1\r\n\r\n"), String::new, |_| true)), 404);
        assert_eq!(status(route(&head("GET /dspi/v2 HTTP/1.1\r\n\r\n"), String::new, |_| true)), 404);
        let Route::Respond(r) = route(&head("GET / HTTP/1.1\r\n\r\n"), String::new, |_| true) else { panic!() };
        assert_eq!(r.status, 200);
        assert!(r.headers.contains(&("Content-Type", "text/html; charset=utf-8".into())));
        assert!(r.headers.contains(&("Cache-Control", "no-cache".into())));
        assert!(!r.headers.iter().any(|(n, _)| *n == "Access-Control-Allow-Origin"), "CORS only on info");
    }

    #[test]
    fn upgrade_needs_the_subprotocol_and_an_allowed_origin() {
        let ok = route(&head(&upgrade("Sec-WebSocket-Protocol: other, DSPI-LINK-1\r\n")), String::new, |o| o.is_none());
        assert_eq!(ok, Route::Upgrade { accept: "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=".into() });
        assert_eq!(status(route(&head(&upgrade("")), String::new, |_| true)), 400, "no sub-protocol");
        assert_eq!(status(route(&head(&upgrade("Sec-WebSocket-Protocol: dspi-link-2\r\n")), String::new, |_| true)), 400);
        let foreign = upgrade("Sec-WebSocket-Protocol: dspi-link-1\r\nOrigin: http://evil.example\r\n");
        assert_eq!(status(route(&head(&foreign), String::new, |o| o.is_none())), 403);
        let bad_version = upgrade("Sec-WebSocket-Protocol: dspi-link-1\r\n").replace("Version: 13", "Version: 8");
        assert_eq!(status(route(&head(&bad_version), String::new, |_| true)), 426);
        let bad_key = upgrade("Sec-WebSocket-Protocol: dspi-link-1\r\n").replace("dGhlIHNhbXBsZSBub25jZQ==", "short");
        assert_eq!(status(route(&head(&bad_key), String::new, |_| true)), 400);
        let query = upgrade("Sec-WebSocket-Protocol: dspi-link-1\r\n").replace("/dspi/v1 ", "/dspi/v1?x=1 ");
        assert_eq!(status(route(&head(&query), String::new, |_| true)), 101, "the query is not part of the path");
    }
}
