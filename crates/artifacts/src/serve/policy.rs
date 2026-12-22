//! Every response header, built in one place per route class, so no route
//! can forget one. Nothing here ever emits `Access-Control-Allow-Origin` or `Set-Cookie`.

use crate::config::Pages;
use crate::store::Key;

pub type Headers = Vec<(String, String)>;

const SANDBOX: &str =
    "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads allow-forms";

fn h(name: &str, value: impl Into<String>) -> (String, String) {
    (name.to_string(), value.into())
}

fn list(items: &[String]) -> String {
    items.iter().map(|s| format!(" {s}")).collect()
}

/// Class **page**: every response under `/a/`, the 301, 404, 206 and 416 included.
///
/// `origin` is the scheme, host and port of the request after the `Host` check. With a `key`
/// the fetch rules name that artifact's own folder; without one (a path that names no artifact)
/// nothing may be loaded at all. `sandbox` without `allow-same-origin` is the line that
/// matters: it gives the page an opaque origin whatever else is wrong.
pub fn page(pages: &Pages, frame_ancestors: &[String], origin: &str, key: Option<&Key>) -> Headers {
    let csp = match key {
        Some(key) => {
            let own = format!("{origin}/a/{}/{}/", key.category, key.slug);
            let wait = format!("{origin}/_/wait/{}/{}", key.category, key.slug);
            format!(
                "{SANDBOX}; default-src 'none'; \
                 script-src 'unsafe-inline' 'unsafe-eval' {own}{scripts}; \
                 style-src 'unsafe-inline' {own}{styles}; \
                 font-src {own} data:{fonts}; \
                 img-src {own} {wait} data: blob:{images}; \
                 media-src {own} data: blob:; \
                 connect-src {own}{connect}; \
                 frame-src {own}; worker-src blob:; \
                 object-src 'none'; base-uri 'none'; form-action 'none'; \
                 frame-ancestors {origin}{ancestors}",
                scripts = list(&pages.scripts),
                styles = list(&pages.styles),
                fonts = list(&pages.fonts),
                images = list(&pages.images),
                connect = list(&pages.connect),
                ancestors = list(frame_ancestors),
            )
        }
        None => format!(
            "{SANDBOX}; default-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; \
             frame-ancestors 'none'"
        ),
    };
    vec![
        h("Content-Security-Policy", csp),
        h("X-Content-Type-Options", "nosniff"),
        h("Referrer-Policy", "no-referrer"),
        h(
            "Permissions-Policy",
            "camera=(), microphone=(), geolocation=(), usb=(), serial=(), hid=(), bluetooth=(), payment=()",
        ),
        h("Cache-Control", "no-store"),
    ]
}

/// Which of the server's own answers a response is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Own<'a> {
    /// `/`, `/_/id`, redirects, and every refusal.
    Plain,
    /// The frame page of `check`: may run its one script (by hash), frame this server and
    /// load the tick picture.
    Frame { script_hash: &'a str },
    /// The reload signal. No resource policy, because the page that asks is sandboxed and its
    /// origin matches nothing.
    Wait,
}

/// The sandbox of every own answer but the frame page: an opaque origin, forms (the plain
/// list's search) allowed, nothing else. Never `allow-same-origin`.
pub const OWN_SANDBOX: &str = "sandbox allow-forms";

/// Class **own**: the server's own answers. `origin` is `None` for a refusal that happened
/// before the `Host` header was accepted. Every one of them is sandboxed too, so no answer on
/// this port has a real origin, with one exception: the frame page of `check`, fixed bytes whose
/// one script is pinned by its hash, which must keep its origin because the pages it frames
/// allow only this server's own origin as a frame ancestor.
pub fn own(origin: Option<&str>, kind: Own) -> Headers {
    let form = origin.map_or("'none'".to_string(), str::to_string);
    let sandbox = match kind {
        Own::Frame { .. } => String::new(),
        _ => format!("{OWN_SANDBOX}; "),
    };
    let mut csp = format!(
        "{sandbox}default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action {form}"
    );
    if let (Own::Frame { script_hash }, Some(origin)) = (kind, origin) {
        csp.push_str(&format!(
            "; script-src 'sha256-{script_hash}'; frame-src {origin}; img-src {origin}/_/check/tick"
        ));
    }
    let mut out = vec![
        h("Content-Security-Policy", csp),
        h("X-Content-Type-Options", "nosniff"),
        h("Referrer-Policy", "no-referrer"),
        h("Cache-Control", "no-store"),
    ];
    if kind != Own::Wait {
        out.push(h("Cross-Origin-Resource-Policy", "same-origin"));
    }
    out
}
