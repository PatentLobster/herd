//! Exit codes, value sets, identifiers, cursors, times, framing, SSE text and the
//! `HERD_HOME` layout with its placement rule.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use herd_protocol::home::SOCKET_PATH_MAX;
use herd_protocol::*;
use serde_json::{json, Map, Value};

// ------------------------------------------------------------- exit codes

#[test]
fn exit_code_table_is_wire_md_section_10() {
    let table = [
        (ErrorCode::Internal, "internal", 1),
        (ErrorCode::BadRequest, "bad_request", 2),
        (ErrorCode::Refused, "refused", 3),
        (ErrorCode::OwnerRequired, "owner_required", 3),
        (ErrorCode::Unauthorized, "unauthorized", 3),
        (ErrorCode::Unavailable, "unavailable", 4),
        (ErrorCode::NotFound, "not_found", 5),
        (ErrorCode::Precondition, "precondition", 6),
        (ErrorCode::IdConflict, "id_conflict", 6),
        (ErrorCode::UnknownMethod, "unknown_method", 7),
        (ErrorCode::Unsupported, "unsupported", 7),
        (ErrorCode::ApiMismatch, "api_mismatch", 7),
        (ErrorCode::Gap, "gap", 9),
    ];
    assert_eq!(table.len(), ErrorCode::ALL.len());
    for (code, text, exit) in table {
        assert_eq!(code.as_str(), text);
        assert_eq!(code.exit_code(), exit, "{text}");
        assert_eq!(ErrorCode::parse(text).unwrap(), code);
        assert_eq!(serde_json::to_value(code).unwrap(), json!(text));
    }
    assert!(ErrorCode::parse("teapot").is_err());
    assert_eq!(
        [
            exit::OK,
            exit::ERROR,
            exit::USAGE,
            exit::REFUSED,
            exit::UNAVAILABLE,
            exit::NOT_FOUND
        ],
        [0, 1, 2, 3, 4, 5]
    );
    assert_eq!(
        [
            exit::PRECONDITION,
            exit::UNSUPPORTED,
            exit::WAITING,
            exit::GAP,
            exit::TIMEOUT
        ],
        [6, 7, 8, 9, 10]
    );
}

#[test]
fn exit_for_every_command_status() {
    use CommandStatus::*;
    let table = [
        (Done, 0),
        (Failed, 1),
        (Unknown, 1),
        (Refused, 3),
        (Dismissed, 3),
        (Observed, 3),
        (Expired, 6),
        (Suggested, 8),
        (Approved, 8),
        (Running, 8),
    ];
    assert_eq!(table.len(), CommandStatus::ALL.len());
    for (status, exit) in table {
        assert_eq!(exit_for_status(status), exit, "{status}");
        assert_eq!(status.is_terminal(), exit != 8, "{status}");
    }
}

// ------------------------------------------------------------- value sets

#[test]
fn value_sets_parse_print_and_order() {
    assert!(Level::Off < Level::Observe);
    assert!(Level::Observe < Level::Suggest);
    assert!(Level::Suggest < Level::Click);
    assert!(Level::Click < Level::Auto);
    assert!(PermMode::Ask < PermMode::Reviewed && PermMode::Reviewed < PermMode::Unattended);
    assert!(SessionStatus::Idle.is_resting() && SessionStatus::Done.is_resting());
    assert!(!SessionStatus::Working.is_resting() && !SessionStatus::Blocked.is_resting());
    assert!(!SessionStatus::Unknown.is_resting());
    for k in CommandKind::ALL {
        assert_eq!(CommandKind::parse(k.as_str()).unwrap(), *k);
        assert_eq!(k.as_str().parse::<CommandKind>().unwrap(), *k);
        assert_eq!(
            serde_json::from_value::<CommandKind>(json!(k.as_str())).unwrap(),
            *k
        );
    }
    assert_eq!(CommandKind::SessionStart.class(), CommandClass::Act);
    assert_eq!(CommandKind::ItemMilestone.class(), CommandClass::Record);
    assert_eq!(CommandKind::PolicyPause.class(), CommandClass::Tighten);
    assert_eq!(CommandKind::Ack.class(), CommandClass::Loosen);
    let e = Role::parse("boss").unwrap_err();
    assert_eq!(e, ParseError::new("role", "boss"));
    assert_eq!(e.to_string(), "invalid role: \"boss\"");
    assert_eq!(
        DoneRule::from_input_kind("direct").unwrap(),
        DoneRule::CommitOnDefault
    );
    assert!(DoneRule::from_input_kind("epic").is_err());
    assert!(serde_json::from_value::<Role>(json!("boss")).is_err());
}

