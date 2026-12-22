//! The board app: the files of `crates/herdd/web/` embedded in the
//! binary and served from one fixed table, with no path parsing. `/` is board v2,
//! and `/auth` is the same page: it reads the one-time code from the URL fragment
//! and spends it with `POST /api/session` ([`crate::http`]), the one place the page gets its
//! write token.
//!
//! The files hold no data and no token, so serving them before sign-in shows nothing. Every
//! answer here carries the app's Content-Security-Policy, which holds every W1 directive and
//! adds `style-src 'self'`, no fonts from elsewhere, no forms and Trusted Types, so an inline
//! script, an inline style or an HTML sink fails in the browser.

use std::sync::OnceLock;

use crate::http::{response_bytes, response_head};

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const WOFF2: &str = "font/woff2";

/// One embedded file: the path it is served at, its type and its bytes.
pub struct Asset {
    /// The request path, exactly.
    pub path: &'static str,
    /// The `Content-Type`.
    pub mime: &'static str,
    /// The file.
    pub bytes: &'static [u8],
}

/// Every file the app is made of. A path not in this table is not served.
pub const ASSETS: &[Asset] = &[
    // Board v2 is the board: its page at `/`.
    Asset {
        path: "/",
        mime: HTML,
        bytes: include_bytes!("../web/v2.html"),
    },
    // The sign-in page `herd web open` starts the browser at (`/auth#code=…`): board v2
    // itself, which reads the code from the fragment and spends it with `POST /api/session`.
    Asset {
        path: "/auth",
        mime: HTML,
        bytes: include_bytes!("../web/v2.html"),
    },
    // Board v2's page again at `/v2`, where stage 1 served it, so old links keep working; its
    // stylesheet, the bundle `bun crates/herdd/web/v2/build.ts` makes from `web/v2/src`, and
    // its three fonts (SIL Open Font License, `web/fonts/`).
    Asset {
        path: "/v2",
        mime: HTML,
        bytes: include_bytes!("../web/v2.html"),
    },
    Asset {
        path: "/v2.css",
        mime: CSS,
        bytes: include_bytes!("../web/v2.css"),
    },
    Asset {
        path: "/v2.js",
        mime: JS,
        bytes: include_bytes!("../web/v2.js"),
    },
    Asset {
        path: "/v2-geist.woff2",
        mime: WOFF2,
        bytes: include_bytes!("../web/fonts/geist.woff2"),
    },
    Asset {
        path: "/v2-geist-mono.woff2",
        mime: WOFF2,
        bytes: include_bytes!("../web/fonts/geist-mono.woff2"),
    },
    Asset {
        path: "/v2-instrument-serif.woff2",
        mime: WOFF2,
        bytes: include_bytes!("../web/fonts/instrument-serif.woff2"),
    },
];

static ETAGS: OnceLock<Vec<String>> = OnceLock::new();

/// Computes the ETags (the sha256 of each file, quoted). herdd calls it at start; a request
/// before that computes them itself.
pub fn init() {
    etags();
}

fn etags() -> &'static [String] {
    ETAGS.get_or_init(|| {
        ASSETS
            .iter()
            .map(|a| {
                let h = herd_profile::ack::content_hash(a.bytes);
                format!("\"{}\"", h.trim_start_matches("sha256:"))
            })
            .collect()
    })
}

/// The index of the file served at `path`, if any.
pub fn find(path: &str) -> Option<usize> {
    ASSETS.iter().position(|a| a.path == path)
}

/// The ETag of the file at `index`.
pub fn etag(index: usize) -> &'static str {
    &etags()[index]
}

/// The app's Content-Security-Policy.
pub fn app_csp(content_origin: Option<&str>) -> String {
    let frame = content_origin.unwrap_or("'none'");
    format!(
        "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
         connect-src 'self'; font-src 'self'; form-action 'none'; frame-src {frame}; \
         object-src 'none'; base-uri 'none'; frame-ancestors 'none'; \
         require-trusted-types-for 'script'; trusted-types 'none'"
    )
}

