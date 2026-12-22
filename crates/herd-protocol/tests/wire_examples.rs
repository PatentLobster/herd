//! Round trips of the protocol types against the JSON examples of wire.md and cli.md, copied
//! verbatim (`docs/reference/`, revision 3).

use herd_protocol::types::*;
use herd_protocol::*;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

/// Decodes the example, encodes it again, and checks the encoding holds every field of the
/// example with the same value (results may add null or default fields).
fn round_trip<T: Serialize + DeserializeOwned + std::fmt::Debug + PartialEq>(example: &str) -> T {
    let decoded: T = serde_json::from_str(example).unwrap_or_else(|e| panic!("{e}: {example}"));
    let encoded = serde_json::to_value(&decoded).unwrap();
    let original: Value = serde_json::from_str(example).unwrap();
    contains(&encoded, &original, "");
    let again: T = serde_json::from_value(encoded).unwrap();
    assert_eq!(again, decoded);
    decoded
}

/// Every key of `want` is in `got` with an equal value (recursively for objects).
fn contains(got: &Value, want: &Value, path: &str) {
    match (got, want) {
        (Value::Object(g), Value::Object(w)) => {
            for (k, wv) in w {
                let gv = g
                    .get(k)
                    .unwrap_or_else(|| panic!("{path}.{k} missing in {got}"));
                contains(gv, wv, &format!("{path}.{k}"));
            }
        }
        _ => assert_eq!(got, want, "at {path}"),
    }
}

/// Exactly equal JSON after a round trip: for params, envelopes and full shapes.
fn exact<T: Serialize + DeserializeOwned + std::fmt::Debug + PartialEq>(example: &str) -> T {
    let decoded: T = serde_json::from_str(example).unwrap_or_else(|e| panic!("{e}: {example}"));
    let encoded = serde_json::to_value(&decoded).unwrap();
    let original: Value = serde_json::from_str(example).unwrap();
    assert_eq!(encoded, original);
    decoded
}

// ------------------------------------------------------------- wire.md §2

#[test]
fn request_envelope_example() {
    let r: Request = exact(
        r#"{"id":"r1","method":"items.get","params":{"item":"demo/3b"},"api":0,"rev":3,
 "ctx":{"session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S","pane":"w1:p3","cwd":"/home/user/worktrees/app/widget"}}"#,
    );
    assert_eq!(r.method, methods::ITEMS_GET);
    assert_eq!(r.api, Some(API));
    assert_eq!(r.rev, Some(REV));
    let ctx = r.ctx.as_ref().unwrap();
    assert_eq!(ctx.pane.as_deref(), Some("w1:p3"));
    assert!(r.version_error().is_none());
}

