//! The typed params of every skeleton kind: round trips against params written from the
//! tables of wire.md section 8 and the examples of cli.md, unknown keys refused with the key
//! named, values that reach an argv or a template validated.

use herd_protocol::kinds::*;
use herd_protocol::spool::{spool_file_name, spoolable, SpoolFile};
use herd_protocol::types::CmdSubmitParams;
use herd_protocol::*;
use serde_json::{json, Map, Value};

fn map(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("an object")
}

/// `from_map` then `to_map` gives the same JSON.
fn same<T: KindParams + std::fmt::Debug>(v: Value) -> T {
    let decoded = T::from_map(map(v.clone())).unwrap_or_else(|e| panic!("{e:?} for {v}"));
    assert_eq!(Value::Object(decoded.to_map()), v, "{}", T::KIND);
    decoded
}

/// The error of `from_map`, which must be `bad_request` naming `param`.
fn refused<T: KindParams + std::fmt::Debug>(v: Value, param: &str) -> ErrorBody {
    let e = T::from_map(map(v.clone())).expect_err(&format!("{} must refuse {v}", T::KIND));
    assert_eq!(e.code, ErrorCode::BadRequest, "{v}: {e:?}");
    assert_eq!(e.detail.get("param"), Some(&json!(param)), "{v}: {e:?}");
    e
}

#[test]
fn item_verdict() {
    let v: ItemVerdict = same(
        json!({"item": "demo/3b", "verdict": "fix", "sha": "9f2c1ab",
                                     "note": "two things:\n- the leak\n- the test"}),
    );
    assert_eq!(v.verdict, Verdict::Fix);
    same::<ItemVerdict>(json!({"item": "demo/3b", "verdict": "merge", "sha": "9f2c1ab"}));
    // The evidence table: a row per criterion, each with its proof and pass or fail.
    let v: ItemVerdict = same(
        json!({"item": "demo/3b", "verdict": "merge", "sha": "9f2c1ab",
        "evidence": [{"criterion": "Docs in `docs/guide/agents.md`.",
                      "proof": "docs/guide/agents.md:120", "result": "pass"}]}),
    );
    assert_eq!(v.evidence[0].result, EvidenceResult::Pass);
    for bad in [
        json!([{"criterion": "Docs", "proof": "x", "result": "maybe"}]),
        json!([{"criterion": "Docs", "proof": " ", "result": "pass"}]),
        json!([{"criterion": "", "proof": "x", "result": "pass"}]),
        json!([{"criterion": "Docs", "proof": "a\nb", "result": "pass"}]),
        json!(vec![
            json!({"criterion": "c", "proof": "p", "result": "pass"});
            65
        ]),
    ] {
        refused::<ItemVerdict>(
            json!({"item": "demo/3b", "verdict": "merge", "sha": "9f2c1ab", "evidence": bad}),
            "evidence",
        );
    }
    // A key a row does not have is named itself.
    refused::<ItemVerdict>(
        json!({"item": "demo/3b", "verdict": "merge", "sha": "9f2c1ab", "evidence":
            [{"criterion": "Docs", "proof": "x", "result": "pass", "why": "y"}]}),
        "why",
    );
    refused::<ItemVerdict>(
        json!({"item": "demo/3b", "verdict": "maybe", "sha": "9f2c1ab"}),
        "verdict",
    );
    refused::<ItemVerdict>(
        json!({"item": "demo/3b", "verdict": "fix", "sha": "HEAD~1"}),
        "sha",
    );
    refused::<ItemVerdict>(json!({"item": "demo/3b", "verdict": "fix"}), "sha");
    refused::<ItemVerdict>(
        json!({"item": "3b", "verdict": "fix", "sha": "9f2c1ab"}),
        "item",
    );
    refused::<ItemVerdict>(
        json!({"item": "demo/3b", "verdict": "fix", "sha": "9f2c1ab", "note": "a\u{1b}[2J"}),
        "note",
    );
    refused::<ItemVerdict>(
        json!({"item": "demo/3b", "verdict": "fix", "sha": "9f2c1ab", "counted": true}),
        "counted",
    );
    assert!(!spoolable(
        CommandKind::ItemVerdict,
        &map(json!({"item": "demo/3b", "verdict": "fix", "sha": "9f2c1ab"}))
    ));
}

#[test]
fn a_verdict_counts_for_the_head_or_a_prefix_of_seven_or_more() {
    let head = Some("9f2c1ab3e5d7f9a1c3e5d7f9a1c3e5d7f9a1c3e5");
    for sha in [
        "9f2c1ab3e5d7f9a1c3e5d7f9a1c3e5d7f9a1c3e5",
        "9F2C1AB3E5D7F9A1C3E5D7F9A1C3E5D7F9A1C3E5",
        "9f2c1ab",
        "9F2C1Ab3",
    ] {
        assert!(verdict_counts(sha, head), "{sha}");
    }
    for sha in ["9f2c", "9f2c1a", "0000000", "9f2c1ac", "", "9f2c1ab3e5zz"] {
        assert!(!verdict_counts(sha, head), "{sha}");
    }
    // A short head counts only when given whole.
    assert!(verdict_counts("ABCD", Some("abcd")));
    assert!(!verdict_counts("abc", Some("abcd")));
    assert!(!verdict_counts("9f2c1ab", None));
    assert!(!verdict_counts("9f2c1ab", Some("")));
}

