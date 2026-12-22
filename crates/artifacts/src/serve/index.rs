//! The plain list at `/`: server-rendered HTML with no script, for use without herd. It is one
//! of the few pages with a real origin on this port, so every title and description is escaped.

use crate::store::Listing;
use crate::util::{html_escape as esc, url_part};

const STYLE: &str = "\
:root{color-scheme:light dark}\
body{margin:0 auto;max-width:860px;padding:24px 16px 48px;font:15px/1.45 system-ui,-apple-system,sans-serif}\
h1{font-size:20px;margin:0 0 12px}\
form{display:flex;gap:8px;margin:0 0 16px}\
input{flex:1;font:inherit;padding:6px 8px}button{font:inherit;padding:6px 12px}\
ul{list-style:none;margin:0;padding:0}\
li{padding:10px 0;border-top:1px solid color-mix(in srgb,currentColor 18%,transparent)}\
a{font-weight:600;text-decoration:none}a:hover{text-decoration:underline}\
.where,.n,.skip{opacity:.7;font-size:13px}\
.where{margin-left:8px;font-family:ui-monospace,monospace}\
p{margin:2px 0 0}";

pub fn render(listing: &Listing, query: &str) -> String {
    let shown: Vec<_> = listing.artifacts.iter().filter(|a| query.is_empty() || a.matches(query)).collect();
    let mut out = String::with_capacity(4096 + shown.len() * 256);
    out.push_str("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>artifacts</title>");
    out.push_str(&format!("<style>{STYLE}</style></head><body><h1>artifacts</h1>"));
    out.push_str(&format!(
        "<form method=\"get\" action=\"/\"><input name=\"q\" value=\"{}\" placeholder=\"filter by title, path or description\" aria-label=\"filter\"><button>Filter</button></form>",
        esc(query)
    ));
    out.push_str(&format!("<p class=\"n\">{} of {} artifacts</p><ul>", shown.len(), listing.artifacts.len()));
    for a in shown {
        let title = if a.title().is_empty() { a.key.path() } else { a.title().to_string() };
        let date: String = a.sort_time().chars().take(10).collect();
        let href = format!("/a/{}/{}/", url_part(&a.key.category), url_part(&a.key.slug));
        out.push_str("<li>");
        if a.has_index {
            out.push_str(&format!("<a href=\"{href}\">{}</a>", esc(&title)));
        } else {
            out.push_str(&format!("<b>{}</b>", esc(&title)));
        }
        out.push_str(&format!(
            "<span class=\"where\">{}</span> <span class=\"n\">{}</span>",
            esc(&a.key.path()),
            esc(&date)
        ));
        if !a.description().is_empty() {
            out.push_str(&format!("<p>{}</p>", esc(a.description())));
        }
        out.push_str("</li>");
    }
    out.push_str("</ul>");
    if !listing.skipped.is_empty() {
        out.push_str("<p class=\"skip\">Not listed, because meta.json could not be read: ");
        let names: Vec<String> = listing.skipped.iter().map(|s| esc(&s.path)).collect();
        out.push_str(&names.join(", "));
        out.push_str("</p>");
    }
    out.push_str("</body></html>");
    out
}
