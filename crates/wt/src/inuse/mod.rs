//! Who is using a worktree.
//!
//! `gather` does the I/O once per run: the process table, working directories, harness sessions
//! and config files. `holders` is a pure function over that snapshot, so the matching rules are
//! tested without a live machine.

pub mod configrefs;
pub mod panes;
pub mod procs;
pub mod sessions;

use std::collections::HashSet;
use std::path::Path;
use std::time::SystemTime;

use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strength {
    Hard,
    Soft,
}

impl Strength {
    pub fn as_str(self) -> &'static str {
        match self {
            Strength::Hard => "hard",
            Strength::Soft => "soft",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// `cwd`, `process`, `open_file`, `session`, `pane`, `config`, `shell` or `transcript`.
    pub kind: &'static str,
    pub strength: Strength,
    pub label: String,
    pub pid: Option<i32>,
}

impl Holder {
    /// The program's name, for the labels `<name>:<pid>`.
    fn program(&self) -> &str {
        self.label
            .rsplit_once(':')
            .map(|(n, _)| n)
            .unwrap_or(&self.label)
    }

    fn pid_text(&self) -> String {
        self.pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "?".into())
    }

    /// What holds the worktree and what to do about it, in words: one clause.
    pub fn fix(&self) -> String {
        let pid = self.pid_text();
        match self.kind {
            "cwd" => format!(
                "{} (pid {pid}) has its working folder in it: quit it or cd out of it",
                self.program()
            ),
            "open_file" => format!(
                "{} (pid {pid}) has a file in it open: close the file or quit it",
                self.program()
            ),
            "process" if self.strength == Strength::Soft => format!(
                "process {pid} names a folder of the same name on its command line (ps -o command= -p {pid}); see if it is this one"
            ),
            "process" => format!(
                "process {pid} names it on its command line (ps -o command= -p {pid}): stop it"
            ),
            "session" => format!(
                "the live agent session {} (pid {pid}) was started in it: end that session",
                self.label
            ),
            "pane" => format!(
                "the terminal pane {} is in it: close the pane or cd out of it",
                self.label
            ),
            "config" => format!("{} names it: take that line out", self.label),
            "shell" => format!(
                "{} (pid {pid}) sits idle at its prompt in it, and is left in a removed folder: cd out of it",
                self.program()
            ),
            "transcript" => format!(
                "the live session {} mentioned it recently: make sure it is done with it",
                self.label
            ),
            _ => self.label.clone(),
        }
    }
}

/// Every holder's [`Holder::fix`], once each, joined into one sentence.
pub fn fixes(holders: &[&Holder]) -> String {
    let mut out: Vec<String> = Vec::new();
    for h in holders {
        let f = h.fix();
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out.join("; ")
}

/// Names of shells.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "tcsh", "csh", "nu", "xonsh",
];

pub fn is_shell(comm: &str) -> bool {
    let name = comm.trim_start_matches('-');
    let name = name.rsplit('/').next().unwrap_or(name);
    SHELLS.contains(&name)
}

/// The command line of an interactive shell: a shell's name and then only options that give it
/// nothing to run (`-zsh`, `bash --login`, `/bin/zsh -il`). A script or any other word after
/// it, `c` in an option cluster (`-c`, `-lc`) or a long option that names a command or takes a
/// value runs something, or may.
pub fn interactive(command: &str) -> bool {
    let mut words = command.split_whitespace();
    if !words.next().is_some_and(is_shell) {
        return false;
    }
    words.all(|w| match w.strip_prefix("--") {
        Some(long) => !long.is_empty() && !long.contains("command") && !long.contains('='),
        None => w.len() > 1 && (w.starts_with('-') || w.starts_with('+')) && !w.contains('c'),
    })
}

/// A shell at its prompt, waiting for a person: an interactive shell by its command line, with
/// no child process, whose pid is its terminal's foreground process group. At its prompt an
/// interactive shell puts its own group in front; while it runs a job, the job's group is.
/// A shell running a script or a `-c` command, one fed by a pipe, and one with no terminal (an
/// agent's) don't count, even when they wait with no child (`read`).
fn at_prompt(p: &Proc, with_child: &HashSet<i32>) -> bool {
    p.fg && !with_child.contains(&p.pid) && interactive(&p.command)
}

/// A process and a path it holds (working directory or open file). The path is lower-cased.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcPath {
    pub pid: i32,
    pub comm: String,
    pub path: String,
}

