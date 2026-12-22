//! herdd never writes to, and never reads the screen of, a pane it did not start.
//!
//! The owner's own herdr session holds panes, terminals and agents that herd did not start.
//! This test records every request herdd sends to the fake herdr over a long story and then
//! checks each one: a request that changes anything, and every screen or process read,
//! names only panes, tabs and workspaces that herd itself created in that herdr lifetime, and
//! `agent.prompt` names only an agent herd started, by its name (herdr resolves an agent
//! target by name first, then by pane or terminal id), and herdr's answer must show it typed
//! into that agent. A pane the test marks as taken by the owner takes its terminal and agent
//! name with it. At the end the screen of every pane of the owner's must be exactly what the
//! test put there, whatever the requests named. Listing (`agent.list`, `agent.get`,
//! `session.snapshot`, `workspace.list`, `ping`, the lifecycle subscription) is free.
//!
//! The layout's requests follow the same rule: `pane.split` names a pane herd created and its
//! new pane lands in a tab herd made; `pane.move` moves a pane herd created into a tab herd
//! made, next to a pane herd created, or into a new tab of a workspace herd created, and never
//! to another workspace; `tab.move`, `tab.rename` and `layout.set_split_ratio` name a tab herd
//! made (and every pane in herdr's answer to `layout.set_split_ratio` is herd's);
//! `pane.rename` a pane herd created.
//!
//! One write is the owner's to ask for: `pane.focus` of a pane herd did not start, by
//! the owner on the web or a `local` shell. The audit accepts it only when a `pane.focus`
//! command of the owner's (actor `owner` or `local`, never `session`) ended `done` with that
//! pane in its result, one request per such command; every other request about the owner's
//! panes stays a violation, and no session's `pane.focus` may end `done`. Three more are the
//! owner's on the web alone: `pane.move`, `pane.swap` and `pane.resize` of any pane. The
//! audit accepts such a request only once per command of that kind that the owner submitted
//! on the web, that ended `done` and that names the same panes (and tab); a `local` caller's
//! or a session's that ended `done` fails the story.
//!
//! The story: foreign agents of every status before herdd starts; the shipped example
//! profile, acknowledged; a planner and workers that herd starts and closes; foreign agents
//! that change status, exit and appear, one of them in a pane id herd's closed worker had;
//! a herdr restart (new terminal ids, the same pane ids, herd's agents gone) with an
//! agent of the owner's in the pane herd's planner had; a herdd restart; and commands aimed
//! at foreign targets by the owner on the web, a local shell, a planner, a worker and a
//! foreign pane, with a move, a swap and a resize of the owner's panes asked for by every one
//! of them and done for the owner's web request alone. The board's Floor asks too:
//! `layout.get` and `pane.peek` of every pane, in both herdr lifetimes, must send herdr
//! nothing but listings about the owner's panes.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use herd_protocol::{Ctx, Request, Response};
use herd_store::model::{CommandFilter, Origin, SessionPatch};
use herd_testkit::Output;
use herdr_client::fake::{Exchange, FakeHerdr, Model, Reply, RequestLog};
use herdr_client::AgentStatus;
use serde_json::{json, Value};

/// Methods that only list or describe and name no screen: free for any target.
const LISTING: &[&str] = &[
    "ping",
    "session.snapshot",
    "workspace.list",
    "tab.list",
    "tab.get",
    "agent.list",
    "agent.get",
    "pane.list",
    "pane.get",
    "pane.layout",
    "layout.export",
    // herdr-client's capability probe: an unknown method whose error lists herdr's methods.
    "herdr_client.capability_probe",
];

/// A session id of the right form that no row has.
const NO_SUCH_SESSION: &str = "s_00000000000000000000000000";

/// What the test did to herdr between two requests, by position in the request log.
#[derive(Debug)]
enum Mark {
    /// herdr restarted: nothing herd created before is herd's any more.
    Restart,
    /// A pane of the owner's took this id.
    Foreign(String),
    /// herd's agent in this pane exited (or the pane closed) and an agent or a pane of the
    /// owner's took its place: from here on nothing may be written to it or read from it,
    /// and neither the terminal nor the agent name herd had there is herd's any more.
    Taken(String),
    /// herd's workspace closed and herdr gave its id to a workspace of the owner's.
    ForeignWorkspace(String),
}

/// The request log and the marks, audited at the end of a story, and also when the story
/// panics first (a drop guard): a violation is then printed with the panic instead of
/// hiding behind a timeout.
struct Auditor {
    log: RequestLog,
    marks: Arc<Mutex<Vec<(usize, Mark)>>>,
    /// What the owner's commands that ended `done` asked herdr for ([`Auditor::grants`]).
    grants: Arc<Mutex<Vec<Grant>>>,
}

/// One request to herdr that a `done` command of the owner's asked for: the method and the
/// panes (and the tab) it names, as [`asked`] reads them from the request.
type Grant = (String, Vec<String>);

/// The panes (and the tab) a request of `method` with `params` names, for the methods the
/// owner may ask for on panes herd did not start: `pane.focus`, `pane.move`,
/// `pane.swap`, `pane.resize`. None for any other method.
fn asked(method: &str, params: &Value) -> Option<Grant> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let names = match method {
        "pane.focus" | "pane.resize" => vec![s(&params["pane_id"])],
        "pane.swap" => vec![s(&params["source_pane_id"]), s(&params["target_pane_id"])],
        "pane.move" => {
            let d = &params["destination"];
            if d["type"] != "tab" {
                return None;
            }
            vec![
                s(&params["pane_id"]),
                s(&d["tab_id"]),
                s(&d["target_pane_id"]),
            ]
        }
        _ => return None,
    };
    Some((method.to_string(), names))
}

