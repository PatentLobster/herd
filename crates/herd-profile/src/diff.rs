//! What an acknowledgement would install, for the owner's review: a small line
//! diff in unified form, one sentence per change, and the argv of every command rule.
//!
//! The diff strips the common head and tail, then runs a longest-common-subsequence table on
//! the middle when it is small enough; past that it shows the whole middle as replaced, which
//! is still correct, only less tidy. Profile files are short, so the table is the usual case.

use std::collections::{BTreeMap, BTreeSet};

use herd_protocol::{CommandKind, Level};

use crate::files::{self, PolicyToml, RulesToml};
use crate::policy::compiled_default;

/// The largest diff text [`unified`] returns, and the largest input it diffs line by line.
pub const DIFF_CAP: usize = 256 * 1024;

/// Above this many cells the middle is shown as replaced instead of diffed line by line.
const TABLE_CELLS: usize = 4_000_000;

/// Lines of context around each change.
const CONTEXT: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Same(usize, usize),
    Del(usize),
    Add(usize),
}

fn ops(a: &[&str], b: &[&str]) -> Vec<Op> {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (am, bm) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let mut out: Vec<Op> = (0..head).map(|i| Op::Same(i, i)).collect();
    let (n, m) = (am.len(), bm.len());
    if n > 0 && m > 0 && n.saturating_mul(m) <= TABLE_CELLS {
        // lcs[i][j]: the longest common subsequence of am[i..] and bm[j..]. The smaller side
        // is at most 2000 lines here, so u16 holds every length.
        let w = m + 1;
        let mut lcs = vec![0u16; (n + 1) * w];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * w + j] = if am[i] == bm[j] {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if am[i] == bm[j] {
                out.push(Op::Same(head + i, head + j));
                i += 1;
                j += 1;
            } else if lcs[(i + 1) * w + j] >= lcs[i * w + j + 1] {
                out.push(Op::Del(head + i));
                i += 1;
            } else {
                out.push(Op::Add(head + j));
                j += 1;
            }
        }
        out.extend((i..n).map(|i| Op::Del(head + i)));
        out.extend((j..m).map(|j| Op::Add(head + j)));
    } else {
        out.extend((0..n).map(|i| Op::Del(head + i)));
        out.extend((0..m).map(|j| Op::Add(head + j)));
    }
    out.extend((0..tail).map(|k| Op::Same(a.len() - tail + k, b.len() - tail + k)));
    out
}

/// A unified diff from `old` to `new` with three lines of context, headed `--- old_name` and
/// `+++ new_name`; empty when the texts are equal. The second value is true when the text
/// was cut at [`DIFF_CAP`] (at a line end).
pub fn unified(old: &str, new: &str, old_name: &str, new_name: &str) -> (String, bool) {
    if old == new {
        return (String::new(), false);
    }
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let ops = ops(&a, &b);
    let mut out = format!("--- {old_name}\n+++ {new_name}\n");
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, o)| !matches!(o, Op::Same(..)))
        .map(|(k, _)| k)
        .collect();
    let mut k = 0;
    while k < changed.len() {
        // One hunk: changes closer than twice the context share it.
        let start = changed[k].saturating_sub(CONTEXT);
        let mut last = changed[k];
        while k + 1 < changed.len() && changed[k + 1] <= last + 2 * CONTEXT + 1 {
            k += 1;
            last = changed[k];
        }
        let end = (last + CONTEXT + 1).min(ops.len());
        let hunk = &ops[start..end];
        let a_start = hunk
            .iter()
            .find_map(|o| match o {
                Op::Same(i, _) | Op::Del(i) => Some(*i),
                Op::Add(_) => None,
            })
            .unwrap_or_else(|| a_before(&ops[..start]));
        let b_start = hunk
            .iter()
            .find_map(|o| match o {
                Op::Same(_, j) | Op::Add(j) => Some(*j),
                Op::Del(_) => None,
            })
            .unwrap_or_else(|| b_before(&ops[..start]));
        let a_len = hunk.iter().filter(|o| !matches!(o, Op::Add(_))).count();
        let b_len = hunk.iter().filter(|o| !matches!(o, Op::Del(_))).count();
        let a_at = if a_len == 0 { a_start } else { a_start + 1 };
        let b_at = if b_len == 0 { b_start } else { b_start + 1 };
        out.push_str(&format!("@@ -{a_at},{a_len} +{b_at},{b_len} @@\n"));
        for o in hunk {
            let (mark, line) = match o {
                Op::Same(i, _) => (' ', a[*i]),
                Op::Del(i) => ('-', a[*i]),
                Op::Add(j) => ('+', b[*j]),
            };
            out.push(mark);
            out.push_str(line);
            out.push('\n');
        }
        k += 1;
    }
    cap(out)
}

/// The number of old lines before a hunk that starts with additions only.
fn a_before(ops: &[Op]) -> usize {
    ops.iter().filter(|o| !matches!(o, Op::Add(_))).count()
}

fn b_before(ops: &[Op]) -> usize {
    ops.iter().filter(|o| !matches!(o, Op::Del(_))).count()
}

fn cap(mut s: String) -> (String, bool) {
    if s.len() <= DIFF_CAP {
        return (s, false);
    }
    let mut end = DIFF_CAP;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let cut = s[..end].rfind('\n').map(|i| i + 1).unwrap_or(end);
    s.truncate(cut);
    (s, true)
}

fn level_of(p: &PolicyToml, k: CommandKind) -> Option<Level> {
    p.levels.get(&k).copied().or_else(|| compiled_default(k))
}