/// One line of the process table. The command line is lower-cased.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    /// Its pid is the foreground process group of its terminal: it leads the terminal.
    pub fg: bool,
    pub command: String,
}

/// A live agent session. `text` holds its recent transcript lines, lower-cased.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Session {
    pub label: String,
    pub pid: Option<i32>,
    pub cwd: Option<String>,
    pub sid: Option<String>,
    pub text: String,
}

/// A config file (or the crontab) that may run something from a path. Lower-cased text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigRef {
    pub label: String,
    pub text: String,
}

/// A folder a terminal pane is in, from the optional pane source. The path is lower-cased.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneDir {
    pub label: String,
    pub path: String,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub cwds: Vec<ProcPath>,
    pub open_files: Vec<ProcPath>,
    pub procs: Vec<Proc>,
    pub sessions: Vec<Session>,
    pub pane_dirs: Vec<PaneDir>,
    pub config_refs: Vec<ConfigRef>,
    /// Shells at their prompt ([`at_prompt`]), from the process table. Empty when it could not
    /// be read, so every shell then holds what it is in.
    pub prompt: HashSet<i32>,
    /// Probes that could not be read. Unknown blocks destruction.
    pub unknown: Vec<String>,
    /// Optional sources that failed. They block nothing; the caller shows them as warnings.
    pub notes: Vec<String>,
}

/// Ask the optional pane source. The caller's own pane (`in_use.pane_self_env`) is left out.
fn read_panes(cfg: &Config, source: Option<&dyn panes::PaneSource>, snap: &mut Snapshot) {
    snap.pane_dirs.clear();
    let Some(src) = source else {
        return;
    };
    let name = src.name();
    match src.panes() {
        Ok(list) => {
            for pane in list {
                if cfg.in_use.pane_self.as_deref() == Some(pane.id.as_str()) {
                    continue;
                }
                for dir in pane.cwds {
                    snap.pane_dirs.push(PaneDir {
                        label: format!("{name}:{}", pane.id),
                        path: dir.trim_end_matches('/').to_lowercase(),
                    });
                }
            }
        }
        Err(e) => {
            let why: String = e.chars().take(200).collect();
            snap.notes.push(format!(
                "the pane snapshot is not available ({why}); other in-use checks still ran"
            ));
        }
    }
}

/// Read the process probes again (working directories, command lines, open files, panes) and
/// keep the slower ones (transcripts, config files). `clean --apply` calls this right before
/// each removal.
pub fn refresh_live(cfg: &Config, snap: &mut Snapshot, source: Option<&dyn panes::PaneSource>) {
    let keep_sessions = std::mem::take(&mut snap.sessions);
    let keep_refs = std::mem::take(&mut snap.config_refs);
    let soft_unknown: Vec<String> = snap
        .unknown
        .iter()
        .filter(|u| u.as_str() == "transcripts" || u.as_str() == "process names")
        .cloned()
        .collect();
    let mut fresh = Snapshot::default();
    let me = read_processes(cfg, &mut fresh);
    // A session whose process has gone is no longer live.
    fresh.sessions = keep_sessions
        .into_iter()
        .filter(|s| {
            s.pid
                .map(|p| procs::alive(p) && !me.contains(&p))
                .unwrap_or(true)
        })
        .collect();
    fresh.config_refs = keep_refs;
    fresh.unknown.extend(soft_unknown);
    read_panes(cfg, source, &mut fresh);
    *snap = fresh;
}

/// The process table, working directories and open files. Returns the caller's own ancestry.
///
/// Left out everywhere: that ancestry, and `wt`'s own children. The probes are children of
/// this process; `ps` shows itself, and `lsof` is started after the `ps` table was read, so its
/// parent comes from its own output.
fn read_processes(cfg: &Config, snap: &mut Snapshot) -> HashSet<i32> {
    let own = std::process::id() as i32;
    let mut parents = std::collections::HashMap::new();
    let me: HashSet<i32> = match procs::ps_table() {
        Ok(table) => {
            let me = procs::ancestry(&table, own);
            parents = procs::parent_links(&table);
            let with_child: HashSet<i32> = table.iter().map(|p| p.ppid).collect();
            snap.prompt = table
                .iter()
                .filter(|p| at_prompt(p, &with_child))
                .map(|p| p.pid)
                .collect();
            if cfg.in_use.processes {
                snap.procs = table
                    .into_iter()
                    .filter(|p| !me.contains(&p.pid) && !procs::descends(&parents, p.pid, own))
                    .collect();
            }
            me
        }
        Err(_) => {
            if cfg.in_use.processes {
                snap.unknown.push("processes".to_string());
            }
            HashSet::from([own])
        }
    };
    let mut others = |table: procs::PathTable| -> Vec<ProcPath> {
        parents.extend(table.parents);
        table
            .entries
            .into_iter()
            .filter(|p| !me.contains(&p.pid) && !procs::descends(&parents, p.pid, own))
            .collect()
    };
    if cfg.in_use.cwd {
        match procs::cwd_table() {
            Ok(t) => snap.cwds = others(t),
            Err(_) => snap.unknown.push("cwd".to_string()),
        }
    }
    if cfg.in_use.open_files {
        match procs::files_table() {
            Ok(t) => snap.open_files = others(t),
            Err(_) => snap.unknown.push("open_files".to_string()),
        }
    }
    me
}

