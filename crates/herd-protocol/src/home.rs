//! The layout of `HERD_HOME` (profile.md section 1) and its placement rule P1a.
//!
//! Pure paths: nothing here creates, reads or writes a file, except that
//! [`Home::check_placement`] resolves symbolic links of the parts that exist.

use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// The socket path must stay under this many bytes (macOS `sun_path`; 104 fails, wire.md
/// section 1).
pub const SOCKET_PATH_MAX: usize = 104;

/// One herd instance's directory.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Home {
    root: PathBuf,
}

/// Why a `HERD_HOME` is refused (profile.md P1a).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlacementError {
    /// The resolved root lies under this temporary root (`/tmp`, `$TMPDIR`: writable roots of
    /// every sandboxed Codex).
    UnderTempRoot(PathBuf),
    /// `run/herdd.sock` would be this many bytes long, not under 104.
    SocketPathTooLong(usize),
    /// The root holds `"`, `\` or a control character (paths are inserted into argv and
    /// sandbox rules without escaping, harness.md section 2).
    BadCharacter(char),
    /// The root is not an absolute path.
    NotAbsolute,
}

impl fmt::Display for PlacementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlacementError::UnderTempRoot(p) => write!(
                f,
                "HERD_HOME lies under the temporary directory {}; choose a place outside /tmp and $TMPDIR",
                p.display()
            ),
            PlacementError::SocketPathTooLong(n) => write!(
                f,
                "the socket path run/herdd.sock would be {n} bytes; it must stay under {SOCKET_PATH_MAX}: choose a shorter HERD_HOME"
            ),
            PlacementError::BadCharacter(c) => {
                write!(f, "HERD_HOME holds the character {c:?}, which herd refuses in paths")
            }
            PlacementError::NotAbsolute => write!(f, "HERD_HOME must be an absolute path"),
        }
    }
}

impl std::error::Error for PlacementError {}

/// Resolves symbolic links in the longest existing prefix of `p` and appends the rest.
fn resolve(p: &Path) -> PathBuf {
    if let Ok(c) = p.canonicalize() {
        return c;
    }
    let mut rest = Vec::new();
    let mut cur = p;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            rest.push(name.to_os_string());
        }
        if let Ok(c) = parent.canonicalize() {
            let mut out = c;
            for name in rest.iter().rev() {
                out.push(name);
            }
            return out;
        }
        cur = parent;
    }
    p.to_path_buf()
}

/// Removes `.` and resolves `..` lexically, for a path that does not exist yet.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

impl Home {
    /// A home at this root. Not checked.
    pub fn new(root: impl Into<PathBuf>) -> Home {
        Home { root: root.into() }
    }

    /// The home to use: `--home`, then `HERD_HOME` (ignored when empty), then `~/.herd`.
    /// Pure: the caller passes the environment value and the user's home.
    pub fn resolve(
        arg: Option<PathBuf>,
        env_herd_home: Option<OsString>,
        user_home: Option<PathBuf>,
    ) -> Option<Home> {
        if let Some(a) = arg {
            return Some(Home::new(a));
        }
        if let Some(e) = env_herd_home.filter(|e| !e.is_empty()) {
            return Some(Home::new(PathBuf::from(e)));
        }
        user_home.map(|h| Home::new(h.join(".herd")))
    }

    /// The instance directory.
    pub fn root(&self) -> PathBuf {
        self.root.clone()
    }

    /// `profile/`: edited by the owner; herdd never writes here.
    pub fn profile_dir(&self) -> PathBuf {
        self.root.join("profile")
    }

    /// `state/`: written by herdd (the CLI writes only the spool and `seen-sessions.log`).
    pub fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    /// `state/herd.db`.
    pub fn db(&self) -> PathBuf {
        self.state_dir().join("herd.db")
    }

    /// `state/machine-id`.
    pub fn machine_id_file(&self) -> PathBuf {
        self.state_dir().join("machine-id")
    }

    /// `state/acked/`: the acknowledged copy of every profile file.
    pub fn acked_dir(&self) -> PathBuf {
        self.state_dir().join("acked")
    }

    /// `state/agent-versions/`: the agent's version of each profile file the owner edited
    /// before approving it, named by its hash.
    pub fn agent_versions_dir(&self) -> PathBuf {
        self.state_dir().join("agent-versions")
    }

    /// `state/spool/`.
    pub fn spool_dir(&self) -> PathBuf {
        self.state_dir().join("spool")
    }

    /// `state/spool/rejected/`.
    pub fn spool_rejected_dir(&self) -> PathBuf {
        self.spool_dir().join("rejected")
    }

    /// `state/contracts/`.
    pub fn contracts_dir(&self) -> PathBuf {
        self.state_dir().join("contracts")
    }

    /// `state/prompts/`.
    pub fn prompts_dir(&self) -> PathBuf {
        self.state_dir().join("prompts")
    }