#[test]
fn event_kinds_include_session_changed_and_signals() {
    assert_eq!(EventKind::SessionChanged.as_str(), "session.changed");
    assert_eq!(
        EventKind::parse("session.changed").unwrap(),
        EventKind::SessionChanged
    );
    assert_eq!(
        EventKind::parse("signal.session.blocked").unwrap(),
        EventKind::Signal(IncidentKind::SessionBlocked)
    );
    assert_eq!(
        EventKind::parse("signal.closed").unwrap(),
        EventKind::SignalClosed
    );
    assert!(EventKind::parse("signal.nope").is_err());
    assert!(EventKind::parse("made.up").is_err());
    for k in EventKind::all() {
        assert_eq!(EventKind::parse(k.as_str()).unwrap(), k);
    }
    assert_eq!(
        EventKind::all().len(),
        50 + IncidentKind::ALL.len(),
        "every plain kind and one signal per incident kind"
    );
}

// --------------------------------------------------------------------- ids

#[test]
fn identifier_forms() {
    assert!(ids::plan_id("demo").is_ok());
    assert!(ids::plan_id("a").is_ok());
    assert!(ids::plan_id(&"a".repeat(40)).is_ok());
    assert!(ids::plan_id(&"a".repeat(41)).is_err());
    assert!(ids::plan_id("Demo").is_err());
    assert!(ids::plan_id("-demo").is_err());
    assert!(ids::plan_id("").is_err());
    assert!(ids::item_key("3b").is_ok());
    assert!(ids::item_key("A.b_c-1").is_ok());
    assert!(ids::item_key(&"a".repeat(32)).is_ok());
    assert!(ids::item_key(&"a".repeat(33)).is_err());
    assert!(ids::item_key(".3b").is_err());
    assert!(ids::item_key("3 b").is_err());
    assert_eq!(ids::item_id("demo/3b").unwrap(), ("demo", "3b"));
    assert!(ids::item_id("demo").is_err());
    assert!(ids::item_id("demo/3b/x").is_err());
    assert!(ids::item_id("/3b").is_err());
    assert!(ids::command_id("c_01JCMD0").is_ok());
    assert!(ids::command_id(&"c".repeat(64)).is_ok());
    assert!(ids::command_id(&"c".repeat(65)).is_err());
    assert!(ids::command_id("short").is_err());
    assert!(ids::command_id("has space ok").is_err());
    assert!(ids::machine_id("7f3a9c21").is_ok());
    assert!(ids::machine_id("7F3A9C21").is_err());
    assert!(ids::epoch("b4e10c5").is_err());
    assert!(ids::harness_id("claude").is_ok());
    assert!(ids::harness_id("Claude").is_err());
    assert!(ids::model("openai/gpt-5.6-luna").is_ok());
    assert!(ids::model("-x").is_err());
    assert!(ids::model(&"m".repeat(65)).is_err());
    assert!(ids::repo("example-org/app").is_ok());
    assert!(ids::repo("example-org/app/x").is_err());
    assert!(ids::repo("app").is_err());
    assert!(ids::repo("-org/app").is_err());
    assert!(ids::branch("user/acme-123-widget").is_ok());
    assert!(ids::branch("a..b").is_err());
    assert!(ids::branch("-b").is_err());
    assert!(ids::branch("/b").is_err());
    assert!(ids::branch(&"b".repeat(101)).is_err());
}

