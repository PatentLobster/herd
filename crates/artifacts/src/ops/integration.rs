//! `artifacts integration show instructions`: the text for agents, rendered from the
//! config. It changes nothing; instruction files are the owner's.

use crate::config::Config;
use crate::error::Result;
use crate::output::Outcome;
use serde_json::json;

pub fn instructions(cfg: &Config) -> String {
    let host = |o: &String| o.split("://").nth(1).unwrap_or(o).to_string();
    let mut hosts: Vec<String> =
        cfg.pages.scripts.iter().chain(&cfg.pages.styles).chain(&cfg.pages.fonts).map(host).collect();
    hosts.dedup();
    let outside = if hosts.is_empty() {
        "Nothing may be loaded from another host.".to_string()
    } else {
        format!("Scripts, styles and fonts may also come from these hosts and no others: {}.", hosts.join(", "))
    };
    let views: Vec<String> = cfg.views.iter().map(|(n, w)| format!("{n} ({w}px)")).collect();
    format!(
        "## Artifacts section\n\
HTML artifacts (plans, write-ups, reviews, incident reports, boards, explainers) live in the local artifacts store, one folder per artifact (`<category>/<slug>/`), and are served at {base}. Categories: {cats}.\n\
- Create one with `artifacts new <category> <slug> --title \"<Title>\" --description \"<one sentence>\"`. It prints the folder, the index.html path and the URL, and records your harness and session id.\n\
- Write a self-contained `index.html` (inline CSS/JS) and any supporting files into that folder. {outside} A page without `<!doctype>` gets a standard skeleton (charset, viewport, reset). After each change run `artifacts touch <folder>`; open pages reload by themselves.\n\
- A file or folder that already exists somewhere else is published with one command: `artifacts add <category> <slug> <file-or-folder>... --title \"<Title>\"`.\n\
- A page runs in a browser sandbox. It cannot `fetch` its own files, load ES modules or workers from files, use localStorage or cookies, or load pictures and send requests to other hosts. Put data inline and wrap any storage call in try/catch.\n\
- Before giving the URL, run `artifacts check <folder>` once. It screenshots the page at {views} width, in light and dark, and reports sideways scrolling, elements that stick out of the viewport, fonts that failed to load and requests the sandbox blocked. Look at every tile it lists, since layout bugs only show in the images, and fix what you see. Check again only if you changed the layout.\n\
- Give the user the URL the command printed. Do not publish a copy to another service unless the user asks to share; then publish it with your harness's own tool and record it with `artifacts touch <folder> --link <label>=<url>`.\n\
- To read or update an existing artifact, use its folder. `artifacts ls [query]` lists them with their version and who made it.\n\
- `new`, `touch` and `add` print the version they recorded. When another session may work on the same artifact, pass the version you last saw to your next `touch` or `add` as `--if-match <version>`. Exit 7 (`stale`) means someone changed it since: look at the folder again before you write.\n",
        base = cfg.base_url(),
        cats = cfg.categories.join(", "),
        views = views.join(" and "),
    )
}

pub fn run(cfg: &Config) -> Result<Outcome> {
    let text = instructions(cfg);
    Ok(Outcome { plain: text.trim_end().to_string(), result: json!({"instructions": text}), warnings: Vec::new() })
}
