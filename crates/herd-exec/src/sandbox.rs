//! A start in a dim or dark lane (profile.md section 5, "Sandbox"): the sandbox settings,
//! rendered from the profile's template for this one start, and the GitHub token the session
//! finds in its environment. A harness whose manifest has `sandbox_args` (Claude Code) gets its
//! own sandbox with them. Any other harness starts inside Anthropic's sandbox-runtime, `srt`:
//! herdr types the harness's name into the pane's shell, so herd puts a launcher of that name
//! first on the pane's `PATH`, and the launcher runs the harness under `srt` with the session's
//! settings and a control pipe herd can narrow the network lists through while it runs. A
//! start that is Lit or names no item gets none of this and starts as it always did.
//!
//! The token goes only into the pane's environment. It is never in a file herd writes, a
//! log, an event, a step or a notice, and no `Debug` shows it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use herd_profile::files::{Secret, TokenSource};
use herd_profile::harness::{self, Manifest, SandboxKind};
use herd_profile::template;
use herd_profile::ActiveProfile;
use herd_protocol::{EventKind, Light};
use herd_store::model::{EventDraft, Ms, Origin, Session, SessionFilter, SessionState};
use herd_store::View;

use crate::rule_exec::{kill_program, program_problem};
use crate::start::write_private;
use crate::ExecHandle;

/// The variable a sandboxed session finds its GitHub token in.
pub(crate) const TOKEN_ENV: &str = "GH_TOKEN";
/// The variable that names the folder of the srt launcher, for a shell start-up file that
/// puts it first on `PATH` again.
pub(crate) const BIN_ENV: &str = "HERD_SANDBOX_BIN";
/// The program herd looks for on the pane's `PATH`.
pub(crate) const SRT: &str = "srt";
/// How long a token program may run.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(10);
/// The most of a token program's output herd reads.
const TOKEN_MAX: u64 = 8192;

/// What a start in a dim or dark lane adds to the start.
#[derive(Debug)]
pub(crate) struct Sandbox {
    /// The item's lane.
    pub(crate) lane: String,
    /// Its light when herd starts the session.
    pub(crate) light: Light,
    /// The lane doesn't confine this start now: the session keeps the sandbox it ran in.
    pub(crate) kept: bool,
    /// The rendered settings, canonical: `{sandbox_file}` for the harness's own sandbox, or
    /// the file `srt --settings` reads.
    pub(crate) file: String,
    /// The token, for the pane's environment.
    pub(crate) token: Secret,
    /// For a harness herd starts inside srt: how.
    pub(crate) srt: Option<SrtLaunch>,
}

impl Sandbox {
    /// What the pane's environment gets besides herd's own variables: the token, and for an
    /// srt start the launcher's folder first on `PATH`, its name in [`BIN_ENV`], a `gh`
    /// configuration folder that isn't there (`gh` won't run when it can't read
    /// `~/.config/gh`, which the settings hide), and `NODE_USE_ENV_PROXY`, so a harness
    /// written in Node sends its requests through srt's proxy.
    pub(crate) fn env(&self, home: &herd_protocol::home::Home, env: &mut BTreeMap<String, String>) {
        env.insert(TOKEN_ENV.to_string(), self.token.expose().to_string());
        if let Some(l) = &self.srt {
            let path = match env.get("PATH") {
                Some(p) if !p.is_empty() => format!("{}:{p}", l.bin),
                _ => l.bin.clone(),
            };
            env.insert("PATH".into(), path);
            env.insert(BIN_ENV.into(), l.bin.clone());
            env.insert(
                "GH_CONFIG_DIR".into(),
                home.sandbox_dir().join("gh").to_string_lossy().into_owned(),
            );
            env.insert("NODE_USE_ENV_PROXY".into(), "1".into());
        }
    }
}

/// Why a start in a dim or dark lane can't be confined: it fails before any pane is made.
#[derive(Debug)]
pub(crate) struct Refused {
    lane: String,
    light: Light,
    kept: bool,
    why: String,
}

impl Refused {
    /// The notice, naming what is missing. It never holds the token.
    pub(crate) fn notice(&self, sid: &str, harness: &str) -> String {
        if self.kept {
            return format!(
                "session {sid}: not started: it last started in the sandbox of lane {} ({}), \
                 and herd starts it again only in its sandbox: {}",
                self.lane, self.light, self.why
            );
        }
        format!(
            "session {sid}: not started: lane {} is {}, and herd starts {harness} there only \
             in its sandbox: {}",
            self.lane, self.light, self.why
        )
    }
}

