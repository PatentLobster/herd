//! Rule evaluation. Walks the parsed command, tracks the folder
//! each simple command would run in, unwraps the common wrappers, and applies four rules to
//! every `git` and `gh` invocation it finds. All repository questions go through `RepoProbe`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::config::{Config, Scope};
use crate::git::fsprobe::{plausible_ref_name, Found, Kind, ProbeRefs, RepoProbe};
use crate::git::refs;
use crate::guard::input::CommandInput;
use crate::guard::shell::{self, Conn, Item, Node, Part, Word};
use crate::paths;

pub const DENY_ADD: &str =
    "Worktrees go in {root}/<repo>/<slug>. Create one with `wt new <repo> <branch>` \
(prints the path), or pass a path under {root}/ to git worktree add.";

pub const DENY_SWITCH: &str =
    "{repo} is a parent checkout and stays on {main}. Work on branches in a worktree: \
`wt new {name} <branch>`. If the user asked to have the branch in the parent folder \
(to apply or run it locally), run `wt promote {name} <branch>`; `wt demote {name}` undoes it.";

/// How deep `bash -c` strings and `eval` are followed.
const MAX_SCRIPT_DEPTH: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deny {
    /// `worktree_add`, `worktree_move`, `parent_switch` or `gh_pr_checkout`; `deadline` when
    /// the guard ran out of time (`guard::out_of_time`).
    pub rule: &'static str,
    pub message: String,
    /// Folder name of the repo the rule fired for; empty when there is none.
    pub repo: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evaluation {
    pub deny: Option<Deny>,
    /// Things the reader could not make sense of. The command is allowed; the caller logs them.
    pub notes: Vec<String>,
}

/// The folder a command would run in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Dir {
    Known(PathBuf),
    /// A variable, a substitution, `cd -`: rules that need the folder then allow.
    Unknown,
}

#[derive(Debug, Clone)]
struct Ctx {
    dir: Dir,
    stack: Vec<Dir>,
    /// Shell variables set earlier in the same command list by a literal `NAME=value`.
    /// `None`: set, but to something that is not known here (a substitution, two different
    /// values, `read`, a loop variable). A name that is not in the map comes from the
    /// environment and is not known either.
    vars: HashMap<String, Option<String>>,
}

/// A value that a later unquoted `$NAME` expands to as exactly one word: no blanks, no glob
/// characters. Anything else is kept as "not known".
fn plain_value(v: &str) -> bool {
    !v.is_empty()
        && !v
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '~'))
}

fn is_var_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c == '_' || c.is_ascii_alphabetic())
        .unwrap_or(false)
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

impl Ctx {
    fn at(dir: Dir) -> Ctx {
        Ctx {
            dir,
            stack: Vec::new(),
            vars: HashMap::new(),
        }
    }

    /// Record `NAME=value`. A second, different value makes the name unknown: the two may sit
    /// in the branches of an `if`, and this reader does not follow control flow.
    fn set_var(&mut self, name: &str, value: Option<&str>) {
        let new = value.filter(|v| plain_value(v)).map(String::from);
        let merged = match self.vars.get(name) {
            Some(old) if *old != new => None,
            _ => new,
        };
        self.vars.insert(name.to_string(), merged);
    }
}

/// One word of a simple command after resolving what can be resolved.
#[derive(Debug, Clone)]
struct Arg {
    /// The word's value, when it is known.
    val: Option<String>,
    /// `NAME=value` at the start of the word: the name and the value (when known).
    assign: Option<(String, Option<String>)>,
}

#[derive(Debug, Clone, Default)]
struct GitEnv {
    /// `Some(None)`: set, value not known.
    git_dir: Option<Option<String>>,
    work_tree: Option<Option<String>>,
}

struct Parent {
    top: PathBuf,
    name: String,
}

struct Engine<'a> {
    cfg: &'a Config,
    probe: &'a dyn RepoProbe,
    home: Option<String>,
    deny: Option<Deny>,
    notes: Vec<String>,
}

