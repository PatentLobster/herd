# herdr-client

A typed async client for the [herdr](https://github.com/herdrdev/herdr) socket API, written
against herdr 0.9.5. It is how herd talks to herdr: list agents and their status, read a pane,
start an agent, type into it, and follow herdr's events.

herd-observe polls `agent.list` and follows events through it, and herd-exec starts agents and
types prompts through it. It also ships a fake herdr for tests (feature `fake-server`) and the
`herdr-probe` binary, which checks a real herdr against the client's types.

It speaks herdr's raw protocol, newline-delimited JSON over a Unix socket, and never runs the
`herdr` CLI. Terminal streams use herdr's client socket instead ([Terminal streams](#terminal-streams)
below). It depends on no herd crate.

```mermaid
flowchart LR
    C["herdr-client"] -- "JSON lines: agents, panes, events" --> A["herdr.sock, the API socket"]
    C -- "bincode frames: observe and control" --> T["herdr-client.sock, the client socket"]
    A --> H["herdr"]
    T --> H
```

```rust
use herdr_client::{Client, Method, Signal, Subscriber, Subscription};

let client = Client::new("/path/to/herdr.sock");   // always passed in; there is no default

let capabilities = client.probe().await?;          // ping + the server's method list
if capabilities.supports(Method::AgentList) {
    let agents = client.agent_list().await?;        // Rows<AgentInfo>
    for agent in &agents {
        println!("{} {} {:?} {}", agent.pane_id, agent.terminal_id, agent.agent, agent.agent_status);
    }
    if !agents.is_complete() { /* agents.skipped: rows this client could not decode */ }
}

let mut subscriber = Subscriber::new(client.clone(), Subscription::all_lifecycle());
loop {
    match subscriber.next().await? {
        Signal::Subscribed { .. } => { let _state = client.session_snapshot().await?; } // resync
        Signal::Event(_) => { /* something changed: read again */ }
        Signal::Lost(_) => { /* events lost or herdr went away; next() reconnects */ }
    }
}
```

`Client` has one typed method per herdr method it supports (`agent_list`, `pane_read`,
`agent_start`, `pane_send_text`, ...); the rustdoc lists them. For the rest, use
`call_raw(method, params)`.

## What to know before you use it

Typing is not safe to repeat. When `pane_send_text`, `pane_send_keys`, `pane_send_input` or
`agent_prompt` fails with an error where `is_outcome_unknown()` is true (a timeout, a closed
connection, an unreadable answer), herdr may already have typed the text. Read the pane before you
try again. The same goes for `agent_start`, `tab_create`, `pane_split` and `workspace_create`,
which would make a second agent, tab, pane or workspace. The client never repeats a request on
its own.

Compatibility is decided per method by `probe()`, never by comparing versions. herdr lists its
methods in the error for an unknown method; `probe()` reads that list and never sends a method
that changes anything. A call to a method the server lacks fails with `is_unsupported_method()`.

Decoding is tolerant, so a newer or older herdr doesn't break the client. Unknown fields are
ignored, every string enum keeps unknown values as `Other(String)`, and lists come back as
`Rows<T>`: a row that can't be decoded is left out of `items` and recorded in `skipped`. Only
identities (`pane_id`, `terminal_id`, and so on) are required.

herdr quirks the client does not hide:

- One request per connection. The client opens a connection per call. herdr reads requests in
  100 ms steps, so a call can take under a millisecond or about 100 ms.
- There is no global agent-status subscription. Per-pane events need a `pane_id`, so status for
  all panes has to be polled (`agent_list` or `session_snapshot`).
- Events are wake-ups, not state patches. After an event, or after `events_lost`, read the state
  again. Order holds only within one subscription entry.
- `agent_start` returns at once; the agent stays `launch_pending` until herdr detects it.
  `agent_prompt` success means queued, not run.
- `pane_read` always returns `revision: 0` in 0.9.5, so don't use it to detect change.
- `workspace_create` passes `env` and `cwd` to the root pane only. herdr doesn't pass a pane's
  environment on to panes split from it.