/// The headers of every app answer: the app CSP, the other two W1 headers and no referrer.
pub fn app_headers(content_origin: Option<&str>) -> Vec<(String, String)> {
    vec![
        ("Content-Security-Policy".into(), app_csp(content_origin)),
        ("Cross-Origin-Resource-Policy".into(), "same-origin".into()),
        ("X-Content-Type-Options".into(), "nosniff".into()),
        ("Referrer-Policy".into(), "no-referrer".into()),
    ]
}

fn matches_etag(if_none_match: &str, tag: &str) -> bool {
    if_none_match
        .split(',')
        .map(str::trim)
        .any(|t| t == "*" || t == tag || t.strip_prefix("W/") == Some(tag))
}

/// The answer for the file at `index`: `200` with the file (headers only for `HEAD`), or
/// `304` when `If-None-Match` names its ETag.
pub fn asset(
    index: usize,
    if_none_match: Option<&str>,
    head: bool,
    content_origin: Option<&str>,
) -> Vec<u8> {
    let a = &ASSETS[index];
    let tag = etag(index);
    let mut h = vec![
        ("Content-Type".to_string(), a.mime.to_string()),
        ("Cache-Control".to_string(), "no-cache".to_string()),
        ("ETag".to_string(), tag.to_string()),
    ];
    h.extend(app_headers(content_origin));
    if if_none_match.is_some_and(|v| matches_etag(v, tag)) {
        return response_bytes(304, &h, b"");
    }
    if head {
        response_head(200, &h, a.bytes.len())
    } else {
        response_bytes(200, &h, a.bytes)
    }
}

/// `301` to the same file on `127.0.0.1` (the app's one host name).
pub fn redirect(port: u16, path: &str, content_origin: Option<&str>) -> Vec<u8> {
    let mut h = vec![
        (
            "Location".to_string(),
            format!("http://127.0.0.1:{port}{path}"),
        ),
        (
            "Content-Type".to_string(),
            "text/plain; charset=utf-8".to_string(),
        ),
    ];
    h.extend(app_headers(content_origin));
    response_bytes(301, &h, b"")
}