#[test]
fn plan_register() {
    let p: PlanRegister = same(json!({"plan": "demo", "name": "demo-plan", "create": true}));
    assert!(p.create);
    same::<PlanRegister>(
        json!({"plan": "demo", "title": "Demo plan", "harness_session": "0b5c-1234"}),
    );
    same::<PlanRegister>(json!({"plan": "demo"}));
    refused::<PlanRegister>(json!({"plan": "demo", "planner": "x"}), "planner");
    refused::<PlanRegister>(json!({"plan": "Demo"}), "plan");
    refused::<PlanRegister>(json!({}), "plan");
    refused::<PlanRegister>(json!({"plan": "demo", "create": "yes"}), "create");
}

#[test]
fn item_create() {
    let c: ItemCreate = same(json!({
        "plan": "demo", "key": "3b", "title": "Add the widget", "kind": "pr",
        "repo": "example-org/app", "depends_on": ["3a", "demo/2"],
        "note_path": "/home/user/notes/plans/Demo/PR 3.md",
        "harness": "claude", "perm": "reviewed", "model": "sonnet"
    }));
    assert_eq!(c.resolved_done_rule(), Some(DoneRule::PrMerged));
    assert_eq!(c.item_id(), "demo/3b");
    let d: ItemCreate =
        same(json!({"plan": "adhoc", "key": "smoke-ok", "title": "smoke", "kind": "task"}));
    assert_eq!(d.resolved_done_rule(), Some(DoneRule::Manual));
    let e: ItemCreate = same(json!({"plan": "demo", "key": "x", "done_rule": "commit_on_default"}));
    assert_eq!(e.resolved_done_rule(), Some(DoneRule::CommitOnDefault));
    refused::<ItemCreate>(
        json!({"plan": "demo", "key": "x", "kind": "pr", "done_rule": "manual"}),
        "done_rule",
    );
    refused::<ItemCreate>(json!({"plan": "demo", "key": "x", "kind": "epic"}), "kind");
    refused::<ItemCreate>(json!({"plan": "demo", "key": ".x"}), "key");
    refused::<ItemCreate>(json!({"plan": "demo", "key": "x", "perm": "root"}), "perm");
    refused::<ItemCreate>(json!({"plan": "demo", "key": "x", "model": "-rf"}), "model");
    refused::<ItemCreate>(json!({"plan": "demo", "key": "x", "repo": "app"}), "repo");
    refused::<ItemCreate>(
        json!({"plan": "demo", "key": "x", "title": "two\nlines"}),
        "title",
    );
    refused::<ItemCreate>(
        json!({"plan": "demo", "key": "x", "depends_on": "3a"}),
        "depends_on",
    );
    refused::<ItemCreate>(
        json!({"plan": "demo", "key": "x", "ticket": "ACME-123"}),
        "ticket",
    );
}

#[test]
fn item_set() {
    let s: ItemSet = same(
        json!({"item": "demo/3b", "set": {"ticket": "ACME-123", "branch": "user/acme-123-widget", "pr": "example-org/app#12"}}),
    );
    assert_eq!(s.set["ticket"], "ACME-123");
    same::<ItemSet>(
        json!({"item": "demo/3b", "set": {}, "deps_add": ["3a"], "deps_remove": ["demo/2"]}),
    );
    same::<ItemSet>(
        json!({"note": "/home/user/notes/plans/Demo/PR 3.md", "key": "3b", "set": {"review_note": "x"}, "create": true}),
    );
    refused::<ItemSet>(json!({"set": {}}), "item");
    refused::<ItemSet>(
        json!({"item": "demo/3b", "note": "n", "key": "3b", "set": {}}),
        "note",
    );
    refused::<ItemSet>(json!({"item": "demo/3b", "set": {"Bad-Key": "x"}}), "set");
    refused::<ItemSet>(
        json!({"item": "demo/3b", "set": {"branch": "../escape"}}),
        "set.branch",
    );
    refused::<ItemSet>(
        json!({"item": "demo/3b", "set": {"perm": "god"}}),
        "set.perm",
    );
    refused::<ItemSet>(
        json!({"item": "demo/3b", "set": {"commit": "xyz"}}),
        "set.commit",
    );
    refused::<ItemSet>(json!({"item": "demo/3b", "set": {"pr": 12}}), "set");
    refused::<ItemSet>(
        json!({"item": "demo/3b", "set": {}, "status": "draft"}),
        "status",
    );
}

#[test]
fn item_milestone() {
    let m: ItemMilestone = same(json!({"milestone": "draft", "text": "draft ready"}));
    assert_eq!(m.milestone, Milestone::Draft);
    same::<ItemMilestone>(
        json!({"milestone": "ready", "item": "demo/3b", "commit": "9f2c1ab", "force": true, "reason": "owner checked"}),
    );
    refused::<ItemMilestone>(json!({"milestone": "ready", "force": true}), "reason");
    refused::<ItemMilestone>(json!({"milestone": "draft", "reason": "why"}), "reason");
    refused::<ItemMilestone>(json!({"milestone": "merged"}), "milestone");
    refused::<ItemMilestone>(json!({"text": "x"}), "milestone");
    refused::<ItemMilestone>(json!({"milestone": "draft", "m": "x"}), "m");
}

