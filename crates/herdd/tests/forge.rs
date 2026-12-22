//! The forge watcher (data.md section 6) against herdd with stub engines and a fake GitHub:
//! facts, the episodes each snapshot opens and closes, merges and closes moving items, the
//! PR a worker opened found by its branch, `forge.failed` once, `facts.refresh`, the ready
//! gate of a `pr_merged` item, and the board's `forge`, `orphans` and `safe_to_close`. The
//! fake answers in GitHub's shape with synthetic data only; nothing reaches the network.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use herd_forge::{ForgeError, ForgeErrorKind, GitHub};
use herd_profile::policy::{compiled_default, DecidedAs, Decision};
use herd_protocol::act::{CheckCaller, Refusal};
use herd_protocol::{CommandKind, DoneRule, ErrorCode, ItemState, Ms, Role};
use herd_store::model::{NewItem, NewPlan, NewSession, Origin, TransitionData};
use herd_testkit::{TempHome, WebOwner};
use herdd::{
    ChannelOpener, CheckFuture, Daemon, DaemonConfig, EngineFactory, EngineInput, Engines,
    ExecutorPort, ForgeSetup, HerdrView, LevelFuture, ObserverPort, Timings,
};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

// ----------------------------------------------------------------------- stubs

struct StubObs;

impl ObserverPort for StubObs {
    fn herdr(&self) -> HerdrView {
        HerdrView::Off
    }
    fn hint_rebind(&self, _: &str, _: &str) {}
    fn resync(&self) {}
    fn agent_in_pane(&self, _: &str, _: &str) -> bool {
        false
    }
}

struct StubExec;

impl ExecutorPort for StubExec {
    fn run(&self, _: &str) {}
    fn rescan(&self) {}
    fn check(
        &self,
        _: CommandKind,
        _: Map<String, Value>,
        _: CheckCaller,
        _: Option<String>,
    ) -> CheckFuture {
        Box::pin(async { Err(refusal()) })
    }
    fn check_stored(&self, _: &str) -> CheckFuture {
        Box::pin(async { Err(refusal()) })
    }
    fn level(&self, kind: CommandKind) -> LevelFuture {
        Box::pin(async move {
            Decision {
                as_: DecidedAs::Suggested,
                level: compiled_default(kind),
                trace: json!([]),
                reason: None,
            }
        })
    }
}

fn refusal() -> Refusal {
    Refusal {
        code: ErrorCode::Unavailable,
        reason: "stub".into(),
        message: "stub".into(),
        stored: false,
    }
}

struct Stubs;

impl EngineFactory for Stubs {
    fn start(&self, _: EngineInput) -> Engines {
        Engines {
            observer: Arc::new(StubObs),
            executor: Arc::new(StubExec),
            stop: Box::new(|_| Box::pin(async { Vec::new() })),
        }
    }
}

/// GitHub as the fake answers it: the next scripted answer, else the standing one. Every
/// request is kept, with the host and account it was sent as.
#[derive(Default)]
struct FakeHub {
    script: Mutex<VecDeque<Result<Value, ForgeError>>>,
    standing: Mutex<Option<Result<Value, ForgeError>>>,
    asked: Mutex<Vec<(String, String, Value)>>,
}

impl GitHub for FakeHub {
    fn graphql(&self, host: &str, account: &str, body: &Value) -> Result<Value, ForgeError> {
        self.asked
            .lock()
            .unwrap()
            .push((host.into(), account.into(), body.clone()));
        if let Some(a) = self.script.lock().unwrap().pop_front() {
            return a;
        }
        self.standing
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Ok(json!({"data": {"search": {"nodes": []}}})))
    }
}