/// Evaluate one command. `cwd` is the folder from the payload, if it named one.
pub fn evaluate(
    cfg: &Config,
    probe: &dyn RepoProbe,
    command: &CommandInput,
    cwd: Option<&Path>,
) -> Evaluation {
    let mut e = Engine {
        cfg,
        probe,
        home: cfg.home.as_ref().map(|h| h.to_string_lossy().into_owned()),
        deny: None,
        notes: Vec::new(),
    };
    let mut ctx = Ctx::at(match cwd {
        Some(p) if p.is_absolute() => Dir::Known(p.to_path_buf()),
        _ => Dir::Unknown,
    });
    match command {
        CommandInput::Script(s) => match shell::parse(s) {
            Ok(items) => e.walk(&items, &mut ctx, 0),
            // A command that cannot be read is allowed, and logged.
            Err(err) => e.notes.push(format!("cannot read the command: {}", err.0)),
        },
        CommandInput::Argv(argv) => {
            let words: Vec<Word> = argv.iter().map(|a| Word::lit(a)).collect();
            e.simple(&words, &mut ctx, 0);
        }
    }
    Evaluation {
        deny: e.deny,
        notes: e.notes,
    }
}

fn join(base: &Dir, rel: Option<&str>) -> Dir {
    let Some(rel) = rel else {
        return Dir::Unknown;
    };
    let p = Path::new(rel);
    if p.is_absolute() {
        return Dir::Known(paths::lexical(p));
    }
    match base {
        Dir::Known(b) => Dir::Known(paths::lexical(&b.join(p))),
        Dir::Unknown => Dir::Unknown,
    }
}

fn assignment_name(w: &Word) -> Option<String> {
    let Some(Part::Lit(first)) = w.parts.first() else {
        return None;
    };
    let eq = first.find('=')?;
    let name = &first[..eq];
    let mut chars = name.chars();
    let ok = chars
        .next()
        .map(|c| c == '_' || c.is_ascii_alphabetic())
        .unwrap_or(false)
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric());
    ok.then(|| name.to_string())
}

/// `arg` is `full` or a prefix of it that git would accept (at least `min` characters).
fn long_is(arg: &str, full: &str, min: usize) -> bool {
    let name = arg.split('=').next().unwrap_or(arg);
    name.len() >= min && full.starts_with(name)
}

