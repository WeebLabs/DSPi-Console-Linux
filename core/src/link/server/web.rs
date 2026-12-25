//! The browser UI the hub serves at `/` (spec 4.2, TXT `web=1`): the built
//! `dspi-link-js` app from the macOS Console, embedded from `core/link-web`
//! (see its ORIGIN.txt). Files are looked up in this table only, and only
//! for the types a static site is made of.
//!
//! Port of the macOS `LinkWebBundle` with the Windows `LinkWebRoot` rules:
//! `/`, and any path whose last segment has no extension outside `/dspi/`,
//! serve index.html (the app routes on the client); `.` and `..` segments,
//! dot-files, empty segments, backslashes, colons and control characters are
//! refused.

/// Every embedded file, by its path under the web root.
static FILES: &[(&str, &[u8])] = &[
    ("index.html", include_bytes!("../../../link-web/index.html")),
    ("assets/index-C-luAfuw.js", include_bytes!("../../../link-web/assets/index-C-luAfuw.js")),
    ("assets/index-CUIl9Kty.css", include_bytes!("../../../link-web/assets/index-CUIl9Kty.css")),
    ("assets/wifi-U0zp0oOn.js", include_bytes!("../../../link-web/assets/wifi-U0zp0oOn.js")),
];

/// The content type served for a file extension (no dot), or `None` when
/// the type isn't served.
pub fn content_type(extension: &str) -> Option<&'static str> {
    Some(match extension.to_ascii_lowercase().as_str() {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        _ => return None,
    })
}

/// Whether there is a UI to serve (TXT `web=1`, the `web` capability).
pub fn is_present() -> bool {
    file("/").is_some()
}

fn percent_decode(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Resolves a request path (query already removed) to a file and its type.
pub fn file(path: &str) -> Option<(&'static [u8], &'static str)> {
    lookup(FILES, path)
}

fn lookup(files: &[(&str, &'static [u8])], path: &str) -> Option<(&'static [u8], &'static str)> {
    let rest = path.strip_prefix('/')?;
    let decoded = percent_decode(rest)?;
    if decoded.chars().any(|c| c.is_control() || c == '\\' || c == ':') {
        return None;
    }
    let mut name = decoded.as_str();
    // No `.`/`..` segments or dot-files anywhere, and no empty segment but a
    // trailing one (a route like `/settings/`), before any fallback.
    let segments: Vec<&str> = name.split('/').collect();
    if segments.iter().any(|s| s.starts_with('.')) || segments[..segments.len() - 1].iter().any(|s| s.is_empty()) {
        return None;
    }
    let last = name.rsplit('/').next().unwrap_or("");
    if !last.contains('.') {
        // The root or a client-side route; /dspi/ belongs to the protocol.
        let first = name.split('/').next().unwrap_or("");
        if first.eq_ignore_ascii_case("dspi") {
            return None;
        }
        name = "index.html";
    }
    if name.split('/').any(|s| s.is_empty() || s.starts_with('.')) {
        return None;
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e)?;
    let ty = content_type(ext)?;
    files.iter().find(|(p, _)| *p == name).map(|(_, body)| (*body, ty))
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_FILES: &[(&str, &[u8])] = &[
        ("index.html", b"<html>hi</html>"),
        ("assets/app-abc123.js", b"console.log(1)"),
        ("keys.txt", b"k"),
        (".hidden.js", b"x"),
    ];

    #[test]
    fn root_and_routes_serve_index() {
        let (body, ty) = lookup(TEST_FILES, "/").unwrap();
        assert_eq!(ty, "text/html; charset=utf-8");
        assert_eq!(body, b"<html>hi</html>");
        assert!(lookup(TEST_FILES, "/devices/3").is_some(), "client-side routes fall back to index");
        assert!(lookup(TEST_FILES, "/dspi/v2").is_none(), "/dspi/ belongs to the protocol");
    }

    #[test]
    fn assets_serve_with_their_type() {
        let (body, ty) = lookup(TEST_FILES, "/assets/app-abc123.js").unwrap();
        assert_eq!(ty, "text/javascript; charset=utf-8");
        assert_eq!(body, b"console.log(1)");
        assert!(lookup(TEST_FILES, "/assets/app%2Dabc123.js").is_some(), "percent-decoded");
    }

    #[test]
    fn traversal_and_disallowed_types_refused() {
        assert!(lookup(TEST_FILES, "/../secret.txt").is_none());
        assert!(lookup(TEST_FILES, "/assets/../index.html").is_none());
        assert!(lookup(TEST_FILES, "/../etc/passwd").is_none(), "no fallback for a dot-segment");
        assert!(lookup(TEST_FILES, "/%2e%2e/etc/passwd").is_none());
        assert!(lookup(TEST_FILES, "/settings/").is_some(), "a route with a trailing slash");
        assert!(lookup(TEST_FILES, "/keys.txt").is_none(), "only static-site types are served");
        assert!(lookup(TEST_FILES, "/.hidden.js").is_none(), "no dotfiles");
        assert!(lookup(TEST_FILES, "/missing.js").is_none());
        assert!(lookup(TEST_FILES, "//index.html").is_none());
        assert!(lookup(TEST_FILES, "/assets%5Capp-abc123.js").is_none(), "no backslash");
        assert!(lookup(TEST_FILES, "/%zz.js").is_none());
        assert!(lookup(TEST_FILES, "relative.js").is_none());
    }

    #[test]
    fn absent_bundle_means_no_web_capability() {
        assert!(lookup(&[], "/").is_none());
    }

    #[test]
    fn the_bundle_is_embedded_and_every_file_is_listed() {
        assert!(is_present());
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("link-web");
        let mut on_disk = Vec::new();
        fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, base, out);
                } else {
                    out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
                }
            }
        }
        walk(&root, &root, &mut on_disk);
        on_disk.retain(|p| p != "ORIGIN.txt");
        on_disk.sort();
        let mut listed: Vec<String> = FILES.iter().map(|(p, _)| p.to_string()).collect();
        listed.sort();
        assert_eq!(listed, on_disk);
        // Every file index.html references is served.
        let index = std::str::from_utf8(file("/").unwrap().0).unwrap();
        for (p, _) in FILES.iter().filter(|(p, _)| p.starts_with("assets/")) {
            assert!(index.contains(p), "{p} is referenced");
            assert!(file(&format!("/{p}")).is_some());
        }
    }
}