impl FakeHub {
    fn answer(&self, a: Result<Value, ForgeError>) {
        *self.standing.lock().unwrap() = Some(a);
    }
    fn calls(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

/// One synthetic PR node in GitHub's shape.
fn pr(n: i64, head: &str, f: impl FnOnce(&mut Value)) -> Value {
    let mut v = json!({
        "number": n, "title": format!("Change {n}"), "state": "OPEN", "isDraft": false,
        "createdAt": "2026-11-27T09:00:00Z", "updatedAt": "2026-11-27T09:30:00Z",
        "headRefName": format!("example-user/acme-{n}"), "headRefOid": head, "baseRefName": "main",
        "additions": 10, "deletions": 2, "author": {"login": "example-user"},
        "repository": {"nameWithOwner": "example-org/app", "visibility": "PRIVATE"},
        "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "reviewDecision": null, "mergeCommit": null,
        "commits": {"nodes": [{"commit": {"oid": head, "statusCheckRollup": {"state": "SUCCESS",
            "contexts": {"nodes": [{"__typename": "CheckRun", "name": "build", "conclusion": "SUCCESS", "status": "COMPLETED"}]}}}}]},
        "reviewThreads": {"nodes": []}
    });
    f(&mut v);
    v
}

fn failing(v: &mut Value) {
    v["commits"]["nodes"][0]["commit"]["statusCheckRollup"] = json!({"state": "FAILURE",
        "contexts": {"nodes": [{"__typename": "CheckRun", "name": "build", "conclusion": "FAILURE", "status": "COMPLETED"}]}});
}

fn thread(v: &mut Value) {
    v["reviewThreads"]["nodes"] = json!([{"id": "T_1", "isResolved": false, "path": "src/a.rs", "line": 3,
        "first": {"nodes": [{"id": "C_1", "url": "https://github.example/c1", "author": {"login": "reviewer-a", "__typename": "User"},
                             "authorAssociation": "MEMBER", "createdAt": "2026-11-27T09:10:00Z"}]},
        "recent": {"nodes": [{"id": "C_1", "author": {"login": "reviewer-a", "__typename": "User"},
                              "authorAssociation": "MEMBER", "createdAt": "2026-11-27T09:10:00Z"}]}}]);
}

/// An answer: the item PRs as `p0`, `p1`… and the search's nodes.
fn answer(items: Vec<Value>, search: Vec<Value>) -> Result<Value, ForgeError> {
    let mut data = serde_json::Map::new();
    data.insert("search".into(), json!({"nodes": search}));
    for (i, n) in items.into_iter().enumerate() {
        data.insert(format!("p{i}"), json!({"pullRequest": n}));
    }
    Ok(json!({"data": data}))
}

// ------------------------------------------------------------------------- rig

struct Rig {
    daemon: Option<Daemon>,
    _home: TempHome,
    _scratch: Box<dyn std::any::Any + Send>,
    urls: std::sync::mpsc::Receiver<String>,
    owner: Option<Arc<WebOwner>>,
    hub: Arc<FakeHub>,
}

impl Rig {
    async fn start(with_client: bool) -> Rig {
        let home = herd_testkit::temp_home();
        let scratch = herd_testkit::test_dir();
        let locks = scratch.path().join("locks");
        std::fs::create_dir_all(&locks).unwrap();
        herd_testkit::ProfileBuilder::example()
            .for_tests(&scratch.path().join("no-herdr.sock"), scratch.path())
            .write(&home.home)
            .unwrap();
        let (opener, urls) = ChannelOpener::new();
        let hub = Arc::new(FakeHub::default());
        let cfg = DaemonConfig {
            home: home.home.clone(),
            herdr_socket_override: None,
            clock: Arc::new(herd_store::inject::SystemClock),
            entropy: Arc::new(herd_store::inject::OsEntropy),
            opener: Arc::new(opener),
            engines: Arc::new(Stubs),
            timings: Timings {
                profile_scan: Duration::from_millis(150),
                rules_tick: Duration::from_millis(200),
                ..Timings::default()
            },
            temp_roots: vec![std::env::temp_dir(), "/tmp".into(), "/private/tmp".into()],
            instance_lock_dir: locks,
            forge: ForgeSetup {
                client: with_client.then(|| hub.clone() as Arc<dyn GitHub>),
                poll_override: Some(Duration::from_millis(150)),
            },
            linear: herdd::LinearSetup::default(),
        };
        let daemon = Daemon::start(cfg).await.expect("herdd starts");
        Rig {
            daemon: Some(daemon),
            _home: home,
            _scratch: Box::new(scratch),
            urls,
            owner: None,
            hub,
        }
    }

    fn d(&self) -> &Daemon {
        self.daemon.as_ref().unwrap()
    }

    async fn socket(&self, method: &str, params: Value) -> Value {
        let mut s = tokio::net::UnixStream::connect(self.d().socket_path())
            .await
            .unwrap();
        let req = json!({"id": "t1", "method": method, "params": params});
        s.write_all(format!("{req}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn owner(&mut self) -> Arc<WebOwner> {
        if let Some(o) = &self.owner {
            return o.clone();
        }
        let v = self.socket("web.open", json!({})).await;
        assert!(v.get("result").is_some(), "{v}");
        let url = self.urls.recv_timeout(Duration::from_secs(5)).unwrap();
        let o = Arc::new(
            blocking(move || WebOwner::from_code_url(&url))
                .await
                .expect("sign in"),
        );
        self.owner = Some(o.clone());
        o
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let o = self.owner().await;
        let m = method.to_string();
        blocking(move || o.rpc(&m, params)).await
    }

    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let v = self.rpc(method, params.clone()).await;
        assert!(v.get("result").is_some(), "{method} {params}: {v}");
        v["result"].clone()
    }

    /// Approves the first profile acknowledgement.
    async fn ack(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let show = self.ok("policy.show", json!({})).await;
            if let Some(id) = show["pending"]
                .as_array()
                .and_then(|p| p.iter().find_map(|x| x["command"].as_str()))
            {
                self.ok("cmd.approve", json!({"id": id})).await;
                return;
            }
            assert!(Instant::now() < deadline, "no pending ack: {show}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut herd_store::Tx<'_>) -> herd_store::Result<T> + Send + 'static,
    ) -> T {
        self.d().store().write(Origin::herdd(), f).await.unwrap()
    }

    async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&herd_store::View<'_>) -> herd_store::Result<T> + Send + 'static,
    ) -> T {
        self.d().store().read(f).await.unwrap()
    }

    /// A plan `demo` with item `demo/<key>` tracking `example-org/app#<pr>`, `running`.
    async fn item(&self, key: &str, pr: Option<i64>, branch: Option<&str>) {
        let (key, branch) = (key.to_string(), branch.map(str::to_string));
        self.write(move |tx| {
            if tx.plan("demo")?.is_none() {
                tx.create_plan(
                    NewPlan::new("demo", "Demo"),
                    herd_store::model::EventDraft::new(herd_protocol::EventKind::PlanRegistered),
                )?;
            }
            let mut n = NewItem::new("demo", key.clone(), DoneRule::PrMerged);
            n.repo = Some("example-org/app".into());
            tx.create_item(n)?;
            let id = format!("demo/{key}");
            tx.set_item(
                &id,
                herd_store::model::ItemPatch {
                    pr_number: Some(pr),
                    branch: Some(branch),
                    ..Default::default()
                },
            )?;
            tx.transition_item(&id, ItemState::Running, "test", TransitionData::default())?;
            Ok(())
        })
        .await;
    }

    async fn open_kinds(&self) -> Vec<(String, String)> {
        self.read(|v| {
            Ok(v.open_incidents()?
                .into_iter()
                .map(|i| (i.kind, i.head))
                .collect())
        })
        .await
    }

    async fn events(&mut self, kinds: &[&str]) -> Vec<Value> {
        let v = self
            .ok(
                "events.read",
                json!({"since": "0", "kinds": kinds, "limit": 1000}),
            )
            .await;
        v["events"].as_array().unwrap().clone()
    }

    /// Events of one kind, read from the store.
    async fn count(&self, kind: &'static str) -> usize {
        self.read(move |v| {
            let q = herd_store::model::EventQuery::after(herd_protocol::Cursor::new(
                v.identity().epoch.clone(),
                0,
            ))
            .limit(1000);
            Ok(v.events(&q)?
                .events
                .iter()
                .filter(|e| e.kind == kind)
                .count())
        })
        .await
    }

    async fn shutdown(&mut self) {
        if let Some(d) = self.daemon.take() {
            d.shutdown().await;
        }
    }
}

/// Polls `f` until it gives a value (10 s at most).
async fn wait<'a, T>(
    what: &str,
    mut f: impl FnMut() -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<T>> + 'a>>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap()
}

// ----------------------------------------------------------------------- tests

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forge_is_off_without_a_client_and_before_the_profile_is_acknowledged() {
    let mut r = Rig::start(false).await;
    let b = r.ok("board.get", json!({})).await;
    assert_eq!(b["forge"], "off", "{b}");
    r.ack().await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let b = r.ok("board.get", json!({})).await;
    assert_eq!(b["forge"], "off");
    assert!(b["forge_why"].as_str().unwrap().contains("gh"), "{b}");
    let h = r.ok("hello", json!({})).await;
    assert!(!h["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("forge.github")));
    r.shutdown().await;
    // With a client, nothing is read before the acknowledgement.
    let mut r = Rig::start(true).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        r.hub.calls(),
        0,
        "no read before the profile is acknowledged (I13)"
    );
    r.ack().await;
    wait("a read", || {
        Box::pin(async { (r.hub.calls() > 0).then_some(()) })
    })
    .await;
    let (host, account, body) = r.hub.asked.lock().unwrap()[0].clone();
    assert_eq!(
        (host.as_str(), account.as_str()),
        ("github.com", "example-user"),
        "the profile's account, explicitly"
    );
    assert_eq!(
        body["variables"]["q"],
        "is:pr is:open archived:false author:example-user user:example-org"
    );
    let h = r.ok("hello", json!({})).await;
    assert!(
        h["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("forge.github")),
        "{h}"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_poll_stores_facts_and_each_episode_opens_once_and_closes_with_the_head() {
    let mut r = Rig::start(true).await;
    r.item("1", Some(12), None).await;
    r.hub.answer(answer(
        vec![pr(12, "aaa1111aaa", |v| {
            failing(v);
            v["mergeable"] = json!("CONFLICTING");
            v["reviewDecision"] = json!("CHANGES_REQUESTED");
            thread(v);
        })],
        vec![pr(40, "fff4444", |_| {})],
    ));
    r.ack().await;
    let open = wait("the episodes", || {
        Box::pin(async {
            let o = r.open_kinds().await;
            (o.len() >= 4).then_some(o)
        })
    })
    .await;
    for (k, h) in [
        ("pr.ci_failed", "aaa1111aaa"),
        ("pr.conflict", "aaa1111aaa"),
        ("pr.changes_requested", "aaa1111aaa"),
        ("pr.threads", "aaa1111aaa:C_1"),
    ] {
        assert!(
            open.contains(&(k.to_string(), h.to_string())),
            "{k} in {open:?}"
        );
    }
    // The fact of the item's PR, and of the owner's PR no item tracks (for the PRs page).
    let (f12, f40) = r
        .read(|v| {
            Ok((
                v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12")?,
                v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#40")?,
            ))
        })
        .await;
    let f12 = f12.expect("fact of #12");
    assert_eq!(f12.head, "aaa1111aaa");
    assert_eq!(
        f12.snapshot.to_value()["threads"]["counted"],
        json!(["T_1"])
    );
    assert_eq!(f40.expect("fact of #40").snapshot.to_value()["full"], false);
    // Polls go on; nothing opens twice.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let signals = r.events(&["signal.pr.*"]).await;
    assert_eq!(signals.len(), 4, "{signals:?}");
    // The board: forge ok, the item an orphan (no live worker).
    let b = r.ok("board.get", json!({})).await;
    assert_eq!(b["forge"], "ok");
    assert_eq!(
        b["orphans"],
        json!([{"item": "demo/1", "pr": "example-org/app#12", "why": "open PR, no live session"}])
    );
    // A push: every episode of the old head closes; green checks open nothing new.
    r.hub
        .answer(answer(vec![pr(12, "bbb2222bbb", |_| {})], vec![]));
    wait("episodes closed", || {
        Box::pin(async { r.open_kinds().await.is_empty().then_some(()) })
    })
    .await;
    let closed = r.events(&["signal.closed"]).await;
    assert_eq!(closed.len(), 4, "{closed:?}");
    assert!(
        closed.iter().all(|e| e["subject"]["item"] == "demo/1"),
        "{closed:?}"
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_makes_the_item_done_a_close_closes_it_and_a_branch_finds_its_pr() {
    let mut r = Rig::start(true).await;
    r.item("1", Some(12), None).await;
    r.item("2", Some(13), None).await;
    r.item("3", None, Some("example-user/acme-14")).await;
    r.hub.answer(answer(
        vec![
            pr(12, "aaa", |v| {
                v["state"] = json!("MERGED");
                v["mergeCommit"] = json!({"oid": "mmm9999"});
            }),
            pr(13, "ccc", |v| v["state"] = json!("CLOSED")),
        ],
        vec![pr(14, "ddd", |_| {})],
    ));
    r.ack().await;
    let (one, two, three) = wait("items moved", || {
        Box::pin(async {
            let x = r
                .read(|v| {
                    Ok((
                        v.item("demo/1")?.unwrap(),
                        v.item("demo/2")?.unwrap(),
                        v.item("demo/3")?.unwrap(),
                    ))
                })
                .await;
            (x.0.state == ItemState::Done
                && x.1.state == ItemState::Closed
                && x.2.pr_number.is_some())
            .then_some(x)
        })
    })
    .await;
    assert_eq!(one.done_ref.as_deref(), Some("mmm9999"));
    assert_eq!(
        three.pr_number,
        Some(14),
        "the worker's branch found its PR"
    );
    let _ = two;
    let notices = r.events(&["notice.raised"]).await;
    assert!(
        notices.iter().any(|n| n["payload"]["kind"] == "pr_closed"
            && n["payload"]["text"]
                .as_str()
                .unwrap()
                .contains("example-org/app#13")),
        "{notices:?}"
    );
    // merged and closed are episodes that close at once.
    let sig: Vec<String> = r
        .events(&["signal.pr.*"])
        .await
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect();
    assert!(
        sig.contains(&"signal.pr.merged".into()) && sig.contains(&"signal.pr.closed".into()),
        "{sig:?}"
    );
    assert!(r.open_kinds().await.is_empty());
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_read_keeps_the_facts_and_says_so_once() {
    let mut r = Rig::start(true).await;
    r.item("1", Some(12), None).await;
    r.hub.answer(answer(vec![pr(12, "aaa", |_| {})], vec![]));
    r.ack().await;
    wait("a fact", || {
        Box::pin(async {
            r.read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
                .await
                .map(|_| ())
        })
    })
    .await;
    r.hub.answer(Err(ForgeError::new(
        ForgeErrorKind::Unavailable,
        "gh did not answer within 45 s",
    )));
    let n = r.hub.calls();
    wait("three failed reads", || {
        Box::pin(async { (r.hub.calls() >= n + 3).then_some(()) })
    })
    .await;
    let b = r.ok("board.get", json!({})).await;
    assert_eq!(
        (b["forge"].as_str(), b["forge_why"].as_str()),
        (Some("failed"), Some("gh did not answer within 45 s"))
    );
    assert_eq!(
        r.events(&["forge.failed"]).await.len(),
        1,
        "once per failure"
    );
    let fact = r
        .read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
        .await;
    assert_eq!(fact.unwrap().head, "aaa", "the last good snapshot stays");
    r.hub.answer(answer(vec![pr(12, "aaa", |_| {})], vec![]));
    wait("forge ok again", || {
        Box::pin(async { (r.count("forge.ok").await == 2).then_some(()) })
    })
    .await;
    let b = r.ok("board.get", json!({})).await;
    assert_eq!(b["forge"], "ok");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn facts_refresh_reads_now_once_per_freshness_limit() {
    let mut r = Rig::start(true).await;
    r.item("1", Some(12), None).await;
    r.hub.answer(answer(vec![pr(12, "aaa", |_| {})], vec![]));
    r.ack().await;
    wait("a read", || {
        Box::pin(async { (r.hub.calls() > 0).then_some(()) })
    })
    .await;
    let a = r
        .ok(
            "cmd.submit",
            json!({"id": "c_refresh_00001", "kind": "facts.refresh", "params": {"item": "demo/1"}}),
        )
        .await;
    assert_eq!(a["command"]["status"], "done");
    assert_eq!(a["command"]["result"]["refreshed"], true, "{a}");
    let b = r
        .ok(
            "cmd.submit",
            json!({"id": "c_refresh_00002", "kind": "facts.refresh", "params": {"item": "demo/1"}}),
        )
        .await;
    assert_eq!(b["command"]["result"]["refreshed"], false, "{b}");
    assert!(b["command"]["result"]["next_at"].is_string());
    let e = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_refresh_00003", "kind": "facts.refresh", "params": {"plan": "nope"}}),
        )
        .await;
    assert_eq!(e["error"]["code"], "not_found", "{e}");
    let e = r
        .rpc(
            "cmd.submit",
            json!({"id": "c_refresh_00004", "kind": "facts.refresh", "params": {}}),
        )
        .await;
    assert_eq!(e["error"]["code"], "bad_request", "{e}");
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ready_gate_of_a_pr_item_reads_checks_threads_and_the_report() {
    let mut r = Rig::start(true).await;
    r.item("1", Some(12), None).await;
    r.hub.answer(answer(
        vec![pr(12, "aaa1111", |v| {
            failing(v);
            thread(v);
        })],
        vec![],
    ));
    r.ack().await;
    wait("a fact", || {
        Box::pin(async {
            r.read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
                .await
                .map(|_| ())
        })
    })
    .await;
    let e = r.rpc("cmd.submit", json!({"id": "c_ready_000001", "kind": "item.milestone", "params": {"milestone": "ready", "item": "demo/1"}})).await;
    assert_eq!(e["error"]["code"], "precondition", "{e}");
    assert_eq!(e["error"]["detail"]["reason"], "gate");
    let failed: Vec<&str> = e["error"]["detail"]["failed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert_eq!(
        failed,
        vec![
            "report: none filed",
            "checks: build failing on aaa1111",
            "threads: 1 open that count (herd item threads demo/1)"
        ]
    );
    // Green, handled, reported: ready.
    r.hub
        .answer(answer(vec![pr(12, "aaa1111", |_| {})], vec![]));
    wait("green", || {
        Box::pin(async {
            let f = r
                .read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
                .await?;
            (f.snapshot.to_value()["checks"]["state"] == "success").then_some(())
        })
    })
    .await;
    r.ok("cmd.submit", json!({"id": "c_report_00001", "kind": "item.report", "params": {"item": "demo/1", "body": "done"}})).await;
    let ok = r.ok("cmd.submit", json!({"id": "c_ready_000002", "kind": "item.milestone", "params": {"milestone": "ready", "item": "demo/1"}})).await;
    assert_eq!(ok["command"]["status"], "done", "{ok}");
    r.shutdown().await;
    // With no forge, a PR item's gate says the facts are stale and that it needs the forge.
    let mut r = Rig::start(false).await;
    r.item("1", Some(12), None).await;
    r.ack().await;
    let e = r.rpc("cmd.submit", json!({"id": "c_ready_000003", "kind": "item.milestone", "params": {"milestone": "ready", "item": "demo/1"}})).await;
    assert_eq!(e["error"]["code"], "precondition", "{e}");
    assert_eq!(
        (
            e["error"]["detail"]["reason"].as_str(),
            e["error"]["detail"]["needs"].as_str()
        ),
        (Some("facts_stale"), Some("forge"))
    );
    r.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn threads_wait_for_quiet_and_a_live_worker_on_a_done_item_is_safe_to_close() {
    let mut r = Rig::start(true).await;
    r.item("1", Some(12), None).await;
    // A thread whose newest counted comment is a minute old: within the five quiet minutes.
    let recent = herd_protocol::format_ms(now() - 60_000);
    r.hub.answer(answer(
        vec![pr(12, "aaa", |v| {
            thread(v);
            v["reviewThreads"]["nodes"][0]["first"]["nodes"][0]["createdAt"] = json!(recent);
            v["reviewThreads"]["nodes"][0]["recent"]["nodes"][0]["createdAt"] = json!(recent);
        })],
        vec![],
    ));
    r.ack().await;
    wait("a fact", || {
        Box::pin(async {
            r.read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#12"))
                .await
                .map(|_| ())
        })
    })
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        r.open_kinds().await.is_empty(),
        "no comments nudge before the quiet time"
    );
    // A live worker of an item that is done rests: safe to close.
    r.write(|tx| {
        let mut s = NewSession::new("claude", Some(Role::Worker));
        s.item_id = Some("demo/1".into());
        s.plan_id = Some("demo".into());
        s.name = Some("demo-1".into());
        let row = tx.create_session(s)?;
        tx.bind_session(&row.id, "term-1", "w1:p1", false)?;
        tx.set_session_status(&row.id, herd_protocol::SessionStatus::Idle, None, None)?;
        tx.transition_item("demo/1", ItemState::Done, "test", TransitionData::default())?;
        Ok(())
    })
    .await;
    let b = r.ok("board.get", json!({})).await;
    assert_eq!(
        b["sections"]["safe_to_close"].as_array().unwrap().len(),
        1,
        "{b}"
    );
    assert!(b["orphans"].as_array().unwrap().is_empty());
    r.shutdown().await;
}

fn now() -> Ms {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as Ms
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prs_list_shows_the_owners_prs_with_what_they_need_and_who_holds_them() {
    let mut r = Rig::start(true).await;
    r.item("1", Some(12), None).await;
    r.hub.answer(answer(
        vec![pr(12, "aaa1111", |v| {
            failing(v);
            v["title"] = json!("Fix the widget (ACME-77)");
        })],
        vec![
            pr(40, "fff4444", |v| v["reviewDecision"] = json!("APPROVED")),
            // Another author's PR no item tracks: not the owner's, not listed.
            pr(41, "eee5555", |v| {
                v["author"] = json!({"login": "someone-else"})
            }),
        ],
    ));
    r.ack().await;
    wait("two facts", || {
        Box::pin(async {
            let n = r
                .read(|v| v.facts(herd_protocol::FactSource::Forge))
                .await
                .len();
            (n == 3).then_some(())
        })
    })
    .await;
    let v = r.ok("prs.list", json!({})).await;
    assert_eq!(v["forge"], "ok", "{v}");
    let prs = v["prs"].as_array().unwrap();
    assert_eq!(prs.len(), 2, "{v}");
    let twelve = prs.iter().find(|p| p["number"] == 12).unwrap();
    assert_eq!(twelve["url"], "https://github.com/example-org/app/pull/12");
    assert_eq!(twelve["need"], "action");
    assert_eq!(
        twelve["ticket"], "ACME-77",
        "the example profile's ticket pattern"
    );
    assert_eq!(twelve["item"]["id"], "demo/1");
    assert!(twelve["session"].is_null());
    assert_eq!(twelve["checks"]["failed"], json!(["build"]));
    let forty = prs.iter().find(|p| p["number"] == 40).unwrap();
    assert_eq!(
        (forty["need"].as_str(), forty["item"].is_null()),
        (Some("ready"), true)
    );
    // The web app only.
    let e = r.socket("prs.list", json!({})).await;
    assert_eq!(e["error"]["code"], "bad_request", "{e}");
    // #40 leaves the search (merged): the next poll reads it in full and its fact says so.
    r.hub.answer(answer(
        vec![
            pr(12, "aaa1111", failing),
            pr(40, "fff4444", |v| {
                v["state"] = json!("MERGED");
                v["updatedAt"] = json!(herd_protocol::format_ms(now()));
            }),
        ],
        vec![],
    ));
    wait("#40 merged", || {
        Box::pin(async {
            let f = r
                .read(|v| v.fact(herd_protocol::FactSource::Forge, "pr:example-org/app#40"))
                .await?;
            (f.snapshot.to_value()["state"] == "merged").then_some(())
        })
    })
    .await;
    let v = r.ok("prs.list", json!({})).await;
    assert_eq!(v["prs"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["merged"][0]["number"], 40, "{v}");
    r.shutdown().await;
}
