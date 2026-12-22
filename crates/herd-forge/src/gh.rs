//! The `gh` CLI as herd's GitHub client.
//!
//! profile.md P6: no secrets in herd's files; forge access goes through the `gh` account the
//! profile names, always passed explicitly. Each call first asks `gh auth token --hostname
//! HOST --user ACCOUNT` for that account's token (so the active `gh` account never matters),
//! then runs `gh api graphql --hostname HOST --input -` with the token in the environment and
//! the request body on standard input. The token never reaches an argument list, a log line
//! or an error message. Only GraphQL is sent; the writes are the merge act's and the intake's
//! status line ([`crate::merge`], [`crate::issues`]).

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{ForgeError, ForgeErrorKind, GitHub};

/// The `gh` program and how long one call may take.
#[derive(Clone, Debug)]
pub struct GhCli {
    /// The `gh` binary (an absolute path, from [`find_gh`]).
    pub bin: PathBuf,
    /// Per call (45 s: v1's limit; GitHub answers a slow search with 502 before that).
    pub timeout: Duration,
}

impl GhCli {
    /// `gh` at `bin` with the default timeout.
    pub fn new(bin: PathBuf) -> GhCli {
        GhCli {
            bin,
            timeout: Duration::from_secs(45),
        }
    }
}

/// The first executable `gh` in `path` (a `PATH` value).
pub fn find_gh(path: Option<&OsStr>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path?).find_map(|dir| {
        let p = dir.join("gh");
        let m = std::fs::metadata(&p).ok()?;
        (m.is_file() && m.permissions().mode() & 0o111 != 0 && p.is_absolute()).then_some(p)
    })
}

/// The output of one child process.
struct Ran {
    ok: bool,
    stdout: Vec<u8>,
    stderr: String,
}

fn first_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