- `pane_process_info` lists the whole foreground group. Use `foreground_is_shell()` and
  `foreground_group_leader()` rather than the first entry.
- A terminal id belongs to one herdr run. herdr 0.9.5 makes each from the clock and a counter
  (`term_{micros:x}{counter:x}`, `src/terminal/id.rs`), makes new ones for every pane it
  restores or takes over in a live handoff, and never gives one out again. Pane ids survive a
  restart. Nothing else in the API names the run: `ping` has no server id or start time.

`ClientConfig` sets the connect timeout (2 s), the request timeout (10 s), the largest accepted
line (64 MiB) and the request id prefix. `Error::Connect` means nothing was sent;
`Error::Timeout` always means the request had been sent.

## Terminal streams

`terminal_observe(target, size)` and `terminal_control(target, size, takeover)` are herdr's
`terminal session observe` and `terminal session control`. The target is a pane id or a
terminal id. A `TerminalStream` yields `TerminalEvent::Frame`s (ANSI bytes herdr renders for a
terminal of the asked size, the first one full) until `TerminalEvent::Closed` with herdr's
reason. A control also gives a `TerminalInput`: `send(bytes)` types, as a terminal sends keys
(a whole bracketed paste is taken as a paste), and `release()` detaches.

```rust
let size = TerminalSize { cols: 120, rows: 40 };
let mut watch = client.terminal_observe("w1:p2", size).await?;
while let TerminalEvent::Frame(f) = watch.next().await? { /* f.bytes */ }

let (frames, mut keys) = client.terminal_control("w1:p2", size, true).await?.into_split();
keys.send(b"ls\r").await?;
keys.release().await?;
```

These aren't on the API socket. They go through herdr's client socket next to it
(`herdr-client.sock` beside `herdr.sock`), in herdr's own binary protocol: length-prefixed
bincode messages, the same protocol the `herdr` client uses. herdr requires the exact protocol
version, 22 in 0.9.5, and refuses another at the hello (`Error::TerminalRefused` with herdr's
words), so a herdr release can break these two calls while the rest of the client keeps working.

What herdr does with them:

- An observer gets a full frame, then cell diffs. A smaller observer than the pane sees its top
  left; a bigger one sees it padded. There is no scrollback.
- One controller per terminal: a second is refused unless it takes over, and the one it replaces
  ends with `terminal attach taken over`.
- A controller resizes the terminal to its own size, and herdr keeps it there until the
  controller goes.

## The fake herdr

Feature `fake-server` adds `fake::FakeHerdr`, an in-process server on a socket in a fresh
temporary folder. It models workspaces, tabs, splits, panes, agents and processes, delivers
events the way herdr does (including `events_lost`), and lets a test script how starts and
prompts go. An agent's `completion_seq` follows herdr's rule: it is set when the agent comes to
rest after working and cleared by any other change, a restart included.
`cargo run --example fake-herdr` starts one and prints its socket.

```toml
[dev-dependencies]
herdr-client = { path = "../herdr-client", features = ["fake-server"] }
```

```rust
use herdr_client::fake::{FakeHerdr, LaunchOutcome, LaunchPlan, PromptPlan, Reply};

let fake = FakeHerdr::start().await?;
let client = fake.client();

fake.with_model(|m| m.add_agent("w1:p1", Some("worker"), "claude", AgentStatus::Idle));
fake.set_agent_status("w1:p1", AgentStatus::Blocked);        // notifies per-pane subscribers
fake.script("agent.list", Reply::error("server_unavailable", "busy"));   // one-shot answer
fake.remove_method("tab.move");                               // imitate an older herdr
fake.with_model(|m| m.omit_completion_seq());                 // one that reports no finished turns
fake.with_model(|m| m.work_before_ready());                   // a started agent works before it is ready
fake.on_agent_start(LaunchPlan { delay: Duration::from_millis(300),
    outcome: LaunchOutcome::BlockedAtDialog { screen: dialog.into() } });
fake.on_agent_prompt(PromptPlan::Turn { working_after: ms(100), working_for: ms(500),
    then: AgentStatus::Done, screen_after: None });
fake.restart_like_herdr().await?;                             // herdr restart
assert_eq!(fake.request_methods(), ["ping", "agent.list"]);   // what was sent
```