#[test]
fn ulids_and_generated_ids() {
    let u = ids::ulid(1_795_000_000_000, [7; 10]);
    assert_eq!(u.len(), 26);
    assert!(u.bytes().all(|b| ids::CROCKFORD.contains(&b)));
    assert!(ids::session_id(&format!("s_{u}")).is_ok());
    assert!(ids::session_id(&format!("s_{}", u.to_lowercase())).is_ok());
    assert!(ids::session_id("s_short").is_err());
    assert!(ids::session_id(&format!("x_{u}")).is_err());
    assert!(
        ids::session_id(&format!("s_{}I", &u[..25])).is_err(),
        "I is not Crockford"
    );
    assert!(
        ids::ulid(1, [0xff; 10]) < ids::ulid(2, [0; 10]),
        "ULIDs sort by time"
    );
    assert_eq!(ids::ulid(0, [0; 10]), "0".repeat(26));
    assert_eq!(
        ids::ulid(-5, [0; 10]),
        ids::ulid(0, [0; 10]),
        "negative times clamp to 0"
    );
    let c = ids::new_command_id(1_795_000_000_000, [1; 10]);
    assert!(c.starts_with("c_") && ids::command_id(&c).is_ok());
    let s = ids::new_session_id(1_795_000_000_000, [1; 10]);
    assert!(ids::session_id(&s).is_ok());
    assert_eq!(ids::hex8([0x7f, 0x3a, 0x9c, 0x21]), "7f3a9c21");
}

#[test]
fn cursors_and_since() {
    let c: Cursor = "b4e10c55:1042".parse().unwrap();
    assert_eq!(c, Cursor::new("b4e10c55", 1042));
    assert_eq!(c.to_string(), "b4e10c55:1042");
    assert_eq!(serde_json::to_value(&c).unwrap(), json!("b4e10c55:1042"));
    assert_eq!(
        serde_json::from_value::<Cursor>(json!("b4e10c55:0"))
            .unwrap()
            .seq,
        0
    );
    for bad in [
        "",
        "b4e10c55",
        "b4e10c55:",
        "B4E10C55:1",
        "b4e10c5:1",
        "b4e10c55:-1",
        "b4e10c55:1x",
        "b4e10c55:+1",
        "b4e10c55:99999999999999999999",
        ":1",
    ] {
        assert!(bad.parse::<Cursor>().is_err(), "{bad:?} must be refused");
    }
    assert_eq!("0".parse::<Since>().unwrap(), Since::Zero);
    assert_eq!("head".parse::<Since>().unwrap(), Since::Head);
    assert_eq!(
        "b4e10c55:7".parse::<Since>().unwrap(),
        Since::Cursor(Cursor::new("b4e10c55", 7))
    );
    assert!("HEAD".parse::<Since>().is_err());
    assert!("00".parse::<Since>().is_err());
    for s in ["0", "head", "b4e10c55:7"] {
        assert_eq!(s.parse::<Since>().unwrap().to_string(), s);
        assert_eq!(
            serde_json::from_value::<Since>(json!(s))
                .unwrap()
                .to_string(),
            s
        );
    }
}

// -------------------------------------------------------------------- time