fn level_text(l: Option<Level>) -> &'static str {
    l.map(Level::as_str).unwrap_or("no level")
}

/// Every level, cap, deny, away, `[local]` and hint change from `a` to `l`, one sentence
/// each, such as "raises nudge.ci from suggest to auto".
pub fn policy_changes(a: &PolicyToml, l: &PolicyToml) -> Vec<String> {
    let mut out = Vec::new();
    let kinds: BTreeSet<CommandKind> = a.levels.keys().chain(l.levels.keys()).copied().collect();
    for k in kinds {
        let (before, after) = (level_of(a, k), level_of(l, k));
        if after > before {
            out.push(format!(
                "raises {} from {} to {}",
                k.as_str(),
                level_text(before),
                level_text(after)
            ));
        } else if after < before {
            out.push(format!(
                "lowers {} from {} to {}",
                k.as_str(),
                level_text(before),
                level_text(after)
            ));
        }
    }
    let caps: BTreeSet<CommandKind> = a.caps.keys().chain(l.caps.keys()).copied().collect();
    for k in caps {
        match (a.caps.get(&k), l.caps.get(&k)) {
            (Some(x), None) => out.push(format!(
                "removes the cap on {} (it was {} per session)",
                k.as_str(),
                x.per_session
            )),
            (None, Some(y)) => out.push(format!(
                "adds a cap on {} of {} per session",
                k.as_str(),
                y.per_session
            )),
            (Some(x), Some(y)) if y.per_session > x.per_session => out.push(format!(
                "raises the cap on {} from {} to {} per session",
                k.as_str(),
                x.per_session,
                y.per_session
            )),
            (Some(x), Some(y)) if y.per_session < x.per_session => out.push(format!(
                "lowers the cap on {} from {} to {} per session",
                k.as_str(),
                x.per_session,
                y.per_session
            )),
            _ => {}
        }
    }
    let set = |v: &[String]| v.iter().cloned().collect::<BTreeSet<String>>();
    let (da, dl) = (set(&a.deny.repos), set(&l.deny.repos));
    for r in da.difference(&dl) {
        out.push(format!("removes {r} from the deny list"));
    }
    for r in dl.difference(&da) {
        out.push(format!("adds {r} to the deny list"));
    }
    let kset = |v: &[CommandKind]| v.iter().copied().collect::<BTreeSet<CommandKind>>();
    let (ka, kl) = (kset(&a.away.kinds), kset(&l.away.kinds));
    for k in kl.difference(&ka) {
        out.push(format!("lets an away window raise {} to auto", k.as_str()));
    }
    for k in ka.difference(&kl) {
        out.push(format!(
            "no longer lets an away window raise {} to auto",
            k.as_str()
        ));
    }
    let (na, nl) = (kset(&a.away.new_work), kset(&l.away.new_work));
    for k in nl.difference(&na) {
        out.push(format!(
            "lets an away window opened for new work raise {} to auto",
            k.as_str()
        ));
    }
    for k in na.difference(&nl) {
        out.push(format!(
            "no longer lets an away window opened for new work raise {} to auto",
            k.as_str()
        ));
    }
    if l.away.max_hours != a.away.max_hours {
        let verb = if l.away.max_hours > a.away.max_hours {
            "raises"
        } else {
            "lowers"
        };
        out.push(format!(
            "{verb} the longest away window from {} to {} hours",
            a.away.max_hours, l.away.max_hours
        ));
    }
    if l.local.start > a.local.start {
        out.push(format!(
            "raises local.start from {} to {}: a session.start from your shell (any local \
             caller, also an agent without its pane variables) runs at session.start's level",
            a.local.start, l.local.start
        ));
    } else if l.local.start < a.local.start {
        out.push(format!(
            "lowers local.start from {} to {}: a session.start from your shell waits for a \
             click again",
            a.local.start, l.local.start
        ));
    }
    let workers = |n: u32| match n {
        1 => "1 worker".to_string(),
        n => format!("{n} workers"),
    };
    let in_one_plan = |n: u32| match n {
        0 => String::new(),
        n => format!(", at most {} at once in one plan", workers(n)),
    };
    match (a.dispatch, l.dispatch) {
        (None, None) => {}
        // Without `max_workers` the table brings cards only: herd starts none by itself.
        (None, Some(d)) => out.push(match d.max_workers {
            0 => format!(
                "adds [dispatch] without max_workers: herd files a dispatch.next card for \
                 each item that becomes ready and starts none by itself{}",
                in_one_plan(d.max_workers_per_plan)
            ),
            n => format!(
                "adds [dispatch]: herd files dispatch.next for each item that becomes ready, \
                 at that kind's level, and may start items by itself, at most {} at once{}",
                workers(n),
                in_one_plan(d.max_workers_per_plan)
            ),
        }),
        (Some(_), None) => out.push(
            "removes [dispatch]: herd files no dispatch.next, and withdraws the ones that wait"
                .to_string(),
        ),
        (Some(a), Some(l)) => {
            match (a.max_workers, l.max_workers) {
                (x, y) if x == y => {}
                (0, y) => out.push(format!(
                    "sets dispatch.max_workers to {y}: herd may start items by itself at the \
                     level of dispatch.next, at most {} at once",
                    workers(y)
                )),
                (x, 0) => out.push(format!(
                    "removes dispatch.max_workers (it was {x}): herd starts no item by itself \
                     and files cards instead"
                )),
                (x, y) => out.push(format!(
                    "{} dispatch.max_workers from {x} to {y} workers at once",
                    if y > x { "raises" } else { "lowers" }
                )),
            }
            match (a.max_workers_per_plan, l.max_workers_per_plan) {
                (x, y) if x == y => {}
                (0, y) => out.push(format!(
                    "sets dispatch.max_workers_per_plan: dispatch.next waits while {y} workers \
                     run at once in one plan"
                )),
                (x, 0) => out.push(format!(
                    "removes dispatch.max_workers_per_plan (it was {x}): dispatch.next no \
                     longer waits for workers running at once in one plan"
                )),
                (x, y) => out.push(format!(
                    "{} dispatch.max_workers_per_plan from {x} to {y} workers at once in one \
                     plan",
                    if y > x { "raises" } else { "lowers" }
                )),
            }
        }
    }
    match (a.cleanup, l.cleanup) {
        (None, Some(_)) => out.push(
            "adds [cleanup]: herd files close.done for each session that is safe to close, \
             and worktree.remove for its worktree once that close ran and wt says it can go, \
             each at that kind's level"
                .to_string(),
        ),
        (Some(_), None) => out.push(
            "removes [cleanup]: herd closes no finished session and removes no worktree by \
             itself"
                .to_string(),
        ),
        (Some(x), Some(y)) => {
            if x.rescue_days != y.rescue_days {
                out.push(format!(
                    "keeps the rescue of a removed worktree {} days instead of {}",
                    y.rescue_days, x.rescue_days
                ));
            }
            if x.rescue_max_mb != y.rescue_max_mb {
                out.push(format!(
                    "copies at most {} MB of a removed worktree's ignored files instead of {}",
                    y.rescue_max_mb, x.rescue_max_mb
                ));
            }
        }
        (None, None) => {}
    }
    if a.retired_hints && !l.retired_hints {
        out.push("removes [hints], which herd never used".to_string());
    }
    if a.hand_back != l.hand_back {
        let p = l.hand_back.parked;
        out.push(format!(
            "hand_back.parked from {} to {}: {}",
            a.hand_back.parked.as_str(),
            p.as_str(),
            match p {
                crate::files::HandBackParked::Type => {
                    "after a hand back herd files the acts it parked again at their levels, so \
                     one at auto is typed after your note by itself"
                }
                crate::files::HandBackParked::Cards => {
                    "after a hand back each act herd parked waits for your click as a card"
                }
                crate::files::HandBackParked::Drop => {
                    "after a hand back herd drops the acts it parked: your note is all the \
                     session gets"
                }
            }
        ));
    }
    for (what, was, now) in [
        ("max_risk", &a.band_labels.risk, &l.band_labels.risk),
        (
            "max_complexity",
            &a.band_labels.complexity,
            &l.band_labels.complexity,
        ),
    ] {
        if was != now {
            out.push(format!(
                "{what} reads labels that start with {now:?} instead of {was:?}"
            ));
        }
    }
    let (ha, hl) = (&a.hard_stops.paths, &l.hard_stops.paths);
    for g in hl.iter().filter(|g| !ha.contains(g)) {
        out.push(format!(
            "adds the hard stop {g}: an item whose pull request changes such a file is forced Lit"
        ));
    }
    for g in ha.iter().filter(|g| !hl.contains(g)) {
        out.push(format!("removes the hard stop {g}"));
    }
    let repos: BTreeSet<&String> = [
        &a.merge.queue,
        &a.merge.direct,
        &l.merge.queue,
        &l.merge.direct,
    ]
    .into_iter()
    .flatten()
    .collect();
    for r in repos {
        let says = |act: Option<crate::files::MergeAct>| match act {
            Some(crate::files::MergeAct::Queue) => "adds its pull requests to the merge queue",
            Some(crate::files::MergeAct::Direct) => "merges its pull requests itself",
            None => "merges nothing",
        };
        let (before, after) = (a.merge.act(r), l.merge.act(r));
        if before != after {
            out.push(format!(
                "in {r}, herd {} (was: {})",
                says(after),
                says(before)
            ));
        }
    }
    for (what, before, after) in [
        (
            "CI rounds one failure gets",
            a.breakers.ci_rounds,
            l.breakers.ci_rounds,
        ),
        (
            "turns herd starts without progress",
            a.breakers.no_progress,
            l.breakers.no_progress,
        ),
        (
            "heads a reviewer asks to fix",
            a.breakers.fix_rounds,
            l.breakers.fix_rounds,
        ),
    ] {
        let n = |v: u32| match v {
            0 => "off".to_string(),
            v => v.to_string(),
        };
        if before != after {
            out.push(format!(
                "changes the breaker on {what} from {} to {}",
                n(before),
                n(after)
            ));
        }
    }
    for (what, before, after) in [
        (
            "a commit the worker didn't make",
            a.breakers.foreign_commits,
            l.breakers.foreign_commits,
        ),
        (
            "failing checks on the base branch",
            a.breakers.red_base,
            l.breakers.red_base,
        ),
        (
            "files outside the lane's paths",
            a.breakers.out_of_scope,
            l.breakers.out_of_scope,
        ),
    ] {
        let n = |on: bool| if on { "on" } else { "off" };
        if before != after {
            out.push(format!("turns the breaker on {what} {}", n(after)));
        }
    }
    match (a.backpressure, l.backpressure) {
        (None, Some(b)) => out.push(format!(
            "adds backpressure: once {} wait for you, starts in dim and dark lanes wait too",
            b.waiting
        )),
        (Some(b), None) => out.push(format!(
            "removes backpressure (it held starts in dim and dark lanes once {} waited for you)",
            b.waiting
        )),
        (Some(x), Some(y)) if x != y => out.push(format!(
            "{} backpressure from {} to {} waiting for you",
            if y.waiting > x.waiting {
                "raises"
            } else {
                "lowers"
            },
            x.waiting,
            y.waiting
        )),
        _ => {}
    }
    let rounds = |n: u32| match n {
        1 => "1 round".to_string(),
        n => format!("{n} rounds"),
    };
    match (a.reviews, l.reviews) {
        (None, Some(r)) => out.push(format!(
            "adds [reviews]: herd files review.start for each pull request whose ready gate \
             passes a head with no verdict, at that kind's level, at most {} for one item",
            rounds(r.rounds)
        )),
        (Some(_), None) => out.push(
            "removes [reviews]: herd files no review.start, and withdraws the ones that wait"
                .to_string(),
        ),
        (Some(x), Some(y)) if x != y => out.push(format!(
            "{} reviews.rounds from {} to {} for one item",
            if y.rounds > x.rounds {
                "raises"
            } else {
                "lowers"
            },
            x.rounds,
            y.rounds
        )),
        _ => {}
    }
    budget_changes(a, l, &mut out);
    grades_changes(a, l, &mut out);
    lane_changes(a, l, &mut out);
    preset_changes(a, l, &mut out);
    if l.schema != a.schema {
        out.push(format!(
            "changes the schema from {} to {}",
            a.schema, l.schema
        ));
    }
    out
}