#[test]
fn item_report_and_session_finish() {
    same::<ItemReport>(json!({"body": "## Report\nall done", "item": "demo/3b"}));
    same::<ItemReport>(json!({"body": "x"}));
    refused::<ItemReport>(json!({"text": "x"}), "text");
    refused::<ItemReport>(json!({"body": "  "}), "body");
    same::<SessionFinish>(json!({"text": "finished", "body": "the report"}));
    same::<SessionFinish>(json!({}));
    refused::<SessionFinish>(json!({"session": "s_x"}), "session");
}

#[test]
fn session_start() {
    // cli.md section 4's example params.
    let s: SessionStart =
        same(json!({"role": "worker", "item": "demo/3b", "harness": "claude", "perm": "reviewed"}));
    assert_eq!(s.role, Role::Worker);
    same::<SessionStart>(
        json!({"role": "planner", "plan": "demo", "harness": "claude", "perm": "ask", "model": "opus", "focus": false}),
    );
    same::<SessionStart>(
        json!({"role": "worker", "plan": "demo", "item": "demo/3b", "repo": "example-org/app", "workspace": "Work", "force": true}),
    );
    same::<SessionStart>(
        json!({"role": "routine", "prompt": "prompts/dependency-check.md", "cwd": "/home/user/repos/app"}),
    );
    same::<SessionStart>(
        json!({"role": "planner", "plan": "demo", "resume": "0b5c3e1a-0000-4000-8000-000000000000"}),
    );
    refused::<SessionStart>(
        json!({"role": "worker", "item": "demo/3b", "bogus": 1}),
        "bogus",
    );
    refused::<SessionStart>(json!({"role": "boss"}), "role");
    refused::<SessionStart>(json!({"item": "demo/3b"}), "role");
    refused::<SessionStart>(
        json!({"role": "worker", "plan": "other", "item": "demo/3b"}),
        "item",
    );
    refused::<SessionStart>(
        json!({"role": "worker", "harness": "Claude Code"}),
        "harness",
    );
    refused::<SessionStart>(json!({"role": "worker", "perm": "yolo"}), "perm");
    refused::<SessionStart>(json!({"role": "worker", "model": "a b"}), "model");
    refused::<SessionStart>(json!({"role": "worker", "resume": "--help"}), "resume");
    refused::<SessionStart>(
        json!({"role": "worker", "prompt": "prompts/x.md"}),
        "prompt",
    );
    refused::<SessionStart>(json!({"role": "worker", "cwd": "/home/user"}), "cwd");
    refused::<SessionStart>(
        json!({"role": "routine", "prompt": "../../etc/passwd"}),
        "prompt",
    );
    refused::<SessionStart>(json!({"role": "routine", "cwd": "relative/dir"}), "cwd");
    refused::<SessionStart>(
        json!({"role": "routine", "cwd": "/home/user/\"quoted\""}),
        "cwd",
    );
    refused::<SessionStart>(json!({"role": "worker", "force": 1}), "force");
}

#[test]
fn dispatch_next() {
    // What herdd files: the item and why; what is stored adds the harness, permission mode
    // and model the act check resolved.
    let d: DispatchNext = same(json!({"item": "demo/3b", "why": "3a merged; 3b can start"}));
    assert_eq!(d.item, "demo/3b");
    let d: DispatchNext = same(
        json!({"item": "demo/3b", "harness": "codex", "perm": "unattended", "model": "gpt-5.6-luna",
               "why": "3a merged; 3b can start"}),
    );
    // It runs as the start of the item's worker, with the same harness, mode and model.
    assert_eq!(
        Value::Object(d.as_start().to_map()),
        json!({"role": "worker", "item": "demo/3b", "harness": "codex", "perm": "unattended",
               "model": "gpt-5.6-luna"})
    );
    same::<DispatchNext>(json!({"item": "demo/3b"}));
    refused::<DispatchNext>(json!({}), "item");
    // A full item id: there is no plan to resolve a bare key in.
    refused::<DispatchNext>(json!({"item": "3b"}), "item");
    refused::<DispatchNext>(json!({"item": "demo/3b", "role": "planner"}), "role");
    refused::<DispatchNext>(json!({"item": "demo/3b", "force": true}), "force");
    refused::<DispatchNext>(json!({"item": "demo/3b", "resume": "x"}), "resume");
    refused::<DispatchNext>(
        json!({"item": "demo/3b", "harness": "Claude Code"}),
        "harness",
    );
    refused::<DispatchNext>(json!({"item": "demo/3b", "perm": "yolo"}), "perm");
    refused::<DispatchNext>(json!({"item": "demo/3b", "model": "a b"}), "model");
    refused::<DispatchNext>(json!({"item": "demo/3b", "why": "two\nlines"}), "why");
    refused::<DispatchNext>(
        json!({"item": "demo/3b", "why": "x".repeat(DISPATCH_WHY_MAX + 1)}),
        "why",
    );
    assert!(SKELETON_KINDS.contains(&CommandKind::DispatchNext));
    assert!(check_params(CommandKind::DispatchNext, &map(json!({"item": "demo/3b"}))).is_ok());
}