#[test]
fn response_examples() {
    let ok: Response = exact(r#"{"id":"r1","result":{"item":{"id":"demo/3b","state":"draft"}}}"#);
    assert_eq!(ok.id(), "r1");
    assert_eq!(ok.into_result().unwrap()["item"]["state"], "draft");
    let err: Response = exact(
        r#"{"id":"r1","error":{"code":"not_found","message":"no item demo/9","detail":{"item":"demo/9"},"next":"herd item list --plan demo"}}"#,
    );
    let e = err.into_result().unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert_eq!(e.exit_code(), 5);
    assert_eq!(e.next.as_deref(), Some("herd item list --plan demo"));
    // Exactly one of result and error.
    assert!(serde_json::from_str::<Response>(r#"{"id":"r1"}"#).is_err());
    assert!(serde_json::from_str::<Response>(
        r#"{"id":"r1","result":1,"error":{"code":"internal","message":"x"}}"#
    )
    .is_err());
    // A null result is a result.
    let null: Response = serde_json::from_str(r#"{"id":"r2","result":null}"#).unwrap();
    assert_eq!(null.into_result().unwrap(), Value::Null);
}

#[test]
fn error_body_builder() {
    let e = ErrorBody::new(ErrorCode::Precondition, "not ready")
        .detail("reason", "gate")
        .detail("failed", json!(["checks"]))
        .next("fix them");
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({"code":"precondition","message":"not ready","detail":{"reason":"gate","failed":["checks"]},"next":"fix them"})
    );
    assert_eq!(
        serde_json::to_value(ErrorBody::new(ErrorCode::Internal, "x")).unwrap(),
        json!({"code":"internal","message":"x","detail":{}})
    );
}

#[test]
fn version_mismatch_is_api_mismatch_with_next() {
    let mut r = Request::new("r1", methods::HELLO, Default::default());
    assert!(r.version_error().is_none());
    r.rev = Some(2);
    let e = r.version_error().unwrap();
    assert_eq!(e.code, ErrorCode::ApiMismatch);
    assert_eq!(e.next.as_deref(), Some("restart herdd"));
    assert_eq!(e.detail["server_rev"], 3);
    assert_eq!(e.exit_code(), 7);
    // A client that omits both is served (wire.md section 4, rule 4).
    r.api = None;
    r.rev = None;
    assert!(r.version_error().is_none());
}

// ------------------------------------------------------------- wire.md §3

#[test]
fn hello_examples() {
    let req: Request = exact(
        r#"{"id":"h1","method":"hello","params":{"client":"herd-cli/0.1.0","api":0,"rev":3}}"#,
    );
    let p: HelloParams = serde_json::from_value(Value::Object(req.params)).unwrap();
    assert_eq!(p.client.as_deref(), Some("herd-cli/0.1.0"));
    let resp: Response = serde_json::from_str(
        r#"{"id":"h1","result":{
  "protocol":"herd","api":0,"rev":3,"daemon":"0.1.0",
  "profile":"example","machine":"7f3a9c21","epoch":"b4e10c55","head":"b4e10c55:1042",
  "paused":false,
  "capabilities":["events.follow","http","sse","herdr","forge.github",
                  "harness.claude","harness.codex","harness.pi"]}}"#,
    )
    .unwrap();
    let result = resp.into_result().unwrap();
    let hello: HelloResult = round_trip(&result.to_string());
    assert_eq!(hello.protocol, "herd");
    assert_eq!(hello.head, "b4e10c55:1042");
    assert!(hello.capabilities.iter().any(|c| c == "herdr"));
    assert!(hello.head.parse::<Cursor>().is_ok());
}

// ------------------------------------------------------------- wire.md §6

const EVENT: &str = r#"{"id":"7f3a9c21.b4e10c55.1042","cursor":"b4e10c55:1042",
 "ts":"2026-11-27T10:15:02.123Z","profile":"example",
 "kind":"item.milestone",
 "actor":{"kind":"session","id":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"},"channel":"socket",
 "cause":"c_01JF2QA1B2C3D4E5F6G7H8J9K0",
 "subject":{"plan":"demo","item":"demo/3b","session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"},
 "payload":{"milestone":"draft","text":"draft PR open"}}"#;

#[test]
fn event_example() {
    let e: WireEvent = exact(EVENT);
    assert_eq!(e.kind, "item.milestone");
    assert_eq!(e.actor.kind, "session");
    assert_eq!(parse_ms(&e.ts).unwrap() % 1000, 123);
    assert_eq!(format_ms(parse_ms(&e.ts).unwrap()), e.ts);
    assert_eq!(e.payload["milestone"], "draft");
    // A subject without parts is an empty object.
    let mut bare = e.clone();
    bare.subject = WireSubject::default();
    assert_eq!(serde_json::to_value(&bare).unwrap()["subject"], json!({}));
}

#[test]
fn events_read_shapes() {
    let params: EventsReadParams = exact(
        r#"{"since":"b4e10c55:1000","limit":50,"kinds":["item.*","cmd.finished"],"plan":"demo","inbox":true,"ack":true,"wait_ms":540000}"#,
    );
    assert_eq!(params.limit, Some(50));
    assert_eq!(params.wait_ms, Some(540_000));
    assert!(params.since.as_deref().unwrap().parse::<Since>().is_ok());
    let consumer: EventsReadParams = exact(r#"{"consumer":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"}"#);
    assert_eq!(consumer.since, None);
    let result: EventsReadResult = exact(&format!(
        r#"{{"events":[{EVENT}],"next":"b4e10c55:1042","head":"b4e10c55:1042","more":false}}"#
    ));
    assert_eq!(result.events.len(), 1);
    let empty: EventsReadResult =
        exact(r#"{"events":[],"next":"b4e10c55:0","head":"b4e10c55:0","more":false}"#);
    assert!(empty.events.is_empty());
}

#[test]
fn events_follow_and_ack_shapes() {
    let p: EventsFollowParams = exact(r#"{"since":"head","kinds":["herdr.*"]}"#);
    assert_eq!(p.since.as_deref(), Some("head"));
    let first: Response =
        exact(r#"{"id":"f1","result":{"following":true,"from":"b4e10c55:1042"}}"#);
    let started: FollowStarted = serde_json::from_value(first.into_result().unwrap()).unwrap();
    assert!(started.following);
    let line: FollowLine = exact(&format!(r#"{{"event":{EVENT}}}"#));
    assert_eq!(line.event.cursor, "b4e10c55:1042");
    let ack: EventsAckParams = exact(r#"{"consumer":"local:script","cursor":"b4e10c55:1042"}"#);
    assert_eq!(ack.consumer, "local:script");
    let r: EventsAckResult = exact(r#"{"consumer":"local:script","cursor":"b4e10c55:1042"}"#);
    assert_eq!(r.cursor, "b4e10c55:1042");
    // Nothing freezes at api 0; the three event methods stay open until api 1.
    assert!(methods::FROZEN.is_empty(), "{:?}", methods::FROZEN);
    assert_eq!(
        methods::OPEN_UNTIL_API_1,
        &[
            methods::EVENTS_READ,
            methods::EVENTS_FOLLOW,
            methods::EVENTS_ACK
        ]
    );
}

#[test]
fn gap_error_example() {
    let r: Response = exact(
        r#"{"id":"r7","error":{"code":"gap","message":"cursor is from another epoch",
  "detail":{"reason":"epoch_changed","oldest":"c9d2e1f0:1","head":"c9d2e1f0:57"},
  "next":"herd board --json"}}"#,
    );
    let e = r.into_result().unwrap_err();
    assert_eq!(e.code, ErrorCode::Gap);
    assert_eq!(e.exit_code(), exit::GAP);
    assert_eq!(e.detail["reason"], "epoch_changed");
}

// ------------------------------------------------------------- wire.md §7

#[test]
fn item_shape() {
    let item: WireItem = exact(
        r#"{"id":"demo/3b","plan":"demo","key":"3b","title":"Add the widget","done_rule":"pr_merged",
 "state":"draft","repo":"example-org/app","ticket":"ACME-123","branch":"user/acme-123-widget",
 "pr":12,"head_sha":"9f2c1ab","land_sha":null,"verdict":null,"depends_on":["demo/3a"],"startable":false,
 "note_path":"/home/user/notes/plans/Demo/PR 3.md","session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S",
 "updated_at":"2026-11-27T10:15:02.123Z"}"#,
    );
    assert_eq!(item.pr, Some(12));
    assert_eq!(item.state, "draft");
    assert!(ItemState::parse(&item.state).is_ok());
    assert!(DoneRule::parse(&item.done_rule).is_ok());
}

#[test]
fn session_shape() {
    let s: WireSession = exact(
        r#"{"id":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S","harness":"claude","harness_session":"0b5c…","role":"worker",
 "name":"demo-3b","plan":"demo","item":"demo/3b","state":"live","status":"idle","blocked_kind":null,
 "pane":"w1:p3","where":"Work › Demo","perm":"reviewed","contract_via":"flag",
 "resume":["claude","--resume","0b5c…"]}"#,
    );
    assert_eq!(s.where_.as_deref(), Some("Work › Demo"));
    assert!(ids::session_id(&s.id).is_ok());
    assert!(SessionStatus::parse(s.status.as_deref().unwrap())
        .unwrap()
        .is_resting());
}

#[test]
fn command_shape() {
    let c: WireCommand = exact(
        r#"{"id":"c_01JF2QA1B2C3D4E5F6G7H8J9K0","kind":"nudge.ci","class":"act","params":{"session":"s_01JF…"},
 "actor":{"kind":"herdd","id":""},"channel":"internal","cause":"7f3a9c21.b4e10c55.1040",
 "status":"suggested","level":"click","reason":"level click: waiting for the owner",
 "rendered":"CI is failing on this PR. Find out why from the failing checks, fix it and push.",
 "created_at":"2026-11-27T10:14:00.000Z","expires_at":"2026-11-27T18:14:00.000Z","result":null}"#,
    );
    assert_eq!(
        CommandKind::parse(&c.kind).unwrap().class().as_str(),
        c.class
    );
    let status = CommandStatus::parse(&c.status).unwrap();
    assert_eq!(exit_for_status(status), exit::WAITING);
    assert!(ids::command_id(&c.id).is_ok());
    assert_eq!(
        parse_ms(c.expires_at.as_deref().unwrap()).unwrap() - parse_ms(&c.created_at).unwrap(),
        8 * 3600 * 1000
    );
}

#[test]
fn board_example_is_read_tolerantly() {
    let board: BoardResult = round_trip_tolerant(
        r#"{"schema":1,"cursor":"b4e10c55:1042","profile":"example","paused":false,"away_until":null,
 "herdr":"connected","forge":"ok","web_session":true,
 "sections":{
   "needs_you":[{"key":"session:s_01JF…","why":"suggestion","text":"CI failed on example-org/app#12",
                 "session":{"id":"s_01JF…","name":"demo-3b","role":"worker","status":"idle","where":"Work › Demo"},
                 "item":{"id":"demo/3b","state":"draft","pr":"example-org/app#12"},
                 "commands":[{"id":"c_01JF2QA1…","kind":"nudge.ci","level":"click"}]}],
   "notices":[{"key":"event:7f3a9c21.b4e10c55.1040","why":"notice","text":"herd resumed",
               "session":null,"item":null,"commands":[],"since":"2026-11-28T07:14:00.000Z"}],
   "finished":[],"working":[],"safe_to_close":[],"stale":[],"idle":[]},
 "orphans":[{"item":"demo/2a","pr":"example-org/app#9","why":"open PR, no live session"}],
 "plans":[{"id":"demo","title":"Demo plan","planner":"s_01JE…",
           "counts":{"todo":1,"running":0,"draft":1,"blocked":0,"ready":0,"done":3,"closed":0},
           "startable":["demo/4"]}],
 "unseen":2}"#,
    );
    assert_eq!(board.sections.needs_you.len(), 1);
    assert_eq!(
        board.sections.needs_you[0].why.as_deref(),
        Some("suggestion")
    );
    assert_eq!(board.unseen, 2);
    assert_eq!(board.schema, BRIDGE_SCHEMA);
    // A notice is there to read: its own section, never needs_you.
    assert_eq!(board.sections.notices.len(), 1);
    assert_eq!(board.sections.notices[0].why.as_deref(), Some("notice"));
    assert_eq!(
        board.sections.notices[0].since.as_deref(),
        Some("2026-11-28T07:14:00.000Z")
    );
    assert_eq!(board.sections.needs_you[0].since, None);
    assert_eq!(board.herdr, "connected");
}

/// Results ignore fields they do not know (wire.md section 4, rule 2): decode, encode, decode
/// again.
fn round_trip_tolerant<T: Serialize + DeserializeOwned + std::fmt::Debug + PartialEq>(
    example: &str,
) -> T {
    let decoded: T = serde_json::from_str(example).unwrap();
    let again: T = serde_json::from_value(serde_json::to_value(&decoded).unwrap()).unwrap();
    assert_eq!(again, decoded);
    decoded
}

#[test]
fn policy_show_with_kind_example() {
    let p: PolicyShowResult = round_trip(
        r#"{"kind":"nudge.comments","class":"act","level":"click",
 "trace":[{"layer":"compiled","level":"suggest"},
          {"layer":"profile","level":"auto","file":"policy.toml","acknowledged":true},
          {"layer":"grants","none":true},
          {"layer":"cap","level":"click","why":"public repository: comment nudges stay at click"},
          {"layer":"pause","paused":false}]}"#,
    );
    assert_eq!(p.level.as_deref(), Some("click"));
    assert_eq!(p.trace.as_ref().unwrap().as_array().unwrap().len(), 5);
    let plain: PolicyShowResult = exact(
        r#"{"paused":false,"levels":{"session.start":"click"},"grants":[],"pending":[{"file":"profile.toml","content_hash":"sha256:00","command":null}]}"#,
    );
    assert_eq!(plain.pending[0].file, "profile.toml");
}

#[test]
fn policy_show_grades_example() {
    let p: PolicyShowResult = round_trip(
        r#"{"grades":{"runs":20,"pass":90,"false_positives":5,"overrides":10,"audit":50,"window":30},
 "lanes":[{"name":"docs","light":"lit",
           "grade":{"runs":22,"passed":21,"false_positives":0,"overrides":1,"standing":"meets","done":41,
                    "why":"lane docs meets the bar over its last 22 runs: independent review passed 21 (95%), 0 false positives (0%), 1 override (4%)"},
           "shadow":{"would_run":6,"approved":4,"dismissed":1,"waiting":1}}]}"#,
    );
    assert_eq!(p.grades.as_ref().unwrap()["window"], 30);
    assert_eq!(p.lanes.as_ref().unwrap()[0]["grade"]["standing"], "meets");
}

#[test]
fn whoami_example_from_cli_md() {
    let w: WhoamiResult = round_trip(
        r#"{"actor":{"kind":"session","id":"s_01JF2QC0…"},
 "session":{"id":"s_01JF2QC0…","harness":"claude","harness_session":"0b5c…","name":"demo-3b"},
 "role":"worker","item":"demo/3b","plan":"demo","home":"/home/user/.herd","profile":"example"}"#,
    );
    assert_eq!(w.actor.kind, "session");
    assert_eq!(
        w.session.as_ref().unwrap().harness_session.as_deref(),
        Some("0b5c…")
    );
}