/// `[grades]` in sentences: the bar added, taken out, or each of its numbers moved.
fn grades_changes(a: &PolicyToml, l: &PolicyToml, out: &mut Vec<String>) {
    let bar = |g: &files::GradesCfg| {
        let audit = match g.audit {
            0 => "no audit".to_string(),
            n => format!("herd's merges in a lane wait for you until {n} of its items are done"),
        };
        format!(
            "over at least {} runs, review passes more than {}%, false positives under {}%, \
             overrides under {}%; {audit}",
            g.runs, g.pass, g.false_positives, g.overrides
        )
    };
    match (&a.grades, &l.grades) {
        (None, Some(g)) => out.push(format!(
            "grades the lanes: {}. A switched lane below the bar is set Lit",
            bar(g)
        )),
        (Some(g), None) => out.push(format!(
            "stops grading the lanes (the bar was: {}); no lane is set Lit for its grades",
            bar(g)
        )),
        (Some(x), Some(y)) => {
            for (what, before, after, unit) in [
                (
                    "the runs a lane needs before herd grades it",
                    x.runs,
                    y.runs,
                    "",
                ),
                ("the share of runs review must pass", x.pass, y.pass, "%"),
                (
                    "the share of false positives a lane must stay under",
                    x.false_positives,
                    y.false_positives,
                    "%",
                ),
                (
                    "the share of overrides a lane must stay under",
                    x.overrides,
                    y.overrides,
                    "%",
                ),
                (
                    "the done items a lane needs before herd merges there by itself",
                    x.audit,
                    y.audit,
                    "",
                ),
            ] {
                if before != after {
                    let verb = if after > before { "raises" } else { "lowers" };
                    out.push(format!(
                        "{verb} {what} from {before}{unit} to {after}{unit}"
                    ));
                }
            }
        }
        (None, None) => {}
    }
}