fn looks_hex(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn val(a: Option<&Arg>) -> Option<&str> {
    a.and_then(|a| a.val.as_deref())
}

impl Engine<'_> {
    fn resolve(&self, w: &Word, ctx: &Ctx) -> Option<String> {
        let mut s = String::new();
        for p in &w.parts {
            match p {
                Part::Lit(t) => s.push_str(t),
                Part::Home => s.push_str(self.home.as_deref()?),
                // A variable the command list itself set to a literal.
                Part::Var(n) if ctx.vars.contains_key(n) => {
                    s.push_str(ctx.vars.get(n)?.as_deref()?)
                }
                Part::Var(n) if n == "HOME" => s.push_str(self.home.as_deref()?),
                Part::Var(n) if n == "PWD" => match &ctx.dir {
                    Dir::Known(d) => s.push_str(&d.to_string_lossy()),
                    Dir::Unknown => return None,
                },
                _ => return None,
            }
        }
        Some(s)
    }

    fn arg(&self, w: &Word, ctx: &Ctx) -> Arg {
        let val = self.resolve(w, ctx);
        let assign = assignment_name(w).map(|name| {
            let value = val.as_ref().map(|v| v[name.len() + 1..].to_string());
            (name, value)
        });
        Arg { val, assign }
    }

    fn walk(&mut self, items: &[Item], ctx: &mut Ctx, depth: usize) {
        // The folder before the previous command, when that command was a `cd`.
        let mut prev_cd_from: Option<Dir> = None;
        for item in items {
            if self.deny.is_some() {
                return;
            }
            // `cd x || cmd`: cmd runs only when the cd failed, so it runs in the old folder.
            let or_after_cd = item.conn == Conn::Or && prev_cd_from.is_some();
            // Pipeline members, background lists and the `||` branch do not change the folder
            // of what follows.
            let isolated = item.piped || item.background || or_after_cd;
            let start = match (&prev_cd_from, or_after_cd) {
                (Some(old), true) => old.clone(),
                _ => ctx.dir.clone(),
            };
            prev_cd_from = None;
            let mut local = Ctx {
                dir: start,
                stack: ctx.stack.clone(),
                vars: ctx.vars.clone(),
            };
            match &item.node {
                Node::Sub(inner) => self.walk(inner, &mut local, depth),
                Node::Simple { words, redirs } => {
                    self.substitutions(words, redirs, &local, depth);
                    if self.deny.is_some() {
                        return;
                    }
                    let changed = self.simple(words, &mut local, depth);
                    if changed && !isolated {
                        prev_cd_from = Some(ctx.dir.clone());
                        *ctx = local;
                    }
                }
            }
        }
    }

    /// Commands inside `$(...)`, backticks and process substitutions run too.
    fn substitutions(&mut self, words: &[Word], redirs: &[Word], ctx: &Ctx, depth: usize) {
        for w in words.iter().chain(redirs.iter()) {
            for p in &w.parts {
                if let Part::Subst(inner) = p {
                    let mut sub = ctx.clone();
                    self.walk(inner, &mut sub, depth);
                }
            }
        }
    }

    /// A string that a shell will run: `bash -c '...'`, `eval ...`.
    fn nested(&mut self, script: &str, dir: &Dir, depth: usize) {
        if depth >= MAX_SCRIPT_DEPTH {
            return;
        }
        match shell::parse(script) {
            Ok(items) => {
                let mut ctx = Ctx::at(dir.clone());
                self.walk(&items, &mut ctx, depth + 1);
            }
            Err(err) => self
                .notes
                .push(format!("cannot read a nested command: {}", err.0)),
        }
    }

    /// Look at one simple command. Returns true when it changed `ctx`: the folder, or a
    /// variable.
    fn simple(&mut self, words: &[Word], ctx: &mut Ctx, depth: usize) -> bool {
        // The words are expanded before any assignment on the same line takes effect, as in a
        // shell: `B=x git switch $B` uses the old `B`.
        let args: Vec<Arg> = words.iter().map(|w| self.arg(w, ctx)).collect();
        let mut i = 0usize;
        let mut dir = ctx.dir.clone();
        let mut genv = GitEnv::default();
        loop {
            // Leading NAME=value words. Two of them point git at another repository.
            let first_assign = i;
            while let Some((name, value)) = args.get(i).and_then(|a| a.assign.as_ref()) {
                match name.as_str() {
                    "GIT_DIR" => genv.git_dir = Some(value.clone()),
                    "GIT_WORK_TREE" => genv.work_tree = Some(value.clone()),
                    _ => {}
                }
                i += 1;
            }
            if i == args.len() {
                // Nothing but assignments: they set shell variables for what follows.
                for (name, value) in args[first_assign..]
                    .iter()
                    .filter_map(|a| a.assign.as_ref())
                {
                    ctx.set_var(name, value.as_deref());
                }
                return i > first_assign;
            }
            let Some(first) = val(args.get(i)) else {
                return false;
            };
            // `NAME+=text` appends: the value is no longer the one that was recorded.
            if let Some(n) = first.split_once("+=").map(|(n, _)| n) {
                if is_var_name(n) {
                    ctx.vars.insert(n.to_string(), None);
                    return true;
                }
            }
            let name = first.rsplit('/').next().unwrap_or(first);
            match name {
                // Shell keywords in front of a command.
                "if" | "then" | "else" | "elif" | "do" | "while" | "until" | "!" | "{" => i += 1,
                // `function NAME {`: the body follows the name.
                "function" => {
                    i += 2;
                    if val(args.get(i)) == Some("()") {
                        i += 1;
                    }
                }
                "cd" | "pushd" | "popd" => return self.chdir(name, &args[i + 1..], ctx),
                // Builtins that set variables.
                "export" | "declare" | "typeset" | "local" | "readonly" => {
                    let mut changed = false;
                    for a in &args[i + 1..] {
                        if let Some((name, value)) = &a.assign {
                            ctx.set_var(name, value.as_deref());
                            changed = true;
                        }
                    }
                    return changed;
                }
                // Builtins and keywords that give a variable a value this reader cannot know.
                "read" | "unset" | "for" | "select" | "getopts" | "mapfile" | "readarray"
                | "printf" => {
                    let mut changed = false;
                    let mut after_v = false;
                    for a in &args[i + 1..] {
                        let Some(v) = a.val.as_deref() else { continue };
                        if name == "for" && v == "in" {
                            break;
                        }
                        // `printf` only writes a variable with `-v NAME`.
                        let takes = name != "printf" || after_v;
                        after_v = name == "printf" && v == "-v";
                        if takes && is_var_name(v) {
                            ctx.vars.insert(v.to_string(), None);
                            changed = true;
                        }
                    }
                    return changed;
                }
                // Wrappers that run the rest as a command.
                "command" | "builtin" | "exec" | "nohup" | "noglob" | "nocorrect" | "time"
                | "stdbuf" | "caffeinate" => {
                    i += 1;
                    while let Some(a) = val(args.get(i)) {
                        if name == "command" && (a == "-v" || a == "-V") {
                            return false; // a lookup, not a run
                        }
                        if a == "--" {
                            i += 1;
                            break;
                        }
                        if name == "exec" && a == "-a" {
                            i += 2;
                        } else if a.starts_with('-') && a.len() > 1 {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
                "env" => {
                    i += 1;
                    while let Some(a) = val(args.get(i)) {
                        if a == "-C" || a == "--chdir" {
                            dir = join(&dir, val(args.get(i + 1)));
                            i += 2;
                        } else if let Some(d) = a.strip_prefix("--chdir=") {
                            dir = join(&dir, Some(d));
                            i += 1;
                        } else if a == "-u" || a == "--unset" {
                            i += 2;
                        } else if a == "-S" || a == "--split-string" {
                            return false;
                        } else if a == "--" {
                            i += 1;
                            break;
                        } else if a.starts_with('-') {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
                "sudo" | "doas" => {
                    i += 1;
                    while let Some(a) = val(args.get(i)) {
                        if a == "--" {
                            i += 1;
                            break;
                        }
                        if a == "-D" || a == "--chdir" {
                            dir = join(&dir, val(args.get(i + 1)));
                            i += 2;
                        } else if matches!(
                            a,
                            "-u" | "-g"
                                | "-C"
                                | "-h"
                                | "-p"
                                | "-r"
                                | "-t"
                                | "-T"
                                | "-U"
                                | "--user"
                                | "--group"
                                | "--host"
                                | "--prompt"
                        ) {
                            i += 2;
                        } else if a.starts_with('-') {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
                "nice" | "ionice" => {
                    i += 1;
                    while let Some(a) = val(args.get(i)) {
                        if matches!(a, "-n" | "-c" | "-p") {
                            i += 2;
                        } else if a.starts_with('-') {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
                "timeout" | "gtimeout" => {
                    i += 1;
                    while let Some(a) = val(args.get(i)) {
                        if matches!(a, "-s" | "--signal" | "-k" | "--kill-after") {
                            i += 2;
                        } else if a.starts_with('-') {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    i += 1; // the duration
                }
                "xargs" => {
                    i += 1;
                    while let Some(a) = val(args.get(i)) {
                        if matches!(
                            a,
                            "-I" | "-n"
                                | "-P"
                                | "-L"
                                | "-s"
                                | "-d"
                                | "-E"
                                | "-a"
                                | "-J"
                                | "-R"
                                | "-S"
                        ) {
                            i += 2;
                        } else if a.starts_with('-') {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
                // `find ... -exec CMD ;` runs CMD once per match (also `-execdir`, `-ok`).
                "find" | "gfind" => {
                    let mut j = i + 1;
                    while j < args.len() {
                        let flag = val(args.get(j)).unwrap_or("");
                        j += 1;
                        if !matches!(flag, "-exec" | "-execdir" | "-ok" | "-okdir") {
                            continue;
                        }
                        let end = (j..args.len())
                            .find(|k| matches!(val(args.get(*k)), Some(";" | "+")))
                            .unwrap_or(args.len());
                        // `-execdir` runs in the folder of each match, which is not known.
                        let at = if flag.ends_with("dir") {
                            Dir::Unknown
                        } else {
                            dir.clone()
                        };
                        self.inner(&words[j..end], at, ctx, depth);
                        j = end;
                    }
                    return false;
                }
                // `watch [options] CMD...` hands the joined words to `sh -c`.
                "watch" | "gwatch" => {
                    i += 1;
                    while let Some(a) = val(args.get(i)) {
                        if a == "--" {
                            i += 1;
                            break;
                        }
                        if matches!(a, "-n" | "--interval" | "-d" | "--differences" | "-q") {
                            // `-d` and `-q` take a value only in some versions; the next word
                            // is skipped only when it does not look like a command.
                            let next_is_value = val(args.get(i + 1))
                                .map(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit()))
                                .unwrap_or(false);
                            i += if a == "-n" || a == "--interval" || next_is_value {
                                2
                            } else {
                                1
                            };
                        } else if a.starts_with('-') && a.len() > 1 {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    let rest = &words[i.min(words.len())..];
                    match (rest.len(), val(args.get(i))) {
                        (1, Some(script)) => {
                            let script = script.to_string();
                            self.nested(&script, &dir, depth)
                        }
                        _ => self.inner(rest, dir.clone(), ctx, depth),
                    }
                    return false;
                }
                // `script [options] [file [CMD...]]` (BSD) and `script -c CMD [file]` (Linux).
                "script" => {
                    let mut j = i + 1;
                    while let Some(a) = val(args.get(j)) {
                        if a == "-c" || a == "--command" {
                            if let Some(cmd) = val(args.get(j + 1)) {
                                let cmd = cmd.to_string();
                                self.nested(&cmd, &dir, depth);
                            }
                            return false;
                        }
                        if matches!(
                            a,
                            "-t" | "-F" | "-T" | "-I" | "-O" | "-B" | "-m" | "-E" | "-o"
                        ) {
                            j += 2;
                        } else if a.starts_with('-') && a.len() > 1 {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    // The first word is the typescript file; a command may follow it.
                    if j + 1 < words.len() {
                        self.inner(&words[j + 1..], dir.clone(), ctx, depth);
                    }
                    return false;
                }
                "bash" | "sh" | "zsh" | "dash" | "ksh" => {
                    self.shell_c(&args[i + 1..], &dir, depth);
                    return false;
                }
                "eval" => {
                    let parts: Option<Vec<&str>> =
                        args[i + 1..].iter().map(|a| a.val.as_deref()).collect();
                    if let Some(parts) = parts {
                        self.nested(&parts.join(" "), &dir, depth);
                    }
                    return false;
                }
                "git" => {
                    self.git(&args[i + 1..], &dir, &genv);
                    return false;
                }
                "gh" => {
                    self.gh(&args[i + 1..], &dir);
                    return false;
                }
                _ => return false,
            }
        }
    }

    /// A command that a wrapper runs (`find -exec`, `watch`, `script`): looked at as its own
    /// simple command in `dir`. It cannot change the folder or the variables of what follows.
    fn inner(&mut self, words: &[Word], dir: Dir, ctx: &Ctx, depth: usize) {
        if words.is_empty() || self.deny.is_some() {
            return;
        }
        let mut sub = Ctx {
            dir,
            stack: Vec::new(),
            vars: ctx.vars.clone(),
        };
        self.simple(words, &mut sub, depth);
    }

    /// `cd`, `pushd`, `popd` with a literal path change the folder for what follows.
    fn chdir(&mut self, name: &str, rest: &[Arg], ctx: &mut Ctx) -> bool {
        if name == "popd" {
            ctx.dir = ctx.stack.pop().unwrap_or(Dir::Unknown);
            return true;
        }
        let mut j = 0usize;
        while let Some(a) = val(rest.get(j)) {
            if a == "--" {
                j += 1;
                break;
            }
            if matches!(a, "-L" | "-P" | "-e" | "-@" | "-q" | "-s") {
                j += 1;
            } else {
                break;
            }
        }
        let new = match rest.get(j) {
            None if name == "cd" => match &self.home {
                Some(h) => Dir::Known(PathBuf::from(h)),
                None => Dir::Unknown,
            },
            None => Dir::Unknown, // `pushd` alone swaps the top two folders
            Some(a) => match a.val.as_deref() {
                None | Some("-") => Dir::Unknown,
                Some(t) if t.starts_with('+') || (t.starts_with('-') && t.len() > 1) => {
                    Dir::Unknown
                }
                Some(t) => join(&ctx.dir, Some(t)),
            },
        };
        if name == "pushd" {
            ctx.stack.push(ctx.dir.clone());
        }
        ctx.dir = new;
        true
    }

    /// `bash -c '<script>'` and friends: the string is read as its own command list.
    fn shell_c(&mut self, rest: &[Arg], dir: &Dir, depth: usize) {
        let mut want_script = false;
        let mut j = 0usize;
        while j < rest.len() {
            let Some(a) = rest[j].val.as_deref() else {
                return;
            };
            if a == "--" {
                j += 1;
                break;
            }
            if a.starts_with("--") {
                j += if a == "--rcfile" || a == "--init-file" {
                    2
                } else {
                    1
                };
            } else if (a.starts_with('-') || a.starts_with('+')) && a.len() > 1 {
                let cluster = &a[1..];
                if a.starts_with('-') && cluster.contains('c') {
                    want_script = true;
                }
                j += if cluster.ends_with('o') || cluster.ends_with('O') {
                    2
                } else {
                    1
                };
            } else {
                break;
            }
        }
        if !want_script {
            return; // a script file, or an interactive shell: out of sight
        }
        if let Some(script) = val(rest.get(j)) {
            let script = script.to_string();
            self.nested(&script, dir, depth);
        }
    }

    fn managed_parent(&self, top: &Path) -> Option<Parent> {
        let top = self.probe.canon(top);
        if !self.cfg.is_parent_path(&top) {
            return None;
        }
        let name = top.file_name()?.to_string_lossy().into_owned();
        Some(Parent { top, name })
    }

    fn guard_on(&self, repo_name: &str) -> bool {
        self.cfg
            .repo
            .get(repo_name)
            .map(|r| r.guard)
            .unwrap_or(true)
    }

    /// The repository a git invocation works on: the one named by `--git-dir` or `GIT_DIR` when
    /// that is literal, else the one the folder is in.
    fn repo_for(&self, dir: &Dir, git_dir: &Option<Option<String>>) -> Option<Found> {
        match git_dir {
            Some(None) => None,
            Some(Some(g)) => match join(dir, Some(g)) {
                Dir::Known(p) => self.probe.describe_git_dir(&p),
                Dir::Unknown => None,
            },
            None => match dir {
                Dir::Known(d) if self.probe.exists(d) => self.probe.discover(d),
                _ => None,
            },
        }
    }

    fn git(&mut self, rest: &[Arg], dir: &Dir, env: &GitEnv) {
        let mut dir = dir.clone();
        let mut git_dir = env.git_dir.clone();
        let mut work_tree = env.work_tree.clone();
        let mut j = 0usize;
        while j < rest.len() {
            let Some(a) = rest[j].val.as_deref() else {
                return; // an option or the subcommand, unknown either way
            };
            if !a.starts_with('-') {
                break;
            }
            match a {
                "-C" => {
                    dir = join(&dir, val(rest.get(j + 1)));
                    j += 2;
                }
                "--git-dir" => {
                    git_dir = Some(val(rest.get(j + 1)).map(String::from));
                    j += 2;
                }
                "--work-tree" => {
                    work_tree = Some(val(rest.get(j + 1)).map(String::from));
                    j += 2;
                }
                "-c" | "--namespace" | "--super-prefix" | "--config-env" | "--attr-source" => {
                    j += 2
                }
                "-h" | "--help" | "--version" | "-v" => return,
                _ => {
                    if let Some(v) = a.strip_prefix("--git-dir=") {
                        git_dir = Some(Some(v.to_string()));
                    } else if let Some(v) = a.strip_prefix("--work-tree=") {
                        work_tree = Some(Some(v.to_string()));
                    }
                    j += 1;
                }
            }
        }
        let Some(sub) = val(rest.get(j)) else {
            return;
        };
        let rest = &rest[j + 1..];
        match sub {
            "worktree" => self.git_worktree(rest, &dir, &git_dir),
            "checkout" | "switch" => self.git_switch(sub, rest, &dir, &git_dir, &work_tree),
            _ => {}
        }
    }

    /// `git worktree add|move` with a destination outside the worktrees root.
    fn git_worktree(&mut self, rest: &[Arg], dir: &Dir, git_dir: &Option<Option<String>>) {
        let Some(action) = val(rest.first()) else {
            return;
        };
        let (want, rule) = match action {
            "add" if self.cfg.guard.block_worktree_add => (0usize, "worktree_add"),
            "move" if self.cfg.guard.block_worktree_move => (1usize, "worktree_move"),
            _ => return,
        };
        let mut pos: Vec<&Arg> = Vec::new();
        let mut opts_done = false;
        let mut k = 1usize;
        while k < rest.len() {
            let a = &rest[k];
            match a.val.as_deref() {
                Some("--") if !opts_done => opts_done = true,
                // `--orphan` takes no value in current git.
                Some("-b" | "-B" | "--reason") if !opts_done && action == "add" => k += 1,
                Some(s) if !opts_done && s.starts_with('-') && s.len() > 1 => {}
                _ => pos.push(a),
            }
            k += 1;
        }
        let Some(dest) = pos.get(want).and_then(|a| a.val.as_deref()) else {
            return; // no destination, or one that is not literal
        };
        let Dir::Known(abs) = join(dir, Some(dest)) else {
            return; // a relative destination and no known folder
        };
        let parent = self
            .repo_for(dir, git_dir)
            .and_then(|f| f.parent_top())
            .and_then(|t| self.managed_parent(&t));
        match (&parent, self.cfg.guard.scope) {
            (None, Scope::Managed) => return,
            (Some(p), _) if !self.guard_on(&p.name) => return,
            _ => {}
        }
        let Some(root) = self.cfg.worktrees.as_deref() else {
            return;
        };
        let fold = self.cfg.fold_case;
        let dest = self.probe.canon(&abs);
        if paths::under(&dest, root, fold) && !paths::same(&dest, root, fold) {
            return;
        }
        if let Some(p) = &parent {
            let extra = self.cfg.extra_dirs_of(&p.name, &p.top);
            if extra
                .iter()
                .any(|d| paths::under(&dest, d, fold) && !paths::same(&dest, d, fold))
            {
                return;
            }
        }
        let template = self
            .cfg
            .guard
            .msg_worktree_add
            .as_deref()
            .unwrap_or(DENY_ADD);
        self.deny = Some(Deny {
            rule,
            message: template.replace("{root}", &paths::tilde(root, self.cfg.home.as_deref())),
            repo: parent.map(|p| p.name).unwrap_or_default(),
        });
    }

    fn deny_parent(&mut self, rule: &'static str, parent: &Parent, main: &str) {
        let template = self
            .cfg
            .guard
            .msg_parent_switch
            .as_deref()
            .unwrap_or(DENY_SWITCH);
        self.deny = Some(Deny {
            rule,
            message: template
                .replace(
                    "{repo}",
                    &paths::tilde(&parent.top, self.cfg.home.as_deref()),
                )
                .replace("{main}", main)
                .replace("{name}", &parent.name),
            repo: parent.name.clone(),
        });
    }

    fn default_branch(&self, found: &Found, parent: &Parent) -> String {
        refs::default_branch(
            self.cfg,
            &parent.name,
            &ProbeRefs {
                probe: self.probe,
                found,
            },
        )
    }

    /// `git checkout` / `git switch` that would move a parent off its branch.
    fn git_switch(
        &mut self,
        sub: &str,
        rest: &[Arg],
        dir: &Dir,
        git_dir: &Option<Option<String>>,
        work_tree: &Option<Option<String>>,
    ) {
        if !self.cfg.guard.block_parent_switch {
            return;
        }
        let Some(found) = self.repo_for(dir, git_dir) else {
            return;
        };
        if found.kind != Kind::Main {
            return; // a linked worktree or a submodule is never a parent
        }
        let Some(parent) = found.top.as_deref().and_then(|t| self.managed_parent(t)) else {
            return;
        };
        if !self.guard_on(&parent.name) {
            return;
        }

        let checkout = sub == "checkout";
        let mut creating = false;
        let mut file_mode = false;
        let mut pos: Vec<Option<&str>> = Vec::new();
        // Number of words after a `--`, when there is one.
        let mut after: Option<usize> = None;
        let mut k = 0usize;
        while k < rest.len() {
            let Some(a) = rest[k].val.as_deref() else {
                pos.push(None);
                k += 1;
                continue;
            };
            if a == "--" {
                let tail = &rest[k + 1..];
                after = Some(tail.len());
                if !checkout {
                    pos.extend(tail.iter().map(|x| x.val.as_deref()));
                }
                break;
            }
            if a == "-" || !a.starts_with('-') {
                pos.push(Some(a));
            } else if a.starts_with("--") {
                if long_is(a, "--detach", 4)
                    || long_is(a, "--create", 4)
                    || long_is(a, "--force-create", 9)
                    || long_is(a, "--orphan", 4)
                    || long_is(a, "--track", 4)
                {
                    creating = true;
                } else if checkout
                    && (long_is(a, "--patch", 5)
                        || long_is(a, "--ours", 4)
                        || long_is(a, "--theirs", 4)
                        || long_is(a, "--pathspec-from-file", 6)
                        || long_is(a, "--overlay", 4)
                        || long_is(a, "--no-overlay", 7))
                {
                    file_mode = true;
                } else if a == "--conflict" {
                    k += 1; // its value
                }
            } else {
                // A cluster of short options. `-b`, `-B` (checkout) and `-c`, `-C` (switch) take
                // the rest of the cluster or the next word as the new branch name.
                for ch in a[1..].chars() {
                    match (checkout, ch) {
                        (true, 'b' | 'B') | (false, 'c' | 'C') => {
                            creating = true;
                            break;
                        }
                        (_, 'd' | 't') => creating = true,
                        (true, 'p') => file_mode = true,
                        _ => {}
                    }
                }
            }
            k += 1;
        }

        if checkout && (file_mode || after.map(|n| n > 0).unwrap_or(false)) {
            return; // paths are being checked out, not a branch
        }
        let main = self.default_branch(&found, &parent);
        if creating {
            self.deny_parent("parent_switch", &parent, &main);
            return;
        }
        let Some(Some(target)) = pos.first().copied() else {
            return; // no argument, or one that is not literal
        };
        if checkout && after.is_none() {
            if pos.len() >= 2 {
                return; // `git checkout <tree> <path>...` never switches the branch
            }
            let base = match work_tree {
                Some(Some(w)) => join(dir, Some(w)),
                Some(None) => Dir::Unknown,
                None => dir.clone(),
            };
            let is_path = match join(&base, Some(target)) {
                Dir::Known(p) => self.probe.exists(&p),
                Dir::Unknown => false,
            };
            if target == "." || is_path {
                return;
            }
        }
        if target == "HEAD" || target == "@" {
            return; // stays on the current branch
        }
        let remote_prefix = format!("{}/", self.cfg.remote);
        let protected = self.cfg.is_protected(target, &main)
            || target
                .strip_prefix(&remote_prefix)
                .map(|b| self.cfg.is_protected(b, &main))
                .unwrap_or(false);
        if protected {
            return;
        }
        if self.is_ref(&found, target) {
            self.deny_parent("parent_switch", &parent, &main);
        }
        // Not a ref: a file checkout, or a command git will refuse.
    }

    /// A name git would resolve: a branch, a remote branch, a tag, a remote.
    fn named(&self, f: &Found, n: &str) -> bool {
        if n == "HEAD" || n == "@" {
            return true;
        }
        if matches!(
            n,
            "FETCH_HEAD" | "ORIG_HEAD" | "MERGE_HEAD" | "CHERRY_PICK_HEAD" | "REVERT_HEAD"
        ) {
            return self.probe.pseudo_ref(f, n);
        }
        if !plausible_ref_name(n) {
            return false;
        }
        if n.starts_with("refs/") && self.probe.ref_exists(f, n) {
            return true;
        }
        ["refs/", "refs/tags/", "refs/heads/", "refs/remotes/"]
            .iter()
            .any(|p| self.probe.ref_exists(f, &format!("{p}{n}")))
            || self.probe.ref_exists(f, &format!("refs/remotes/{n}/HEAD"))
    }

    /// "Is this word a ref", answered from files.
    fn is_ref(&self, f: &Found, t: &str) -> bool {
        if t == "-" {
            return true; // the previous branch
        }
        if t.contains(':') {
            return false; // <rev>:<path> and pathspec magic are not commits
        }
        // Revision suffixes: name~2, name^, name@{1}, @{-1}, @{u}.
        let cut = [t.find('~'), t.find('^'), t.find("@{")]
            .into_iter()
            .flatten()
            .min();
        let base = match cut {
            Some(i) => &t[..i],
            None => t,
        };
        if base.is_empty() {
            return t.starts_with("@{");
        }
        if let Some((a, b)) = base.split_once("...") {
            return (!a.is_empty() || !b.is_empty())
                && (a.is_empty() || self.named(f, a))
                && (b.is_empty() || self.named(f, b));
        }
        if self.named(f, base) || looks_hex(base) {
            return true;
        }
        // `git checkout name` creates a tracking branch when one remote has `name`.
        cut.is_none()
            && plausible_ref_name(t)
            && self
                .probe
                .remote_names(f)
                .iter()
                .any(|r| self.probe.ref_exists(f, &format!("refs/remotes/{r}/{t}")))
    }

    /// `gh pr checkout` (and the built-in alias `gh co`) inside a parent.
    fn gh(&mut self, rest: &[Arg], dir: &Dir) {
        if !self.cfg.guard.block_gh_pr_checkout {
            return;
        }
        // `gh pr checkout --help` prints the help and checks nothing out.
        if rest
            .iter()
            .any(|a| matches!(a.val.as_deref(), Some("--help" | "-h")))
        {
            return;
        }
        let mut words = rest
            .iter()
            .map(|a| a.val.as_deref())
            .skip_while(|a| a.map(|s| s.starts_with('-')).unwrap_or(false));
        let is_checkout = match words.next().flatten() {
            Some("co") => true,
            Some("pr") => matches!(
                words
                    .find(|a| a.map(|s| !s.starts_with('-')).unwrap_or(true))
                    .flatten(),
                Some("checkout" | "co")
            ),
            _ => false,
        };
        if !is_checkout {
            return;
        }
        let Some(found) = self.repo_for(dir, &None) else {
            return;
        };
        if found.kind != Kind::Main {
            return;
        }
        let Some(parent) = found.top.as_deref().and_then(|t| self.managed_parent(t)) else {
            return;
        };
        if !self.guard_on(&parent.name) {
            return;
        }
        let main = self.default_branch(&found, &parent);
        self.deny_parent("gh_pr_checkout", &parent, &main);
    }
}