#[test]
fn notice_example_from_cli_md_section_6() {
    let n: Notice = round_trip_tolerant(
        r#"{"schema":1,"id":"7f3a9c21.b4e10c55.1040","cursor":"b4e10c55:1040","at":"2026-11-28T07:14:00.000Z",
 "profile":"example","kind":"breaker","text":"session demo-3b needs you: CI failed 3 times",
 "plan":"demo","item":"demo/3b","session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"}"#,
    );
    assert_eq!(n.schema, BRIDGE_SCHEMA);
    assert_eq!(n.kind, "breaker");
    // Every field is written, null or not: a reader can rely on the keys.
    let v = serde_json::to_value(Notice::default()).unwrap();
    for key in [
        "schema", "id", "cursor", "at", "profile", "kind", "text", "plan", "item", "session",
    ] {
        assert!(v.get(key).is_some(), "{key}");
    }
    // The notice a `notice.raised` event carries, and none for any other event.
    let e: WireEvent = serde_json::from_str(
        r#"{"id":"7f3a9c21.b4e10c55.1040","cursor":"b4e10c55:1040","ts":"2026-11-28T07:14:00.000Z",
 "profile":"example","kind":"notice.raised","actor":{"kind":"herdd","id":""},"channel":"internal",
 "subject":{"plan":"demo","item":"demo/3b","session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"},
 "payload":{"kind":"breaker","text":"session demo-3b needs you: CI failed 3 times","signal":"ci"}}"#,
    )
    .unwrap();
    assert_eq!(Notice::from_event(&e), Some(n));
    let other = WireEvent {
        kind: "item.milestone".into(),
        ..e
    };
    assert_eq!(Notice::from_event(&other), None);
}