/// `[budget]` in sentences: each lane budget added, taken out or moved, the total and the item
/// budget, and the warning share.
fn budget_changes(a: &PolicyToml, l: &PolicyToml, out: &mut Vec<String>) {
    let empty = BTreeMap::new();
    let la = a.budget.as_ref().map_or(&empty, |b| &b.lanes);
    let ll = l.budget.as_ref().map_or(&empty, |b| &b.lanes);
    for name in la.keys().chain(ll.keys()).collect::<BTreeSet<_>>() {
        match (la.get(name), ll.get(name)) {
            (None, Some(u)) => out.push(format!(
                "adds a budget of {u} a day to lane {name}: past it, starts there wait for you"
            )),
            (Some(u), None) => out.push(format!("removes lane {name}'s budget of {u} a day")),
            (Some(x), Some(y)) if x != y => out.push(format!(
                "{} lane {name}'s budget from {x} to {y} a day",
                if y > x { "raises" } else { "lowers" }
            )),
            _ => {}
        }
    }
    let total = |p: &PolicyToml| p.budget.as_ref().and_then(|b| b.total);
    match (total(a), total(l)) {
        (None, Some(u)) => out.push(format!(
            "adds a total budget of {u} a day for everything herd counts: past it, starts wait \
             for you"
        )),
        (Some(u), None) => out.push(format!("removes the total budget of {u} a day")),
        (Some(x), Some(y)) if x != y => out.push(format!(
            "{} the total budget from {x} to {y} a day",
            if y > x { "raises" } else { "lowers" }
        )),
        _ => {}
    }
    let item = |p: &PolicyToml| p.budget.as_ref().and_then(|b| b.item);
    match (item(a), item(l)) {
        (None, Some(u)) => out.push(format!(
            "adds a budget of {u} per item: herd holds an item each time it spends that much \
             more"
        )),
        (Some(u), None) => out.push(format!("removes the budget of {u} per item")),
        (Some(x), Some(y)) if x != y => out.push(format!(
            "{} the budget per item from {x} to {y}",
            if y > x { "raises" } else { "lowers" }
        )),
        _ => {}
    }
    let daily = |p: &PolicyToml| {
        p.budget
            .as_ref()
            .is_some_and(|b| !b.lanes.is_empty() || b.total.is_some())
    };
    let warn = |p: &PolicyToml| p.budget.as_ref().map(|b| b.warn_percent);
    match (warn(a), warn(l)) {
        (Some(x), Some(y)) if x != y => {
            out.push(format!("warns at {y}% of a daily budget instead of {x}%"))
        }
        (None, Some(y)) if daily(l) => out.push(format!("warns at {y}% of a daily budget")),
        _ => {}
    }
}