/// Read every signal once. The caller's own process ancestry is left out everywhere. `source`
/// is the optional pane source; `wt` works the same without one.
pub fn gather(cfg: &Config, now: SystemTime, source: Option<&dyn panes::PaneSource>) -> Snapshot {
    let mut snap = Snapshot::default();
    let me = read_processes(cfg, &mut snap);
    let wants_names = cfg
        .harness
        .values()
        .any(|h| h.enabled && !h.process_names.is_empty());
    let comms = if wants_names {
        match procs::comm_names() {
            Ok(set) => set,
            Err(_) => {
                snap.unknown.push("process names".to_string());
                HashSet::new()
            }
        }
    } else {
        HashSet::new()
    };
    snap.sessions = sessions::scan(cfg, &comms, &me, now, &mut snap.unknown);
    snap.config_refs = configrefs::scan(cfg);
    read_panes(cfg, source, &mut snap);
    snap
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '_' | '+' | '-')
}

/// The match ends at a path boundary: the end of the text, or a character that cannot continue
/// a file name. A full stop that ends a sentence also counts. This is what keeps `.../foo`
/// from matching `.../foo-2`.
fn right_boundary(text: &str, end: usize) -> bool {
    let mut it = text[end..].chars();
    match it.next() {
        None => true,
        Some('.') => match it.next() {
            None => true,
            Some(n) => !is_name_char(n) && n != '/',
        },
        Some(c) => !is_name_char(c),
    }
}

fn left_boundary(text: &str, start: usize) -> bool {
    text[..start]
        .chars()
        .next_back()
        .map(|c| !is_name_char(c))
        .unwrap_or(true)
}

/// `needle` occurs in `text` with the asked boundaries.
pub fn find_bounded(text: &str, needle: &str, left: bool, right: bool) -> bool {
    if needle.is_empty() {
        return false;
    }
    text.match_indices(needle).any(|(i, _)| {
        (!left || left_boundary(text, i)) && (!right || right_boundary(text, i + needle.len()))
    })
}

/// The lower-cased path plus the short forms of macOS `/private/...` folders.
fn aliases(p: &str) -> Vec<String> {
    let mut v = vec![p.to_string()];
    for pre in ["/private/tmp/", "/private/var/", "/private/etc/"] {
        if p.starts_with(pre) {
            v.push(p["/private".len()..].to_string());
        }
    }
    v
}

fn inside(path: &str, alts: &[String]) -> bool {
    alts.iter()
        .any(|a| path == a || (path.starts_with(a.as_str()) && path[a.len()..].starts_with('/')))
}

/// How free text (a transcript, a command line) names a worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mention {
    None,
    /// By its full path.
    Path,
    /// Only by its folder name, in one of the relative forms `../<name>`, `cd <name>`,
    /// `<name>/` and `/<name>`. Tried only when the name has 10 or more characters. Another
    /// folder of the same name elsewhere on the machine matches too, so this is a weak signal.
    Name,
}

fn mention(text: &str, alts: &[String], name: &str) -> Mention {
    if alts.iter().any(|a| find_bounded(text, a, false, true)) {
        return Mention::Path;
    }
    if name.chars().count() >= 10
        && (find_bounded(text, &format!("../{name}"), false, true)
            || find_bounded(text, &format!("cd {name}"), false, true)
            || find_bounded(text, &format!("{name}/"), true, false)
            || find_bounded(text, &format!("/{name}"), false, true))
    {
        return Mention::Name;
    }
    Mention::None
}