/// A plain-text refusal with the app headers.
pub fn refuse(
    status: u16,
    text: &str,
    extra: &[(&str, &str)],
    content_origin: Option<&str>,
) -> Vec<u8> {
    let mut h = vec![(
        "Content-Type".to_string(),
        "text/plain; charset=utf-8".to_string(),
    )];
    h.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    h.extend(app_headers(content_origin));
    response_bytes(status, &h, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(a: &Asset) -> &'static str {
        std::str::from_utf8(a.bytes).unwrap_or_else(|_| panic!("{} is not UTF-8", a.path))
    }

    #[test]
    fn every_asset_has_a_distinct_path_type_and_etag() {
        init();
        let mut paths: Vec<&str> = ASSETS.iter().map(|a| a.path).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), ASSETS.len());
        assert_eq!(find("/"), Some(0));
        assert_eq!(find("/../v2.js"), None);
        assert_eq!(find("/v2.js?x"), None);
        for (i, a) in ASSETS.iter().enumerate() {
            // Text in UTF-8; the one binary type is board v2's fonts.
            let font = a.mime == WOFF2 && a.bytes.starts_with(b"wOF2");
            assert!(a.mime.ends_with("; charset=utf-8") || font, "{}", a.path);
            let tag = etag(i);
            assert_eq!(tag.len(), 66, "{tag}");
            assert!(tag.starts_with('"') && tag.ends_with('"'));
        }
        assert!(matches_etag(&format!("W/{}, \"x\"", etag(0)), etag(0)));
        assert!(!matches_etag("\"x\"", etag(0)));
    }

    /// Board v2 is the board: `/`, `/auth` (where `herd web open` lands) and `/v2` (stage 1's
    /// address) serve its page, and they are the only pages. The old board and its `/v1` are
    /// gone, files and all.
    #[test]
    fn v2_is_the_only_board() {
        let v2 = include_bytes!("../web/v2.html").as_slice();
        for path in ["/", "/auth", "/v2"] {
            let a = &ASSETS[find(path).unwrap_or_else(|| panic!("{path} is not served"))];
            assert_eq!((a.mime, a.bytes), (HTML, v2), "{path}");
        }
        for path in ["/v1", "/app.js", "/app.css", "/api.js", "/floor.js"] {
            assert_eq!(find(path), None, "{path} is still served");
        }
        let pages: Vec<&str> = ASSETS
            .iter()
            .filter(|a| a.mime == HTML)
            .map(|a| a.path)
            .collect();
        assert_eq!(pages, ["/", "/auth", "/v2"]);
        let scripts: Vec<&str> = ASSETS
            .iter()
            .filter(|a| a.mime == JS)
            .map(|a| a.path)
            .collect();
        assert_eq!(scripts, ["/v2.js"], "the bundle is the board's only script");
    }

    /// What no page of the board may hold.
    const BANNED: &[&str] = &[
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
        "localStorage",
        "indexedDB",
        "document.cookie",
        "setTimeout('",
        "setTimeout(\"",
        "setInterval('",
        "setInterval(\"",
    ];

    // React's own code in the bundle names `innerHTML`, so the bundle is not scanned:
    // [`the_v2_source_uses_no_html_sink_eval_or_web_storage`] reads its source instead, and
    // [`the_v2_bundle_is_a_fresh_build_of_its_source`] holds that the bundle is that source.

    /// The CSP forbids inline scripts and styles; the shell must not need them.
    #[test]
    fn the_html_shell_has_no_inline_script_or_style() {
        for a in ASSETS.iter().filter(|a| a.mime == HTML) {
            let t = text(a).to_ascii_lowercase();
            assert!(!t.contains("<style"), "{}: <style>", a.path);
            assert!(!t.contains(" style="), "{}: a style attribute", a.path);
            // An inline handler: whitespace, `on`, letters, `=`.
            let handler = t.match_indices("on").any(|(i, _)| {
                let before = t[..i].chars().last().is_some_and(char::is_whitespace);
                let rest = &t[i + 2..];
                let letters = rest.chars().take_while(char::is_ascii_lowercase).count();
                before && letters > 0 && rest[letters..].trim_start().starts_with('=')
            });
            assert!(!handler, "{}: an inline event handler", a.path);
            let mut rest = t.as_str();
            while let Some(i) = rest.find("<script") {
                let tag_end = rest[i..].find('>').map(|j| i + j).unwrap_or(rest.len());
                assert!(
                    rest[i..tag_end].contains(" src="),
                    "{}: an inline script",
                    a.path
                );
                rest = &rest[tag_end..];
            }
            assert!(!t.contains("fonts.googleapis"), "{}: web fonts", a.path);
        }
    }

    /// The dev server, its mock and sample data, the recordings and the e2e script live next to
    /// the app under `web/dev/` and `web/e2e/`. None of them is embedded or served: the table
    /// names the app's own files only, one level deep.
    #[test]
    fn no_dev_e2e_or_fixture_file_is_served() {
        for a in ASSETS {
            assert!(
                !a.path.starts_with("/dev") && !a.path.starts_with("/e2e"),
                "{}",
                a.path
            );
            assert!(!a.path.contains("fixture"), "{}", a.path);
            assert_eq!(a.path.matches('/').count(), 1, "{}", a.path);
            if a.mime != WOFF2 {
                let t = text(a);
                assert!(!t.contains("createMock"), "{} holds the dev mock", a.path);
            }
        }
        assert_eq!(find("/dev/server.ts"), None);
        assert_eq!(find("/dev/mock.ts"), None);
        assert_eq!(find("/dev/sample-data.js"), None);
    }

    /// Board v2's source, `web/v2/src`: what [`BANNED`] names, and what React would turn into
    /// an HTML sink or an inline script or style the CSP refuses. `sessionStorage` (the token)
    /// only in `api.ts`.
    #[test]
    fn the_v2_source_uses_no_html_sink_eval_or_web_storage() {
        const REACT: &[&str] = &["dangerouslySetInnerHTML", "srcDoc", "<script", "<style"];
        let dir = v2_dir().join("src");
        let mut files = 0;
        let mut found = Vec::new();
        for e in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let path = e.expect("a directory entry").path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if !(name.ends_with(".ts") || name.ends_with(".tsx")) {
                continue;
            }
            files += 1;
            let t = std::fs::read_to_string(&path).expect("UTF-8 source");
            for b in BANNED.iter().chain(REACT) {
                if t.contains(b) {
                    found.push(format!("{name} uses {b}"));
                }
            }
            if name != "api.ts" && t.contains("sessionStorage") {
                found.push(format!("{name} uses sessionStorage outside api.ts"));
            }
        }
        assert!(files >= 5, "only {files} source files in {}", dir.display());
        assert!(found.is_empty(), "{found:#?}");
    }

    fn v2_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/v2")
    }

    /// Board v2 ships React and nothing else: `package.json` depends on `react` and `react-dom`
    /// only, and the source imports nothing but those and its own files (a dev dependency
    /// imported there would be bundled).
    #[test]
    fn the_v2_package_depends_on_react_and_react_dom_only() {
        let dir = v2_dir();
        let pkg: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("package.json")).expect("v2/package.json"),
        )
        .expect("package.json is JSON");
        let deps: Vec<&str> = pkg["dependencies"]
            .as_object()
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();
        assert_eq!(deps, ["react", "react-dom"]);
        for k in [
            "optionalDependencies",
            "peerDependencies",
            "bundleDependencies",
            "bundledDependencies",
        ] {
            assert!(pkg.get(k).is_none(), "package.json has {k}");
        }
        for e in std::fs::read_dir(dir.join("src")).expect("v2/src") {
            let path = e.expect("a directory entry").path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if name.ends_with(".test.ts") || !(name.ends_with(".ts") || name.ends_with(".tsx")) {
                continue;
            }
            let t = std::fs::read_to_string(&path).expect("UTF-8 source");
            for part in t.split(" from \"").skip(1) {
                let spec = part.split('"').next().unwrap_or_default();
                let ok = spec.starts_with("./")
                    || ["react", "react-dom", "react-dom/client"].contains(&spec);
                assert!(ok, "{name} imports {spec}");
            }
        }
    }

    /// The checked-in bundle is what `build.ts` makes of the source now. The bundle depends on
    /// the Bun version, which `package.json` pins (`packageManager`): with no Bun, another
    /// version, or no `node_modules` (run `bun install` in `crates/herdd/web/v2`), the test says
    /// why and checks nothing.
    #[test]
    fn the_v2_bundle_is_a_fresh_build_of_its_source() {
        let dir = v2_dir();
        let pkg: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("package.json")).expect("v2/package.json"),
        )
        .expect("package.json is JSON");
        let pinned = pkg["packageManager"]
            .as_str()
            .and_then(|v| v.strip_prefix("bun@"))
            .expect("package.json pins Bun as packageManager: bun@<version>");
        let version = match std::process::Command::new("bun").arg("--version").output() {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            _ => {
                eprintln!("SKIPPED: no bun on PATH, so the v2 bundle was not compared with a fresh build (needs Bun {pinned})");
                return;
            }
        };
        if version != pinned {
            eprintln!("SKIPPED: bun is {version}, package.json pins {pinned}: the v2 bundle was not compared with a fresh build");
            return;
        }
        if !dir.join("node_modules/react").is_dir() {
            eprintln!("SKIPPED: no node_modules in {}: run bun install there, then this test compares the v2 bundle with a fresh build", dir.display());
            return;
        }
        let out = std::process::Command::new("bun")
            .arg(dir.join("build.ts"))
            .arg("--check")
            .current_dir(&dir)
            .output()
            .expect("bun runs");
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn app_csp_holds_every_w1_directive_and_the_stricter_ones() {
        let csp = app_csp(Some("http://localhost:4848"));
        for d in [
            "default-src 'self'",
            "script-src 'self'",
            "frame-src http://localhost:4848",
            "object-src 'none'",
            "base-uri 'none'",
            "frame-ancestors 'none'",
            "style-src 'self'",
            "form-action 'none'",
            "require-trusted-types-for 'script'",
            "trusted-types 'none'",
        ] {
            assert!(csp.contains(d), "{d}: {csp}");
        }
        assert!(app_csp(None).contains("frame-src 'none'"));
    }
}