/// Why a start runs confined, and for which lane and light.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Confined {
    /// The lane.
    pub(crate) lane: String,
    /// Its light.
    pub(crate) light: Light,
    /// True when the lane doesn't confine this start now, and the session keeps the sandbox
    /// its last start ran in.
    pub(crate) kept: bool,
}

/// Whether a start of session `sid` for `item` runs confined (profile.md section 5,
/// "Sandbox"). It does while the item's lane is dim or dark, unless the lane says
/// `sandbox = false`. Otherwise a session whose last start ran in a sandbox starts in it
/// again, until it ends: an item that drops to Lit, or a lane whose sandbox is turned off,
/// never frees a session that is running. Only the owner's take over does: once anyone but
/// herd took the session over after that start, the next start follows the lane. `None`: the
/// start runs as it always did.
pub(crate) fn confinement(
    v: &View<'_>,
    profile: &ActiveProfile,
    item: &str,
    sid: &str,
    now: Ms,
) -> herd_store::Result<Option<Confined>> {
    if let Some((lane, light)) = crate::check::lane_light(v, profile, item, now)? {
        let on = profile
            .policy
            .as_ref()
            .and_then(|p| p.lane_named(&lane))
            .is_none_or(|l| l.sandbox);
        if on {
            return Ok(Some(Confined {
                lane,
                light,
                kept: false,
            }));
        }
    }
    let Some(sb) = v.start_sandbox(sid)? else {
        return Ok(None);
    };
    if v.taken_over_since(sid, sb.began)? {
        return Ok(None);
    }
    Ok(Some(Confined {
        lane: sb.lane,
        // herd wrote the step itself; one it can't read keeps the tighter light.
        light: Light::parse(&sb.light).unwrap_or(Light::Dark),
        kept: true,
    }))
}

/// The sandbox of the start of `s` in `cwd`, when it runs confined ([`confinement`]);
/// `Ok(None)` otherwise. Renders the profile's `templates/sandbox/<harness>.json` into
/// `state/sandbox/<session>.json` (mode 0600) and reads the token from the source
/// `[sandbox].gh_token` names. For a harness without `sandbox_args` it also finds `srt` and
/// the harness on the pane's `PATH` and writes the launcher and the control pipe. Anything
/// missing fails closed.
pub(crate) async fn prepare(
    h: &ExecHandle,
    s: &Session,
    manifest: &Manifest,
    cwd: &str,
) -> Result<Option<Sandbox>, Refused> {
    let deps = &h.inner.deps;
    let kind = manifest.sandbox_kind();
    let Some(item) = s.item_id.clone() else {
        return Ok(None);
    };
    let profile = deps.profile.borrow().clone();
    let now = deps.clock.now_ms();
    let p2 = profile.clone();
    let it = item.clone();
    let sid = s.id.clone();
    let standing = deps
        .store
        .read(move |v| confinement(v, &p2, &it, &sid, now))
        .await;
    let (lane, light, kept) = match standing {
        Ok(Some(c)) => (c.lane, c.light, c.kept),
        Ok(None) => return Ok(None),
        // herd can't tell the light: it starts nothing it might have to confine.
        Err(e) => {
            return Err(Refused {
                lane: "(unknown)".into(),
                light: Light::Dark,
                kept: false,
                why: format!("herd could not read the lane of {item}: {e}"),
            })
        }
    };
    let refuse = |why: String| Refused {
        lane: lane.clone(),
        light,
        kept,
        why,
    };
    let rel = template::sandbox_rel(&s.harness);
    if profile.templates.get(&rel).is_none() {
        return Err(refuse(format!("the profile has no templates/{rel}")));
    }
    // srt and the harness, found where the pane will look: without either the start fails
    // here, before the token is read.
    let found = match kind {
        SandboxKind::Own => None,
        SandboxKind::Srt => {
            let path = crate::start::pane_path(&deps.herd_exe, deps.daemon_path.as_ref());
            let srt = on_path(SRT, &path).ok_or_else(|| {
                refuse("srt is not on herdd's PATH (install sandbox-runtime)".into())
            })?;
            let program = on_path(manifest.executable(), &path).ok_or_else(|| {
                refuse(format!("{} is not on herdd's PATH", manifest.executable()))
            })?;
            Some((srt, program))
        }
    };
    let source = profile
        .profile
        .as_ref()
        .and_then(|p| p.sandbox.gh_token.clone())
        .ok_or_else(|| refuse("profile.toml names no [sandbox] gh_token".into()))?;
    let token = h.read_token(source, "gh_token").await.map_err(refuse)?;
    let home = &deps.home;
    let vars = sandbox_vars(home, cwd);
    let mut text = template::render_sandbox(&profile.templates, &s.harness, kind, &vars)
        .map_err(|e| refuse(e.to_string()))?;
    if found.is_some() {
        text = hide_pipes(home, &text).map_err(refuse)?;
    }
    let file = home.sandbox_file(&s.id);
    write_private(&file, &text)
        .map_err(|e| refuse(format!("herd could not write {}: {e}", file.display())))?;
    let file =
        harness::canonical(&file).map_err(|_| refuse("the settings file is not there".into()))?;
    let srt = match found {
        Some((srt, program)) => Some(
            launcher(
                home,
                &s.id,
                manifest.executable(),
                srt,
                file.clone(),
                program,
            )
            .map_err(refuse)?,
        ),
        None => None,
    };
    Ok(Some(Sandbox {
        lane,
        light,
        kept,
        file,
        token,
        srt,
    }))
}