The fake serves terminal streams too, as herdr 0.9.5 does: frames of the model's screen text,
one controller at a time with takeover, a controller's input in `Model::typed` and echoed on the
screen, `terminal_bytes` to send a frame of a test's own bytes, `terminal_clients` to count
observers and controllers, and `set_terminal_version` to imitate another herdr.

The rustdoc in `src/fake/` describes each plan and state. It is a model, not herdr: it detects
no agents and emulates no terminal, its `Ready` start answers at once (real herdr takes 3 to
4 s), and its event drain runs every 10 ms instead of 100 ms.

## herdr-probe

```text
herdr-probe --socket <path> [options]
```

Checks a real herdr against the client's types. By default it sends only read-only requests and
reports latency, counts and one line per agent. `--write-checks` creates a scratch tab, runs the
layout, pane and tab methods on it, then closes it and checks the workspace is as before. Exit
codes: 0 passed, 1 a check failed, 2 usage or refused, 3 no server.

<details>
<summary>Every option</summary>

| Option | What it does |
| --- | --- |
| `--socket <path>` | herdr's API socket; required, no default |
| `--allow-default-session` | allow a default herdr socket, or the one your shell runs in |
| `--polls <n>` | `agent.list` and `session.snapshot` polls to time (50) |
| `--poll-interval-ms <ms>` | pause between polls (0) |
| `--probe-fallback` | if herdr doesn't list its methods, probe each read-only one with params that can't decode |
| `--watch-seconds <n>` | follow lifecycle events for n seconds and print every signal |
| `--json` | print a JSON report instead of text |
| `--write-checks` | run the write checks on a scratch tab, then close it |
| `--workspace <id>` | the workspace for the scratch tab (the focused one) |
| `--input-checks` | also type into the scratch pane's shell |
| `--agent-check <kind>` | also start an agent of this kind in the scratch pane and watch its status |
| `--agent-prompt <text>` | with `--agent-check`: prompt that agent |
| `--notify-check` | also show one notification |
| `--events-lost-check` | also flood the scratch tab with renames to force `events_lost`, then resubscribe |
| `--workspace-move-check` | also move the scratch pane into a new workspace, then close it |

</details>

It refuses to run without `--socket`, and refuses your default herdr socket and the one your
shell is in unless you pass `--allow-default-session`. It can't tell another named session from
a scratch one, so check the path before you use `--write-checks`.

## Tests

```sh
cargo test -p herdr-client
```

Every test runs against the fake on sockets in fresh temporary folders; none contacts a real
herdr. `tests/contract.rs` checks the crate against herdr's own API schema: every typed method's
params and results, in smallest and fullest form, must decode and encode back unchanged, and a
new method in the schema fails the test until it is added or listed. The schema doesn't say which
result a method answers with, so the same file pins each pairing to the handler in herdr's source
(`RESULT_HERDR_ANSWERS_WITH`), and the fake answers each method with that result.

### The vendored schema

`schema/herdr-api.schema.json` is an unmodified copy of `docs/next/api/herdr-api.schema.json`
from the herdr repository at tag `v0.9.5` (Apache-2.0; SHA-256
`9e2af207e9aa8183d4aeca5fde9cc48e7909bb40cdbd7cf21608a6d3ea78075b`). herdr prints the same file
with `herdr api schema --json`. The fake reads its method names from it.

To check a newer herdr, replace the file with that version's `herdr api schema --json` output and
run `cargo test -p herdr-client --test contract`. Additive changes fail too, on purpose: the fix
is to add the field. At run time the client isn't affected by them. The schema can't show that a
method now answers with a different result, so read the handlers in herdr's source again and
update `RESULT_HERDR_ANSWERS_WITH`, the method table and the fake together.