    /// `state/sandbox/`.
    pub fn sandbox_dir(&self) -> PathBuf {
        self.state_dir().join("sandbox")
    }

    /// `state/integration/<harness>/`.
    pub fn integration_dir(&self, harness: &str) -> PathBuf {
        self.state_dir().join("integration").join(harness)
    }

    /// `state/seen-sessions.log`.
    pub fn seen_sessions_log(&self) -> PathBuf {
        self.state_dir().join("seen-sessions.log")
    }

    /// `state/backups/`.
    pub fn backups_dir(&self) -> PathBuf {
        self.state_dir().join("backups")
    }

    /// `state/generated/`.
    pub fn generated_dir(&self) -> PathBuf {
        self.state_dir().join("generated")
    }

    /// `run/`.
    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }

    /// `run/herdd.sock`.
    pub fn socket(&self) -> PathBuf {
        self.run_dir().join("herdd.sock")
    }

    /// `run/herdd.lock`.
    pub fn lock(&self) -> PathBuf {
        self.run_dir().join("herdd.lock")
    }

    /// `run/web.port`.
    pub fn web_port_file(&self) -> PathBuf {
        self.run_dir().join("web.port")
    }

    /// `run/herdd.refused`.
    pub fn refused_file(&self) -> PathBuf {
        self.run_dir().join("herdd.refused")
    }

    /// `log/`.
    pub fn log_dir(&self) -> PathBuf {
        self.root.join("log")
    }

    /// `log/hook.log`.
    pub fn hook_log(&self) -> PathBuf {
        self.log_dir().join("hook.log")
    }

    /// `state/contracts/<session>.md`.
    pub fn contract_file(&self, session: &str) -> PathBuf {
        self.contracts_dir().join(format!("{session}.md"))
    }

    /// `state/prompts/<session>.md`.
    pub fn prompt_file(&self, session: &str) -> PathBuf {
        self.prompts_dir().join(format!("{session}.md"))
    }

    /// `state/sandbox/<session>.json`: the sandbox settings of a start in a dim or dark lane.
    pub fn sandbox_file(&self, session: &str) -> PathBuf {
        self.sandbox_dir().join(format!("{session}.json"))
    }

    /// `state/sandbox/<session>.bin/`: the launcher that starts a harness inside `srt`.
    pub fn sandbox_bin(&self, session: &str) -> PathBuf {
        self.sandbox_dir().join(format!("{session}.bin"))
    }

    /// `state/sandbox/ctl/`: the control pipes, a folder every srt sandbox hides.
    pub fn sandbox_ctl_dir(&self) -> PathBuf {
        self.sandbox_dir().join("ctl")
    }

    /// `state/sandbox/ctl/<session>`: the named pipe `srt` reads policy updates from.
    pub fn sandbox_ctl(&self, session: &str) -> PathBuf {
        self.sandbox_ctl_dir().join(session)
    }

    /// Rule P1a (profile.md section 1): the resolved root does not lie under any of
    /// `temp_roots` (themselves resolved), `run/herdd.sock` stays under 104 bytes, and the root
    /// holds no `"`, `\` or control character. Empty when the placement is fine.
    ///
    /// herdd passes `std::env::temp_dir()`, `/tmp` and `/private/tmp`.
    pub fn check_placement(&self, temp_roots: &[PathBuf]) -> Vec<PlacementError> {
        let mut errors = Vec::new();
        if !self.root.is_absolute() {
            errors.push(PlacementError::NotAbsolute);
            return errors;
        }
        let given = lexical(&self.root);
        let real = resolve(&given);

        for r in temp_roots {
            if r.as_os_str().is_empty() {
                continue;
            }
            let r_lex = lexical(r);
            let r_real = resolve(&r_lex);
            let under = real.starts_with(&r_real)
                || real.starts_with(&r_lex)
                || given.starts_with(&r_lex)
                || given.starts_with(&r_real);
            let already = errors
                .iter()
                .any(|e| matches!(e, PlacementError::UnderTempRoot(_)));
            if under && !already {
                errors.push(PlacementError::UnderTempRoot(r.clone()));
            }
        }

        let sock_len = |root: &Path| {
            root.join("run")
                .join("herdd.sock")
                .as_os_str()
                .as_encoded_bytes()
                .len()
        };
        let len = sock_len(&given).max(sock_len(&real));
        if len >= SOCKET_PATH_MAX {
            errors.push(PlacementError::SocketPathTooLong(len));
        }

        for p in [&given, &real] {
            let text = p.to_string_lossy();
            if let Some(c) = text
                .chars()
                .find(|c| *c == '"' || *c == '\\' || c.is_control() || *c == '\u{FFFD}')
            {
                errors.push(PlacementError::BadCharacter(c));
                break;
            }
        }
        errors
    }
}