/// The values of a sandbox template's variables for a start in `cwd`.
fn sandbox_vars(home: &herd_protocol::home::Home, cwd: &str) -> BTreeMap<&'static str, String> {
    let canon = |p: &Path| harness::canonical(p).ok();
    // The spool is there before the session needs it, so a rule can name it.
    let _ = std::fs::create_dir_all(home.spool_dir());
    let mut vars: BTreeMap<&str, String> = BTreeMap::new();
    vars.insert("cwd", cwd.to_string());
    vars.insert("git_common_dir", git_common_dir(Path::new(cwd)));
    for (k, v) in [
        ("herd_home", canon(&home.root())),
        ("socket", canon(&home.socket())),
        ("spool_dir", canon(&home.spool_dir())),
    ] {
        if let Some(v) = v {
            vars.insert(k, v);
        }
    }
    vars
}

/// srt's settings `text` with herd's folder of control pipes added to `filesystem.denyRead`
/// and `denyWrite`, whatever the template says: only herd writes to a pipe, and a harness
/// doesn't see one, its own or another session's.
fn hide_pipes(home: &herd_protocol::home::Home, text: &str) -> Result<String, String> {
    let dir = home.sandbox_ctl_dir();
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)))
        .map_err(|e| format!("herd could not make {}: {e}", dir.display()))?;
    let dir = harness::canonical(&dir).map_err(|_| format!("{} is not there", dir.display()))?;
    let mut v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    for key in ["denyRead", "denyWrite"] {
        if let Some(list) = v
            .pointer_mut(&format!("/filesystem/{key}"))
            .and_then(serde_json::Value::as_array_mut)
        {
            list.push(dir.clone().into());
        }
    }
    Ok(format!(
        "{}\n",
        serde_json::to_string_pretty(&v).unwrap_or_default()
    ))
}

/// The first `dir/name` on `path` that is an executable file, `dir` absolute. Links are
/// kept as found: herdr knows a harness by the name it runs under. None when there is none,
/// or when its path holds a control character.
pub(crate) fn on_path(name: &str, path: &OsStr) -> Option<String> {
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .and_then(|p| p.to_str().map(str::to_string))
        .filter(|p| !p.chars().any(char::is_control))
}

/// How a harness without a sandbox of its own starts inside srt (profile.md section 5,
/// "Sandbox"). herdr types the harness's name, so the launcher has that name, in a folder
/// herd puts first on the pane's `PATH`. It runs `srt --settings <file> --control-fd 3 --
/// <harness> <herd's arguments>` with the control pipe open on fd 3. srt gives the harness
/// `/dev/null` in that slot, so nothing inside the sandbox can read or write the channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SrtLaunch {
    /// srt, as found on the pane's `PATH`.
    pub(crate) srt: String,
    /// The settings file.
    pub(crate) settings: String,
    /// The named pipe srt reads policy updates from.
    pub(crate) ctl: String,
    /// The harness, as found on the pane's `PATH`.
    pub(crate) program: String,
    /// The folder that holds the launcher.
    pub(crate) bin: String,
}