/// Everyone who holds `path`, from the snapshot. Pure.
pub fn holders(path: &Path, snap: &Snapshot) -> Vec<Holder> {
    let p = path.to_string_lossy().to_lowercase();
    let p = p.trim_end_matches('/').to_string();
    let alts = aliases(&p);
    let name = p.rsplit('/').next().unwrap_or("").to_string();
    let mut out: Vec<Holder> = Vec::new();
    let mut push = |h: Holder| {
        if !out.iter().any(|o| o.kind == h.kind && o.label == h.label) {
            out.push(h);
        }
    };
    for e in &snap.cwds {
        if inside(&e.path, &alts) {
            // A shell at its prompt runs nothing there and holds no unsaved work.
            let idle = is_shell(&e.comm) && snap.prompt.contains(&e.pid);
            push(Holder {
                kind: if idle { "shell" } else { "cwd" },
                strength: if idle { Strength::Soft } else { Strength::Hard },
                label: format!("{}:{}", e.comm.trim_start_matches('-'), e.pid),
                pid: Some(e.pid),
            });
        }
    }
    for e in &snap.open_files {
        if inside(&e.path, &alts) {
            push(Holder {
                kind: "open_file",
                strength: Strength::Hard,
                label: format!("{}:{}", e.comm, e.pid),
                pid: Some(e.pid),
            });
        }
    }
    for pr in &snap.procs {
        // A command line that names the path is a hard holder. One that only names a folder of
        // the same name (two repos with the same branch each have one) is a soft one: `clean`
        // keeps the row either way, `rm` warns unless it is strict.
        let strength = match mention(&pr.command, &alts, &name) {
            Mention::None => continue,
            Mention::Path => Strength::Hard,
            Mention::Name => Strength::Soft,
        };
        push(Holder {
            kind: "process",
            strength,
            label: format!("process:{} (parent {})", pr.pid, pr.ppid),
            pid: Some(pr.pid),
        });
    }
    for s in &snap.sessions {
        let cwd_inside = s
            .cwd
            .as_deref()
            .map(|c| inside(&c.to_lowercase(), &alts))
            .unwrap_or(false);
        if cwd_inside {
            push(Holder {
                kind: "session",
                strength: Strength::Hard,
                label: s.label.clone(),
                pid: s.pid,
            });
        } else if mention(&s.text, &alts, &name) != Mention::None
            || s.sid
                .as_deref()
                .map(|id| !id.is_empty() && p.contains(&id.to_lowercase()))
                .unwrap_or(false)
        {
            push(Holder {
                kind: "transcript",
                strength: Strength::Soft,
                label: s.label.clone(),
                pid: s.pid,
            });
        }
    }
    for d in &snap.pane_dirs {
        if inside(&d.path, &alts) {
            push(Holder {
                kind: "pane",
                strength: Strength::Hard,
                label: d.label.clone(),
                pid: None,
            });
        }
    }
    for c in &snap.config_refs {
        if alts.iter().any(|a| find_bounded(&c.text, a, false, true)) {
            push(Holder {
                kind: "config",
                strength: Strength::Hard,
                label: c.label.clone(),
                pid: None,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wt() -> &'static Path {
        Path::new("/home/user/src/worktrees/example-repo/feature-ACME-123")
    }

    fn kinds(h: &[Holder]) -> Vec<&'static str> {
        h.iter().map(|x| x.kind).collect()
    }

    #[test]
    fn boundaries() {
        assert!(find_bounded("cd /w/foo && ls", "/w/foo", false, true));
        assert!(find_bounded("open /w/foo/src/a.rs", "/w/foo", false, true));
        assert!(find_bounded("it is in /w/foo.", "/w/foo", false, true));
        assert!(find_bounded("\"/w/foo\"", "/w/foo", false, true));
        assert!(
            !find_bounded("cd /w/foo-2", "/w/foo", false, true),
            "foo must not match foo-2"
        );
        assert!(!find_bounded("cd /w/foo.bak", "/w/foo", false, true));
        assert!(!find_bounded("cd /w/foobar", "/w/foo", false, true));
        assert!(find_bounded(
            "x/feature-acme-123/y",
            "feature-acme-123/",
            true,
            false
        ));
        assert!(!find_bounded(
            "x/my-feature-acme-123/y",
            "feature-acme-123/",
            true,
            false
        ));
        assert!(!find_bounded("anything", "", false, false));
    }

    #[test]
    fn a_working_directory_inside_is_a_hard_holder() {
        let snap = Snapshot {
            cwds: vec![
                ProcPath {
                    pid: 10,
                    comm: "node".into(),
                    path: "/home/user/src/worktrees/example-repo/feature-acme-123/web".into(),
                },
                ProcPath {
                    pid: 11,
                    comm: "zsh".into(),
                    path: "/home/user/src/worktrees/example-repo/feature-acme-123-2".into(),
                },
                ProcPath {
                    pid: 12,
                    comm: "zsh".into(),
                    path: "/home/user".into(),
                },
            ],
            ..Snapshot::default()
        };
        let h = holders(wt(), &snap);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].label, "node:10");
        assert_eq!(h[0].strength, Strength::Hard);
        assert_eq!(h[0].pid, Some(10));
    }

    /// Only a shell at its prompt is idle: an interactive one by its command line, with no
    /// child, leading its terminal. PR #71 called every shell with no child idle, so a
    /// `bash ./setup.sh` waiting at `read` was only a warning.
    #[test]
    fn a_shell_is_idle_only_at_its_prompt() {
        for c in [
            "-zsh",
            "zsh",
            "/bin/zsh -il",
            "bash --login",
            "-bash --noprofile",
            "fish -l",
        ] {
            assert!(interactive(c), "{c}");
        }
        for c in [
            "bash ./setup.sh",
            "/bin/sh -c read x",
            "zsh -lc make",
            "sh -ec make",
            "fish --command=make",
            "fish --init-command make",
            "bash --rcfile=x",
            "bash --",
            "sh -",
            "node server.js",
            "",
        ] {
            assert!(!interactive(c), "{c}");
        }
        let shell = |pid, fg, command: &str| Proc {
            pid,
            ppid: 1,
            fg,
            command: command.into(),
        };
        let none = HashSet::new();
        assert!(at_prompt(&shell(7, true, "-zsh"), &none));
        // a child runs, no terminal, or a script
        assert!(!at_prompt(&shell(7, true, "-zsh"), &HashSet::from([7])));
        assert!(!at_prompt(&shell(7, false, "-zsh"), &none));
        assert!(!at_prompt(&shell(7, true, "bash ./setup.sh"), &none));
        let dir = "/home/user/src/worktrees/example-repo/feature-acme-123";
        let snap = Snapshot {
            cwds: vec![
                ProcPath {
                    pid: 11,
                    comm: "zsh".into(),
                    path: dir.into(),
                },
                ProcPath {
                    pid: 12,
                    comm: "bash".into(),
                    path: dir.into(),
                },
            ],
            prompt: HashSet::from([11]),
            ..Snapshot::default()
        };
        let h = holders(wt(), &snap);
        assert_eq!(kinds(&h), ["shell", "cwd"]);
        assert_eq!(
            (h[0].strength, h[1].strength),
            (Strength::Soft, Strength::Hard)
        );
    }

    #[test]
    fn every_holder_is_recorded_not_only_the_first() {
        let snap = Snapshot {
            cwds: vec![
                ProcPath {
                    pid: 10,
                    comm: "node".into(),
                    path: "/home/user/src/worktrees/example-repo/feature-acme-123".into(),
                },
                ProcPath {
                    pid: 11,
                    comm: "zsh".into(),
                    path: "/home/user/src/worktrees/example-repo/feature-acme-123".into(),
                },
            ],
            ..Snapshot::default()
        };
        assert_eq!(holders(wt(), &snap).len(), 2);
    }

    #[test]
    fn a_command_line_that_names_the_worktree() {
        let snap = Snapshot {
            procs: vec![
                Proc {
                    pid: 20,
                    ppid: 1,
                    fg: false,
                    command:
                        "node /home/user/src/worktrees/example-repo/feature-acme-123/server.js"
                            .into(),
                },
                Proc {
                    pid: 21,
                    ppid: 1,
                    fg: false,
                    command:
                        "node /home/user/src/worktrees/example-repo/feature-acme-1234/server.js"
                            .into(),
                },
                Proc {
                    pid: 22,
                    ppid: 5,
                    fg: false,
                    command: "zsh -c cd feature-acme-123 && npm run dev".into(),
                },
            ],
            ..Snapshot::default()
        };
        let h = holders(wt(), &snap);
        let labels: Vec<&str> = h.iter().map(|x| x.label.as_str()).collect();
        assert_eq!(labels, ["process:20 (parent 1)", "process:22 (parent 5)"]);
        assert!(h.iter().all(|x| x.kind == "process"));
        // By full path: hard. By folder name only: soft, because a folder of the same name in
        // another repo's worktrees would match as well.
        assert_eq!(h[0].strength, Strength::Hard);
        assert_eq!(h[1].strength, Strength::Soft);
        let elsewhere = Snapshot {
            procs: vec![Proc {
                pid: 30,
                ppid: 1,
                fg: false,
                command: "node /home/user/src/worktrees/other-repo/feature-acme-123/server.js"
                    .into(),
            }],
            ..Snapshot::default()
        };
        let h = holders(wt(), &elsewhere);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].strength, Strength::Soft);
    }

    #[test]
    fn short_folder_names_match_by_full_path_only() {
        let snap = Snapshot {
            procs: vec![Proc {
                pid: 1,
                ppid: 0,
                fg: false,
                command: "sh -c cd fix && ls".into(),
            }],
            ..Snapshot::default()
        };
        assert!(holders(Path::new("/w/app/fix"), &snap).is_empty());
    }

    #[test]
    fn sessions_by_cwd_are_hard_and_by_transcript_are_soft() {
        let snap = Snapshot {
            sessions: vec![
                Session {
                    label: "claude:planner".into(),
                    pid: Some(30),
                    cwd: Some("/home/user/src/worktrees/example-repo/feature-ACME-123".into()),
                    sid: Some("aaaa".into()),
                    text: String::new(),
                },
                Session {
                    label: "claude:other".into(),
                    pid: Some(31),
                    cwd: Some("/home/user/src/example-repo".into()),
                    sid: Some("bbbb".into()),
                    text:
                        "ran git -c /home/user/src/worktrees/example-repo/feature-acme-123 status"
                            .into(),
                },
                Session {
                    label: "codex:12345678".into(),
                    pid: None,
                    cwd: None,
                    sid: None,
                    text: "nothing relevant".into(),
                },
            ],
            ..Snapshot::default()
        };
        let h = holders(wt(), &snap);
        assert_eq!(kinds(&h), ["session", "transcript"]);
        assert_eq!(h[0].strength, Strength::Hard);
        assert_eq!(h[1].strength, Strength::Soft);
    }

    #[test]
    fn a_session_id_in_the_path_counts() {
        let snap = Snapshot {
            sessions: vec![Session {
                label: "claude:x".into(),
                pid: Some(1),
                cwd: None,
                sid: Some("0f0f0f0f-1111".into()),
                text: String::new(),
            }],
            ..Snapshot::default()
        };
        let h = holders(Path::new("/w/app/agent-0F0F0F0F-1111"), &snap);
        assert_eq!(kinds(&h), ["transcript"]);
    }

    #[test]
    fn config_references() {
        let snap = Snapshot {
            config_refs: vec![
                ConfigRef { label: "~/.zshrc".into(), text: "alias x='cd /home/user/src/worktrees/example-repo/feature-acme-123 && make'".into() },
                ConfigRef { label: "crontab".into(), text: "0 * * * * /home/user/src/worktrees/example-repo/feature-acme-123-old/run.sh".into() },
            ],
            ..Snapshot::default()
        };
        let h = holders(wt(), &snap);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].label, "~/.zshrc");
        assert_eq!(h[0].kind, "config");
    }

    #[test]
    fn a_pane_inside_is_a_hard_holder() {
        let snap = Snapshot {
            pane_dirs: vec![
                PaneDir {
                    label: "mux:p1".into(),
                    path: "/home/user/src/worktrees/example-repo/feature-acme-123/web".into(),
                },
                PaneDir {
                    label: "mux:p2".into(),
                    path: "/home/user/src/worktrees/example-repo/feature-acme-1234".into(),
                },
            ],
            ..Snapshot::default()
        };
        let h = holders(wt(), &snap);
        assert_eq!(h.len(), 1);
        assert_eq!((h[0].kind, h[0].label.as_str()), ("pane", "mux:p1"));
        assert_eq!(h[0].strength, Strength::Hard);
    }

    #[test]
    fn private_tmp_alias() {
        let snap = Snapshot {
            procs: vec![Proc {
                pid: 5,
                ppid: 1,
                fg: false,
                command: "tail -f /tmp/scratch/wt-a/log".into(),
            }],
            cwds: vec![ProcPath {
                pid: 6,
                comm: "sh".into(),
                path: "/private/tmp/scratch/wt-a".into(),
            }],
            ..Snapshot::default()
        };
        let h = holders(Path::new("/private/tmp/scratch/wt-a"), &snap);
        assert_eq!(kinds(&h), ["cwd", "process"]);
    }
}