/// What a lane covers, in words: "every item", or its match keys.
fn lane_cover(m: &files::LaneMatch) -> String {
    let paths = m.paths.as_ref().map(|p| p.join(", "));
    let parts: Vec<String> = [
        ("repo", &m.repo),
        ("plan", &m.plan),
        ("kind", &m.kind),
        ("paths", &paths),
    ]
    .into_iter()
    .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k} {v}")))
    .collect();
    if parts.is_empty() {
        "every item".into()
    } else {
        format!("items of {}", parts.join(", "))
    }
}

fn lane_table(t: &BTreeMap<CommandKind, Level>) -> String {
    if t.is_empty() {
        return "nothing".into();
    }
    t.iter()
        .map(|(k, l)| format!("{} to {}", k.as_str(), l.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every `[[lane]]` change from `a` to `l`, one sentence each.
fn lane_changes(a: &PolicyToml, l: &PolicyToml, out: &mut Vec<String>) {
    let names = |p: &PolicyToml| p.lane.iter().map(|x| x.name.clone()).collect::<Vec<_>>();
    let (na, nl) = (names(a), names(l));
    for lane in &l.lane {
        let Some(before) = a.lane_named(&lane.name) else {
            let bands: String = lane
                .bands()
                .map(|(what, n)| format!(", and it takes only items labelled {what} up to {n}"))
                .collect();
            out.push(format!(
                "adds lane {} for {}: dim raises {}, dark raises {}, and a switch lasts at \
                 most {} hours{bands}",
                lane.name,
                lane_cover(&lane.match_),
                lane_table(&lane.dim),
                lane_table(&lane.dark),
                lane.max_hours
            ));
            if let Some(s) = &lane.schedule {
                out.push(format!(
                    "opens lane {} by itself: {}",
                    lane.name,
                    schedule_words(s)
                ));
            }
            continue;
        };
        if before.match_ != lane.match_ {
            out.push(format!(
                "changes what lane {} covers from {} to {}",
                lane.name,
                lane_cover(&before.match_),
                lane_cover(&lane.match_)
            ));
        }
        for light in herd_protocol::Light::ALL {
            let (was, now) = (before.table(*light), lane.table(*light));
            let kinds: BTreeSet<&CommandKind> = was.keys().chain(now.keys()).collect();
            for k in kinds {
                match (was.get(k), now.get(k)) {
                    (None, Some(y)) => out.push(format!(
                        "lets {light} raise {} to {y} in lane {}",
                        k.as_str(),
                        lane.name
                    )),
                    (Some(_), None) => out.push(format!(
                        "no longer lets {light} raise {} in lane {}",
                        k.as_str(),
                        lane.name
                    )),
                    (Some(x), Some(y)) if y > x => out.push(format!(
                        "lets {light} raise {} to {y} instead of {x} in lane {}",
                        k.as_str(),
                        lane.name
                    )),
                    (Some(x), Some(y)) if y < x => out.push(format!(
                        "lets {light} raise {} only to {y}, no longer to {x}, in lane {}",
                        k.as_str(),
                        lane.name
                    )),
                    _ => {}
                }
            }
        }
        for ((what, was), (_, now)) in [
            ("risk", before.max_risk),
            ("complexity", before.max_complexity),
        ]
        .into_iter()
        .zip([("risk", lane.max_risk), ("complexity", lane.max_complexity)])
        {
            match (was, now) {
                (None, Some(n)) => out.push(format!(
                    "lane {} takes only items labelled {what} up to {n}",
                    lane.name
                )),
                (Some(_), None) => out.push(format!(
                    "lane {} takes items of any {what} label, or none",
                    lane.name
                )),
                (Some(x), Some(y)) if x != y => out.push(format!(
                    "lane {} takes items labelled {what} up to {y} instead of {x}",
                    lane.name
                )),
                _ => {}
            }
        }
        match (&before.schedule, &lane.schedule) {
            (None, Some(s)) => out.push(format!(
                "opens lane {} by itself: {}",
                lane.name,
                schedule_words(s)
            )),
            (Some(_), None) => out.push(format!("stops opening lane {} by itself", lane.name)),
            (Some(x), Some(y)) if x != y => out.push(format!(
                "opens lane {} by itself {} instead of {}",
                lane.name,
                schedule_words(y),
                schedule_words(x)
            )),
            _ => {}
        }
        for ((what, was), now) in [("files", before.max_files), ("lines", before.max_lines)]
            .into_iter()
            .zip([lane.max_files, lane.max_lines])
        {
            match (was, now) {
                (None, Some(n)) => out.push(format!(
                    "lane {} takes only items whose pull request changes up to {n} {what}",
                    lane.name
                )),
                (Some(_), None) => out.push(format!(
                    "lane {} takes items whose pull request changes any number of {what}",
                    lane.name
                )),
                (Some(x), Some(y)) if x != y => out.push(format!(
                    "lane {} takes items whose pull request changes up to {y} {what} instead \
                     of {x}",
                    lane.name
                )),
                _ => {}
            }
        }
        if lane.shadow != before.shadow {
            out.push(match lane.shadow {
                true => format!(
                    "runs lane {} in shadow: each command about its items records what dark \
                     would do, and nothing more happens",
                    lane.name
                ),
                false => format!("stops running lane {} in shadow", lane.name),
            });
        }
        if lane.sandbox != before.sandbox {
            out.push(match lane.sandbox {
                true => format!(
                    "starts the sessions of lane {} in their sandbox again while it is dim or dark",
                    lane.name
                ),
                false => format!(
                    "starts the sessions of lane {} without their sandbox while it is dim or \
                     dark: no sandbox settings, no token of their own",
                    lane.name
                ),
            });
        }
        if lane.max_hours != before.max_hours {
            let verb = if lane.max_hours > before.max_hours {
                "raises"
            } else {
                "lowers"
            };
            out.push(format!(
                "{verb} the longest switch of lane {} from {} to {} hours",
                lane.name, before.max_hours, lane.max_hours
            ));
        }
    }
    for (i, name) in na.iter().enumerate().filter(|(_, n)| !nl.contains(n)) {
        // A lane that stays after this one takes the items of this one that it matches,
        // which is why the removal waits for the owner: say so.
        if na[i + 1..].iter().any(|n| nl.contains(n)) {
            out.push(format!(
                "removes lane {name}: its items fall to the next lane that matches them, if \
                 one does"
            ));
        } else {
            out.push(format!("removes lane {name}"));
        }
    }
    // The lanes both files hold, in each file's order.
    let kept = |v: &[String], other: &[String]| {
        v.iter()
            .filter(|n| other.contains(n))
            .cloned()
            .collect::<Vec<_>>()
    };
    if kept(&na, &nl) != kept(&nl, &na) {
        out.push(
            "changes the order of the lanes: an item belongs to the first lane that matches it"
                .into(),
        );
    }
}

/// Every `[presets]` change from `a` to `l`, one sentence each. A lane a preset doesn't name
/// is Lit when it is applied.
fn preset_changes(a: &PolicyToml, l: &PolicyToml, out: &mut Vec<String>) {
    use herd_protocol::LaneLight;
    let words = |m: &BTreeMap<String, LaneLight>| {
        let set: Vec<String> = m
            .iter()
            .filter(|(_, l)| **l != LaneLight::Lit)
            .map(|(n, l)| format!("lane {n} {l}"))
            .collect();
        match set.is_empty() {
            true => "every lane lit".to_string(),
            false => format!("{}, every other lane lit", set.join(", ")),
        }
    };
    let length = |p: &crate::files::PresetCfg| match (&p.until, &p.for_) {
        (Some(u), _) => format!(" until {u}"),
        (_, Some(f)) => format!(" for {f}"),
        _ => String::new(),
    };
    let names: BTreeSet<&String> = a.presets.0.keys().chain(l.presets.0.keys()).collect();
    for p in names {
        match (a.presets.0.get(p), l.presets.0.get(p)) {
            (None, Some(y)) => out.push(format!(
                "adds the preset {p}: {}{}",
                words(&y.lights),
                length(y)
            )),
            (Some(_), None) => out.push(format!("removes the preset {p}")),
            (Some(x), Some(y)) if x != y => {
                let lanes: BTreeSet<&String> = x.lights.keys().chain(y.lights.keys()).collect();
                for lane in lanes {
                    let get = |m: &BTreeMap<String, LaneLight>| {
                        m.get(lane).copied().unwrap_or(LaneLight::Lit)
                    };
                    let (was, now) = (get(&x.lights), get(&y.lights));
                    if was != now {
                        out.push(format!(
                            "makes the preset {p} set lane {lane} {now} instead of {was}"
                        ));
                    }
                }
                let (was, now) = (length(x), length(y));
                if was != now {
                    out.push(match now.is_empty() {
                        true => format!("makes the preset {p} ask how long when you apply it"),
                        false => format!("makes the preset {p} last{now}"),
                    });
                }
            }
            _ => {}
        }
    }
}

/// A lane's schedule in a few words: "dark on mon, tue at 22:00 until 07:00 (Europe/Paris)".
pub fn schedule_words(s: &crate::files::ScheduleCfg) -> String {
    let zone = s
        .timezone
        .as_deref()
        .map(|z| format!(" ({z})"))
        .unwrap_or_default();
    format!(
        "{} on {} at {} until {}{zone}",
        s.light,
        s.days.join(", "),
        s.from,
        s.until
    )
}

fn first_error(errors: &[files::ProfileError]) -> String {
    errors
        .first()
        .map(|e| e.message.clone())
        .unwrap_or_else(|| "unknown error".into())
}

/// Top-level tables or keys of a TOML file that were added, removed or changed.
fn toml_areas(a: Option<&str>, l: &str) -> Result<Vec<String>, String> {
    let parse = |t: &str| {
        t.parse::<toml::Table>()
            .map_err(|e| e.message().to_string())
    };
    let lt = parse(l)?;
    let at = match a {
        Some(a) => parse(a).unwrap_or_default(),
        None => toml::Table::new(),
    };
    let keys: BTreeSet<&String> = at.keys().chain(lt.keys()).collect();
    let mut out = Vec::new();
    for k in keys {
        let name = match lt.get(k).or_else(|| at.get(k)) {
            Some(toml::Value::Table(_)) => format!("[{k}]"),
            _ => format!("`{k}`"),
        };
        match (at.get(k), lt.get(k)) {
            (None, Some(_)) => out.push(format!("adds {name}")),
            (Some(_), None) => out.push(format!("removes {name}")),
            (Some(x), Some(y)) if x != y => out.push(format!("changes {name}")),
            _ => {}
        }
    }
    Ok(out)
}

fn rule_changes(a: &RulesToml, l: &RulesToml) -> Vec<String> {
    let by_id = |r: &RulesToml| {
        r.rule
            .iter()
            .map(|x| (x.id.clone(), x.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let (ra, rl) = (by_id(a), by_id(l));
    let ids: BTreeSet<&String> = ra.keys().chain(rl.keys()).collect();
    let mut out = Vec::new();
    for id in ids {
        match (ra.get(id), rl.get(id)) {
            (None, Some(r)) if r.argv.is_some() => {
                out.push(format!("adds rule {id}, which runs a command"))
            }
            (None, Some(_)) => out.push(format!("adds rule {id}")),
            (Some(_), None) => out.push(format!("removes rule {id}")),
            (Some(x), Some(y)) if x.argv != y.argv && y.argv.is_some() => {
                out.push(format!("changes the command rule {id} runs"))
            }
            (Some(x), Some(y)) if x != y => out.push(format!("changes rule {id}")),
            _ => {}
        }
    }
    match (&a.judge, &l.judge) {
        (None, Some(_)) => out.push("adds the judge, which runs a command".into()),
        (Some(_), None) => out.push("removes the judge".into()),
        (Some(x), Some(y)) if x.argv != y.argv => {
            out.push("changes the command the judge runs".into())
        }
        (Some(x), Some(y)) if x != y => out.push("changes the judge's timeout".into()),
        _ => {}
    }
    match (&a.supervisor, &l.supervisor) {
        (None, Some(_)) => out.push("adds the supervisor, which runs a command".into()),
        (Some(_), None) => out.push("removes the supervisor".into()),
        (Some(x), Some(y)) if x.argv != y.argv => {
            out.push("changes the command the supervisor runs".into())
        }
        (Some(x), Some(y)) if x.wake_on != y.wake_on => {
            out.push("changes the signals that wake the supervisor".into())
        }
        (Some(x), Some(y)) if x != y => {
            out.push("changes the supervisor's timeout, daily budget or cards an hour".into())
        }
        _ => {}
    }
    if l.schema != a.schema {
        out.push(format!(
            "changes the schema from {} to {}",
            a.schema, l.schema
        ));
    }
    out
}

/// One sentence per change from the acknowledged copy (`acked`, None when there is none) to
/// the live file (`live`, None when it was removed). For `policy.toml` each level, cap, deny
/// or away change; for `rules.toml` each rule; for other TOML files each top-level table;
/// for a template one sentence.
pub fn summary(rel: &str, acked: Option<&str>, live: Option<&str>) -> Vec<String> {
    let Some(live) = live else {
        return vec![match rel {
            "policy.toml" => {
                "removes the file: herd goes back to the compiled levels, caps and away set".into()
            }
            _ => "removes the file".into(),
        }];
    };
    if acked == Some(live) {
        return vec!["no change".into()];
    }
    let mut out = Vec::new();
    if acked.is_none() {
        out.push("a new file: nothing of it was acknowledged before".to_string());
    }
    let changes = match rel {
        "policy.toml" => match files::parse_policy(live) {
            Err(e) => Err(first_error(&e)),
            Ok(l) => {
                let a = acked
                    .and_then(|a| files::parse_policy(a).ok())
                    .unwrap_or_default();
                Ok(policy_changes(&a, &l))
            }
        },
        "rules.toml" => match files::parse_rules(live) {
            Err(e) => Err(first_error(&e)),
            Ok(l) => {
                let a = acked
                    .and_then(|a| files::parse_rules(a).ok())
                    .unwrap_or_default();
                Ok(rule_changes(&a, &l))
            }
        },
        r if r.ends_with(".toml") => toml_areas(acked, live),
        r if r.starts_with("templates/") => Ok(if acked.is_some() {
            vec!["changes the template text".into()]
        } else {
            Vec::new()
        }),
        _ => Ok(Vec::new()),
    };
    match changes {
        Err(e) => out.push(format!("the file does not parse: {e}")),
        Ok(c) if c.is_empty() && acked.is_some() => {
            out.push("changes only comments, spacing or order".into())
        }
        Ok(c) => out.extend(c),
    }
    if rel == "profile.toml" {
        if let Ok(l) = files::parse_profile(live) {
            out.extend(
                files::retired_warnings(&l)
                    .into_iter()
                    .map(|w| format!("warning: {}", w.message)),
            );
        }
    }
    out
}

/// The `(rule id, argv)` of every command rule in a `rules.toml` text, then `[judge]` and
/// `[supervisor]` with their argv; empty when it does not parse.
pub fn command_rules(text: &str) -> Vec<(String, Vec<String>)> {
    match files::parse_rules(text) {
        Ok(r) => r
            .rule
            .into_iter()
            .filter_map(|x| x.argv.map(|a| (x.id, a)))
            .chain(r.judge.map(|j| ("[judge]".to_string(), j.argv)))
            .chain(r.supervisor.map(|s| ("[supervisor]".to_string(), s.argv)))
            .collect(),
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_diff_has_hunks_with_context_and_line_numbers() {
        let old = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nm\n";
        let new = "a\nb\nc\nD\ne\nf\ng\nh\ni\nj\nk\nl\nm\nn\n";
        let (d, cut) = unified(old, new, "acked/x", "profile/x");
        assert!(!cut);
        assert_eq!(
            d,
            "--- acked/x\n+++ profile/x\n@@ -1,7 +1,7 @@\n a\n b\n c\n-d\n+D\n e\n f\n g\n\
             @@ -11,3 +11,4 @@\n k\n l\n m\n+n\n"
        );
        // Changes six or fewer lines apart share one hunk, as in diff -u.
        let (d, _) = unified(
            "a\nb\nc\nd\ne\nf\ng\nh\n",
            "A\nb\nc\nd\ne\nf\ng\nH\n",
            "a",
            "b",
        );
        assert_eq!(d.matches("@@ -").count(), 1, "{d}");
        assert_eq!(
            unified("same\n", "same\n", "a", "b"),
            (String::new(), false)
        );
    }

    #[test]
    fn unified_diff_of_a_new_and_an_emptied_file() {
        let (d, _) = unified("", "x\ny\n", "a", "b");
        assert_eq!(d, "--- a\n+++ b\n@@ -0,0 +1,2 @@\n+x\n+y\n");
        let (d, _) = unified("x\n", "", "a", "b");
        assert_eq!(d, "--- a\n+++ b\n@@ -1,1 +0,0 @@\n-x\n");
    }

    #[test]
    fn a_large_diff_is_cut_at_the_cap_on_a_line_end() {
        let old: String = (0..40_000).map(|i| format!("old line {i}\n")).collect();
        let new: String = (0..40_000).map(|i| format!("new line {i}\n")).collect();
        let (d, cut) = unified(&old, &new, "a", "b");
        assert!(cut);
        assert!(d.len() <= DIFF_CAP);
        assert!(d.ends_with('\n'));
    }

    #[test]
    fn policy_summary_names_each_direction_change() {
        let a = "schema = 0\n[levels]\n\"nudge.ci\" = \"suggest\"\n";
        let l =
            "schema = 0\n[levels]\n\"nudge.ci\" = \"auto\"\n[deny]\nrepos = [\"acme/secret\"]\n";
        let s = summary("policy.toml", Some(a), Some(l));
        assert!(
            s.contains(&"raises nudge.ci from suggest to auto".to_string()),
            "{s:?}"
        );
        assert!(
            s.contains(&"adds acme/secret to the deny list".to_string()),
            "{s:?}"
        );
        let s = summary("policy.toml", Some(l), Some(a));
        assert!(
            s.contains(&"lowers nudge.ci from auto to suggest".to_string()),
            "{s:?}"
        );
        let s = summary(
            "policy.toml",
            Some(a),
            Some("schema = 0\n# note\n[levels]\n\"nudge.ci\" = \"suggest\"\n"),
        );
        assert_eq!(
            s,
            vec!["changes only comments, spacing or order".to_string()]
        );
        let s = summary("policy.toml", Some(a), Some("levels = 3"));
        assert!(s[0].starts_with("the file does not parse"), "{s:?}");
    }

    #[test]
    fn other_files_get_one_sentence_per_area_and_rules_their_argv() {
        let s = summary(
            "profile.toml",
            Some("name = \"x\"\n[web]\nport = 1\n"),
            Some("name = \"x\"\n[web]\nport = 2\n[layout]\nx = 1\n"),
        );
        assert_eq!(
            s,
            vec!["adds [layout]".to_string(), "changes [web]".to_string()]
        );
        let rules =
            "schema = 0\n[[rule]]\nid = \"ping\"\nevery = \"5m\"\nargv = [\"/bin/echo\", \"hi\"]\n";
        let s = summary("rules.toml", None, Some(rules));
        assert_eq!(s[0], "a new file: nothing of it was acknowledged before");
        assert!(
            s.contains(&"adds rule ping, which runs a command".to_string()),
            "{s:?}"
        );
        assert_eq!(
            command_rules(rules),
            vec![(
                "ping".to_string(),
                vec!["/bin/echo".to_string(), "hi".to_string()]
            )]
        );
        // The judge runs a program too: the review says so and lists its argv.
        let judged = format!("{rules}[judge]\nargv = [\"/bin/judge\", \"-q\"]\n");
        let s = summary("rules.toml", Some(rules), Some(&judged));
        assert_eq!(s, vec!["adds the judge, which runs a command".to_string()]);
        assert_eq!(
            command_rules(&judged).last(),
            Some(&(
                "[judge]".to_string(),
                vec!["/bin/judge".to_string(), "-q".to_string()]
            ))
        );
        let other = judged.replace("-q", "-v");
        assert_eq!(
            summary("rules.toml", Some(&judged), Some(&other)),
            vec!["changes the command the judge runs".to_string()]
        );
        let slower = format!("{judged}timeout_s = 90\n");
        assert_eq!(
            summary("rules.toml", Some(&judged), Some(&slower)),
            vec!["changes the judge's timeout".to_string()]
        );
        assert_eq!(
            summary("rules.toml", Some(&judged), Some(rules)),
            vec!["removes the judge".to_string()]
        );
        // So does the supervisor; its budget is part of what the owner approves.
        let supervised = format!("{rules}[supervisor]\nargv = [\"/bin/sup\"]\n");
        assert_eq!(
            summary("rules.toml", Some(rules), Some(&supervised)),
            vec!["adds the supervisor, which runs a command".to_string()]
        );
        assert_eq!(
            command_rules(&supervised).last(),
            Some(&("[supervisor]".to_string(), vec!["/bin/sup".to_string()]))
        );
        let richer = format!("{supervised}budget_usd = 5.0\n");
        assert_eq!(
            summary("rules.toml", Some(&supervised), Some(&richer)),
            vec!["changes the supervisor's timeout, daily budget or cards an hour".to_string()]
        );
        let woken = format!("{supervised}wake_on = [\"turn_done\"]\n");
        assert_eq!(
            summary("rules.toml", Some(&supervised), Some(&woken)),
            vec!["changes the signals that wake the supervisor".to_string()]
        );
        assert_eq!(
            summary("templates/a.txt", Some("x"), Some("y")),
            vec!["changes the template text".to_string()]
        );
        assert_eq!(
            summary("templates/a.txt", Some("x"), None),
            vec!["removes the file".to_string()]
        );
    }
}