impl SrtLaunch {
    /// srt's argv up to the harness's own arguments.
    pub(crate) fn argv(&self) -> Vec<String> {
        [
            self.srt.as_str(),
            "--settings",
            &self.settings,
            "--control-fd",
            "3",
            "--",
            &self.program,
        ]
        .map(str::to_string)
        .to_vec()
    }

    /// The launcher: a shell script that replaces itself with srt.
    pub(crate) fn script(&self) -> String {
        let words: Vec<String> = self.argv().iter().map(|a| sh_quote(a)).collect();
        format!(
            "#!/bin/sh\n# herd's launcher (profile.md section 5, \"Sandbox\"): this harness runs \
             inside srt.\nexec {} \"$@\" 3<>{}\n",
            words.join(" "),
            sh_quote(&self.ctl)
        )
    }

    /// Whether a pane's foreground process is this launch with `args`. srt may run under
    /// its interpreter (`node /path/to/srt ...`), so its path is the first or second word.
    pub(crate) fn matches(&self, argv: &[String], args: &[String]) -> bool {
        let want: Vec<String> = self
            .argv()
            .into_iter()
            .chain(args.iter().cloned())
            .collect();
        (0..=1).any(|i| argv.get(i..) == Some(want.as_slice()))
    }
}

/// `s` as one word for `sh`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Writes the launcher `state/sandbox/<session>.bin/<program>` (mode 0700) and makes the
/// control pipe `state/sandbox/ctl/<session>` (mode 0600), a new one at every start.
fn launcher(
    home: &herd_protocol::home::Home,
    sid: &str,
    executable: &str,
    srt: String,
    settings: String,
    program: String,
) -> Result<SrtLaunch, String> {
    let ctl = home.sandbox_ctl(sid);
    let _ = std::fs::remove_file(&ctl);
    make_fifo(&ctl).map_err(|e| format!("herd could not make {}: {e}", ctl.display()))?;
    let bin = home.sandbox_bin(sid);
    std::fs::create_dir_all(&bin)
        .and_then(|()| std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)))
        .map_err(|e| format!("herd could not make {}: {e}", bin.display()))?;
    let canon =
        |p: &Path| harness::canonical(p).map_err(|_| format!("{} is not there", p.display()));
    let launch = SrtLaunch {
        srt,
        settings,
        ctl: canon(&ctl)?,
        program,
        bin: canon(&bin)?,
    };
    let exe = bin.join(executable);
    write_private(&exe, &launch.script())
        .and_then(|()| std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)))
        .map_err(|e| format!("herd could not write {}: {e}", exe.display()))?;
    Ok(launch)
}

/// A named pipe at `path`, mode 0600, made by the system's `mkfifo` (herd's code has no
/// `unsafe` to call it directly).
fn make_fifo(path: &Path) -> std::io::Result<()> {
    let prog = ["/usr/bin/mkfifo", "/bin/mkfifo"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .ok_or_else(|| std::io::Error::other("there is no mkfifo in /usr/bin or /bin"))?;
    let status = std::process::Command::new(prog)
        .args(["-m", "600", "--"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("mkfifo failed ({status})")))
    }
}

/// The network lists of srt settings that change while a session runs.
const LIVE_LISTS: [&str; 2] = ["allowedDomains", "deniedDomains"];

/// The allowed and denied domains of srt settings, as sets.
type Domains = (BTreeSet<String>, BTreeSet<String>);