#[test]
fn times_round_trip_and_edges() {
    assert_eq!(format_ms(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(parse_ms("1970-01-01T00:00:00Z").unwrap(), 0);
    let t = parse_ms("2026-11-27T10:15:02.123Z").unwrap();
    assert_eq!(format_ms(t), "2026-11-27T10:15:02.123Z");
    assert_eq!(t, 1_795_774_502_123);
    assert_eq!(parse_ms("2026-11-27T12:15:02.123+02:00").unwrap(), t);
    assert_eq!(parse_ms("2026-11-27T05:45:02.123-04:30").unwrap(), t);
    assert_eq!(parse_ms("2026-11-27t10:15:02.123z").unwrap(), t);
    assert_eq!(parse_ms("2026-11-27T10:15:02.1Z").unwrap(), t - 23);
    assert_eq!(
        parse_ms("2026-11-27T10:15:02.123999Z").unwrap(),
        t,
        "cut to milliseconds"
    );
    assert_eq!(parse_ms("2024-02-29T00:00:00Z").unwrap() % 86_400_000, 0);
    assert_eq!(format_ms(-1), "1969-12-31T23:59:59.999Z");
    assert_eq!(
        format_ms(parse_ms("2000-03-01T00:00:00.000Z").unwrap()),
        "2000-03-01T00:00:00.000Z"
    );
    assert_eq!(format_ms(i64::MAX), "9999-12-31T23:59:59.999Z", "clamped");
    for bad in [
        "",
        "2026-11-27",
        "2026-11-27T10:15:02",
        "2026-11-27 10:15:02Z",
        "2026-13-01T00:00:00Z",
        "2025-02-29T00:00:00Z",
        "2026-11-31T00:00:00Z",
        "2026-11-27T24:00:00Z",
        "2026-11-27T10:60:00Z",
        "2026-11-27T10:15:60Z",
        "2026-11-27T10:15:02.Z",
        "2026-11-27T10:15:02+0200",
        "2026-11-27T10:15:02Zjunk",
        "26-11-27T10:15:02Z",
    ] {
        assert!(parse_ms(bad).is_err(), "{bad:?} must be refused");
    }
    for ms in [
        0,
        1,
        999,
        86_399_999,
        951_782_400_000,
        1_795_774_502_123,
        -86_400_001,
    ] {
        assert_eq!(parse_ms(&format_ms(ms)).unwrap(), ms);
    }
}

// ----------------------------------------------------------------- framing

#[test]
fn framing_encodes_one_line_and_enforces_the_limit() {
    let r = Request::new("r1", methods::HELLO, Map::new());
    let line = encode_line(&r).unwrap();
    assert_eq!(*line.last().unwrap(), b'\n');
    assert_eq!(line.iter().filter(|b| **b == b'\n').count(), 1);
    assert_eq!(decode_request(&line).unwrap(), r);

    // Exactly at the limit is fine; one byte more is refused.
    let overhead = serde_json::to_vec(&json!({"t": ""})).unwrap().len();
    let at = json!({"t": "x".repeat(LINE_LIMIT - overhead)});
    assert_eq!(encode_line(&at).unwrap().len(), LINE_LIMIT + 1);
    let over = json!({"t": "x".repeat(LINE_LIMIT - overhead + 1)});
    assert_eq!(encode_line(&over), Err(FrameError::TooLong(LINE_LIMIT + 1)));

    let mut long = br#"{"id":"r9","method":"hello","params":{"t":""#.to_vec();
    long.extend(std::iter::repeat_n(b'x', LINE_LIMIT));
    long.extend_from_slice(b"\"}}\n");
    let (id, e) = decode_request(&long).unwrap_err();
    assert_eq!(id, "");
    assert_eq!(e.code, ErrorCode::BadRequest);
}

#[test]
fn decode_request_recovers_the_id_or_answers_with_an_empty_one() {
    let (id, e) = decode_request(b"not json\n").unwrap_err();
    assert_eq!((id.as_str(), e.code), ("", ErrorCode::BadRequest));
    let (id, _) = decode_request(br#"{"method":"hello"}"#).unwrap_err();
    assert_eq!(id, "");
    let (id, _) = decode_request(br#"{"id":7,"method":"hello"}"#).unwrap_err();
    assert_eq!(id, "", "an id that is not a string is not recovered");
    let (id, e) = decode_request(br#"{"id":"r2","method":"hello","params":[]}"#).unwrap_err();
    assert_eq!(
        (id.as_str(), e.detail["param"].as_str()),
        ("r2", Some("params"))
    );
    let (id, e) = decode_request(br#"{"id":"r3","params":{}}"#).unwrap_err();
    assert_eq!(
        (id.as_str(), e.detail["param"].as_str()),
        ("r3", Some("method"))
    );
    let (id, e) = decode_request(br#"{"id":"r4","method":"hello","api":"zero"}"#).unwrap_err();
    assert_eq!((id.as_str(), e.code), ("r4", ErrorCode::BadRequest));
    let (id, _) = decode_request(b"[1,2]").unwrap_err();
    assert_eq!(id, "");
    // CRLF and a missing params are fine; unknown envelope keys are ignored (wire.md section 4,
    // rule 2).
    let r = decode_request(b"{\"id\":\"r5\",\"method\":\"whoami\",\"extra\":1}\r\n").unwrap();
    assert_eq!(r.params, Map::new());
    assert_eq!(r.api, None);
}

#[test]
fn decode_response_reads_both_forms() {
    let ok = decode_response(b"{\"id\":\"r1\",\"result\":{}}\n").unwrap();
    assert_eq!(
        ok,
        Response::Ok {
            id: "r1".into(),
            result: json!({})
        }
    );
    let err = decode_response(br#"{"id":"","error":{"code":"bad_request","message":"not JSON"}}"#)
        .unwrap();
    assert_eq!(err.id(), "");
    assert!(decode_response(b"{}").is_err());
}

// --------------------------------------------------------------------- SSE

#[test]
fn sse_text() {
    assert_eq!(
        sse_event("b4e10c55:1042", "item.milestone", r#"{"id":"x"}"#),
        "id: b4e10c55:1042\nevent: item.milestone\ndata: {\"id\":\"x\"}\n\n"
    );
    assert_eq!(
        sse_gap(r#"{"code":"gap"}"#),
        "event: gap\ndata: {\"code\":\"gap\"}\n\n"
    );
    assert_eq!(SSE_KEEPALIVE, ": keepalive\n\n");
    assert!(SSE_KEEPALIVE.starts_with(':'), "a comment line");
    // A stray newline cannot end an event early.
    assert_eq!(
        sse_event("e:1", "k", "a\nb"),
        "id: e:1\nevent: k\ndata: a\ndata: b\n\n"
    );
}

// -------------------------------------------------------------------- home

#[test]
fn home_layout_is_profile_md_section_1() {
    let h = Home::new("/home/user/.herd");
    let rel = |p: PathBuf| {
        p.strip_prefix("/home/user/.herd")
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    assert_eq!(rel(h.profile_dir()), "profile");
    assert_eq!(rel(h.state_dir()), "state");
    assert_eq!(rel(h.db()), "state/herd.db");
    assert_eq!(rel(h.machine_id_file()), "state/machine-id");
    assert_eq!(rel(h.acked_dir()), "state/acked");
    assert_eq!(rel(h.spool_dir()), "state/spool");
    assert_eq!(rel(h.spool_rejected_dir()), "state/spool/rejected");
    assert_eq!(rel(h.contracts_dir()), "state/contracts");
    assert_eq!(rel(h.prompts_dir()), "state/prompts");
    assert_eq!(rel(h.integration_dir("claude")), "state/integration/claude");
    assert_eq!(rel(h.seen_sessions_log()), "state/seen-sessions.log");
    assert_eq!(rel(h.backups_dir()), "state/backups");
    assert_eq!(rel(h.generated_dir()), "state/generated");
    assert_eq!(rel(h.run_dir()), "run");
    assert_eq!(rel(h.socket()), "run/herdd.sock");
    assert_eq!(rel(h.lock()), "run/herdd.lock");
    assert_eq!(rel(h.web_port_file()), "run/web.port");
    assert_eq!(rel(h.refused_file()), "run/herdd.refused");
    assert_eq!(rel(h.log_dir()), "log");
    assert_eq!(rel(h.hook_log()), "log/hook.log");
    assert_eq!(rel(h.contract_file("s_X")), "state/contracts/s_X.md");
    assert_eq!(rel(h.prompt_file("s_X")), "state/prompts/s_X.md");
    assert_eq!(h.root(), PathBuf::from("/home/user/.herd"));
}

#[test]
fn home_resolves_flag_then_env_then_user_home() {
    let flag = Some(PathBuf::from("/a"));
    let env = Some(OsString::from("/b"));
    let user = Some(PathBuf::from("/home/user"));
    assert_eq!(
        Home::resolve(flag, env.clone(), user.clone())
            .unwrap()
            .root(),
        PathBuf::from("/a")
    );
    assert_eq!(
        Home::resolve(None, env, user.clone()).unwrap().root(),
        PathBuf::from("/b")
    );
    assert_eq!(
        Home::resolve(None, Some(OsString::new()), user.clone())
            .unwrap()
            .root(),
        PathBuf::from("/home/user/.herd"),
        "an empty HERD_HOME is unset"
    );
    assert_eq!(
        Home::resolve(None, None, user).unwrap().root(),
        PathBuf::from("/home/user/.herd")
    );
    assert!(Home::resolve(None, None, None).is_none());
}

/// A directory in the workspace target dir: not under any temporary root, resolved.
fn base_dir() -> PathBuf {
    let target = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"),
    };
    let dir = target.join("protocol-test-homes");
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn temp_roots() -> Vec<PathBuf> {
    vec![
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
    ]
}

#[test]
fn placement_refuses_temporary_roots() {
    let under_tmpdir = Home::new(std::env::temp_dir().join("herd-home"));
    let errors = under_tmpdir.check_placement(&temp_roots());
    assert!(
        errors
            .iter()
            .any(|e| matches!(e, PlacementError::UnderTempRoot(_))),
        "{errors:?}"
    );
    // /tmp is a link to /private/tmp on macOS; both spellings are caught.
    for p in [
        "/tmp/herd-home",
        "/private/tmp/herd-home",
        "/tmp/./x/../herd-home",
    ] {
        let errors = Home::new(p).check_placement(&temp_roots());
        assert!(
            errors
                .iter()
                .any(|e| matches!(e, PlacementError::UnderTempRoot(_))),
            "{p}: {errors:?}"
        );
    }
    let fine = Home::new(base_dir().join("ok"));
    assert_eq!(fine.check_placement(&temp_roots()), vec![]);
    // A root given as a temp root only counts when the home is under it.
    assert_eq!(
        Home::new("/home/user/.herd").check_placement(&[PathBuf::from("/tmp")]),
        vec![]
    );
}

#[test]
fn placement_socket_path_must_stay_under_104_bytes() {
    let base = base_dir();
    let tail = "/run/herdd.sock".len();
    let name_len = |total: usize| total - base.as_os_str().len() - 1 - tail;
    assert!(
        name_len(103) >= 1,
        "the workspace path is too long for this test"
    );
    let at = |total: usize| Home::new(base.join("h".repeat(name_len(total))));
    assert_eq!(at(103).socket().as_os_str().len(), 103);
    assert_eq!(at(103).check_placement(&temp_roots()), vec![]);
    assert_eq!(at(104).socket().as_os_str().len(), SOCKET_PATH_MAX);
    assert_eq!(
        at(104).check_placement(&temp_roots()),
        vec![PlacementError::SocketPathTooLong(104)]
    );
}

#[test]
fn placement_refuses_quotes_backslashes_control_characters_and_relative_roots() {
    let base = base_dir();
    for (name, c) in [
        ("a\"b", '"'),
        ("a\\b", '\\'),
        ("a\nb", '\n'),
        ("a\tb", '\t'),
    ] {
        let errors = Home::new(base.join(name)).check_placement(&temp_roots());
        assert_eq!(errors, vec![PlacementError::BadCharacter(c)], "{name:?}");
    }
    assert_eq!(
        Home::new("relative/home").check_placement(&temp_roots()),
        vec![PlacementError::NotAbsolute]
    );
    assert!(!PlacementError::SocketPathTooLong(104)
        .to_string()
        .is_empty());
}

#[test]
fn json_values_in_params_keep_their_numbers() {
    // Params are carried as JSON values, never re-typed through untagged serde paths.
    let r = decode_request(br#"{"id":"r1","method":"cmd.submit","params":{"id":"c_01JF2QD4","kind":"item.set","params":{"n":12345678901234567890}}}"#).unwrap();
    let inner = &r.params["params"]["n"];
    assert!(inner.is_number());
    assert_eq!(
        Value::from(inner.as_u64().unwrap()),
        json!(12_345_678_901_234_567_890u64)
    );
}