/// Runs `cmd` with `input` on stdin, reading both outputs while it runs (a large answer
/// would otherwise fill the pipe), and kills it after `timeout`.
fn run(mut cmd: Command, input: &[u8], timeout: Duration) -> Result<Ran, ForgeError> {
    let unavailable = |m: String| ForgeError::new(ForgeErrorKind::Unavailable, m);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| unavailable(format!("cannot run gh: {e}")))?;
    let mut stdin = child.stdin.take();
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let body = input.to_vec();
    let writer = std::thread::spawn(move || {
        if let Some(s) = stdin.as_mut() {
            let _ = s.write_all(&body);
        }
        drop(stdin);
    });
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut b);
        }
        b
    });
    let ereader = std::thread::spawn(move || {
        let mut b = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_string(&mut b);
        }
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(unavailable(format!(
                    "gh did not answer within {} s",
                    timeout.as_secs()
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(unavailable(format!("gh: {e}"))),
        }
    };
    let _ = writer.join();
    let stdout = reader.join().unwrap_or_default();
    let stderr = ereader.join().unwrap_or_default();
    Ok(Ran {
        ok: status.success(),
        stdout,
        stderr,
    })
}

/// A `gh` command with nothing of the caller's `gh` environment that could pick another
/// account, host or repository.
fn gh(bin: &Path) -> Command {
    let mut c = Command::new(bin);
    for k in [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "GH_HOST",
        "GH_REPO",
    ] {
        c.env_remove(k);
    }
    c.env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1");
    c
}

impl GitHub for GhCli {
    fn graphql(&self, host: &str, account: &str, body: &Value) -> Result<Value, ForgeError> {
        if account.is_empty() {
            return Err(ForgeError::new(
                ForgeErrorKind::Auth,
                "forge.account is empty: herd passes the gh account explicitly",
            ));
        }
        let mut c = gh(&self.bin);
        c.args(["auth", "token", "--hostname", host, "--user", account]);
        let r = run(c, b"", self.timeout)?;
        let token = String::from_utf8_lossy(&r.stdout).trim().to_string();
        if !r.ok || token.is_empty() || token.contains(char::is_whitespace) {
            return Err(ForgeError::new(
                ForgeErrorKind::Auth,
                format!(
                    "gh has no token for account {account} on {host}: {}",
                    first_line(&r.stderr)
                ),
            ));
        }
        let mut c = gh(&self.bin);
        c.args(["api", "graphql", "--hostname", host, "--input", "-"]);
        if host == "github.com" {
            c.env("GH_TOKEN", &token);
        } else {
            c.env("GH_ENTERPRISE_TOKEN", &token).env("GH_HOST", host);
        }
        let input = serde_json::to_vec(body).unwrap_or_default();
        let r = run(c, &input, self.timeout)?;
        let parsed: Option<Value> = serde_json::from_slice(&r.stdout).ok();
        match parsed {
            Some(v) if v.get("data").is_some_and(|d| !d.is_null()) => Ok(v),
            Some(v) => {
                let msg = v
                    .pointer("/errors/0/message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| first_line(&r.stderr));
                Err(ForgeError::new(
                    ForgeErrorKind::Query,
                    format!("GitHub answered with no data: {}", first_line(&msg)),
                ))
            }
            None => Err(ForgeError::new(
                ForgeErrorKind::Unavailable,
                format!("gh api graphql failed: {}", first_line(&r.stderr)),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    /// A fake `gh`: `auth token` prints a token for one account only and records its
    /// arguments; `api graphql` checks the token arrived in the environment and answers
    /// with what the test put in `answer.json`, after saving its stdin.
    fn fake(dir: &Path) -> PathBuf {
        let bin = dir.join("gh");
        let script = format!(
            r#"#!/bin/sh
D='{d}'
echo "$@" >> "$D/args"
if [ "$1" = auth ]; then
  [ "$6" = example-user ] || {{ echo "no account $6" >&2; exit 1; }}
  echo "tok_example"
  exit 0
fi
[ "$GH_TOKEN" = tok_example ] || {{ echo "no token in env" >&2; exit 1; }}
cat > "$D/stdin"
cat "$D/answer.json"
"#,
            d = dir.display()
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "herd-forge-{name}-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_account_is_passed_explicitly_and_the_token_only_in_the_environment() {
        let d = tmp("gh");
        let bin = fake(&d);
        std::fs::write(
            d.join("answer.json"),
            r#"{"data":{"rateLimit":{"cost":1}}}"#,
        )
        .unwrap();
        let gh = GhCli::new(bin);
        let body = json!({"query": "query { rateLimit { cost } }", "variables": {}});
        let v = gh.graphql("github.com", "example-user", &body).unwrap();
        assert_eq!(v["data"]["rateLimit"]["cost"], 1);
        let args = std::fs::read_to_string(d.join("args")).unwrap();
        assert!(
            args.contains("auth token --hostname github.com --user example-user"),
            "{args}"
        );
        assert!(
            args.contains("api graphql --hostname github.com --input -"),
            "{args}"
        );
        assert!(
            !args.contains("tok_example"),
            "the token is never an argument: {args}"
        );
        let sent: Value = serde_json::from_slice(&std::fs::read(d.join("stdin")).unwrap()).unwrap();
        assert_eq!(sent, body);
        // Another account has no token: Auth, and the API is never called.
        let e = gh.graphql("github.com", "someone-else", &body).unwrap_err();
        assert_eq!(e.kind, ForgeErrorKind::Auth);
        assert!(!e.message.contains("tok_"), "{e}");
        let e = gh.graphql("github.com", "", &body).unwrap_err();
        assert_eq!(e.kind, ForgeErrorKind::Auth);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn errors_without_data_and_slow_answers_fail() {
        let d = tmp("gh-err");
        let bin = fake(&d);
        std::fs::write(
            d.join("answer.json"),
            r#"{"data":null,"errors":[{"message":"Bad credentials"}]}"#,
        )
        .unwrap();
        let gh = GhCli::new(bin.clone());
        let e = gh
            .graphql(
                "github.com",
                "example-user",
                &json!({"query": "query { x }"}),
            )
            .unwrap_err();
        assert_eq!(e.kind, ForgeErrorKind::Query);
        assert!(e.message.contains("Bad credentials"), "{e}");
        let slow = d.join("slow");
        std::fs::write(&slow, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
        let gh = GhCli {
            bin: slow,
            timeout: Duration::from_millis(200),
        };
        let t0 = Instant::now();
        let e = gh
            .graphql("github.com", "example-user", &json!({}))
            .unwrap_err();
        assert_eq!(e.kind, ForgeErrorKind::Unavailable);
        assert!(t0.elapsed() < Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn gh_is_found_on_the_path_given() {
        let d = tmp("gh-path");
        let bin = fake(&d);
        let path = std::env::join_paths([PathBuf::from("/nonexistent-dir"), d.clone()]).unwrap();
        assert_eq!(find_gh(Some(&path)), Some(bin));
        assert_eq!(find_gh(Some(OsStr::new("/nonexistent-dir"))), None);
        assert_eq!(find_gh(None), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