#[test]
fn review_start() {
    // What herdd files: the item and the head its ready gate passed.
    let r: ReviewStart = same(json!({"item": "demo/3b", "sha": "0123abcd"}));
    // It runs as a reviewer on the pull request the item records.
    assert_eq!(
        Value::Object(r.as_pr_session("example-org/app", 42).to_map()),
        json!({"repo": "example-org/app", "pr": 42, "task": "review"})
    );
    same::<ReviewStart>(json!({"item": "demo/3b", "sha": "0".repeat(40)}));
    refused::<ReviewStart>(json!({"sha": "0123abcd"}), "item");
    refused::<ReviewStart>(json!({"item": "3b", "sha": "0123abcd"}), "item");
    refused::<ReviewStart>(json!({"item": "demo/3b"}), "sha");
    refused::<ReviewStart>(json!({"item": "demo/3b", "sha": "0123ab"}), "sha");
    refused::<ReviewStart>(json!({"item": "demo/3b", "sha": "HEAD~1x"}), "sha");
    refused::<ReviewStart>(
        json!({"item": "demo/3b", "sha": "0123abcd", "task": "ci"}),
        "task",
    );
    assert!(SKELETON_KINDS.contains(&CommandKind::ReviewStart));
}

#[test]
fn session_close() {
    let c: SessionClose = same(json!({"session": "s_01JF2Q8Z6T0V9W4K3M7N5P1R2S", "force": true}));
    assert!(c.force);
    same::<SessionClose>(json!({"session": "demo-3b"}));
    refused::<SessionClose>(json!({}), "session");
    refused::<SessionClose>(json!({"session": ""}), "session");
    refused::<SessionClose>(json!({"session": "s_x", "now": true}), "now");
}

/// herd's own close of a finished session and the removal of its worktree name one session
/// and nothing else: no `force`, no path. A path herd took from a param could name any
/// folder; the worktree is the one herd recorded on the session.
#[test]
fn close_done_and_worktree_remove_name_a_session_only() {
    same::<CloseDone>(json!({"session": "s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"}));
    refused::<CloseDone>(json!({}), "session");
    refused::<CloseDone>(json!({"session": ""}), "session");
    refused::<CloseDone>(json!({"session": "s_x", "force": true}), "force");
    same::<WorktreeRemove>(json!({"session": "s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"}));
    refused::<WorktreeRemove>(json!({"session": "s_x\nrm"}), "session");
    refused::<WorktreeRemove>(json!({"session": "s_x", "path": "/tmp"}), "path");
    for k in [CommandKind::CloseDone, CommandKind::WorktreeRemove] {
        assert!(SKELETON_KINDS.contains(&k), "{k}");
        assert!(
            check_params(k, &map(json!({"session": "s_x"}))).is_ok(),
            "{k}"
        );
    }
}

#[test]
fn pane_focus_takes_a_session_or_a_pane() {
    let f: PaneFocus = same(json!({"session": "demo-3b"}));
    assert_eq!((f.session.as_deref(), f.pane), (Some("demo-3b"), None));
    // The owner names a pane herd did not start by its herdr pane id.
    let f: PaneFocus = same(json!({"pane": "w2:p3"}));
    assert_eq!((f.session, f.pane.as_deref()), (None, Some("w2:p3")));
    refused::<PaneFocus>(json!({}), "session");
    refused::<PaneFocus>(json!({"session": "demo-3b", "pane": "w2:p3"}), "pane");
    refused::<PaneFocus>(json!({"pane": ""}), "pane");
    refused::<PaneFocus>(json!({"pane": "w2:p3\nrm"}), "pane");
    refused::<PaneFocus>(json!({"pane": "w2:p3", "text": "yes"}), "text");
}

#[test]
fn session_adopt_names_a_session_or_a_pane_and_what_the_role_needs() {
    let s = "s_01J9ZQ5Y6X7W8V9T0S1R2Q3P4N";
    let a: SessionAdopt = same(json!({"session": s, "role": "planner", "plan": "demo"}));
    assert_eq!((a.role, a.plan.as_deref()), (Role::Planner, Some("demo")));
    let a: SessionAdopt = same(json!({"pane": "w2:p3", "role": "worker", "item": "demo/3b"}));
    assert_eq!(
        (a.pane.as_deref(), a.item.as_deref()),
        (Some("w2:p3"), Some("demo/3b"))
    );
    same::<SessionAdopt>(json!({"pane": "w2:p3", "role": "desk"}));
    // Exactly one of session and pane.
    refused::<SessionAdopt>(json!({"role": "desk"}), "session");
    refused::<SessionAdopt>(
        json!({"session": s, "pane": "w2:p3", "role": "desk"}),
        "pane",
    );
    refused::<SessionAdopt>(json!({"session": "demo-3b", "role": "desk"}), "session");
    refused::<SessionAdopt>(json!({"pane": "w2:p3\nrm", "role": "desk"}), "pane");
    // Planner, worker and desk only, each with what it needs and nothing else.
    refused::<SessionAdopt>(json!({"pane": "w2:p3", "role": "reviewer"}), "role");
    refused::<SessionAdopt>(json!({"pane": "w2:p3", "role": "routine"}), "role");
    refused::<SessionAdopt>(json!({"pane": "w2:p3", "role": "planner"}), "plan");
    refused::<SessionAdopt>(json!({"pane": "w2:p3", "role": "worker"}), "item");
    refused::<SessionAdopt>(
        json!({"pane": "w2:p3", "role": "worker", "item": "3b"}),
        "item",
    );
    refused::<SessionAdopt>(
        json!({"pane": "w2:p3", "role": "desk", "plan": "demo"}),
        "plan",
    );
    refused::<SessionAdopt>(
        json!({"pane": "w2:p3", "role": "planner", "plan": "demo", "item": "demo/3b"}),
        "item",
    );
    refused::<SessionAdopt>(
        json!({"pane": "w2:p3", "role": "desk", "name": "x"}),
        "name",
    );
    assert_eq!(CommandKind::SessionAdopt.class(), CommandClass::Loosen);
}