#[test]
fn param_structs_refuse_unknown_fields() {
    assert!(serde_json::from_str::<EventsReadParams>(r#"{"since":"0","bogus":1}"#).is_err());
    assert!(
        serde_json::from_str::<CmdSubmitParams>(r#"{"id":"c_1234567","kind":"ack","x":1}"#)
            .is_err()
    );
    assert!(serde_json::from_str::<HelloParams>(r#"{"nope":true}"#).is_err());
    assert!(serde_json::from_str::<SessionReportParams>(
        r#"{"harness":"claude","event":"blocked","foo":"bar"}"#
    )
    .is_err());
    // Results do not.
    assert!(serde_json::from_str::<HelloResult>(r#"{"protocol":"herd","new_field":1}"#).is_ok());
}

#[test]
fn contract_and_session_report_shapes() {
    let p: ContractGetParams =
        exact(r#"{"role":"worker","plan":"demo","item":"demo/3b","harness":"claude"}"#);
    assert_eq!(p.role.as_deref(), Some("worker"));
    let r: ContractGetResult =
        exact(r#"{"role":"worker","text":"Run `herd whoami`.","hash":"sha256:ab"}"#);
    assert_eq!(r.role, "worker");
    let s: SessionReportParams = exact(
        r#"{"harness":"claude","event":"blocked","blocked_kind":"permission","tool":"Bash","perm":"default"}"#,
    );
    assert_eq!(s.blocked_kind.as_deref(), Some("permission"));
    let f: SessionReportParams = exact(
        r#"{"harness":"pi","event":"turn_failed","harness_session":"live-2","text":"OpenAI API error (400)"}"#,
    );
    assert_eq!(f.event, "turn_failed");
}

#[test]
fn session_gate_shapes() {
    let p: SessionGateParams = exact(
        r#"{"harness":"pi","tool":"bash","gate":"ask","harness_session":"live-2","builtin":true,"parent":false}"#,
    );
    assert_eq!((p.tool.as_str(), p.gate.as_str()), ("bash", "ask"));
    let short: SessionGateParams =
        serde_json::from_str(r#"{"harness":"pi","tool":"mcp__x__y","gate":"off"}"#).unwrap();
    assert!(!short.builtin && !short.parent && short.harness_session.is_none());
    assert!(serde_json::from_str::<SessionGateParams>(
        r#"{"harness":"pi","tool":"bash","gate":"ask","input":"rm -rf /"}"#
    )
    .is_err());
    let r: SessionGateResult =
        round_trip(r#"{"decision":"ask","reason":"mode ask: every tool call asks the owner"}"#);
    assert_eq!(r.decision, "ask");
}

#[test]
fn session_deliver_shapes() {
    let p: SessionDeliverParams = exact(
        r#"{"harness":"claude","hook":"stop","harness_session":"0b5c1d2e-3f40-4a5b-8c6d-7e8f90a1b2c3","stop_hook_active":true}"#,
    );
    assert!(p.stop_hook_active);
    let w: SessionDeliverParams =
        serde_json::from_str(r#"{"harness":"claude","hook":"wait"}"#).unwrap();
    assert!(!w.stop_hook_active && w.harness_session.is_none());
    let r: SessionDeliverResult = exact(
        r#"{"text":"CI is failing on this PR. Find out why from the failing checks, fix it and push."}"#,
    );
    assert!(r.text.unwrap().starts_with("CI is failing"));
    let none: SessionDeliverResult = exact("{}");
    assert!(none.text.is_none());
}

// --------------------------------------------------------- cli.md §4 writes

#[test]
fn cli_command_examples() {
    let m: CmdResult = round_trip(
        r#"{"command":{"id":"c_01JF2QA1B2C3D4E5F6G7H8J9K0","kind":"item.milestone","class":"record","status":"done",
            "result":{"item":{"id":"demo/3b","state":"draft"}}}}"#,
    );
    assert_eq!(m.command.status, "done");
    assert!(!m.dry_run && !m.spooled);
    let encoded = serde_json::to_value(&m).unwrap();
    assert!(encoded.get("dry_run").is_none() && encoded.get("spooled").is_none());

    let suggested: CmdResult = round_trip(
        r#"{"command":{"id":"c_01JF2QB7…","kind":"session.start","class":"act","status":"suggested","level":"click",
            "params":{"role":"worker","item":"demo/3b","harness":"claude","perm":"reviewed"},
            "reason":"level click: waiting for the owner","expires_at":"2026-11-27T10:25:00.000Z"}}"#,
    );
    assert_eq!(
        exit_for_status(CommandStatus::parse(&suggested.command.status).unwrap()),
        8
    );
    let start =
        kinds::SessionStart::from_map(suggested.command.params.as_object().cloned().unwrap())
            .unwrap();
    assert_eq!(start.role, Role::Worker);
    assert_eq!(start.perm, Some(PermMode::Reviewed));

    let done: CmdResult = round_trip(
        r#"{"command":{"id":"c_01JF2QB7…","kind":"session.start","class":"act","status":"done","level":"click",
            "result":{"session":"s_01JF2QC0…","name":"demo-3b","pane":"w1:p4","harness":"claude",
                      "harness_session":"0b5c…","prompt_started":true}}}"#,
    );
    assert_eq!(
        done.command.result.as_ref().unwrap()["prompt_started"],
        true
    );

    let gate: Value = serde_json::from_str(
        r#"{"error":{"code":"precondition","message":"not ready: 2 checks left",
          "detail":{"reason":"gate","failed":["checks: build failing on 9f2c1ab","threads: 1 open"]},
          "next":"fix them, then run herd milestone ready again"}}"#,
    )
    .unwrap();
    let e: ErrorBody = serde_json::from_value(gate["error"].clone()).unwrap();
    assert_eq!(e.exit_code(), exit::PRECONDITION);
    assert_eq!(serde_json::to_value(&e).unwrap(), gate["error"]);

    let spooled: CmdResult =
        round_trip(r#"{"spooled":true,"command":{"id":"c_01JF2QD4…","kind":"item.set"}}"#);
    assert!(spooled.spooled);
}

/// wire.md section 7, "Shapes": the holds of an item forced Lit, and the same holds as a
/// `lit.clear` names them.
#[test]
fn hold_examples() {
    let holds: Vec<Hold> = exact(
        r#"[
  {"id":"move","source":"move","reason":"moved into lane docs when its repository changed",
   "by":{"kind":"session","id":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2T"},"at":"2026-11-28T05:10:00.000Z"},
  {"id":"force:owner","source":"force","reason":"the worker asked a question",
   "by":{"kind":"owner","id":""},"at":"2026-11-28T05:40:00.000Z"}]"#,
    );
    assert_eq!(holds[0].source, HoldSource::Move.as_str());
    assert_eq!(holds[1].source, HoldSource::Force.as_str());
    // A clear names a hold by its id alone, or in full: the full name reads as the hold.
    let clear = kinds::LitClear::from_map(
        json!({"item": "demo/3b", "holds": [{"id": "move"}, holds[1]]})
            .as_object()
            .unwrap()
            .clone(),
    )
    .unwrap();
    let named = clear.holds.unwrap();
    assert!(named[0].reads_as(&holds[0]) && named[1].reads_as(&holds[1]));
    assert!(!named[1].reads_as(&holds[0]));
}

/// wire.md section 7, "Shapes": the guard of a session the owner took over.
#[test]
fn guard_example() {
    let g: WireGuard = exact(
        r#"{"mode":"held","by":{"kind":"owner","id":""},"since":"2026-12-20T09:50:00.000Z",
 "reason":"fixing the config by hand","parked":2}"#,
    );
    assert_eq!(g.mode, GuardMode::Held.as_str());
    assert_eq!(g.by.kind, ActorKind::Owner.as_str());
    assert_eq!(g.parked, Some(2));
}

#[test]
fn every_method_name_is_dotted_or_hello() {
    for m in methods::ALL {
        assert!(*m == "hello" || *m == "whoami" || m.contains('.'), "{m}");
    }
    assert_eq!(methods::ALL.len(), 42);
}
