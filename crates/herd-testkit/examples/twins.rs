//! herd's twin of GitHub as a program, for callers outside Rust (the board's end-to-end run)
//! and for trying herd by hand. It starts it on `127.0.0.1` and a free port, prints where it
//! is as one line of JSON, `{"github": URL, "gh": PATH}`, and runs until its standard input
//! closes. Seed GitHub with `POST <github>/_twin/pr`.
//!
//! ```text
//! cargo run -p herd-testkit --example twins [ACCOUNT]    # the gh account, default example-user
//! ```

use std::io::{Read, Write};

fn main() {
    let account = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "example-user".to_string());
    let github = herd_testkit::GitHubTwin::start(&account);
    let line = serde_json::json!({
        "github": github.url(),
        "gh": github.gh().to_string_lossy(),
    });
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
    let mut rest = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut rest);
}