#[test]
fn pane_move_swap_and_resize() {
    // The owner at the board moves, swaps and resizes herdr panes by their ids.
    let m: PaneMove = same(json!({"pane": "w2:p3", "tab": "w2:t1", "split": "right"}));
    assert_eq!((m.split, m.target, m.ratio), (MoveSplit::Right, None, None));
    let m: PaneMove = same(json!({"pane": "w2:p3", "tab": "w2:t1", "target": "w2:p1",
                                  "split": "down", "ratio": 0.3}));
    assert_eq!((m.target.as_deref(), m.ratio), (Some("w2:p1"), Some(0.3)));
    for ratio in [0.1, 0.9] {
        same::<PaneMove>(json!({"pane": "w2:p3", "tab": "w2:t1", "split": "down", "ratio": ratio}));
    }
    refused::<PaneMove>(
        json!({"pane": "w2:p3", "tab": "w2:t1", "split": "left"}),
        "split",
    );
    refused::<PaneMove>(json!({"pane": "w2:p3", "tab": "w2:t1"}), "split");
    for ratio in [0.0, 0.05, 0.95, 1.0, -0.5] {
        refused::<PaneMove>(
            json!({"pane": "w2:p3", "tab": "w2:t1", "split": "right", "ratio": ratio}),
            "ratio",
        );
    }
    refused::<PaneMove>(json!({"tab": "w2:t1", "split": "right"}), "pane");
    refused::<PaneMove>(
        json!({"pane": "", "tab": "w2:t1", "split": "right"}),
        "pane",
    );
    refused::<PaneMove>(
        json!({"pane": "w2:p3", "tab": "w2:t1\nx", "split": "right"}),
        "tab",
    );
    refused::<PaneMove>(
        json!({"pane": "w2:p3", "tab": "w2:t1", "split": "right", "target": "x".repeat(65)}),
        "target",
    );
    refused::<PaneMove>(
        json!({"pane": "w2:p3", "tab": "w2:t1", "split": "right", "focus": true}),
        "focus",
    );

    let s: PaneSwap = same(json!({"pane": "w2:p3", "target": "w2:p1"}));
    assert_eq!((s.pane.as_str(), s.target.as_str()), ("w2:p3", "w2:p1"));
    refused::<PaneSwap>(json!({"target": "w2:p1"}), "pane");
    refused::<PaneSwap>(json!({"pane": "w2:p3"}), "target");
    refused::<PaneSwap>(json!({"pane": "w2:p3", "target": " "}), "target");
    refused::<PaneSwap>(
        json!({"pane": "w2:p3", "target": "w2:p1", "direction": "left"}),
        "direction",
    );

    for d in ["left", "right", "up", "down"] {
        let r: PaneResize = same(json!({"pane": "w2:p3", "direction": d, "amount": 0.1}));
        assert_eq!(r.direction.as_str(), d);
    }
    same::<PaneResize>(json!({"pane": "w2:p3", "direction": "up", "amount": 0.01}));
    same::<PaneResize>(json!({"pane": "w2:p3", "direction": "up", "amount": 0.5}));
    refused::<PaneResize>(
        json!({"pane": "w2:p3", "direction": "in", "amount": 0.1}),
        "direction",
    );
    for amount in [0.0, 0.005, 0.51, 1.0, -0.1] {
        refused::<PaneResize>(
            json!({"pane": "w2:p3", "direction": "left", "amount": amount}),
            "amount",
        );
    }
    refused::<PaneResize>(json!({"pane": "w2:p3", "direction": "left"}), "amount");
    refused::<PaneResize>(json!({"direction": "left", "amount": 0.1}), "pane");
    refused::<PaneResize>(
        json!({"pane": "w2:p3", "direction": "left", "amount": 0.1, "session": "s_x"}),
        "session",
    );
    // All three are skeleton kinds: herdd checks their params at submit.
    for (k, p) in [
        (
            CommandKind::PaneMove,
            json!({"pane": "w2:p3", "tab": "w2:t1", "split": "right"}),
        ),
        (
            CommandKind::PaneSwap,
            json!({"pane": "w2:p3", "target": "w2:p1"}),
        ),
        (
            CommandKind::PaneResize,
            json!({"pane": "w2:p3", "direction": "up", "amount": 0.2}),
        ),
    ] {
        assert!(SKELETON_KINDS.contains(&k), "{k}");
        assert_eq!(k.class(), CommandClass::Act, "{k}");
        assert!(check_params(k, &map(p)).is_ok(), "{k}");
        assert_eq!(
            check_params(k, &Map::new()).unwrap_err().code,
            ErrorCode::BadRequest,
            "{k}"
        );
    }
}