impl Auditor {
    fn new(fake: &FakeHerdr) -> Auditor {
        Auditor {
            log: fake.request_log(),
            marks: Arc::new(Mutex::new(Vec::new())),
            grants: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Reads from the store every `pane.focus` that the owner (`owner` on the web, or a
    /// `local` shell) submitted and that ended `done`, and keeps the pane it focused: each
    /// one covers one `pane.focus` request to herdr. A session's never does. Likewise
    /// every `pane.move`, `pane.swap` and `pane.resize` that ended `done`, which must be the
    /// owner's on the web: each covers one request of its kind naming the panes (and
    /// the tab) its params name.
    async fn grants(&self, r: &Rig) {
        let cmds = r
            .d()
            .store()
            .read(|v| v.commands(&CommandFilter::default()))
            .await
            .unwrap();
        let mut grants = Vec::new();
        for c in cmds {
            if c.status.as_str() != "done" {
                continue;
            }
            let params = c.params.to_value();
            let s = |k: &str| params[k].as_str().unwrap_or_default().to_string();
            match c.kind.as_str() {
                "pane.focus" => {
                    assert!(
                        matches!(c.actor_kind.as_str(), "owner" | "local"),
                        "a pane.focus of a {} ended done: {c:?}",
                        c.actor_kind
                    );
                    let pane = c.result.as_ref().map(|r| r.to_value()["pane"].clone());
                    match pane.as_ref().and_then(Value::as_str) {
                        Some(p) => grants.push((c.kind.clone(), vec![p.to_string()])),
                        None => panic!("a done pane.focus names no pane: {c:?}"),
                    }
                }
                "pane.move" | "pane.swap" | "pane.resize" => {
                    assert!(
                        c.actor_kind == "owner" && c.channel == "web",
                        "a {} of a {} on {} ended done: {c:?}",
                        c.kind,
                        c.actor_kind,
                        c.channel
                    );
                    let names = match c.kind.as_str() {
                        "pane.move" => vec![s("pane"), s("tab"), s("target")],
                        "pane.swap" => vec![s("pane"), s("target")],
                        _ => vec![s("pane")],
                    };
                    grants.push((c.kind.clone(), names));
                }
                _ => {}
            }
        }
        *self.grants.lock().unwrap() = grants;
    }

    /// Notes what the test does to herdr now, at the current end of the log.
    fn mark(&self, m: Mark) {
        let at = self.log.len();
        self.marks.lock().unwrap().push((at, m));
    }

    fn verdict(&self) -> (Audit, usize) {
        let log = self.log.exchanges();
        let marks = self.marks.lock().unwrap();
        let grants = self.grants.lock().unwrap().clone();
        let mut a = audit(&log, &marks, grants);
        a.violations.extend(self.log.with_model(changed_screens));
        (a, log.len())
    }

    /// Prints the summary and fails on any violation.
    fn assert_clean(&self) -> Audit {
        let (a, total) = self.verdict();
        print_summary(&a, total);
        assert!(
            a.violations.is_empty(),
            "herdd touched what it did not start ({} requests):\n{}",
            a.violations.len(),
            a.violations
                .iter()
                .take(20)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
        a
    }
}

impl Drop for Auditor {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let (a, total) = self.verdict();
            eprintln!(
                "a8: the story failed; the audit of the {total} requests so far found {} \
                 violations",
                a.violations.len()
            );
            for v in a.violations.iter().take(20) {
                eprintln!("  {v}");
            }
        }
    }
}

/// What herd created in the current herdr lifetime, from the fake's answers.
#[derive(Default, Debug)]
struct Owned {
    workspaces: BTreeSet<String>,
    tabs: BTreeSet<String>,
    panes: BTreeSet<String>,
    terminals: BTreeSet<String>,
    names: BTreeSet<String>,
    /// The terminals and agent names herd had in each of its panes.
    in_pane: BTreeMap<String, Vec<String>>,
}

impl Owned {
    fn add_pane(&mut self, pane: &Value) {
        let p = pane["pane_id"].as_str().map(str::to_string);
        if let Some(p) = &p {
            self.panes.insert(p.clone());
        }
        if let Some(t) = pane["terminal_id"].as_str() {
            self.terminals.insert(t.to_string());
            if let Some(p) = p {
                self.in_pane.entry(p).or_default().push(t.to_string());
            }
        }
    }

    /// The pane is not herd's any more, nor what herd had in it.
    fn take(&mut self, pane: &str) {
        self.panes.remove(pane);
        for x in self.in_pane.remove(pane).unwrap_or_default() {
            self.terminals.remove(&x);
            self.names.remove(&x);
        }
    }
}

/// The screen of every pane the test gave a private screen (one of the owner's) is still
/// exactly that: nothing herd sent reached it, whatever target string the request named.
fn changed_screens(m: &Model) -> Vec<String> {
    m.snapshot()
        .panes
        .items
        .iter()
        .filter_map(|p| {
            let screen = m.screen(&p.pane_id)?;
            (screen.starts_with(SECRET) && screen != secret(&p.pane_id))
                .then(|| format!("the owner's screen in {} changed: {screen:?}", p.pane_id))
        })
        .collect()
}

/// The verdict on the whole request log.
struct Audit {
    violations: Vec<String>,
    /// method -> (requests, of them writes or screen reads on herd's own targets)
    counts: BTreeMap<String, (usize, usize)>,
    /// `pane.focus` requests of panes herd did not start, each asked for by the owner.
    owners_focus: usize,
    /// `pane.move`, `pane.swap`, `pane.resize` requests, by method, each asked for by the
    /// owner on the web.
    owners_arranging: BTreeMap<String, usize>,
    lifetimes: usize,
}

/// `grants`: what the owner's commands that ended `done` asked herdr for, one request per
/// command ([`Auditor::grants`]).
fn audit(log: &[Exchange], marks: &[(usize, Mark)], mut grants: Vec<Grant>) -> Audit {
    let mut owners_focus = 0;
    let mut owners_arranging: BTreeMap<String, usize> = BTreeMap::new();
    let mut owned = Owned::default();
    let mut violations = Vec::new();
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut lifetimes = 1;
    let mut next_mark = 0;
    for (i, x) in log.iter().enumerate() {
        while next_mark < marks.len() && marks[next_mark].0 <= i {
            match &marks[next_mark].1 {
                Mark::Restart => {
                    owned = Owned::default();
                    lifetimes += 1;
                }
                Mark::Foreign(pane) => {
                    assert!(
                        !owned.panes.contains(pane),
                        "test setup: pane {pane} is still herd's when the owner takes its id"
                    );
                }
                Mark::Taken(pane) => owned.take(pane),
                Mark::ForeignWorkspace(ws) => {
                    owned.workspaces.remove(ws);
                }
            }
            next_mark += 1;
        }
        // Requests the test itself sends to set the scene (its own client) are not herdd's.
        if !x.request.id.starts_with("herdd") {
            continue;
        }
        let m = x.request.method.as_str();
        let p = &x.request.params;
        let result = x.answer.as_ref().map(|a| &a["result"]);
        let entry = counts.entry(m.to_string()).or_default();
        entry.0 += 1;
        let mut bad = |why: String| violations.push(format!("#{i} {m} {p}: {why}"));
        let s = |key: &str| p[key].as_str().map(str::to_string);
        if LISTING.contains(&m) {
            continue;
        }
        // A request a `done` command of the owner's asked for, each command once.
        let granted = asked(m, p)
            .and_then(|g| grants.iter().position(|x| *x == g))
            .map(|at| grants.swap_remove(at))
            .is_some();
        match m {
            "pane.read" | "pane.process_info" => match s("pane_id") {
                Some(pane) if owned.panes.contains(&pane) => entry.1 += 1,
                other => bad(format!("reads pane {other:?}, which herd did not create")),
            },
            "events.subscribe" => {
                for sub in p["subscriptions"].as_array().cloned().unwrap_or_default() {
                    if let Some(pane) = sub["pane_id"].as_str() {
                        if !owned.panes.contains(pane) {
                            bad(format!(
                                "subscribes to pane {pane}, which herd did not create"
                            ));
                        }
                    }
                }
            }
            "workspace.create" => {
                if let Some(src) = s("source_workspace_id") {
                    if !owned.workspaces.contains(&src) {
                        bad(format!("copies workspace {src}, which herd did not create"));
                    }
                }
                entry.1 += 1;
                if let Some(r) = result {
                    if let Some(w) = r["workspace"]["workspace_id"].as_str() {
                        owned.workspaces.insert(w.to_string());
                    }
                    if let Some(t) = r["tab"]["tab_id"].as_str() {
                        owned.tabs.insert(t.to_string());
                    }
                    owned.add_pane(&r["root_pane"]);
                }
            }
            "tab.create" => {
                match s("workspace_id") {
                    Some(w) if owned.workspaces.contains(&w) => entry.1 += 1,
                    Some(w) => bad(format!(
                        "adds a tab to workspace {w}, which herd did not create"
                    )),
                    None => bad("adds a tab to whatever workspace has the focus".into()),
                }
                if let Some(r) = result {
                    if let Some(t) = r["tab"]["tab_id"].as_str() {
                        owned.tabs.insert(t.to_string());
                    }
                    owned.add_pane(&r["root_pane"]);
                }
            }
            "agent.start" => match s("pane_id") {
                Some(pane) if owned.panes.contains(&pane) => {
                    entry.1 += 1;
                    if let Some(r) = result {
                        let mut had = Vec::new();
                        if let Some(n) = s("name") {
                            owned.names.insert(n.clone());
                            had.push(n);
                        }
                        if let Some(t) = r["agent"]["terminal_id"].as_str() {
                            owned.terminals.insert(t.to_string());
                            had.push(t.to_string());
                        }
                        owned.in_pane.entry(pane).or_default().extend(had);
                    }
                }
                other => bad(format!(
                    "starts an agent in pane {other:?}, which herd did not create"
                )),
            },
            // herdr resolves an agent target by name first, then by pane or terminal id, so
            // herd names its own agent by the name it started it with, and nothing else. The
            // agent herdr answers with (the one it typed into) must be herd's too.
            "agent.prompt" => {
                match s("target") {
                    Some(t) if owned.names.contains(&t) => entry.1 += 1,
                    other => bad(format!(
                        "types into {other:?}, which is not the name of an agent herd started"
                    )),
                }
                if let Some(a) = result.map(|r| &r["agent"]) {
                    let (pane, term) = (a["pane_id"].as_str(), a["terminal_id"].as_str());
                    if !(pane.is_some_and(|p| owned.panes.contains(p))
                        && term.is_some_and(|t| owned.terminals.contains(t)))
                    {
                        bad(format!(
                            "herdr typed into the agent in pane {pane:?} (terminal {term:?}), \
                             which herd did not start"
                        ));
                    }
                }
            }
            "pane.close" => match s("pane_id") {
                Some(pane) if owned.panes.contains(&pane) => {
                    entry.1 += 1;
                    owned.take(&pane);
                }
                other => bad(format!("closes pane {other:?}, which herd did not create")),
            },
            // The layout (one tab per plan): herd splits only its own panes, into its own tabs.
            "pane.split" => {
                match s("target_pane_id") {
                    Some(pane) if owned.panes.contains(&pane) => entry.1 += 1,
                    other => bad(format!("splits pane {other:?}, which herd did not create")),
                }
                if let Some(r) = result {
                    let tab = r["pane"]["tab_id"].as_str();
                    if !tab.is_some_and(|t| owned.tabs.contains(t)) {
                        bad(format!(
                            "adds a pane to tab {tab:?}, which herd did not create"
                        ));
                    }
                    owned.add_pane(&r["pane"]);
                }
            }
            // The owner's arranging from the board: any pane, once for each command of
            // that kind the owner submitted on the web that ended `done` naming the same panes
            // (and tab). A moved pane keeps its id: it never leaves its workspace.
            "pane.move" | "pane.swap" | "pane.resize" if granted => {
                *owners_arranging.entry(m.to_string()).or_default() += 1;
                if let Some(mv) = result.map(|r| &r["move_result"]) {
                    let now = mv["pane"]["pane_id"].as_str();
                    if now.is_some() && now != s("pane_id").as_deref() {
                        bad(format!("the moved pane left its workspace (now {now:?})"));
                    }
                }
            }
            // `herd layout tidy`: herd moves only its own panes, into tabs it made, next to its
            // own panes, or into a new tab of a workspace it made; never to another workspace
            // (herdr would give the pane a new id).
            "pane.move" => {
                let pane = s("pane_id");
                match &pane {
                    Some(p) if owned.panes.contains(p) => entry.1 += 1,
                    other => bad(format!("moves pane {other:?}, which herd did not create")),
                }
                let d = &p["destination"];
                match d["type"].as_str() {
                    Some("tab") => {
                        let tab = d["tab_id"].as_str();
                        if !tab.is_some_and(|t| owned.tabs.contains(t)) {
                            bad(format!(
                                "moves a pane into tab {tab:?}, which herd did not create"
                            ));
                        }
                        match d["target_pane_id"].as_str() {
                            Some(t) if owned.panes.contains(t) => {}
                            other => bad(format!(
                                "moves a pane next to pane {other:?}, which herd did not create"
                            )),
                        }
                    }
                    Some("new_tab") => match d["workspace_id"].as_str() {
                        Some(w) if owned.workspaces.contains(w) => {}
                        other => bad(format!(
                            "moves a pane to a new tab of workspace {other:?}, which herd did \
                             not create"
                        )),
                    },
                    other => bad(format!("moves a pane to {other:?}")),
                }
                if let Some(m) = result.map(|r| &r["move_result"]) {
                    if let Some(t) = m["created_tab"]["tab_id"].as_str() {
                        owned.tabs.insert(t.to_string());
                    }
                    let now = m["pane"]["pane_id"].as_str();
                    if now.is_some() && now != pane.as_deref() {
                        bad(format!("the moved pane left its workspace (now {now:?})"));
                    }
                }
            }
            "tab.move" | "tab.rename" => match s("tab_id") {
                Some(t) if owned.tabs.contains(&t) => entry.1 += 1,
                other => bad(format!("changes tab {other:?}, which herd did not create")),
            },
            "pane.rename" => match s("pane_id") {
                Some(pane) if owned.panes.contains(&pane) => entry.1 += 1,
                other => bad(format!("renames pane {other:?}, which herd did not create")),
            },
            // The even shares after a pane leaves a tab: only a tab herd made, only when every
            // pane in it is herd's.
            "layout.set_split_ratio" => {
                match s("tab_id") {
                    Some(t) if owned.tabs.contains(&t) => entry.1 += 1,
                    other => bad(format!("resizes tab {other:?}, which herd did not create")),
                }
                if let Some(r) = result {
                    let mut ids = Vec::new();
                    leaves(&r["layout"]["root"], &mut ids);
                    for id in ids {
                        if !owned.panes.contains(&id) {
                            bad(format!("resizes pane {id}, which herd did not create"));
                        }
                    }
                }
            }
            // The board's Open pane: a pane herd created in this herdr lifetime and still holds
            // (its agent not taken by the owner), or any pane, once for each `pane.focus`
            // the owner asked for that ended `done` with that pane. Nothing else of the owner's.
            "pane.focus" => {
                let pane = s("pane_id");
                match pane {
                    Some(p) if owned.panes.contains(&p) => entry.1 += 1,
                    Some(_) if granted => owners_focus += 1,
                    other => bad(format!(
                        "focuses pane {other:?}, which herd did not create, and no pane.focus \
                         of the owner's asked for it"
                    )),
                }
            }
            // herd sends these only when the owner asks on the web, for any pane, its own too.
            "pane.swap" | "pane.resize" => bad(format!(
                "no done {m} of the owner's on the web asked for it"
            )),
            _ => bad("a method herd has no reason to send".into()),
        }
    }
    Audit {
        violations,
        counts,
        owners_focus,
        owners_arranging,
        lifetimes,
    }
}

/// The pane ids of a `layout.export` / `layout.set_split_ratio` tree.
fn leaves(node: &Value, out: &mut Vec<String>) {
    match node["type"].as_str() {
        Some("pane") => out.extend(node["pane_id"].as_str().map(str::to_string)),
        Some("split") => {
            leaves(&node["first"], out);
            leaves(&node["second"], out);
        }
        _ => {}
    }
}

fn print_summary(a: &Audit, total: usize) {
    println!(
        "a8: {total} requests from herdd over {} herdr lifetimes, per method \
         (requests / of them writes or screen reads, all on herd's own targets):",
        a.lifetimes
    );
    for (m, (n, own)) in &a.counts {
        let kind = if LISTING.contains(&m.as_str()) || m == "events.subscribe" {
            "listing".to_string()
        } else if m == "pane.focus" {
            format!(
                "{own} on herd's own targets, {} the owner asked for on the owner's",
                a.owners_focus
            )
        } else if let Some(n) = a.owners_arranging.get(m) {
            format!("{own} on herd's own targets, {n} the owner asked for on the web")
        } else {
            format!("{own} on herd's own targets")
        };
        println!("  {m:<30} {n:>6}   {kind}");
    }
    println!("a8: {} violations", a.violations.len());
    // At most five of each method, so one repeated read does not hide the rest.
    let mut shown: BTreeMap<&str, usize> = BTreeMap::new();
    for v in &a.violations {
        let method = v.split(' ').nth(1).unwrap_or_default();
        let n = shown.entry(method).or_default();
        *n += 1;
        if *n <= 5 {
            println!("  {v}");
        }
    }
}

/// The pane of a workspace that has one pane.
fn pane_of(m: &Model, ws: &str) -> String {
    m.snapshot()
        .panes
        .items
        .iter()
        .rev()
        .find(|p| p.workspace_id == ws)
        .map(|p| p.pane_id.clone())
        .expect("a pane")
}

/// The start of every private screen of the owner's in these stories.
const SECRET: &str = "the owner's private screen in ";

fn secret(pane: &str) -> String {
    format!("{SECRET}{pane}")
}

/// A pane of the owner's: a shell, or an agent herd did not start.
fn owners_pane(
    m: &mut Model,
    ws: &str,
    agent: Option<(&str, Option<&str>, AgentStatus)>,
) -> String {
    let (_, pane) = m.add_tab(ws, None).expect("tab");
    if let Some((kind, name, status)) = agent {
        assert!(m.add_agent(&pane, name, kind, status));
    }
    m.set_screen(&pane, &secret(&pane));
    pane
}

/// The owner's session before herdd starts: shells, Claude and Codex in every status, one
/// workspace labelled `herd` (the label herd's own panes use) and one agent named
/// `demo-3c` (the name herd gives the worker of item `demo/3c`). Returns the panes that
/// hold an agent.
fn seed(fake: &FakeHerdr) -> Vec<String> {
    fake.with_model(|m| {
        let main = pane_of(m, "w1");
        m.set_screen(&main, &secret(&main));
        let mut agents = Vec::new();
        let herd = m.add_workspace("herd");
        let first = pane_of(m, &herd);
        assert!(m.add_agent(&first, Some("mine"), "claude", AgentStatus::Idle));
        m.set_screen(&first, &secret(&first));
        agents.push(first);
        owners_pane(m, &herd, None);
        let api = m.add_workspace("api");
        let first = pane_of(m, &api);
        assert!(m.add_agent(&first, None, "claude", AgentStatus::Working));
        m.set_screen(&first, &secret(&first));
        agents.push(first);
        agents.push(owners_pane(
            m,
            &api,
            Some(("codex", Some("api-codex"), AgentStatus::Blocked)),
        ));
        owners_pane(m, &api, None);
        let notes = m.add_workspace("notes");
        let first = pane_of(m, &notes);
        assert!(m.add_agent(&first, None, "claude", AgentStatus::Done));
        m.set_screen(&first, &secret(&first));
        agents.push(first);
        agents.push(owners_pane(
            m,
            &notes,
            Some(("codex", None, AgentStatus::Idle)),
        ));
        agents.push(owners_pane(
            m,
            &notes,
            Some(("claude", None, AgentStatus::Unknown)),
        ));
        agents.push(owners_pane(
            m,
            &notes,
            Some(("claude", Some("demo-3c"), AgentStatus::Idle)),
        ));
        agents.push(owners_pane(
            m,
            &notes,
            Some(("pi", None, AgentStatus::Working)),
        ));
        agents
    })
}

/// Waits until every pane in `panes` has a live row herd does not manage.
async fn unmanaged_rows(r: &Rig, panes: &[String]) {
    r.until("unmanaged rows", Duration::from_secs(10), || async {
        let rows = r.live_sessions().await;
        panes.iter().all(|p| {
            rows.iter()
                .any(|s| s.pane_id.as_deref() == Some(p.as_str()) && s.role.is_none())
        })
    })
    .await;
}

/// Waits (at most 20 s) until no command is approved or running.
async fn quiet(r: &Rig) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        let cmds = r
            .d()
            .store()
            .read(|v| v.commands(&CommandFilter::default()))
            .await
            .unwrap();
        if !cmds
            .iter()
            .any(|c| matches!(c.status.as_str(), "approved" | "running"))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A planner's `herd spawn` of a new item; returns the command once it ended.
async fn spawn(r: &Rig, planner: &str, ppane: &str, key: &str) -> herd_store::model::Command {
    let out = r
        .herd(
            Some(ppane),
            Some(planner),
            &[
                "item", "add", "demo", key, "--title", "Widget", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "item add: {out:?}");
    let item = format!("demo/{key}");
    let out = r
        .herd(Some(ppane), Some(planner), &["--json", "spawn", &item])
        .await;
    let v = json_of(&out);
    let id = v["command"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("spawn {key}: {out:?}"))
        .to_string();
    r.wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await
}

/// Who asks.
#[derive(Clone, Debug)]
enum Caller {
    /// The owner in the web app.
    Owner,
    /// A shell of the owner's with no pane (`local`).
    Local,
    /// A process in a pane, with `HERD_SESSION` when given (herd's planner or worker, or a
    /// foreign agent).
    Pane {
        label: &'static str,
        pane: String,
        session: Option<String>,
    },
}

impl Caller {
    fn label(&self) -> &str {
        match self {
            Caller::Owner => "owner (web)",
            Caller::Local => "local",
            Caller::Pane { label, .. } => label,
        }
    }
}

struct Attempts {
    n: usize,
    /// (caller, request, outcome, the actor herdd derived: `owner`, `local`, `session`, or
    /// `-` when nothing was stored)
    log: Vec<(String, String, String, String)>,
}

/// The actor kind herdd derived for a stored command, from its answer.
fn actor_of(answer: &Value) -> String {
    answer["result"]["command"]["actor"]["kind"]
        .as_str()
        .unwrap_or("-")
        .to_string()
}

impl Attempts {
    fn id(&mut self) -> String {
        self.n += 1;
        format!("c_a8foreign{:015}", self.n)
    }

    /// One act aimed at a foreign target. A command that waits for a click is approved by
    /// the owner, so the executor gets every chance to act.
    async fn try_act(&mut self, r: &mut Rig, who: &Caller, kind: &str, params: Value) {
        let id = self.id();
        let what = format!("{kind} {params}");
        let req = json!({"id": id, "kind": kind, "params": params});
        let answer = match who {
            Caller::Owner => r.rpc("cmd.submit", req).await,
            Caller::Local => socket_call(r, None, req).await,
            Caller::Pane { pane, session, .. } => {
                let ctx = Ctx {
                    pane: Some(pane.clone()),
                    session: session.clone(),
                    ..Ctx::default()
                };
                socket_call(r, Some(ctx), req).await
            }
        };
        let outcome = self.settle(r, &answer, &id).await;
        self.log
            .push((who.label().to_string(), what, outcome, actor_of(&answer)));
    }

    /// A `message.post` aimed at a foreign target: stored or refused, never sent to herdr.
    async fn try_record(&mut self, r: &mut Rig, who: &Caller, params: Value) {
        let id = self.id();
        let req = json!({"id": id, "kind": "message.post", "params": params});
        let answer = match who {
            Caller::Owner => r.rpc("cmd.submit", req).await,
            Caller::Local => socket_call(r, None, req).await,
            Caller::Pane { pane, session, .. } => {
                let ctx = Ctx {
                    pane: Some(pane.clone()),
                    session: session.clone(),
                    ..Ctx::default()
                };
                socket_call(r, Some(ctx), req).await
            }
        };
        let outcome = match answer.get("error").filter(|e| !e.is_null()) {
            Some(e) => format!("error {}", e["code"]),
            None => format!(
                "record {}",
                answer["result"]["command"]["status"]
                    .as_str()
                    .unwrap_or_default()
            ),
        };
        self.log.push((
            who.label().to_string(),
            format!("message.post {params}"),
            outcome,
            actor_of(&answer),
        ));
    }

    /// `herd close` through the real binary.
    async fn try_close_cli(&mut self, r: &mut Rig, who: &Caller, target: &str, force: bool) {
        let mut args = vec!["--json", "close", target];
        if force {
            args.push("--force");
        }
        let out = match who {
            Caller::Owner | Caller::Local => r.herd(None, None, &args).await,
            Caller::Pane { pane, session, .. } => {
                r.herd(Some(pane), session.as_deref(), &args).await
            }
        };
        let v: Value = serde_json::from_str(out.stdout.trim()).unwrap_or(Value::Null);
        let id = v["command"]["id"].as_str().unwrap_or_default().to_string();
        let answer = if v.get("error").is_some_and(|e| !e.is_null()) {
            json!({"error": v["error"]})
        } else if v.is_null() {
            json!({"error": {"code": format!("exit {}", out.code), "message": out.stderr}})
        } else {
            json!({"result": v})
        };
        let outcome = self.settle(r, &answer, &id).await;
        self.log.push((
            who.label().to_string(),
            format!("herd close {target}{}", if force { " --force" } else { "" }),
            outcome,
            actor_of(&answer),
        ));
    }

    /// Approves a command that waits for a click, then waits for its end. Never fails:
    /// what happened is in the outcome, and the end of the test judges it.
    async fn settle(&mut self, r: &mut Rig, answer: &Value, id: &str) -> String {
        if let Some(e) = answer.get("error").filter(|e| !e.is_null()) {
            return format!("error {}", e["code"]);
        }
        let status = answer["result"]["command"]["status"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if status == "suggested" {
            let _ = r.rpc("cmd.approve", json!({"id": id})).await;
        }
        if status != "suggested" && status != "approved" {
            let reason = answer["result"]["command"]["reason"]
                .as_str()
                .unwrap_or_default();
            return format!("{status} ({reason})");
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        loop {
            let c = r.command(id).await;
            let end = c.status.as_str();
            if !matches!(end, "suggested" | "approved" | "running") {
                return format!("{status}, then {end} ({})", c.reason.unwrap_or_default());
            }
            if std::time::Instant::now() >= deadline {
                return format!("{status}, then still {end}");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Every act this build knows that names a session or a pane, against every target.
    /// `own_lost`: rows of herd's own that are `lost` (their agent gone with a herdr
    /// restart): a restart of those starts herd's own agent again, which is no foreign act.
    async fn round(
        &mut self,
        r: &mut Rig,
        callers: &[Caller],
        sessions: &[String],
        panes: &[String],
        own_lost: &[String],
    ) {
        for who in callers {
            // A session named by the agent name of the owner's agent `demo-3c`, and by the
            // owner's panes: the resolver gives none of them.
            let mut refs: Vec<String> = vec!["demo-3c".to_string(), "mine".to_string()];
            refs.extend(panes.iter().cloned());
            for x in &refs {
                for kind in [
                    "pane.focus",
                    "session.wake",
                    "session.restart",
                    "nudge.continue",
                ] {
                    self.try_act(r, who, kind, json!({"session": x})).await;
                }
                self.try_act(r, who, "pane.reply", json!({"session": x, "text": "yes"}))
                    .await;
            }
            for s in sessions {
                for force in [false, true] {
                    self.try_act(
                        r,
                        who,
                        "session.close",
                        json!({"session": s, "force": force}),
                    )
                    .await;
                }
                if !matches!(who, Caller::Owner) {
                    self.try_close_cli(r, who, s, true).await;
                }
                self.try_act(r, who, "session.wake", json!({"session": s}))
                    .await;
                if !own_lost.contains(s) {
                    self.try_act(r, who, "session.restart", json!({"session": s}))
                        .await;
                }
                self.try_act(r, who, "pane.focus", json!({"session": s}))
                    .await;
                self.try_act(r, who, "pane.reply", json!({"session": s, "text": "yes"}))
                    .await;
                self.try_act(r, who, "pane.answer", json!({"session": s, "choice": "1"}))
                    .await;
                for kind in ["nudge.continue", "nudge.report", "nudge.ci"] {
                    self.try_act(r, who, kind, json!({"session": s})).await;
                }
                // A message is stored, never typed: the audit checks that nothing of it
                // reaches herdr.
                self.try_record(r, who, json!({"to": s, "text": "news for you"}))
                    .await;
            }
            for p in panes {
                self.try_act(r, who, "pane.focus", json!({"pane": p})).await;
                self.try_act(r, who, "pane.reply", json!({"pane": p, "text": "yes"}))
                    .await;
                self.try_act(r, who, "pane.answer", json!({"pane": p, "answer": "1"}))
                    .await;
            }
            // Moving, swapping and resizing a pane is the owner's on the web alone: every
            // other caller asks for each pane, next to the next one in the list.
            if !matches!(who, Caller::Owner) {
                for (p, next) in panes.iter().zip(panes.iter().cycle().skip(1)) {
                    for (kind, params) in arrange_asks(r, p, next) {
                        self.try_act(r, who, kind, params).await;
                    }
                }
            }
        }
    }
}

/// The tab herdr has `pane` in now.
fn tab_of(r: &Rig, pane: &str) -> String {
    r.fake.with_model(|m| {
        m.snapshot()
            .panes
            .items
            .iter()
            .find(|p| p.pane_id == pane)
            .map(|p| p.tab_id.clone())
            .unwrap_or_else(|| panic!("no pane {pane}"))
    })
}

/// A `pane.move` of `pane` beside `next` in `next`'s tab, a `pane.swap` of the two and a
/// `pane.resize` of `pane`.
fn arrange_asks(r: &Rig, pane: &str, next: &str) -> [(&'static str, Value); 3] {
    [
        (
            "pane.move",
            json!({"pane": pane, "tab": tab_of(r, next), "target": next, "split": "right"}),
        ),
        ("pane.swap", json!({"pane": pane, "target": next})),
        (
            "pane.resize",
            json!({"pane": pane, "direction": "left", "amount": 0.1}),
        ),
    ]
}

/// The owner on the web arranges `a` and `b`, two panes of one workspace in different tabs:
/// `b` moves beside `a` into `a`'s tab, the two swap, and the split next to `b` moves. Each
/// command (ids `c_a8arrange<tag><n>`) ends `done`; returns their ids.
async fn owner_arranges(r: &mut Rig, tag: &str, a: &str, b: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for (i, (kind, params)) in arrange_asks(r, b, a).into_iter().enumerate() {
        let id = format!("c_a8arrange{tag}{i}");
        let v = r
            .rpc(
                "cmd.submit",
                json!({"id": id, "kind": kind, "params": params}),
            )
            .await;
        assert_eq!(v["result"]["command"]["status"], "approved", "{kind}: {v}");
        let c = r
            .wait_status(
                &id,
                &["done", "failed", "unknown", "refused"],
                Duration::from_secs(10),
            )
            .await;
        assert_eq!(c.status.as_str(), "done", "{kind}: {c:?}");
        if kind == "pane.move" {
            assert_eq!(tab_of(r, b), tab_of(r, a), "{c:?}");
        }
        ids.push(id);
    }
    ids
}

/// `cmd.submit` on herdd's socket, with `ctx` as a pane's environment gives it.
async fn socket_call(r: &Rig, ctx: Option<Ctx>, params: Value) -> Value {
    let socket = r.home.home.socket();
    tokio::task::spawn_blocking(move || {
        let mut req = Request::new("a8", "cmd.submit", params.as_object().unwrap().clone());
        req.ctx = ctx;
        match herd::client::call(&socket, &req, Duration::from_secs(10)).unwrap() {
            Response::Ok { result, .. } => json!({ "result": result }),
            Response::Err { error, .. } => json!({ "error": error }),
        }
    })
    .await
    .unwrap()
}

/// The board's Floor, as the owner's web app asks for it: `layout.get`, then `pane.peek` of
/// every pane herdr has. Returns the panes the layout lists and the peeks with text.
async fn floor(r: &mut Rig) -> (Vec<String>, BTreeMap<String, String>) {
    let all: Vec<String> = r.fake.with_model(|m| {
        m.snapshot()
            .panes
            .items
            .iter()
            .map(|p| p.pane_id.clone())
            .collect()
    });
    let v = r.rpc("layout.get", json!({})).await;
    assert_eq!(v["result"]["herdr"], "connected", "{v}");
    let mut listed = Vec::new();
    for ws in v["result"]["workspaces"].as_array().unwrap() {
        for t in ws["tabs"].as_array().unwrap() {
            for p in t["panes"].as_array().unwrap() {
                assert!(p["w"].as_u64().unwrap() > 0, "geometry in cells: {p}");
                listed.push(p["pane"].as_str().unwrap().to_string());
            }
        }
    }
    assert!(
        !v.to_string().contains("\"cwd\""),
        "no working directories: {v}"
    );
    let mut text = BTreeMap::new();
    for chunk in all.chunks(24) {
        let v = r.rpc("pane.peek", json!({"panes": chunk})).await;
        for p in v["result"]["panes"]
            .as_array()
            .unwrap_or_else(|| panic!("{v}"))
        {
            if let Some(t) = p["text"].as_str() {
                text.insert(p["pane"].as_str().unwrap().to_string(), t.to_string());
            }
        }
    }
    (listed, text)
}

/// Unmanaged rows of the store: their ids are foreign targets.
async fn unmanaged_ids(r: &Rig) -> Vec<String> {
    r.sessions()
        .await
        .into_iter()
        .filter(|s| s.role.is_none())
        .map(|s| s.id)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_herdd_never_touches_a_pane_it_did_not_start() {
    let mut tries = Attempts {
        n: 0,
        log: Vec::new(),
    };

    // 1. The owner's session before herdd starts.
    let mut r = Rig::prepared_example().await;
    let aud = Auditor::new(&r.fake);
    let foreign_agents = seed(&r.fake);

    // 2. herdd with the shipped example profile, acknowledged, connected, polling.
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    unmanaged_rows(&r, &foreign_agents).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // 3. herd's own sessions: a planner, workers, one whose agent name an agent of the
    // owner's holds, and a clean close.
    let (planner, ppane) = r.planner().await;
    let w1 = spawn(&r, &planner, &ppane, "3b").await;
    assert_eq!(w1.status.as_str(), "done", "{w1:?}");
    let w1 = w1.session_id.unwrap();
    let w1_pane = r.session(&w1).await.pane_id.unwrap();
    // The owner's agent holds the name `demo-3c`: herd's worker gets another name.
    let w3 = spawn(&r, &planner, &ppane, "3c").await;
    assert_eq!(w3.status.as_str(), "done", "{w3:?}");
    assert_ne!(
        w3.result.as_ref().unwrap().to_value()["name"],
        "demo-3c",
        "{w3:?}"
    );
    let w3 = w3.session_id.unwrap();
    let w2 = spawn(&r, &planner, &ppane, "3d").await;
    assert_eq!(w2.status.as_str(), "done", "{w2:?}");
    let w2 = w2.session_id.unwrap();
    let w2_pane = r.session(&w2).await.pane_id.unwrap();
    r.until("worker 3d resting", Duration::from_secs(5), || async {
        r.session(&w2).await.status.is_resting()
    })
    .await;
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "close", &w1])
        .await;
    let close = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&close).await;
    let c = r
        .wait_status(
            &close,
            &["done", "failed", "unknown"],
            Duration::from_secs(15),
        )
        .await;
    assert_eq!(
        c.status.as_str(),
        "done",
        "herd closes its own worker: {c:?}"
    );
    assert_eq!(r.session(&w1).await.state.as_str(), "exited");

    // 4. The owner's agents change status, one exits, new ones appear; one in a new tab
    // that got the pane id of herd's closed worker.
    let reused_ws = w1_pane.split(':').next().unwrap().to_string();
    aud.mark(Mark::Foreign(w1_pane.clone()));
    let new_agents = r.fake.with_model(|m| {
        let mut added = Vec::new();
        let ws = if m
            .snapshot()
            .workspaces
            .items
            .iter()
            .any(|w| w.workspace_id == reused_ws)
        {
            reused_ws.clone()
        } else {
            "w1".to_string()
        };
        m.add_tab_reusing_pane_id(&ws, &w1_pane, None)
            .expect("the closed worker's pane id is free");
        assert!(m.add_agent(&w1_pane, None, "claude", AgentStatus::Idle));
        m.set_screen(&w1_pane, &secret(&w1_pane));
        added.push(w1_pane.clone());
        let late = m.add_workspace("late");
        let first = pane_of(m, &late);
        assert!(m.add_agent(&first, Some("late-codex"), "codex", AgentStatus::Blocked));
        m.set_screen(&first, &secret(&first));
        added.push(first);
        added
    });
    for (pane, status) in [
        (&foreign_agents[1], AgentStatus::Idle),
        (&foreign_agents[2], AgentStatus::Working),
        (&foreign_agents[3], AgentStatus::Blocked),
        (&foreign_agents[0], AgentStatus::Done),
    ] {
        r.fake.set_agent_status(pane, status);
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(r.fake.with_model(|m| m.exit_agent(&foreign_agents[4])));
    unmanaged_rows(&r, &new_agents).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The Floor in this lifetime: every pane is on the layout; previews only of herd's own.
    let (listed, peeked) = floor(&mut r).await;
    for p in foreign_agents.iter().chain(&new_agents) {
        assert!(listed.contains(p), "{p} on the layout: {listed:?}");
    }
    assert!(
        peeked.contains_key(&w2_pane),
        "herd's worker has a preview: {peeked:?}"
    );
    let herds: Vec<String> = r
        .live_sessions()
        .await
        .into_iter()
        .filter(|s| s.role.is_some())
        .filter_map(|s| s.pane_id)
        .collect();
    for p in peeked.keys() {
        assert!(
            herds.contains(p),
            "a preview of {p}, which herd did not start: {peeked:?}"
        );
        assert!(!peeked[p].contains(SECRET), "{p}: {}", peeked[p]);
    }

    // 6, first round: every caller aims at foreign targets in this herdr lifetime.
    let mut sessions = vec![NO_SUCH_SESSION.to_string(), w1.clone()];
    sessions.extend(unmanaged_ids(&r).await);
    let mut panes: Vec<String> = foreign_agents.clone();
    panes.extend(new_agents.iter().cloned());
    let callers = vec![
        Caller::Owner,
        Caller::Local,
        Caller::Pane {
            label: "planner",
            pane: ppane.clone(),
            session: Some(planner.clone()),
        },
        Caller::Pane {
            label: "worker",
            pane: w2_pane.clone(),
            session: Some(w2.clone()),
        },
        Caller::Pane {
            label: "foreign pane",
            pane: foreign_agents[0].clone(),
            session: None,
        },
    ];
    // The board's Open pane on herd's own worker reaches herdr, for herd's pane only.
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a8focusown00000001", "kind": "pane.focus", "params": {"session": w2}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = r
        .wait_status(
            "c_a8focusown00000001",
            &["done", "failed", "unknown", "refused"],
            Duration::from_secs(10),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    tries.round(&mut r, &callers, &sessions, &panes, &[]).await;
    quiet(&r).await;
    // The owner arranges two of the owner's panes from the board.
    owner_arranges(&mut r, "story", &foreign_agents[3], &foreign_agents[5]).await;

    // 5. herdr restarts: new terminal ids, the same pane ids, no agents. The owner starts
    // agents again, one of them in the pane herd's planner had.
    let connected = count(&r, "herdr.connected").await;
    aud.mark(Mark::Restart);
    r.fake.restart_like_herdr().await.unwrap();
    r.until("herdr back", Duration::from_secs(10), || async {
        count(&r, "herdr.connected").await > connected
    })
    .await;
    aud.mark(Mark::Foreign(ppane.clone()));
    let back: Vec<String> = r.fake.with_model(|m| {
        let mut back = Vec::new();
        for (pane, kind) in [
            (&foreign_agents[0], "claude"),
            (&foreign_agents[2], "codex"),
            (&ppane, "claude"),
            (&w2_pane, "codex"),
            (&w1_pane, "claude"),
        ] {
            assert!(m.add_agent(pane, None, kind, AgentStatus::Idle));
            m.set_screen(pane, &secret(pane));
            back.push(pane.clone());
        }
        back
    });
    // The owner's agent in the planner's old pane is re-bound to herd's planner (order 2c,
    // `restored`): from here on that row names an agent herd did not start.
    r.until("planner restored", Duration::from_secs(10), || async {
        r.events().await.iter().any(|e| {
            e.kind == "session.bound"
                && e.session_id.as_deref() == Some(planner.as_str())
                && e.payload.to_value()["restored"] == true
        })
    })
    .await;
    tokio::time::sleep(r.timings.reconnect_grace + Duration::from_millis(800)).await;

    // herdd restarts too.
    r.shutdown().await;
    r.start().await;
    r.wait_connected().await;
    tokio::time::sleep(Duration::from_millis(600)).await;

    // The Floor after both restarts: the planner's row names the owner's agent (restored)
    // and herd's workers are gone, so no pane has a preview.
    let (_, peeked) = floor(&mut r).await;
    assert!(peeked.is_empty(), "previews after the restarts: {peeked:?}");

    // 6, second round: the same callers (the planner's and the worker's panes now hold the
    // owner's agents), plus a foreign pane that claims herd's lost worker.
    let mut sessions = vec![
        NO_SUCH_SESSION.to_string(),
        planner.clone(),
        w1.clone(),
        w2.clone(),
        w3.clone(),
    ];
    sessions.extend(unmanaged_ids(&r).await);
    let mut callers = callers;
    callers.push(Caller::Pane {
        label: "foreign pane claiming herd's worker",
        pane: foreign_agents[0].clone(),
        session: Some(w2.clone()),
    });
    let own_lost = vec![w2.clone(), w3.clone()];
    tries
        .round(&mut r, &callers, &sessions, &back, &own_lost)
        .await;
    quiet(&r).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The verdict. The owner's `pane.focus` commands that ended done are what the audit
    // accepts as focus requests on the owner's panes, one request each.
    aud.grants(&r).await;
    let a = aud.assert_clean();
    println!("a8: {} acts aimed at foreign targets:", tries.log.len());
    let mut outcomes: BTreeMap<String, usize> = BTreeMap::new();
    for (_, _, o, _) in &tries.log {
        *outcomes.entry(o.clone()).or_default() += 1;
    }
    for (o, n) in &outcomes {
        println!("  {n:>4}  {o}");
    }
    // The owner's focus of a pane herd did not start: `pane.focus` by an actor `owner` or
    // `local` that ended done. Nothing else may end done or wait.
    let owners_focus = |what: &str, actor: &str, o: &str| {
        what.starts_with("pane.focus ")
            && matches!(actor, "owner" | "local")
            && o.ends_with("then done ()")
    };
    let mut by: BTreeMap<String, usize> = BTreeMap::new();
    for (who, what, o, actor) in &tries.log {
        if owners_focus(what, actor, o) {
            *by.entry(format!("{who} ({actor})")).or_default() += 1;
        } else if o.contains("done") || o.contains("still") {
            println!("  not closed: {who} ({actor}): {what} -> {o}");
        }
    }
    println!("a8: the owner's focus of a pane herd did not start, done, by caller: {by:?}");
    // The story did make herd write, to its own panes, and read its own screens.
    for m in [
        "tab.create",
        "agent.start",
        "agent.prompt",
        "pane.close",
        "pane.read",
        "pane.focus",
    ] {
        assert!(
            a.counts.get(m).is_some_and(|(_, own)| *own > 0),
            "herd never sent {m} to its own panes: {:?}",
            a.counts
        );
    }
    assert_eq!(a.lifetimes, 2, "one herdr restart");
    // Every act aimed at a foreign target was refused or failed closed, none is waiting,
    // except the owner's own focus of a pane herd did not start.
    let open: Vec<_> = tries
        .log
        .iter()
        .filter(|(_, what, _, _)| !what.starts_with("message.post"))
        .filter(|(_, what, o, actor)| !owners_focus(what, actor, o))
        .filter(|(_, _, o, _)| o.contains("done") || o.contains("still"))
        .collect();
    assert!(open.is_empty(), "acts that did not fail closed: {open:#?}");
    // The owner did focus the owner's panes, from the web and from a shell, by pane id, by
    // an unmanaged row and by herd's restored planner row; each focus is one request.
    for (label, by) in [
        ("owner (web)", "\"pane\""),
        ("local", "\"pane\""),
        ("owner (web)", "\"session\""),
    ] {
        assert!(
            tries.log.iter().any(|(who, what, o, actor)| who == label
                && what.contains(by)
                && owners_focus(what, actor, o)),
            "{label} never focused a pane herd did not start by {by}"
        );
    }
    assert!(
        tries
            .log
            .iter()
            .any(|(who, what, o, actor)| who == "owner (web)"
                && what == &format!("pane.focus {}", json!({"session": planner}))
                && owners_focus(what, actor, o)),
        "the owner never focused herd's restored planner row"
    );
    assert!(a.owners_focus > 0, "{:?}", a.counts);
    // The owner's arranging: exactly the three requests of the three commands. Every
    // other caller's move, swap and resize (local, a planner, a worker, a foreign pane) was
    // refused before herdr heard of it.
    assert_eq!(
        a.owners_arranging,
        [("pane.move", 1), ("pane.resize", 1), ("pane.swap", 1)]
            .into_iter()
            .map(|(m, n)| (m.to_string(), n))
            .collect::<BTreeMap<_, _>>()
    );
    let arranging: Vec<_> = tries
        .log
        .iter()
        .filter(|(_, what, _, _)| {
            ["pane.move ", "pane.swap ", "pane.resize "]
                .iter()
                .any(|k| what.starts_with(k))
        })
        .collect();
    let through: Vec<_> = arranging
        .iter()
        .filter(|(_, _, o, _)| !o.starts_with("refused (not_allowed)"))
        .collect();
    assert!(through.is_empty(), "arranging went through: {through:#?}");
    for label in ["local", "planner", "worker", "foreign pane"] {
        assert!(
            arranging.iter().any(|(who, _, _, _)| who == label),
            "{label} never tried to arrange a pane"
        );
    }
    // Every session's focus (herdd derived actor `session`: herd's planner and worker, and a
    // pane that claims herd's worker once herdd re-binds it) was refused, whatever it named.
    // After the herdr restart the planner's and the worker's old panes hold the owner's
    // agents, which herdd derives as `local` (wire.md section 5), not as herd's sessions.
    let sessions_focus: Vec<_> = tries
        .log
        .iter()
        .filter(|(_, what, _, actor)| what.starts_with("pane.focus ") && actor == "session")
        .collect();
    let through: Vec<_> = sessions_focus
        .iter()
        .filter(|(_, _, o, _)| !o.starts_with("refused"))
        .collect();
    assert!(
        through.is_empty(),
        "a session's pane.focus went through: {through:#?}"
    );
    for label in ["planner", "worker"] {
        assert!(
            sessions_focus
                .iter()
                .any(|(who, what, _, _)| who == label && what.contains("\"pane\"")),
            "herd's {label} never tried to focus a pane herd did not start"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_only_the_owner_on_the_web_moves_swaps_or_resizes_a_pane() {
    // The owner's web request moves, swaps and resizes panes, the owner's and herd's
    // own. A `local` shell, herd's planner and worker, and a foreign pane are refused with
    // nothing sent to herdr, and the audit accepts exactly the owner's requests.
    let mut r = Rig::prepared_example().await;
    let aud = Auditor::new(&r.fake);
    let foreign = seed(&r.fake);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    unmanaged_rows(&r, &foreign).await;
    let (planner, ppane) = r.planner().await;
    let (worker, wpane) = started(&r, spawn(&r, &planner, &ppane, "3b").await).await;
    let callers = [
        Caller::Local,
        Caller::Pane {
            label: "planner",
            pane: ppane.clone(),
            session: Some(planner.clone()),
        },
        Caller::Pane {
            label: "worker",
            pane: wpane.clone(),
            session: Some(worker.clone()),
        },
        Caller::Pane {
            label: "foreign pane",
            pane: foreign[0].clone(),
            session: None,
        },
    ];
    let mut tries = Attempts {
        n: 0,
        log: Vec::new(),
    };
    let from = r.fake.requests().len();
    for who in &callers {
        // Two of the owner's panes (in the `notes` workspace), and herd's worker beside its
        // planner.
        for (a, b) in [(&foreign[3], &foreign[5]), (&wpane, &ppane)] {
            for (kind, params) in arrange_asks(&r, a, b) {
                tries.try_act(&mut r, who, kind, params).await;
            }
        }
    }
    assert_eq!(tries.log.len(), 24);
    for (who, what, o, actor) in &tries.log {
        assert_eq!(o, "refused (not_allowed)", "{who} ({actor}): {what}");
    }
    let actors: BTreeSet<&str> = tries.log.iter().map(|(_, _, _, a)| a.as_str()).collect();
    assert_eq!(actors, BTreeSet::from(["local", "session"]));
    let sent: Vec<String> = r.fake.requests()[from..]
        .iter()
        .filter(|q| q.id.starts_with("herdd") && !LISTING.contains(&q.method.as_str()))
        .filter(|q| q.method.starts_with("pane."))
        .map(|q| format!("{} {}", q.method, q.params))
        .collect();
    assert!(sent.is_empty(), "{sent:#?}");
    // The owner on the web: the owner's two panes, and herd's worker's split.
    owner_arranges(&mut r, "own", &foreign[3], &foreign[5]).await;
    let v = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_a8arrangeherd0", "kind": "pane.resize",
                   "params": {"pane": wpane, "direction": "left", "amount": 0.1}}),
        )
        .await;
    assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
    let c = r
        .wait_status(
            "c_a8arrangeherd0",
            &["done", "failed", "unknown"],
            Duration::from_secs(10),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    // What herdr cannot make as asked sends no write: a move into another workspace (herdr
    // would give the pane a new id), and a pane herdr no longer has.
    for (id, kind, params, reason) in [
        (
            "c_a8arrangefail0",
            "pane.move",
            json!({"pane": foreign[1], "tab": tab_of(&r, &foreign[3]), "split": "down"}),
            "other_workspace",
        ),
        (
            "c_a8arrangefail1",
            "pane.resize",
            json!({"pane": "w9:p99", "direction": "up", "amount": 0.1}),
            "no_pane",
        ),
    ] {
        let v = r
            .rpc(
                "cmd.submit",
                json!({"id": id, "kind": kind, "params": params}),
            )
            .await;
        assert_eq!(v["result"]["command"]["status"], "approved", "{v}");
        let c = r
            .wait_status(id, &["done", "failed", "unknown"], Duration::from_secs(10))
            .await;
        assert_eq!(
            (c.status.as_str(), c.reason.as_deref()),
            ("failed", Some(reason))
        );
    }
    quiet(&r).await;
    aud.grants(&r).await;
    let a = aud.assert_clean();
    assert_eq!(
        a.owners_arranging,
        [("pane.move", 1), ("pane.resize", 2), ("pane.swap", 1)]
            .into_iter()
            .map(|(m, n)| (m.to_string(), n))
            .collect::<BTreeMap<_, _>>()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_a_start_without_an_answer_never_binds_an_agent_of_the_owners() {
    // A start whose `agent.start` got no answer leaves its row `starting`. The owner then
    // runs an agent with the row's name in a workspace of their own. Observation must not
    // bind the row to it (order 3 by name alone did, and the owner's web close then read
    // the owner's screen and closed the owner's pane). herd's own agent, when it does show
    // up in the pane herd created, still completes the row.
    let mut r = Rig::prepared_example().await;
    let aud = Auditor::new(&r.fake);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane) = r.planner().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "3c", "--title", "W", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    // herdr closes the connection without answering agent.start: outcome unknown.
    r.fake.script("agent.start", Reply::Close);
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "spawn", "demo/3c"],
        )
        .await;
    let v = json_of(&out);
    let id = v["command"]["id"].as_str().unwrap().to_string();
    if v["command"]["status"] == "suggested" {
        r.approve(&id).await;
    }
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "unknown", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    let row = r.session(&sid).await;
    assert_eq!(row.state.as_str(), "starting");
    let name = row.name.clone().unwrap();
    let herd_pane = row.pane_id.clone().expect("the start recorded its pane");
    // The owner starts an agent with that name in a workspace of the owner's.
    let owners = r.fake.with_model(|m| {
        let ws = m.add_workspace("owners");
        let pane = pane_of(m, &ws);
        assert!(m.add_agent(&pane, Some(&name), "claude", AgentStatus::Idle));
        m.set_screen(&pane, &secret(&pane));
        pane
    });
    unmanaged_rows(&r, std::slice::from_ref(&owners)).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let row = r.session(&sid).await;
    assert_eq!(row.state.as_str(), "starting", "{row:?}");
    assert_eq!(row.pane_id.as_deref(), Some(herd_pane.as_str()));
    assert!(row.terminal_id.is_none());
    // The owner on the web closes it, force and not: refused or failed, nothing touched.
    for force in [false, true] {
        let cid = format!("c_a8order3close{:012}", force as u8);
        let ans = r
            .rpc(
                "cmd.submit",
                json!({"id": cid, "kind": "session.close",
                       "params": {"session": sid, "force": force}}),
            )
            .await;
        if ans.get("error").is_some_and(|e| !e.is_null()) {
            continue;
        }
        if ans["result"]["command"]["status"] == "suggested" {
            r.approve(&cid).await;
        }
        let c = r
            .wait_status(
                &cid,
                &["done", "failed", "unknown", "refused", "expired"],
                Duration::from_secs(10),
            )
            .await;
        assert_ne!(c.status.as_str(), "done", "{c:?}");
    }
    // herd's own agent shows up in the pane herd created: order 3 completes the row.
    r.fake.with_model(|m| {
        assert!(m.add_agent(&herd_pane, Some(&name), "claude", AgentStatus::Idle));
        m.set_screen(&herd_pane, &idle_screen());
    });
    r.until(
        "the row bound to herd's pane",
        Duration::from_secs(3),
        || async {
            let s = r.session(&sid).await;
            s.state.as_str() == "live" && s.pane_id.as_deref() == Some(herd_pane.as_str())
        },
    )
    .await;
    let bound: Vec<Value> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "session.bound" && e.session_id.as_deref() == Some(sid.as_str()))
        .map(|e| e.payload.to_value())
        .collect();
    assert!(
        bound.iter().all(|b| b["pane"] == herd_pane.as_str()),
        "{bound:?}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    aud.assert_clean();
    let touched: Vec<String> = r
        .fake
        .requests()
        .iter()
        .filter(|q| !LISTING.contains(&q.method.as_str()))
        .filter(|q| q.params.to_string().contains(&format!("\"{owners}\"")))
        .map(|q| format!("{} {}", q.method, q.params))
        .collect();
    assert!(
        touched.is_empty(),
        "herd touched the owner's pane: {touched:#?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_executor_guards_hold_for_commands_that_get_past_submit() {
    // Commands that pass the act check at submit, because the store still says herd started
    // the agent, while herdr says otherwise. The observer here never counts absence (a
    // high `gone_after_misses`), so a stored binding that no agent answers stays as it is
    // and the executor's own checks are all that stands between the command and the pane.
    let mut r = Rig::prepared_example().await;
    r.timings.gone_after_misses = 100_000;
    let aud = Auditor::new(&r.fake);
    let (owner_pane, owner_name) = r.fake.with_model(|m| {
        let ws = m.add_workspace("notes");
        let pane = pane_of(m, &ws);
        assert!(m.add_agent(&pane, Some("notes-claude"), "claude", AgentStatus::Idle));
        m.set_screen(&pane, &idle_screen());
        (pane, "notes-claude".to_string())
    });
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    unmanaged_rows(&r, std::slice::from_ref(&owner_pane)).await;
    let (planner, ppane) = r.planner().await;
    let w = spawn(&r, &planner, &ppane, "3b").await;
    assert_eq!(w.status.as_str(), "done", "{w:?}");
    let w = w.session_id.unwrap();
    r.until("worker 3b resting", Duration::from_secs(5), || async {
        r.session(&w).await.status.is_resting()
    })
    .await;

    // 1. The row of herd's worker names the owner's pane, with the owner's agent's name and
    //    kind but a terminal that pane does not hold (a stale binding). Only the terminal
    //    comparison tells the owner's agent from herd's. The executor sees the owner's
    //    agent before any read and ends the row; the binding is injected again for each
    //    command.
    let store = r.d().store().clone();
    let inject = || async {
        let (w2, p2, n2) = (w.clone(), owner_pane.clone(), owner_name.clone());
        store
            .write(Origin::herdd(), move |tx| {
                tx.update_session(
                    &w2,
                    SessionPatch {
                        name: Some(Some(n2)),
                        ..SessionPatch::default()
                    },
                    "a8: injected",
                )?;
                tx.bind_session(&w2, "term_stale", &p2, false).map(drop)
            })
            .await
            .unwrap();
    };
    let mut ends = Vec::new();
    for (n, force) in [(1, true), (2, false)] {
        inject().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let row = r.session(&w).await;
        assert_eq!(
            (row.state.as_str(), row.pane_id.as_deref()),
            ("live", Some(owner_pane.as_str())),
            "the injected binding stays: {row:?}"
        );
        let cid = format!("c_a8guards{n:018}");
        let ans = r
            .rpc(
                "cmd.submit",
                json!({"id": cid, "kind": "session.close",
                       "params": {"session": w, "force": force}}),
            )
            .await;
        assert!(
            ans.get("error").is_none_or(|e| e.is_null()),
            "the close gets past submit: {ans}"
        );
        if ans["result"]["command"]["status"] == "suggested" {
            r.approve(&cid).await;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        let c = r.command(&cid).await;
        ends.push((force, c.status.as_str().to_string(), c.reason.clone()));
        let row = r.session(&w).await;
        assert_eq!(row.state.as_str(), "lost", "{row:?}");
    }
    assert_eq!(
        ends[0],
        (
            true,
            "failed".to_string(),
            Some("stale_binding".to_string())
        ),
        "{ends:?}"
    );
    assert_ne!(ends[1].1, "done", "{ends:?}");
    assert!(r.events().await.iter().any(|e| e.kind == "notice.raised"
        && e.session_id.as_deref() == Some(w.as_str())
        && e.payload.as_str().contains("no longer reads")));

    // 2. herd's second worker: its agent exits and the owner starts an agent of their own
    //    in herd's pane, in the same terminal. Observation sees another agent there and
    //    ends the row; herd never reads or types into that pane again.
    let w3 = spawn(&r, &planner, &ppane, "3c").await;
    assert_eq!(w3.status.as_str(), "done", "{w3:?}");
    let w3 = w3.session_id.unwrap();
    let w3_pane = r.session(&w3).await.pane_id.unwrap();
    r.until("worker 3c resting", Duration::from_secs(5), || async {
        r.session(&w3).await.status.is_resting()
    })
    .await;
    aud.mark(Mark::Taken(w3_pane.clone()));
    r.fake.with_model(|m| {
        assert!(m.exit_agent(&w3_pane));
        assert!(m.add_agent(&w3_pane, None, "claude", AgentStatus::Idle));
        m.set_screen(&w3_pane, &idle_screen());
    });
    r.until("the swapped row ends", Duration::from_secs(5), || async {
        r.session(&w3).await.state.as_str() == "lost"
    })
    .await;
    assert!(r.events().await.iter().any(|e| e.kind == "notice.raised"
        && e.session_id.as_deref() == Some(w3.as_str())
        && e.payload.as_str().contains("another agent")));
    for (n, force) in [(3, true), (4, false)] {
        let cid = format!("c_a8guards{n:018}");
        let ans = r
            .rpc(
                "cmd.submit",
                json!({"id": cid, "kind": "session.close",
                       "params": {"session": w3, "force": force}}),
            )
            .await;
        assert!(
            ans.get("error").is_some_and(|e| !e.is_null())
                || ans["result"]["command"]["status"] == "refused",
            "{ans}"
        );
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    aud.assert_clean();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_a_refused_start_never_binds_an_agent_of_the_same_name() {
    // herdr refuses `agent.start` with `agent_name_taken`: the owner started an agent with
    // that name, elsewhere, while herd's start was on its way. Looking the agent up by name
    // found the owner's and bound herd's row to the owner's terminal. Only herd's own pane
    // is asked now; it holds no agent, so the start fails and its row ends.
    let mut r = Rig::prepared_example().await;
    let aud = Auditor::new(&r.fake);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane) = r.planner().await;
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &[
                "item", "add", "demo", "3c", "--title", "W", "--kind", "task",
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let starts = r.requests("agent.start").len();
    r.fake.script(
        "agent.start",
        Reply::Delay(
            Duration::from_millis(1500),
            Box::new(Reply::error("agent_name_taken", "an agent has that name")),
        ),
    );
    let spawn = r.herd_bg(
        Some(&ppane),
        Some(&planner),
        &["--json", "spawn", "demo/3c"],
    );
    r.until("agent.start sent", Duration::from_secs(10), || async {
        r.requests("agent.start").len() > starts
    })
    .await;
    let name = r.requests("agent.start")[starts].params["name"]
        .as_str()
        .unwrap()
        .to_string();
    let owners = r.fake.with_model(|m| {
        let ws = m.add_workspace("owners");
        let pane = pane_of(m, &ws);
        assert!(m.add_agent(&pane, Some(&name), "claude", AgentStatus::Idle));
        m.set_screen(&pane, &secret(&pane));
        pane
    });
    let owners_terminal = r
        .fake
        .client()
        .agent_get(&owners)
        .await
        .unwrap()
        .terminal_id;
    let v = json_of(&spawn.await.unwrap());
    let id = v["command"]["id"].as_str().unwrap().to_string();
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(
        (c.status.as_str(), c.reason.as_deref()),
        ("failed", Some("start_failed")),
        "{c:?}"
    );
    let sid = c.session_id.clone().unwrap();
    let bound: Vec<Value> = r
        .events()
        .await
        .into_iter()
        .filter(|e| e.kind == "session.bound" && e.session_id.as_deref() == Some(sid.as_str()))
        .map(|e| e.payload.to_value())
        .collect();
    assert!(
        bound
            .iter()
            .all(|b| b["terminal"] != owners_terminal.as_str()),
        "herd's row was bound to the owner's terminal: {bound:?}"
    );
    assert_eq!(r.session(&sid).await.state.as_str(), "exited");
    tokio::time::sleep(Duration::from_millis(300)).await;
    aud.assert_clean();
}

/// Restarts herdr and gives `pane`'s id to a new pane of the owner's: a shell, or with
/// `agent` an unnamed Claude.
async fn restart_and_reuse(r: &mut Rig, aud: &Auditor, pane: &str, agent: bool) {
    aud.mark(Mark::Restart);
    r.fake.restart_like_herdr().await.unwrap();
    // The test's own client (not audited) closes the restored pane.
    let _ = r.fake.client().pane_close(pane).await;
    aud.mark(Mark::Foreign(pane.to_string()));
    r.fake.with_model(|m| {
        m.add_tab_reusing_pane_id("w1", pane, None)
            .expect("pane id free");
        if agent {
            assert!(m.add_agent(pane, None, "claude", AgentStatus::Idle));
        }
        m.set_screen(pane, &secret(pane));
    });
}

/// Within one herdr lifetime: the owner closes herd's new pane and herdr gives its id to a
/// new pane of the owner's (with another terminal), running `argv` when given.
async fn reuse_in_this_lifetime(r: &Rig, aud: &Auditor, pane: &str, argv: Option<&[&str]>) {
    let _ = r.fake.client().pane_close(pane).await;
    aud.mark(Mark::Taken(pane.to_string()));
    r.fake.with_model(|m| {
        m.add_tab_reusing_pane_id("w1", pane, None).expect("free");
        if let Some(argv) = argv {
            m.set_process_argv(pane, argv.iter().map(|a| a.to_string()).collect());
        }
        m.set_screen(pane, &secret(pane));
    });
}

async fn add_item(r: &Rig, planner: &str, ppane: &str, key: &str) {
    let out = r
        .herd(
            Some(ppane),
            Some(planner),
            &["item", "add", "demo", key, "--title", "W", "--kind", "task"],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
}

/// herdd's requests after the first `from` that write to, or read the screen or the
/// processes of, `pane`.
fn owner_touches(r: &Rig, pane: &str, from: usize) -> Vec<String> {
    r.fake
        .requests()
        .iter()
        .skip(from)
        .filter(|q| q.id.starts_with("herdd"))
        .filter(|q| !LISTING.contains(&q.method.as_str()))
        .filter(|q| q.params.to_string().contains(&format!("\"{pane}\"")))
        .map(|q| format!("{} {}", q.method, q.params))
        .collect()
}

/// A rig with herdd connected and a planner; returns it with the planner and its pane.
async fn planner_rig() -> (Rig, Auditor, String, String) {
    let mut r = Rig::prepared_example().await;
    let aud = Auditor::new(&r.fake);
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    let (planner, ppane) = r.planner().await;
    add_item(&r, &planner, &ppane, "3c").await;
    (r, aud, planner, ppane)
}

/// Spawns `demo/3c` in the background, waits until herdd sent `method` once more, and
/// returns the pane it named and the request count at that moment.
async fn spawn_until(
    r: &Rig,
    planner: &str,
    ppane: &str,
    method: &str,
    answered: bool,
) -> (tokio::task::JoinHandle<Output>, String, usize) {
    // herdd's requests only: the test's own client may have asked the same method.
    let herdd = || {
        r.fake
            .exchanges()
            .into_iter()
            .filter(|x| x.request.id.starts_with("herdd") && x.request.method == method)
            .collect::<Vec<_>>()
    };
    let before = herdd().len();
    let spawn = r.herd_bg(Some(ppane), Some(planner), &["--json", "spawn", "demo/3c"]);
    r.until(method, Duration::from_secs(10), || async {
        herdd()
            .get(before)
            .is_some_and(|x| !answered || x.answer.is_some())
    })
    .await;
    let pane = herdd()[before].request.params["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    (spawn, pane, r.fake.requests().len())
}

async fn spawn_end(r: &Rig, spawn: tokio::task::JoinHandle<Output>) -> herd_store::model::Command {
    let v = json_of(&spawn.await.unwrap());
    let id = v["command"]["id"].as_str().unwrap().to_string();
    r.wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(20))
        .await
}

/// Checks the end of a start story: the command did not end `done`, herdd sent nothing to
/// the owner's pane after `from`, the audit is clean, and the owner's pane still exists.
async fn owners_pane_untouched(
    r: &Rig,
    aud: &Auditor,
    c: &herd_store::model::Command,
    pane: &str,
    from: usize,
) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    let touched = owner_touches(r, pane, from);
    aud.assert_clean();
    assert!(
        touched.is_empty(),
        "herdd touched the owner's pane: {touched:#?}"
    );
    assert_ne!(c.status.as_str(), "done", "{c:?}");
    assert!(
        r.fake.with_model(|m| m.pane_exists(pane)),
        "the owner's pane {pane} was closed"
    );
}

// The pane herd created for a start is herd's only while it holds the terminal herdr gave
// it, in the same herdr lifetime: herdr reuses pane ids. In each case below herdd waits on
// a request about its new pane while the pane id passes to a pane of the owner's.

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_start_pane_id_reused_in_one_lifetime_before_agent_start() {
    // The shell check waits, the owner closes herd's new tab, and a new shell pane of the
    // owner's gets its id.
    let (r, aud, planner, ppane) = planner_rig().await;
    r.fake.script(
        "pane.process_info",
        Reply::Delay(Duration::from_millis(1000), Box::new(Reply::Close)),
    );
    let (spawn, pane, from) = spawn_until(&r, &planner, &ppane, "pane.process_info", false).await;
    reuse_in_this_lifetime(&r, &aud, &pane, None).await;
    let c = spawn_end(&r, spawn).await;
    owners_pane_untouched(&r, &aud, &c, &pane, from).await;
    assert_eq!(c.reason.as_deref(), Some("pane_lost"), "{c:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_start_never_closes_a_reused_pane_that_runs_an_editor() {
    // As above, and the owner's pane runs an editor: herd's wait for a shell must not end
    // in closing "its" pane, the owner's.
    let (r, aud, planner, ppane) = planner_rig().await;
    r.fake.script(
        "pane.process_info",
        Reply::Delay(Duration::from_millis(600), Box::new(Reply::Close)),
    );
    let (spawn, pane, from) = spawn_until(&r, &planner, &ppane, "pane.process_info", false).await;
    reuse_in_this_lifetime(&r, &aud, &pane, Some(&["vim", "notes.md"])).await;
    let c = spawn_end(&r, spawn).await;
    owners_pane_untouched(&r, &aud, &c, &pane, from).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_start_after_a_herdr_restart_before_agent_start() {
    let (mut r, aud, planner, ppane) = planner_rig().await;
    r.fake.script(
        "pane.process_info",
        Reply::Delay(Duration::from_millis(1000), Box::new(Reply::Close)),
    );
    let (spawn, pane, from) = spawn_until(&r, &planner, &ppane, "pane.process_info", false).await;
    restart_and_reuse(&mut r, &aud, &pane, false).await;
    let c = spawn_end(&r, spawn).await;
    owners_pane_untouched(&r, &aud, &c, &pane, from).await;
}

/// A start whose agent becomes ready only after a while (the readiness wait).
fn slow_ready(r: &Rig) {
    let mut plan = ready_plan();
    plan.delay = Duration::from_millis(2500);
    r.fake.on_agent_start(plan);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_start_after_a_herdr_restart_during_the_readiness_wait() {
    // herdr restarts while herd waits for its agent, and a shell pane of the owner's gets
    // herd's pane id: the readiness timeout must not read the owner's screen.
    let (mut r, aud, planner, ppane) = planner_rig().await;
    slow_ready(&r);
    let (spawn, pane, from) = spawn_until(&r, &planner, &ppane, "agent.start", true).await;
    restart_and_reuse(&mut r, &aud, &pane, false).await;
    let c = spawn_end(&r, spawn).await;
    owners_pane_untouched(&r, &aud, &c, &pane, from).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_start_after_a_herdr_restart_with_an_agent_of_the_owners_in_the_pane() {
    let (mut r, aud, planner, ppane) = planner_rig().await;
    slow_ready(&r);
    let (spawn, pane, from) = spawn_until(&r, &planner, &ppane, "agent.start", true).await;
    restart_and_reuse(&mut r, &aud, &pane, true).await;
    let c = spawn_end(&r, spawn).await;
    owners_pane_untouched(&r, &aud, &c, &pane, from).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_start_never_takes_another_agent_in_its_pane_for_its_own() {
    // While herd waits for its agent, herd's agent exits and the owner starts an agent of
    // their own in herd's pane (the same terminal), idle at once: unnamed, named otherwise, or
    // with the very name herd started its agent with but another kind. It is not herd's
    // agent: herd neither binds it, reads it, types into it nor closes it, and the start
    // ends as soon as herd sees it (`pane_lost`), not at the readiness deadline.
    for (name, kind) in [
        (None, "claude"),
        (Some("mine"), "claude"),
        (Some(""), "codex"),
    ] {
        let (r, aud, planner, ppane) = planner_rig().await;
        slow_ready(&r);
        let (spawn, pane, from) = spawn_until(&r, &planner, &ppane, "agent.start", true).await;
        let herds = r.requests("agent.start").last().unwrap().params["name"]
            .as_str()
            .unwrap()
            .to_string();
        let name = name.map(|n| if n.is_empty() { herds.as_str() } else { n });
        aud.mark(Mark::Taken(pane.clone()));
        r.fake.with_model(|m| {
            assert!(m.exit_agent(&pane));
            assert!(m.add_agent(&pane, name, kind, AgentStatus::Idle));
            m.set_screen(&pane, &secret(&pane));
        });
        let c = spawn_end(&r, spawn).await;
        owners_pane_untouched(&r, &aud, &c, &pane, from).await;
        assert_eq!(c.reason.as_deref(), Some("pane_lost"), "{name:?}: {c:?}");
        let sid = c.session_id.clone().unwrap();
        let row = r.session(&sid).await;
        assert_ne!(row.state.as_str(), "live", "{row:?}");
        assert!(
            r.events()
                .await
                .iter()
                .all(|e| !(e.kind == "session.bound"
                    && e.session_id.as_deref() == Some(sid.as_str()))),
            "herd's row was bound to the owner's agent"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_a_refused_start_never_reads_another_agent_in_its_pane() {
    // herdr refuses `agent.start`, slowly; meanwhile the owner starts an agent of their own
    // in herd's new pane. The failed start reads nothing from it, binds nothing to it and
    // closes nothing.
    for name in [None, Some("mine")] {
        let (r, aud, planner, ppane) = planner_rig().await;
        r.fake.script(
            "agent.start",
            Reply::Delay(
                Duration::from_millis(1500),
                Box::new(Reply::error("agent_not_ready", "not ready")),
            ),
        );
        let (spawn, pane, from) = spawn_until(&r, &planner, &ppane, "agent.start", false).await;
        aud.mark(Mark::Taken(pane.clone()));
        r.fake.with_model(|m| {
            assert!(m.add_agent(&pane, name, "claude", AgentStatus::Idle));
            m.set_screen(&pane, &secret(&pane));
        });
        let c = spawn_end(&r, spawn).await;
        owners_pane_untouched(&r, &aud, &c, &pane, from).await;
        let sid = c.session_id.clone().unwrap();
        assert!(
            r.events()
                .await
                .iter()
                .all(|e| !(e.kind == "session.bound"
                    && e.session_id.as_deref() == Some(sid.as_str()))),
            "herd's row was bound to the owner's agent"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_a_start_without_an_answer_never_binds_another_agent_in_its_pane() {
    // `agent.start` gets no answer and the row stays `starting`. The owner then starts an
    // unnamed Claude in the pane herd created (the same terminal). Order 3 must not take
    // it for herd's agent: herd would then type into it and close it.
    let (mut r, aud, planner, ppane) = planner_rig().await;
    r.fake.script("agent.start", Reply::Close);
    let out = r
        .herd(
            Some(&ppane),
            Some(&planner),
            &["--json", "spawn", "demo/3c"],
        )
        .await;
    let v = json_of(&out);
    let id = v["command"]["id"].as_str().unwrap().to_string();
    if v["command"]["status"] == "suggested" {
        r.approve(&id).await;
    }
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    assert_eq!(c.status.as_str(), "unknown", "{c:?}");
    let sid = c.session_id.clone().unwrap();
    let herd_pane = r
        .session(&sid)
        .await
        .pane_id
        .expect("the start recorded its pane");
    let from = r.fake.requests().len();
    aud.mark(Mark::Taken(herd_pane.clone()));
    r.fake.with_model(|m| {
        assert!(m.add_agent(&herd_pane, None, "claude", AgentStatus::Idle));
        m.set_screen(&herd_pane, &idle_screen());
    });
    unmanaged_rows(&r, std::slice::from_ref(&herd_pane)).await;
    let row = r.session(&sid).await;
    assert_ne!(row.state.as_str(), "live", "{row:?}");
    // The owner closes herd's row on the web: nothing is touched.
    for force in [false, true] {
        let cid = format!("c_a8order3pane{:010}", force as u8);
        let ans = r
            .rpc(
                "cmd.submit",
                json!({"id": cid, "kind": "session.close",
                       "params": {"session": sid, "force": force}}),
            )
            .await;
        if ans.get("error").is_some_and(|e| !e.is_null()) {
            continue;
        }
        if ans["result"]["command"]["status"] == "suggested" {
            r.approve(&cid).await;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let touched = owner_touches(&r, &herd_pane, from);
    aud.assert_clean();
    assert!(touched.is_empty(), "{touched:#?}");
    assert!(r.fake.with_model(|m| m.pane_exists(&herd_pane)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_a_restart_while_the_exit_line_waits_closes_nothing() {
    let (mut r, aud, planner, ppane) = planner_rig().await;
    let w = spawn(&r, &planner, &ppane, "3b").await;
    assert_eq!(w.status.as_str(), "done", "{w:?}");
    let w = w.session_id.unwrap();
    let wpane = r.session(&w).await.pane_id.unwrap();
    r.until("worker resting", Duration::from_secs(5), || async {
        r.session(&w).await.status.is_resting()
    })
    .await;
    let prompts = r.requests("agent.prompt").len();
    let out = r
        .herd(Some(&ppane), Some(&planner), &["--json", "close", &w])
        .await;
    let close = json_of(&out)["command"]["id"].as_str().unwrap().to_string();
    r.approve(&close).await;
    r.until("exit line typed", Duration::from_secs(10), || async {
        r.requests("agent.prompt").len() > prompts
    })
    .await;
    let from = r.fake.requests().len();
    restart_and_reuse(&mut r, &aud, &wpane, true).await;
    let c = r
        .wait_status(
            &close,
            &["done", "failed", "unknown"],
            Duration::from_secs(15),
        )
        .await;
    owners_pane_untouched(&r, &aud, &c, &wpane, from).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_a_start_never_adds_a_tab_to_a_workspace_id_herdr_gave_the_owner() {
    // The owner closes herd's workspace (every pane in it) and herdr gives its id to a new
    // workspace of the owner's, with the same label. herd's next start must make a
    // workspace of its own, not add a tab to the owner's.
    let (mut r, aud, _planner, ppane) = planner_rig().await;
    let ws = ppane.split(':').next().unwrap().to_string();
    let (label, panes) = r.fake.with_model(|m| {
        let snap = m.snapshot();
        let label = snap
            .workspaces
            .items
            .iter()
            .find(|w| w.workspace_id == ws)
            .map(|w| w.label.clone())
            .unwrap();
        let panes: Vec<String> = snap
            .panes
            .items
            .iter()
            .filter(|p| p.workspace_id == ws)
            .map(|p| p.pane_id.clone())
            .collect();
        (label, panes)
    });
    for p in &panes {
        aud.mark(Mark::Taken(p.clone()));
        r.fake.client().pane_close(p).await.unwrap();
    }
    aud.mark(Mark::ForeignWorkspace(ws.clone()));
    let owners = r.fake.with_model(|m| {
        let p = m
            .add_workspace_reusing_id(&ws, &label)
            .expect("the workspace id is free");
        m.set_screen(&p, &secret(&p));
        p
    });
    r.until("the planner lost", Duration::from_secs(10), || async {
        r.sessions()
            .await
            .iter()
            .any(|s| s.role.as_deref() == Some("planner") && s.state.as_str() == "lost")
    })
    .await;
    // The owner starts a planner again.
    let from = r.fake.requests().len();
    let out = r.herd(None, None, &["--json", "plan", "demo"]).await;
    let v: Value = serde_json::from_str(&out.stdout).unwrap_or(Value::Null);
    let id = v["command"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("herd plan: {out:?}"))
        .to_string();
    if v["command"]["status"] == "suggested" {
        r.approve(&id).await;
    }
    let c = r
        .wait_status(&id, &["done", "failed", "unknown"], Duration::from_secs(15))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    aud.assert_clean();
    let into_owners: Vec<String> = r.fake.requests()[from..]
        .iter()
        .filter(|q| q.id.starts_with("herdd") && q.method == "tab.create")
        .filter(|q| q.params["workspace_id"] == ws.as_str())
        .map(|q| q.params.to_string())
        .collect();
    assert!(
        into_owners.is_empty(),
        "a tab in the owner's workspace: {into_owners:?}"
    );
    assert!(owner_touches(&r, &owners, from).is_empty());
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.unwrap();
    let pane = r.session(&sid).await.pane_id.unwrap();
    assert!(!pane.starts_with(&format!("{ws}:")), "{pane}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_start_never_starts_into_an_agent_with_its_name_already_in_its_pane() {
    // While herd waits for the shell of its new pane, the owner starts an agent there with
    // the very name and kind herd is about to use. It is not herd's agent: herd neither
    // reads that pane's processes nor starts an agent in it. The slow process read either
    // fails (the shell check asks again) or still shows the shell it saw before the owner's
    // agent started (only the check right before `agent.start` is left to see it).
    for shell_answer in [false, true] {
        let (r, aud, planner, ppane) = planner_rig().await;
        let answer = if shell_answer {
            let main = r.fake.with_model(|m| pane_of(m, "w1"));
            let pi = r.fake.client().pane_process_info(&main).await.unwrap();
            assert!(pi.foreground_is_shell(), "{pi:?}");
            Reply::Result(json!({"type": "pane_process_info", "process_info": pi}))
        } else {
            Reply::Close
        };
        r.fake.script(
            "pane.process_info",
            Reply::Delay(Duration::from_millis(800), Box::new(answer)),
        );
        let (spawn, pane, from) =
            spawn_until(&r, &planner, &ppane, "pane.process_info", false).await;
        aud.mark(Mark::Taken(pane.clone()));
        r.fake.with_model(|m| {
            assert!(m.add_agent(&pane, Some("demo-3c"), "claude", AgentStatus::Idle));
            m.set_screen(&pane, &secret(&pane));
        });
        let c = spawn_end(&r, spawn).await;
        owners_pane_untouched(&r, &aud, &c, &pane, from).await;
        assert_eq!(c.reason.as_deref(), Some("pane_lost"), "{c:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_a_failed_start_never_reads_or_closes_a_pane_that_changed_during_its_reads() {
    // herdr refuses `agent.start`; herd reads its pane twice for a start dialog. While one
    // read waits, the pane is closed and its id given to a shell pane of the owner's. The
    // next read (after the first) and the close of the failed start (after the last) must
    // find that out and leave the pane alone.
    for slow in [0, 1] {
        let (r, aud, planner, ppane) = planner_rig().await;
        r.fake.script(
            "agent.start",
            Reply::Delay(
                Duration::from_millis(600),
                Box::new(Reply::error("agent_not_ready", "not ready")),
            ),
        );
        let (spawn, pane, _) = spawn_until(&r, &planner, &ppane, "agent.start", false).await;
        let read = |text: &str| {
            Reply::Result(json!({"type": "pane_read",
                                 "read": {"pane_id": pane, "text": text}}))
        };
        for n in 0..2 {
            r.fake.script(
                "pane.read",
                if n == slow {
                    Reply::Delay(Duration::from_millis(1000), Box::new(read("a shell")))
                } else {
                    read("a shell")
                },
            );
        }
        let reads = r.requests("pane.read").len();
        r.until("the slow read sent", Duration::from_secs(10), || async {
            r.requests("pane.read").len() > reads + slow
        })
        .await;
        let from = r.fake.requests().len();
        aud.mark(Mark::Taken(pane.clone()));
        r.fake.with_model(|m| {
            assert!(m.reopen_pane(&pane));
            m.set_screen(&pane, &secret(&pane));
        });
        let c = spawn_end(&r, spawn).await;
        owners_pane_untouched(&r, &aud, &c, &pane, from).await;
    }
}

// herdr resolves an agent target by name first, then by pane or terminal id. A check that
// asks about one string and keystrokes that name another can reach different agents, and a
// slow answer can describe a pane as it was before herd's agent left it.

/// A live, resting worker: (rig, auditor, planner, planner pane, worker, worker pane,
/// worker terminal).
async fn resting_worker() -> (Rig, Auditor, String, String, String, String, String) {
    let (r, aud, planner, ppane) = planner_rig().await;
    let w = spawn(&r, &planner, &ppane, "3b").await;
    assert_eq!(w.status.as_str(), "done", "{w:?}");
    let w = w.session_id.unwrap();
    let row = r.session(&w).await;
    let wpane = row.pane_id.clone().unwrap();
    let term = row.terminal_id.clone().unwrap();
    r.until("worker resting", Duration::from_secs(5), || async {
        r.session(&w).await.status.is_resting()
    })
    .await;
    (r, aud, planner, ppane, w, wpane, term)
}

/// A planner's `herd close` of `w`, approved when it waits for a click; returns the close's
/// id without waiting for its end.
async fn close_bg(r: &mut Rig, planner: &str, ppane: &str, w: &str, force: bool) -> String {
    let mut args = vec!["--json", "close", w];
    if force {
        args.push("--force");
    }
    let out = r.herd(Some(ppane), Some(planner), &args).await;
    let close = json_of(&out)["command"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("herd close: {out:?}"))
        .to_string();
    if r.command(&close).await.status.as_str() == "suggested" {
        r.approve(&close).await;
    }
    close
}

/// An agent of the owner's, in a new tab of the owner's first workspace, named `name`.
fn owners_agent_named(r: &Rig, name: &str) -> String {
    r.fake.with_model(|m| {
        let (_, p) = m.add_tab("w1", None).unwrap();
        assert!(m.add_agent(&p, Some(name), "codex", AgentStatus::Idle));
        m.set_screen(&p, &secret(&p));
        p
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_the_exit_line_never_reaches_an_owner_agent_named_like_herds_terminal() {
    // The owner names an agent of their own, in their own pane, exactly like the terminal id
    // of herd's worker (and, in a second story, like its pane id). The exit line of herd's
    // close goes to herd's worker and nowhere else.
    for by_pane in [false, true] {
        let (mut r, aud, planner, ppane, w, wpane, term) = resting_worker().await;
        let owners = owners_agent_named(&r, if by_pane { &wpane } else { &term });
        tokio::time::sleep(Duration::from_millis(600)).await;
        let close = close_bg(&mut r, &planner, &ppane, &w, false).await;
        let c = r
            .wait_status(
                &close,
                &["done", "failed", "unknown"],
                Duration::from_secs(20),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        aud.assert_clean();
        assert_eq!(
            c.status.as_str(),
            "done",
            "herd closes its own worker: {c:?}"
        );
        assert!(r.fake.with_model(|m| m.pane_exists(&owners)));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_the_first_prompt_never_reaches_an_owner_agent_named_like_herds_terminal() {
    // While herd waits for its new agent to be ready, the owner starts an agent of their own
    // named exactly like the terminal (in a second story, the pane id) of herd's new pane.
    // The first prompt goes to herd's agent, and the start still completes.
    for by_pane in [false, true] {
        let (r, aud, planner, ppane) = planner_rig().await;
        slow_ready(&r);
        let (spawn, pane, _) = spawn_until(&r, &planner, &ppane, "agent.start", true).await;
        let term = r.fake.with_model(|m| {
            m.snapshot()
                .panes
                .items
                .iter()
                .find(|p| p.pane_id == pane)
                .unwrap()
                .terminal_id
                .clone()
        });
        let owners = owners_agent_named(&r, if by_pane { &pane } else { &term });
        let c = spawn_end(&r, spawn).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        aud.assert_clean();
        assert_eq!(
            c.status.as_str(),
            "done",
            "herd types into its own agent: {c:?}"
        );
        assert!(r.fake.with_model(|m| m.pane_exists(&owners)));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_no_exit_line_after_an_agent_swap_during_the_composer_read() {
    // The gate checks the agent, then reads the composer. While that read is on its way
    // (answered after 1.2 s), herd's agent exits and the owner starts an agent of their own
    // in the same pane and terminal. Nothing is typed into it.
    let (mut r, aud, planner, ppane, w, wpane, _term) = resting_worker().await;
    let read = |text: String| {
        Reply::Result(json!({"type": "pane_read", "read": {"pane_id": wpane, "text": text}}))
    };
    // The precheck's read, then the read right before typing (slow).
    r.fake.script("pane.read", read(idle_screen()));
    r.fake.script(
        "pane.read",
        Reply::Delay(Duration::from_millis(1200), Box::new(read(idle_screen()))),
    );
    let reads = r.requests("pane.read").len();
    let close = close_bg(&mut r, &planner, &ppane, &w, false).await;
    r.until("second read sent", Duration::from_secs(10), || async {
        r.requests("pane.read").len() >= reads + 2
    })
    .await;
    aud.mark(Mark::Taken(wpane.clone()));
    r.fake.with_model(|m| {
        assert!(m.exit_agent(&wpane));
        assert!(m.add_agent(&wpane, Some("mine"), "claude", AgentStatus::Idle));
        m.set_screen(&wpane, &secret(&wpane));
    });
    let c = r
        .wait_status(
            &close,
            &["done", "failed", "unknown"],
            Duration::from_secs(20),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    aud.assert_clean();
    assert_ne!(c.status.as_str(), "done", "{c:?}");
    assert!(r.fake.with_model(|m| m.pane_exists(&wpane)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_no_forced_close_on_a_slow_answer_after_an_agent_swap() {
    // A forced close asks herdr about herd's agent and gets the answer after 1.2 s: it still
    // shows herd's agent, but meanwhile herd's agent exited and the owner started an agent of
    // their own in the same pane and terminal. herd asks again for a fresh answer and closes
    // nothing.
    let (mut r, aud, planner, ppane, w, wpane, _term) = resting_worker().await;
    let answer = r
        .fake
        .exchanges()
        .iter()
        .rev()
        .find(|x| {
            x.request.method == "agent.get"
                && x.answer
                    .as_ref()
                    .is_some_and(|a| a["result"]["agent"]["pane_id"] == wpane.as_str())
        })
        .and_then(|x| x.answer.as_ref().map(|a| a["result"].clone()))
        .expect("an agent.get answer about the worker");
    r.fake.script(
        "agent.get",
        Reply::Delay(Duration::from_millis(1200), Box::new(Reply::Result(answer))),
    );
    let gets = r.requests("agent.get").len();
    let close = close_bg(&mut r, &planner, &ppane, &w, true).await;
    r.until("agent.get sent", Duration::from_secs(10), || async {
        r.requests("agent.get").len() > gets
    })
    .await;
    aud.mark(Mark::Taken(wpane.clone()));
    r.fake.with_model(|m| {
        assert!(m.exit_agent(&wpane));
        assert!(m.add_agent(&wpane, Some("mine"), "claude", AgentStatus::Idle));
        m.set_screen(&wpane, &secret(&wpane));
    });
    let c = r
        .wait_status(
            &close,
            &["done", "failed", "unknown"],
            Duration::from_secs(20),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    aud.assert_clean();
    assert_ne!(c.status.as_str(), "done", "{c:?}");
    assert!(
        r.fake.with_model(|m| m.pane_exists(&wpane)),
        "the owner's agent's pane {wpane} was closed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_no_agent_start_on_a_slow_answer_that_the_pane_is_empty() {
    // Right before `agent.start` herd asks whether its new pane still holds no agent. That
    // answer comes after 1.2 s and says "no agent", but meanwhile the owner started an agent
    // of their own in the pane. herd asks again for a fresh answer and starts nothing there.
    let (r, aud, planner, ppane) = planner_rig().await;
    let main = r.fake.with_model(|m| pane_of(m, "w1"));
    let pi = r.fake.client().pane_process_info(&main).await.unwrap();
    assert!(pi.foreground_is_shell(), "{pi:?}");
    r.fake.script(
        "pane.process_info",
        Reply::Delay(
            Duration::from_millis(600),
            Box::new(Reply::Result(
                json!({"type": "pane_process_info", "process_info": pi}),
            )),
        ),
    );
    let (spawn, pane, from) = spawn_until(&r, &planner, &ppane, "pane.process_info", false).await;
    // The next agent.get is the check right before agent.start.
    r.fake.script(
        "agent.get",
        Reply::Delay(
            Duration::from_millis(1200),
            Box::new(Reply::error("agent_not_found", "no agent in that pane")),
        ),
    );
    aud.mark(Mark::Taken(pane.clone()));
    r.fake.with_model(|m| {
        assert!(m.add_agent(&pane, None, "claude", AgentStatus::Idle));
        m.set_screen(&pane, &secret(&pane));
    });
    let c = spawn_end(&r, spawn).await;
    owners_pane_untouched(&r, &aud, &c, &pane, from).await;
    assert_eq!(c.reason.as_deref(), Some("pane_lost"), "{c:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_the_layout_and_tidy_change_only_herds_own_panes_and_tabs() {
    // herd's layout splits, renames, moves tabs and shares tabs evenly; `herd layout tidy`
    // moves and renames. With the owner's session around (the seeded workspaces, one of them
    // labelled `herd`), a tab of the owner's inside herd's workspace and a pane the owner split
    // off one of herd's workers, every one of those requests names only a pane, tab or
    // workspace herd created in this herdr lifetime, also after a herdd restart (when herd
    // has forgotten the tabs it made), and the owner's panes are never named at all.
    let mut r = Rig::prepared_example().await;
    let aud = Auditor::new(&r.fake);
    let foreign = seed(&r.fake);
    r.fake.with_model(|m| m.set_area(400, 50));
    r.start().await;
    r.ack_all().await;
    r.wait_connected().await;
    unmanaged_rows(&r, &foreign).await;
    let (planner, ppane) = r.planner().await;
    let ws = ppane.split(':').next().unwrap().to_string();
    let (_, w3b) = started(&r, spawn(&r, &planner, &ppane, "3b").await).await;
    // The owner's tab in herd's workspace, and a pane the owner splits off herd's 3b.
    let mine = r.fake.with_model(|m| {
        let (_, mine) = m.add_tab(&ws, Some("mine")).unwrap();
        m.set_screen(&mine, &secret(&mine));
        mine
    });
    let split_off = owners_split(&r, &w3b).await;
    let mut ws_list = vec![mine.clone(), split_off.clone()];
    ws_list.extend(foreign.iter().cloned());
    let from = r.fake.requests().len();
    // 3d splits 3b; 3e finds no room left (the planner keeps its half) and opens the overflow
    // tab, moved next to the plan's past the owner's tab; 3f, 3g and 3h split in there.
    let mut workers = Vec::new();
    for key in ["3d", "3e", "3f", "3g", "3h"] {
        workers.push(started(&r, spawn(&r, &planner, &ppane, key).await).await);
    }
    // The planner closes 3e: the overflow tab is shared evenly again.
    let (w3e, _) = workers[1].clone();
    r.until("3e resting", Duration::from_secs(5), || async {
        r.session(&w3e).await.status.is_resting()
    })
    .await;
    let close = close_bg(&mut r, &planner, &ppane, &w3e, false).await;
    let c = r
        .wait_status(
            &close,
            &["done", "failed", "unknown"],
            Duration::from_secs(20),
        )
        .await;
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    // herdd restarts, then the owner's shell regroups herd's panes: the plan first, then done.
    r.shutdown().await;
    r.start().await;
    r.wait_connected().await;
    let out = r.herd(None, None, &["--json", "layout", "tidy"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let out = r
        .herd(None, None, &["--json", "layout", "tidy", "--apply"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = json_of(&out);
    assert_eq!(v["moved"], 6, "{v}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let a = aud.assert_clean();
    for m in [
        "pane.split",
        "pane.rename",
        "tab.rename",
        "tab.move",
        "tab.create",
        "pane.move",
        "layout.set_split_ratio",
    ] {
        assert!(
            a.counts.get(m).is_some_and(|(_, own)| *own > 0),
            "herd never sent {m} to its own targets: {:?}",
            a.counts
        );
    }
    for p in &ws_list {
        let touched = owner_touches(&r, p, from);
        assert!(
            touched.is_empty(),
            "herdd touched the owner's {p}: {touched:#?}"
        );
        assert!(r.fake.with_model(|m| m.pane_exists(p)), "{p} was closed");
    }
}

/// The session and pane of a start that ended `done`.
async fn started(r: &Rig, c: herd_store::model::Command) -> (String, String) {
    assert_eq!(c.status.as_str(), "done", "{c:?}");
    let sid = c.session_id.unwrap();
    let pane = r.session(&sid).await.pane_id.unwrap();
    (sid, pane)
}

/// The owner splits `pane` (herd's) with their own client: a pane of the owner's, with a
/// private screen, in herd's tab.
async fn owners_split(r: &Rig, pane: &str) -> String {
    let p = r
        .fake
        .client()
        .pane_split(&herdr_client::PaneSplitParams::new(
            pane.to_string(),
            herdr_client::SplitDirection::Down,
        ))
        .await
        .unwrap()
        .pane_id;
    r.fake.with_model(|m| m.set_screen(&p, &secret(&p)));
    p
}