fn domains(v: &serde_json::Value) -> Option<Domains> {
    let list = |key: &str| -> Option<BTreeSet<String>> {
        v.pointer(&format!("/network/{key}"))?
            .as_array()?
            .iter()
            .map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    Some((list("allowedDomains")?, list("deniedDomains")?))
}

/// The settings `in_force` with the network lists of `new`, when they only narrow: no
/// allowed domain added and no denied one taken out. None when they are the same, or when
/// anything in them widens.
pub(crate) fn narrowed(
    in_force: &serde_json::Value,
    new: &serde_json::Value,
) -> Option<serde_json::Value> {
    let ((old_allowed, old_denied), (new_allowed, new_denied)) =
        (domains(in_force)?, domains(new)?);
    let narrower = new_allowed.is_subset(&old_allowed) && old_denied.is_subset(&new_denied);
    if !narrower || (new_allowed == old_allowed && new_denied == old_denied) {
        return None;
    }
    let mut out = in_force.clone();
    for key in LIVE_LISTS {
        out["network"][key] = new["network"][key].clone();
    }
    Some(out)
}

/// Writes one line to the control pipe at `ctl` without waiting for a reader: a pipe nobody
/// reads (its srt is gone) is an error.
fn send_line(ctl: &Path, line: &str) -> std::io::Result<()> {
    let is_fifo = {
        use std::os::unix::fs::FileTypeExt;
        std::fs::symlink_metadata(ctl)?.file_type().is_fifo()
    };
    if !is_fifo {
        return Err(std::io::Error::other("not a named pipe"));
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(ctl)?;
    let mut rest = format!("{line}\n").into_bytes();
    let started = Instant::now();
    while !rest.is_empty() {
        match f.write(&rest) {
            Ok(n) => {
                rest.drain(..n);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if started.elapsed() > Duration::from_secs(2) {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl ExecHandle {
    /// Follows the approved profile for the life of the executor: when the sandbox template
    /// of a harness herd starts inside srt changes, each of its running sessions whose lists
    /// the new ones only narrow gets them on its control pipe, and its settings file says so.
    /// srt applies them at the next connection. A change that widens anything, or touches
    /// anything else, reaches new starts only. One notice says what reached whom.
    pub(crate) async fn follow_sandbox_templates(&self) {
        let deps = &self.inner.deps;
        let mut rx = deps.profile.clone();
        let mut seen = srt_templates(&rx.borrow());
        while rx.changed().await.is_ok() {
            if self
                .inner
                .stopping
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return;
            }
            let now = srt_templates(&rx.borrow_and_update());
            for (harness, text) in &now {
                if seen.get(harness).is_some_and(|old| old != text) {
                    self.narrow_running(harness, text).await;
                }
            }
            seen = now;
        }
    }

    /// Sends the network lists of the template `text` of `harness` to each of its running
    /// srt sessions they narrow.
    async fn narrow_running(&self, harness: &str, text: &str) {
        let deps = &self.inner.deps;
        let home = deps.home.clone();
        // The lists name hosts, not paths: render with herd's own folders for every session.
        let root = harness::canonical(&home.root()).unwrap_or_default();
        let one = template::Templates::from_map(
            [(template::sandbox_rel(harness), text.to_string())].into(),
        );
        let Ok(rendered) =
            template::render_sandbox(&one, harness, SandboxKind::Srt, &sandbox_vars(&home, &root))
        else {
            return;
        };
        let Ok(new) = serde_json::from_str::<serde_json::Value>(&rendered) else {
            return;
        };
        let h = harness.to_string();
        let filter = SessionFilter {
            states: vec![SessionState::Starting, SessionState::Live],
            ..SessionFilter::default()
        };
        let Ok(sessions) = deps.store.read(move |v| v.sessions(&filter)).await else {
            return;
        };
        let sids: Vec<String> = sessions
            .into_iter()
            .filter(|s| s.harness == h)
            .map(|s| s.id)
            .collect();
        let (sent, kept) = tokio::task::spawn_blocking(move || {
            let (mut sent, mut kept) = (Vec::new(), Vec::new());
            for sid in sids {
                let (ctl, file) = (home.sandbox_ctl(&sid), home.sandbox_file(&sid));
                let Some(in_force) = std::fs::read_to_string(&file)
                    .ok()
                    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                else {
                    continue;
                };
                if !ctl.exists() {
                    continue;
                }
                match narrowed(&in_force, &new) {
                    Some(next) => {
                        let line = next.to_string();
                        if send_line(&ctl, &line).is_ok() {
                            let pretty = serde_json::to_string_pretty(&next).unwrap_or(line);
                            let _ = write_private(&file, &format!("{pretty}\n"));
                            sent.push(sid);
                        }
                    }
                    None if domains(&in_force) != domains(&new) => kept.push(sid),
                    None => {}
                }
            }
            (sent, kept)
        })
        .await
        .unwrap_or_default();
        let rel = template::sandbox_rel(harness);
        let mut texts = Vec::new();
        if !sent.is_empty() {
            texts.push(format!(
                "the narrower network lists of templates/{rel} reached the running sessions {}",
                sent.join(", ")
            ));
        }
        if !kept.is_empty() {
            texts.push(format!(
                "templates/{rel} widens the network lists, which herd narrows only while a \
                 session runs: the sessions {} keep theirs, new starts get the new ones",
                kept.join(", ")
            ));
        }
        for text in texts {
            let _ = deps
                .store
                .write(Origin::herdd(), move |tx| {
                    tx.append_event(
                        EventDraft::new(EventKind::NoticeRaised)
                            .field("kind", "sandbox")
                            .field("text", text),
                    )
                    .map(drop)
                })
                .await;
        }
    }
}

/// The approved sandbox template of each harness herd starts inside srt, by harness.
fn srt_templates(p: &herd_profile::ActiveProfile) -> BTreeMap<String, String> {
    p.manifests
        .iter()
        .filter(|m| m.sandbox_kind() == SandboxKind::Srt)
        .filter_map(|m| {
            p.templates
                .get(&template::sandbox_rel(&m.id))
                .map(|t| (m.id.clone(), t.to_string()))
        })
        .collect()
}

/// The Git directory the repository at `cwd` shares between its worktrees: `.git` of a
/// checkout, or the common directory a linked worktree's `.git` file leads to. `cwd` itself
/// when it lies in no repository, so a rule that names it gives nothing more away. Reads only
/// `.git` files and directories.
pub(crate) fn git_common_dir(cwd: &Path) -> String {
    let found = cwd.ancestors().find_map(|dir| {
        let dot = dir.join(".git");
        if dot.is_dir() {
            return Some(dot);
        }
        let text = std::fs::read_to_string(&dot).ok()?;
        let gitdir = dir.join(text.trim().strip_prefix("gitdir:")?.trim());
        let common = std::fs::read_to_string(gitdir.join("commondir"))
            .ok()
            .map(|c| gitdir.join(c.trim()));
        Some(common.unwrap_or(gitdir))
    });
    found
        .and_then(|p| harness::canonical(&p).ok())
        .unwrap_or_else(|| cwd.to_string_lossy().into_owned())
}

impl ExecHandle {
    /// The token `source` gives, read now: a variable of herdd's environment, or a program
    /// run as the rule programs' C1 rules say (an absolute path outside `repos_root`,
    /// `worktrees_root` and herd's home), without a shell, for at most 10 seconds. `key` names
    /// the setting in an error, which says what is wrong with the source and never what it
    /// gave. `[sandbox] gh_token` and `[linear] token` are read this way.
    pub async fn read_token(&self, source: TokenSource, key: &str) -> Result<Secret, String> {
        let deps = &self.inner.deps;
        let profile = deps.profile.borrow().clone();
        let roots: Vec<PathBuf> = profile
            .profile
            .as_ref()
            .map(|p| {
                vec![
                    PathBuf::from(&p.paths.repos_root),
                    PathBuf::from(&p.paths.worktrees_root),
                ]
            })
            .unwrap_or_default();
        let home = deps.home.root();
        let path = crate::start::pane_path(&deps.herd_exe, deps.daemon_path.as_ref());
        let key = key.to_string();
        tokio::task::spawn_blocking(move || read_token(&source, &key, &home, &roots, path))
            .await
            .map_err(|e| format!("the token read was lost: {e}"))?
    }
}

/// The token from its source. An error says what is wrong with the source, never what it
/// gave.
fn read_token(
    source: &TokenSource,
    key: &str,
    home: &Path,
    roots: &[PathBuf],
    path: std::ffi::OsString,
) -> Result<Secret, String> {
    match source {
        TokenSource::Env(name) => match std::env::var(name) {
            Ok(v) => one_word(&v).map_err(|why| format!("herdd's {name} {why}")),
            Err(_) => Err(format!(
                "herdd's environment has no {name}, the {key} source"
            )),
        },
        TokenSource::Argv(argv) => {
            let a0 = argv
                .first()
                .ok_or_else(|| format!("the {key} argv is empty"))?;
            if let Some(why) = program_problem(a0, home, roots) {
                return Err(why);
            }
            let out = run_program(argv, home, path)?;
            one_word(&out).map_err(|why| format!("{a0} {why}"))
        }
    }
}

/// A token is one word: no space, no line break, no control character.
fn one_word(text: &str) -> Result<Secret, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("gave no token".into());
    }
    if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("gave more than one word".into());
    }
    Ok(Secret::new(t.to_string()))
}

/// Runs a token program without a shell, in `HERD_HOME`, with only `PATH`, `HOME`, `USER`
/// and `LOGNAME`. Its standard error goes nowhere and its output is returned, never logged.
fn run_program(argv: &[String], home: &Path, path: std::ffi::OsString) -> Result<String, String> {
    let a0 = &argv[0];
    let mut c = std::process::Command::new(a0);
    c.args(&argv[1..])
        .env_clear()
        .env("PATH", path)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    for key in ["HOME", "USER", "LOGNAME"] {
        if let Some(v) = std::env::var_os(key) {
            c.env(key, v);
        }
    }
    let mut child = c.spawn().map_err(|e| format!("{a0} did not start: {e}"))?;
    let pgid = i32::try_from(child.id()).unwrap_or(0);
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut out).take(TOKEN_MAX).read_to_end(&mut buf);
            let _ = std::io::copy(&mut out, &mut std::io::sink());
            let _ = tx.send(buf);
        });
    }
    let started = Instant::now();
    let status = loop {
        if started.elapsed() >= TOKEN_TIMEOUT {
            kill_program(&mut child, pgid);
            let _ = child.wait();
            return Err(format!(
                "{a0} gave no token within {} s",
                TOKEN_TIMEOUT.as_secs()
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                kill_program(&mut child, pgid);
                return Err(format!("waiting for {a0} failed: {e}"));
            }
        }
    };
    if !status.success() {
        let code = status
            .code()
            .map_or_else(|| "on a signal".to_string(), |c| c.to_string());
        return Err(format!("{a0} exited {code}"));
    }
    let out = rx
        .recv_timeout(TOKEN_TIMEOUT.saturating_sub(started.elapsed()))
        .map_err(|_| format!("{a0} kept its output open"))?;
    String::from_utf8(out).map_err(|_| format!("{a0} printed something that is not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_one_word_and_no_debug_shows_it() {
        let t = one_word("  ghs_example123\n").unwrap();
        assert_eq!(t.expose(), "ghs_example123");
        assert_eq!(format!("{t:?}"), "Secret(..)");
        assert!(one_word(" \n").is_err());
        assert!(one_word("two words").is_err());
    }

    #[test]
    fn a_failed_source_says_what_failed_and_never_what_it_gave() {
        let dir = tempfile::tempdir().unwrap();
        let path: std::ffi::OsString = "/usr/bin:/bin".into();
        let run = |argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            read_token(
                &TokenSource::Argv(argv),
                "gh_token",
                dir.path(),
                &[],
                path.clone(),
            )
        };
        assert_eq!(
            run(&["/bin/echo", "ghs_fromprogram"]).unwrap().expose(),
            "ghs_fromprogram"
        );
        let e = run(&["/bin/echo", "ghs_one", "ghs_two"]).unwrap_err();
        assert!(!e.contains("ghs_"), "{e}");
        assert_eq!(e, "/bin/echo gave more than one word");
        let e = run(&["/usr/bin/false"]).unwrap_err();
        assert_eq!(e, "/usr/bin/false exited 1");
        let e = run(&["bin/echo"]).unwrap_err();
        assert!(e.contains("not an absolute path"), "{e}");
        let e = read_token(
            &TokenSource::Env("HERD_N6_NO_SUCH_TOKEN".into()),
            "gh_token",
            dir.path(),
            &[],
            path.clone(),
        )
        .unwrap_err();
        assert_eq!(
            e,
            "herdd's environment has no HERD_N6_NO_SUCH_TOKEN, the gh_token source"
        );
    }

    #[test]
    fn the_git_common_dir_of_a_linked_worktree_is_its_repositorys() {
        let dir = tempfile::tempdir().unwrap();
        let root = harness::canonical(dir.path()).unwrap();
        let repo = Path::new(&root).join("repo");
        let gitdir = repo.join(".git/worktrees/wt1");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(gitdir.join("commondir"), "../..\n").unwrap();
        let wt = Path::new(&root).join("worktrees/wt1");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        let common = format!("{root}/repo/.git");
        assert_eq!(git_common_dir(&wt.join("src")), common);
        assert_eq!(git_common_dir(&repo), common);
        // No repository: the start directory itself.
        let bare = Path::new(&root).join("plain");
        std::fs::create_dir_all(&bare).unwrap();
        assert_eq!(git_common_dir(&bare), bare.to_string_lossy());
    }

    fn launch() -> SrtLaunch {
        SrtLaunch {
            srt: "/opt/bin/srt".into(),
            settings: "/h/state/sandbox/s1.json".into(),
            ctl: "/h/state/sandbox/ctl/s1".into(),
            program: "/opt/it's/codex".into(),
            bin: "/h/state/sandbox/s1.bin".into(),
        }
    }

    #[test]
    fn the_launcher_runs_the_harness_under_srt_with_the_control_pipe_on_fd_3() {
        let script = launch().script();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.ends_with(
            "exec '/opt/bin/srt' '--settings' '/h/state/sandbox/s1.json' '--control-fd' '3' \
             '--' '/opt/it'\\''s/codex' \"$@\" 3<>'/h/state/sandbox/ctl/s1'\n"
        ));
    }

    #[test]
    fn the_pane_runs_the_launch_when_srt_or_its_interpreter_leads() {
        let l = launch();
        let args = vec!["--model".to_string(), "m".to_string()];
        let mut argv = l.argv();
        argv.extend(args.clone());
        assert!(l.matches(&argv, &args));
        let node: Vec<String> = std::iter::once("node".to_string())
            .chain(argv.clone())
            .collect();
        assert!(l.matches(&node, &args));
        assert!(!l.matches(&argv, &["--model".to_string()]));
        let bare = vec!["/opt/it's/codex".to_string(), "--model".into(), "m".into()];
        assert!(!l.matches(&bare, &args));
        let other: Vec<String> = argv
            .iter()
            .map(|a| a.replace("s1.json", "other.json"))
            .collect();
        assert!(!l.matches(&other, &args));
    }

    #[test]
    fn on_path_finds_the_first_executable_and_keeps_links() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("srt"), "not executable").unwrap();
        std::fs::write(b.join("real"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(b.join("real"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(b.join("real"), b.join("srt")).unwrap();
        let path =
            std::env::join_paths(["relative", a.to_str().unwrap(), b.to_str().unwrap()]).unwrap();
        assert_eq!(
            on_path("srt", &path),
            Some(b.join("srt").to_string_lossy().into_owned())
        );
        assert_eq!(on_path("missing", &path), None);
    }

    #[test]
    fn only_narrower_network_lists_reach_a_running_session() {
        let in_force = serde_json::json!({
            "network": {"allowedDomains": ["a.example", "b.example"], "deniedDomains": [],
                        "allowUnixSockets": ["/h/herd.sock"]},
            "filesystem": {"denyRead": [], "allowWrite": ["/w"], "denyWrite": []}
        });
        let with = |allowed: &[&str], denied: &[&str]| {
            let mut v = in_force.clone();
            v["network"]["allowedDomains"] = serde_json::json!(allowed);
            v["network"]["deniedDomains"] = serde_json::json!(denied);
            // What else changed reaches new starts only.
            v["filesystem"]["allowWrite"] = serde_json::json!(["/elsewhere"]);
            v
        };
        let fewer = narrowed(&in_force, &with(&["a.example"], &[])).unwrap();
        assert_eq!(
            fewer["network"]["allowedDomains"],
            serde_json::json!(["a.example"])
        );
        assert_eq!(fewer["filesystem"], in_force["filesystem"]);
        assert_eq!(
            fewer["network"]["allowUnixSockets"],
            serde_json::json!(["/h/herd.sock"])
        );
        let denied = narrowed(
            &in_force,
            &with(&["a.example", "b.example"], &["c.example"]),
        );
        assert_eq!(
            denied.unwrap()["network"]["deniedDomains"],
            serde_json::json!(["c.example"])
        );
        assert!(narrowed(&in_force, &with(&["a.example", "b.example"], &[])).is_none());
        assert!(narrowed(&in_force, &with(&["a.example", "c.example"], &[])).is_none());
        assert!(narrowed(
            &in_force,
            &with(&["a.example", "b.example", "c.example"], &[])
        )
        .is_none());
        let unlisted = serde_json::json!({"network": {}});
        assert!(narrowed(&in_force, &unlisted).is_none());
    }

    #[test]
    fn a_pipe_nobody_reads_takes_no_line() {
        let dir = tempfile::tempdir().unwrap();
        let ctl = dir.path().join("s1.ctl");
        make_fifo(&ctl).unwrap();
        let mode = std::fs::metadata(&ctl).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(send_line(&ctl, "{}").is_err());
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&ctl)
            .unwrap();
        send_line(&ctl, "{\"network\":{}}").unwrap();
        let mut got = String::new();
        (&reader).read_to_string(&mut got).ok();
        assert_eq!(got, "{\"network\":{}}\n");
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "").unwrap();
        assert!(send_line(&plain, "{}").is_err());
    }
}