/// The owner closes an item: `item`, and a reason of one line at most.
#[test]
fn item_close() {
    let c: ItemClose = same(json!({"item": "demo/3b", "reason": "abandoned after the check"}));
    assert_eq!(c.reason.as_deref(), Some("abandoned after the check"));
    same::<ItemClose>(json!({"item": "demo/3b"}));
    refused::<ItemClose>(json!({"item": "demo"}), "item");
    refused::<ItemClose>(json!({"item": "demo/3b", "reason": " "}), "reason");
    refused::<ItemClose>(json!({"item": "demo/3b", "reason": "one\ntwo"}), "reason");
    refused::<ItemClose>(json!({"item": "demo/3b", "force": true}), "force");
    assert_eq!(CommandKind::ItemClose.class(), CommandClass::Record);
    assert!(SKELETON_KINDS.contains(&CommandKind::ItemClose));
    // Never spooled: closing needs herdd's answer about the item's sessions now.
    assert!(!spoolable(
        CommandKind::ItemClose,
        &map(json!({"item": "demo/3b"}))
    ));
}

#[test]
fn policy_pause_and_resume() {
    same::<PolicyPause>(json!({"reason": "lunch"}));
    same::<PolicyPause>(json!({}));
    refused::<PolicyPause>(json!({"until": "12:00"}), "until");
    same::<PolicyResume>(json!({}));
    refused::<PolicyResume>(json!({"confirm": true}), "confirm");
}

const HASH: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn ack_takes_both_forms_and_writes_files() {
    // The first acknowledgement lists every file.
    let many: Ack = same(json!({"files": [
        {"file": "profile.toml", "content_hash": HASH},
        {"file": "templates/contracts/worker.md", "content_hash": HASH}
    ]}));
    assert_eq!(many.files.len(), 2);
    // wire.md's single form decodes and is written back as `files`.
    let one = Ack::from_map(map(json!({"file": "policy.toml", "content_hash": HASH}))).unwrap();
    assert_eq!(
        Value::Object(one.to_map()),
        json!({"files": [{"file": "policy.toml", "content_hash": HASH}]})
    );
    refused::<Ack>(json!({"file": "policy.toml"}), "content_hash");
    refused::<Ack>(json!({"content_hash": HASH}), "file");
    refused::<Ack>(json!({"files": []}), "files");
    refused::<Ack>(
        json!({"files": [{"file": "../x", "content_hash": HASH}]}),
        "file",
    );
    refused::<Ack>(
        json!({"files": [{"file": "a.toml", "content_hash": "md5:00"}]}),
        "content_hash",
    );
    refused::<Ack>(
        json!({"files": [{"file": "a.toml", "content_hash": HASH, "extra": 1}]}),
        "extra",
    );
    refused::<Ack>(
        json!({"files": [{"file": "a.toml", "content_hash": HASH}], "file": "b.toml"}),
        "file",
    );
    refused::<Ack>(
        json!({"file": "a.toml", "content_hash": HASH, "note": "x"}),
        "note",
    );
    refused::<Ack>(
        json!({"files": [{"file": "a.toml", "content_hash": HASH}, {"file": "a.toml", "content_hash": HASH}]}),
        "file",
    );
}

/// A clear names holds by id, each with what the caller read of it. If a present field were
/// ignored, a clear could lift a hold that reads differently from what its card shows.
#[test]
fn lit_force_and_lit_clear() {
    same::<LitForce>(json!({"item": "demo/3b", "reason": "the worker asked a question"}));
    refused::<LitForce>(json!({"item": "demo/3b", "reason": " "}), "reason");
    refused::<LitForce>(json!({"item": "demo/3b"}), "reason");
    refused::<LitForce>(json!({"item": "3b", "reason": "x"}), "item");
    // No holds named: all of them.
    let all: LitClear = same(json!({"item": "demo/3b"}));
    assert_eq!(all.holds, None);
    let one: LitClear = same(json!({"item": "demo/3b", "holds": [{"id": "move"}]}));
    let named = &one.holds.as_ref().unwrap()[0];
    let hold = |reason: &str, at: &str| herd_protocol::types::Hold {
        id: "move".into(),
        source: "move".into(),
        reason: reason.into(),
        by: herd_protocol::types::WireActor {
            kind: "session".into(),
            id: "s_1".into(),
        },
        at: at.into(),
    };
    let now = hold("moved into lane docs", "2026-12-19T10:00:00.000Z");
    assert!(named.reads_as(&now), "an id alone names the hold as it is");
    // Named in full, as a clear that waits is stored: every field must still read the same.
    let full: LitClear = same(json!({"item": "demo/3b", "holds": [
        {"id": "move", "source": "move", "reason": "moved into lane docs",
         "by": {"kind": "session", "id": "s_1"}, "at": "2026-12-19T10:00:00.000Z"}]}));
    let full = &full.holds.as_ref().unwrap()[0];
    assert_eq!(full, &HoldName::from(now.clone()));
    assert!(full.reads_as(&now));
    assert!(!full.reads_as(&hold("moved into lane site", "2026-12-19T10:00:00.000Z")));
    assert!(!full.reads_as(&hold("moved into lane docs", "2026-12-19T11:00:00.000Z")));
    let mut other = now.clone();
    other.by.id = "s_2".into();
    assert!(!full.reads_as(&other));
    other = now.clone();
    other.id = "force:session:s_1".into();
    assert!(!full.reads_as(&other));
    refused::<LitClear>(json!({"item": "demo/3b", "holds": []}), "holds");
    refused::<LitClear>(
        json!({"item": "demo/3b", "holds": [{"id": "move"}, {"id": "move"}]}),
        "holds",
    );
    refused::<LitClear>(
        json!({"item": "demo/3b", "holds": [{"id": ""}]}),
        "holds.id",
    );
    refused::<LitClear>(json!({"item": "3b"}), "item");
    refused::<LitClear>(json!({"item": "demo/3b", "reason": "x"}), "reason");
    for s in HoldSource::ALL {
        assert_eq!(HoldSource::parse(s.as_str()).unwrap(), *s);
    }
    assert!(HoldSource::Force.per_caller() && !HoldSource::Move.per_caller());
    assert!(
        !HoldSource::HardStop.per_caller(),
        "an item has one hard-stop hold"
    );
}

/// `lane.switch` sets lights: dim or dark need an end unless a preset gives its own, lit
/// takes none (it ends a switch and makes none) and applies at once, and a preset is named
/// like a lane. A later start (`starts_at`) comes before the end. A switch that loosened
/// without an end would be refused only in herdd; here the CLI's own check catches it.
#[test]
fn lane_switch() {
    let until = "2026-11-28T07:00:00.000Z";
    let from = "2026-11-27T22:00:00.000Z";
    let one: LaneSwitch = same(json!({"lights": {"docs": "dark"}, "expires_at": until}));
    assert_eq!(one.parsed_lights(), vec![("docs", LaneLight::Dark)]);
    assert!(!one.only_lit());
    let night: LaneSwitch = same(json!({"lights": {"docs": "dark", "ops": "lit"},
        "expires_at": until, "preset": "night"}));
    assert_eq!(night.preset.as_deref(), Some("night"));
    // A preset may leave the end to its own length in policy.toml.
    same::<LaneSwitch>(json!({"lights": {"docs": "dark"}, "preset": "weekend"}));
    same::<LaneSwitch>(json!({"lights": {"docs": "dark"}, "starts_at": from, "expires_at": until}));
    let lit: LaneSwitch = same(json!({"lights": {"docs": "lit"}}));
    assert!(lit.only_lit());
    same::<LaneSwitch>(json!({"lights": {"docs": "lit", "ops": "lit"}, "preset": "today"}));
    refused::<LaneSwitch>(json!({"lights": {}}), "lights");
    refused::<LaneSwitch>(json!({"lights": {"docs": "off"}}), "lights");
    refused::<LaneSwitch>(json!({"lights": {"Docs": "lit"}}), "lights");
    refused::<LaneSwitch>(json!({"lights": {"docs": "dim"}}), "expires_at");
    refused::<LaneSwitch>(
        json!({"lights": {"docs": "lit"}, "expires_at": until}),
        "expires_at",
    );
    refused::<LaneSwitch>(
        json!({"lights": {"docs": "dark"}, "expires_at": "tomorrow"}),
        "expires_at",
    );
    refused::<LaneSwitch>(
        json!({"lights": {"docs": "lit"}, "preset": "Night!"}),
        "preset",
    );
    refused::<LaneSwitch>(
        json!({"lights": {"docs": "lit"}, "starts_at": from}),
        "starts_at",
    );
    refused::<LaneSwitch>(
        json!({"lights": {"docs": "dark"}, "starts_at": "later", "expires_at": until}),
        "starts_at",
    );
    refused::<LaneSwitch>(
        json!({"lights": {"docs": "dark"}, "starts_at": until, "expires_at": from}),
        "expires_at",
    );
    refused::<LaneSwitch>(json!({"lights": {"docs": "lit"}, "lane": "docs"}), "lane");
    assert_eq!(CommandKind::LaneSwitch.class(), CommandClass::Loosen);
    assert_eq!(LaneLight::Dim.switched(), Some(Light::Dim));
    assert_eq!(LaneLight::Lit.switched(), None);
    assert_eq!(LaneLight::from(Light::Dark), LaneLight::Dark);
    assert!(LaneLight::Lit < LaneLight::Dim && LaneLight::Dim < LaneLight::Dark);
}

/// `lane.skip` names a lane; it only tightens.
#[test]
fn lane_skip() {
    same::<LaneSkip>(json!({"lane": "docs"}));
    refused::<LaneSkip>(json!({"lane": "Docs"}), "lane");
    refused::<LaneSkip>(json!({"lane": "docs", "window": "x"}), "window");
    assert_eq!(CommandKind::LaneSkip.class(), CommandClass::Tighten);
}

#[test]
fn check_params_dispatches_and_refuses_kinds_outside_the_skeleton() {
    for kind in SKELETON_KINDS {
        assert!(kind.as_str().contains('.') || *kind == CommandKind::Ack);
    }
    assert!(check_params(CommandKind::SessionStart, &map(json!({"role": "worker"}))).is_ok());
    let e = check_params(
        CommandKind::SessionStart,
        &map(json!({"role": "worker", "x": 1})),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::BadRequest);
    assert_eq!(e.detail["param"], "x");
    // The forge nudges are built: their params are a nudge's.
    for k in [
        CommandKind::NudgeCi,
        CommandKind::NudgeConflict,
        CommandKind::NudgeComments,
    ] {
        assert!(
            check_params(k, &map(json!({"session": "s_x", "incident": 3}))).is_ok(),
            "{k}"
        );
    }
    let e = check_params(CommandKind::Merge, &map(json!({"item": "demo/1"}))).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unsupported);
    assert_eq!(e.exit_code(), 7);
    let outside: Vec<_> = CommandKind::ALL
        .iter()
        .filter(|k| !SKELETON_KINDS.contains(k))
        .collect();
    for k in outside {
        assert_eq!(
            check_params(*k, &Map::new()).unwrap_err().code,
            ErrorCode::Unsupported,
            "{k}"
        );
    }
}

#[test]
fn spoolable_kinds_follow_wire_md_section_9() {
    assert!(spoolable(
        CommandKind::ItemSet,
        &map(json!({"item": "demo/3b", "set": {}}))
    ));
    assert!(spoolable(
        CommandKind::ItemReport,
        &map(json!({"body": "x", "item": "demo/3b"}))
    ));
    // An item-scoped record without its item: resolved at replay otherwise, so never spooled.
    assert!(!spoolable(
        CommandKind::ItemReport,
        &map(json!({"body": "x"}))
    ));
    assert!(herd_protocol::spool::needs_item_to_spool(
        CommandKind::ItemReport,
        &map(json!({"body": "x"}))
    ));
    assert!(spoolable(CommandKind::SessionFinish, &Map::new()));
    assert!(spoolable(
        CommandKind::ItemMilestone,
        &map(json!({"milestone": "draft", "item": "demo/3b"}))
    ));
    assert!(!spoolable(
        CommandKind::ItemMilestone,
        &map(json!({"milestone": "blocked"}))
    ));
    assert!(spoolable(
        CommandKind::ItemMilestone,
        &map(json!({"milestone": "blocked", "item": "demo/3b"}))
    ));
    assert!(!spoolable(
        CommandKind::ItemMilestone,
        &map(json!({"milestone": "ready"}))
    ));
    assert!(!spoolable(
        CommandKind::ItemMilestone,
        &map(json!({"milestone": "draft", "force": true, "reason": "x"}))
    ));
    assert!(!spoolable(
        CommandKind::ItemMilestone,
        &map(json!({"milestone": "nope"}))
    ));
    for k in [
        CommandKind::SessionStart,
        CommandKind::PolicyPause,
        CommandKind::Ack,
        CommandKind::PlanRegister,
        CommandKind::ItemCreate,
    ] {
        assert!(!spoolable(k, &Map::new()), "{k}");
    }
    assert_eq!(spool_file_name("c_01JF2QD4"), "c_01JF2QD4.json");
}

#[test]
fn spool_file_round_trip() {
    let text = r#"{"id":"r1","method":"cmd.submit","params":{"id":"c_01JF2QD4B2C3D4E5F6G7H8J9K0","kind":"item.set","params":{"item":"demo/3b","set":{"ticket":"ACME-123"}}},"api":0,"rev":3,"ctx":{"session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S","pane":"w1:p3"},"spooled_at":"2026-11-27T10:15:02.123Z"}"#;
    let f: SpoolFile = serde_json::from_str(text).unwrap();
    assert_eq!(
        serde_json::to_value(&f).unwrap(),
        serde_json::from_str::<Value>(text).unwrap()
    );
    let req = f.to_request();
    assert_eq!(req.method, methods::CMD_SUBMIT);
    let params: CmdSubmitParams = serde_json::from_value(Value::Object(req.params)).unwrap();
    assert_eq!(params.kind, "item.set");
    assert!(params.expires_at.is_none());
    let made = SpoolFile::new("r1", params, f.ctx.clone(), "2026-11-27T10:15:02.123Z");
    assert_eq!(made, f);
    // A spool file is wire format: unknown top-level keys are refused.
    assert!(
        serde_json::from_str::<SpoolFile>(&text.replace("\"api\"", "\"x\":1,\"api\"")).is_err()
    );
}

#[test]
fn numbers_survive_the_kinds_under_any_feature_set() {
    // No kind decodes numbers through untagged or flattened serde types; a bool given as a
    // number is still a type error naming its key.
    let e = SessionStart::from_map(map(json!({"role": "worker", "focus": 1}))).unwrap_err();
    assert_eq!(e.detail["param"], "focus");
    let line = |wait: &str| {
        format!(
            r#"{{"id":"c_01JF2QD4B2C3D4E5F6G7H8J9K0","kind":"session.start","params":{{"role":"worker"}},"wait_ms":{wait}}}"#
        )
    };
    let p: CmdSubmitParams = serde_json::from_str(&line("30000")).unwrap();
    assert_eq!(p.wait_ms, Some(30_000));
    assert!(serde_json::from_str::<CmdSubmitParams>(&line("1e3")).is_err());
    assert!(serde_json::from_str::<CmdSubmitParams>(&line("-1")).is_err());
}
