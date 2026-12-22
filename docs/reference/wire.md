# The herdd protocol

herdd speaks one JSON protocol over two transports. The CLI, the hooks and the agents reach it on a Unix socket; the web board reaches it on loopback HTTP with server-sent events. Both carry the same methods with the same JSON, and this page is their reference.

**On this page**

1. [Transport: Unix socket](#1-transport-unix-socket)
2. [Envelope](#2-envelope)
3. [hello](#3-hello)
4. [Versioning](#4-versioning)
5. [Actor and channel](#5-actor-and-channel): who is calling, and what each caller may do
6. [Events and cursors](#6-events-and-cursors), with every [event kind](#event-kinds)
7. [Methods](#7-methods): reads, the board's reads, writes and the [shapes](#shapes) they answer in
8. [Commands](#8-commands): [a command's life](#a-commands-life) and the [kind index](#kind-index)
9. [Spool](#9-spool)
10. [Error codes and CLI exit codes](#10-error-codes-and-cli-exit-codes)
11. [Transport: loopback HTTP and SSE](#11-transport-loopback-http-and-sse)
12. [`wt` and `artifacts`](#12-wt-and-artifacts)

And [known limits](#known-limits) at the end.

```mermaid
flowchart LR
    cli["herd CLI, hooks, agents"] -- "Unix socket" --> herdd
    board["web board"] -- "HTTP and SSE" --> herdd
    herdd -- "panes, keys, streams" --> herdr
    herdd -- "gh" --> forge["GitHub"]
    herdd -- "wt" --> wt["worktrees"]
    herdd --> log[("state and event log")]
```

Three ideas carry the whole protocol:

- herdd works out who is calling from how a request arrives, not from what the caller says ([section 5](#5-actor-and-channel)).
- Events are read by cursor only ([section 6](#6-events-and-cursors)).
- Every write is a command with an id the client makes, and the command's class and level decide whether it runs, waits for the owner or is refused ([section 8](#8-commands)).

## 1. Transport: Unix socket

| | |
| --- | --- |
| Path | `$HERD_HOME/run/herdd.sock`, which must stay under 104 bytes |
| Permissions | socket `0600`, its directory `0700`, owned by you |
| Framing | newline-delimited JSON in UTF-8: one request per line, one response per line |
| Line limit | 1 MiB; a longer line gets `bad_request` (with `id: ""`) and the connection closes |
| Connections | send as many requests on one connection as you like; responses come in request order |
| Streaming | `events.follow` keeps sending lines after its first response; `session.deliver` may wait, answers once and ends the connection. Each is the last request on its connection |

There is one herdd per `HERD_HOME`: it takes `run/herdd.lock` before it binds the socket, and a second herdd exits. An agent in a sandbox (Codex, for example) reaches herdd only if its sandbox allows this socket path.

## 2. Envelope

A request:

```json
{"id":"r1","method":"items.get","params":{"item":"demo/3b"},"api":0,"rev":3,
 "ctx":{"session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S","pane":"w1:p3","cwd":"/home/user/worktrees/app/widget"}}
```

| Field | Required | Meaning |
| --- | --- | --- |
| `id` | yes | any string; the response echoes it |
| `method` | yes | a method of section 7 |
| `params` | no | an object; defaults to `{}` |
| `api`, `rev` | no | the protocol version the client was built for (section 4) |
| `ctx` | no | where the call comes from |

The CLI fills `ctx` from its environment:

| `ctx` field | Where the CLI takes it from |
| --- | --- |
| `pane` | `HERDR_PANE_ID` |
| `session` | `HERD_SESSION`, when it has the session id form |
| `cwd` | the working directory |
| `harness_session` | the variable the harness manifest names in `[session].id_env` |
| `harness_session_var` | the name of that variable |
| `rule_run` | `HERD_RULE_RUN`, when a command rule runs the CLI ([known limits](#known-limits)) |

herdd treats `ctx` as evidence, not as a claim (section 5), and ignores `ctx` keys it doesn't know. Over HTTP it ignores `ctx` altogether.

A success and a failure:

```json
{"id":"r1","result":{"item":{"id":"demo/3b","state":"draft"}}}
{"id":"r1","error":{"code":"not_found","message":"no item demo/9","detail":{"item":"demo/9"},"next":"herd item list --plan demo"}}
```

| Error field | Meaning |
| --- | --- |
| `code` | a stable string from section 10; branch on this only |
| `message` | one line for a person; the wording may change |
| `detail` | machine-readable specifics; new fields may appear |
| `next` | optional: the command to run next |

A line that is not valid JSON, or has no string `id`, gets `bad_request` with `id: ""`.

Times are RFC 3339 strings in UTC with milliseconds, such as `2026-11-27T10:15:02.123Z`. Ids and cursors have the forms in [data.md](data.md) section 2.

## 3. hello

`hello` is optional. A client that sends one request and disconnects can skip it: `api` and `rev` on the request get the same check.

```json
{"id":"h1","method":"hello","params":{"client":"herd-cli/0.1.0","api":0,"rev":3}}
```

```json
{"id":"h1","result":{
  "protocol":"herd","api":0,"rev":3,"daemon":"0.1.0",
  "profile":"example","machine":"7f3a9c21","epoch":"b4e10c55","head":"b4e10c55:1042",
  "paused":false,
  "capabilities":["events.follow","http","sse","herdr","forge.github",
                  "harness.claude","harness.codex","harness.pi"]}}
```

| Field | Meaning |
| --- | --- |
| `api`, `rev` | the protocol version (section 4) |
| `profile` | the profile name of this instance |
| `machine`, `epoch`, `head` | the identity of the event stream, and its newest cursor |
| `paused` | herd is paused |
| `capabilities` | what this daemon can do right now |

| Capability | When it is there |
| --- | --- |
| `events.follow`, `http`, `sse` | always |
| `herdr` | herdr is connected; it reads `herdr.readonly` instead when another herd instance acts on the same herdr session, and is missing while herdr cannot be reached |
| `forge.github` | the last read of the forge answered |
| `harness.<id>` | one per harness manifest of the profile |

Detect features with `capabilities` and the errors `unknown_method` and `unsupported`, never with the `daemon` version. `herd version --json` names the storage engine.

## 4. Versioning

This release speaks `api` 0, `rev` 3.

1. Within a major version, changes only add: methods, optional params, result fields, event kinds, command kinds, error `detail` fields and capabilities.
2. Clients ignore fields, event kinds and capabilities they don't know. An unknown method is the ordinary error `unknown_method`, never a disconnect.
3. A field, kind or code never changes meaning. A new meaning gets a new name.
4. While `api` is 0 the protocol may still change, and `rev` goes up with every breaking change; `api` 1 will freeze it. A client that sends neither `api` nor `rev` is served under rules 1 to 3.
5. Spool files (section 9) are in wire format and carry `api` and `rev`.

The CLI and herdd are one binary, so a CLI that gets `api_mismatch` (with `next: restart herdd`) is talking to a herdd that was not restarted after an upgrade. The CLI spools what it can in that case.

## 5. Actor and channel

herdd works out who is calling. A caller cannot declare it.

| Channel | How the request arrived |
| --- | --- |
| `socket` | the Unix socket |
| `spool` | a spooled request, replayed by herdd |
| `web` | loopback HTTP with a valid session |
| `rule` | made by a rule from `rules.toml` |
| `internal` | made by herdd itself |

| Actor | `id` | When |
| --- | --- | --- |
| `owner` | empty | channel `web` |
| `session` | session id | `socket` or `spool`, and `ctx.pane` is the pane of a live session |
| `local` | empty | `socket` or `spool`, and no session matched |
| `rule` | rule id | channel `rule` |
| `herdd` | empty | channel `internal` |
| `supervisor` | empty | channel `internal`: herd's supervisor ([profile.md](profile.md) section 6), which records its decisions and posts cards, and on shift files `dispatch.next`, `session.close`, `lit.force`, `session.restart`, `nudge.continue` and `nudge.ci` |

```mermaid
flowchart TD
    req["a request arrives"] --> how{"how did it come?"}
    how -- "HTTP, signed in" --> owner["owner"]
    how -- "socket or spool" --> pane{"is ctx.pane a live session's pane?"}
    pane -- "yes" --> session["session"]
    pane -- "no" --> local["local"]
    how -- "a rule fired" --> rule["rule"]
    how -- "from herdd itself" --> herdd["herdd or supervisor"]
```

The pane is the main evidence, because `HERDR_PANE_ID` keeps its value when herdr restores a pane, while `HERD_SESSION` is lost. If `ctx.session` names another session than the pane, the caller is `local` and the event carries `"ctx_mismatch": true`. Your own shell is `local` too: the owner's authority exists only on the web.

What a command may do depends on its class (section 8):

| Class | Owner on the web | A session or `local` caller |
| --- | --- | --- |
| `record` | runs | runs, within the write rules of [data.md](data.md) section 4 |
| `act` | runs, unless the kind is `off` or herd is paused | if the kind allows the caller, at its level; below `auto` it waits for the owner |
| `tighten` | runs | runs |
| `loosen` | runs | stored `suggested` for the owner |

Some records also wait for the owner (section 8). A `grant.create` from anyone but the owner is checked against the profile's `[away]` limits (or, for a lane grant, its lane's), and approving it takes a second confirmation. So does a `lit.clear`, and a `lane.switch` that sets a lane dim or dark. An `ack` from anyone but the owner is `owner_required`.

Taking a session over, handing it back and setting its guard (section 8, "Take over and hand back") are the owner's alone: on the web, or from a `local` shell. A session, a rule and herdd are `refused` (`not_allowed`), the tightening `session.take_over` included, so an agent never holds a session or frees one. Closing an item (`item.close`, section 8) is the owner's alone in the same way: no session closes an item, not even its plan's planner.

Adopting an agent herd did not start (`session.adopt`, section 8) is the owner's to decide. From the owner on the web it runs at once. From a `local` caller, the owner's shell or the agent itself in its own pane, it waits for the owner. A session, a rule, the supervisor and herdd are `refused` (`not_allowed`). Once adopted, the agent's pane is a live session's pane with a role, so its calls are actor `session`.

This is not a security boundary, because every caller runs as the same user. It guards against mistakes. Every loosening leaves an event, and one that is not the owner's own action on the web also leaves a notice (invariant I4, [profile.md](profile.md) section 9).

## 6. Events and cursors

Cursors are the only way to read events: there is no "latest N" and no query by time. An event looks the same on either transport:

```json
{"id":"7f3a9c21.b4e10c55.1042","cursor":"b4e10c55:1042",
 "ts":"2026-11-27T10:15:02.123Z","profile":"example",
 "kind":"item.milestone",
 "actor":{"kind":"session","id":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"},"channel":"socket",
 "cause":"c_01JF2QA1B2C3D4E5F6G7H8J9K0",
 "subject":{"plan":"demo","item":"demo/3b","session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"},
 "payload":{"milestone":"draft","text":"draft PR open"}}
```

`id` is `<machine>.<epoch>.<seq>`.

| Method | Params | Result |
| --- | --- | --- |
| `events.read` | `since` or `consumer`, filters, `limit`, `inbox`, `ack`, `wait_ms` | `{"events":[…],"next":"<cursor>","head":"<cursor>","more":false}` |
| `events.follow` | as `events.read`, without `limit`, `ack` and `wait_ms` | `{"following":true,"from":"<cursor>"}`, then one `{"event":{…}}` line per event |
| `events.ack` | `consumer`, `cursor` | `{"consumer":"…","cursor":"…"}` |

The params of a read:

- `since`: a cursor, `"0"` for the oldest event kept (never a gap), or `"head"`, which returns nothing and gives the newest cursor.
- `consumer`: read from a saved cursor (below) instead.
- `limit`: default 200, at most 1000.
- `kinds`: an array of kinds; a trailing `.*` matches a prefix. `plan`, `item` and `session` filter by subject.
- `inbox: true`: only the events addressed to the caller, by the rule in [data.md](data.md) section 6, "Who has news". A reviewer session's reads are always `inbox` (section 7, "Reads").
- `ack: true`: move the consumer to `next` when the read succeeds.
- `wait_ms`: when nothing matches, wait up to this long for the first matching event. Any harness that can run a shell command can wait for news this way, and nothing is typed into its pane.

`next` is the cursor to pass as the next `since`. Filters never cause a gap: `next` moves past the events that did not match.

A named consumer is a cursor herdd keeps for a reader that cannot remember one, such as an agent after its context was compacted. A session's consumer is named after its session id and starts at its `session.started` event, so the first read gets the news posted before it. The CLI reads with the caller's session id as consumer, and `inbox` and `ack` on.

A session may move its own consumer, the owner on the web the `inbox` consumer, and a `local` caller any consumer whose name starts with `local:`; anything else is `refused` (`not_allowed`). A read with any filter beyond `inbox` never moves a consumer.

Events come in `seq` order. The events that say what herdd did or decided are complete. `session.status` comes from polling herdr and is best effort: it is appended only for changes into and out of `blocked`, and between `working` and resting (`idle` and `done` count as one resting state).

### Gaps

A read fails with `gap` when the cursor is from another epoch, when events after it were pruned, or when it is past the head:

```json
{"id":"r7","error":{"code":"gap","message":"cursor is from another epoch",
  "detail":{"reason":"epoch_changed","oldest":"c9d2e1f0:1","head":"c9d2e1f0:57"},
  "next":"herd board --json"}}
```

`detail.reason` is `epoch_changed`, `pruned` or `ahead`. On an empty log `oldest` and `head` are both `<epoch>:0`. After a gap, re-read the state you care about (`board.get`, `items.get`) and go on from `detail.head`. On `events.follow` the gap arrives as the error response, and the connection closes.

### Event kinds

The set is open: ignore kinds you don't know.

| Kind | Subject | Payload |
| --- | --- | --- |
| `herdd.started` | none | `daemon`, `api`, `rev`, `epoch`, `new_epoch` |
| `config.loaded` | none | `ok`, `errors[]`, `pending[]` (profile files waiting for approval) |
| `plan.registered`, `plan.imported` | plan | `planner`, or what was imported |
| `item.created`, `item.changed` | item | `done_rule`, `imported`, or `set` (the changed fields) |
| `item.milestone` | item, session | `milestone`, `text`, `forced`, `reason`, `spooled_at` |
| `item.state` | item | `from`, `to`, `why` |
| `item.report` | item, session | `report` (its id), `bytes` |
| `item.verdict` | item, session | `verdict`, `sha`, `note`, `counted`; `evidence` when given; `given` and `downgraded` when herd counted a `merge` as `fix` |
| `message.posted` | the target session | `from`, `text` |
| `session.started`, `session.bound`, `session.id_changed`, `session.nested`, `session.changed`, `session.finished`, `session.ended` | session | `harness`, `role`, `pane`, `restored`, `resumed`, `set`, `why`, … |
| `session.status` | session | `status`, `blocked_kind`, `text` |
| `signal.<name>`, `signal.closed` | per signal | `incident`, `subject`, `head` |
| `cmd.decided`, `cmd.approved`, `cmd.started`, `cmd.finished` | as the command | `command`, `kind`, `status`, `level`, `reason`, `by` |
| `policy.loosened`, `policy.tightened` | none, the item for `lit`, the session for `guard` | `what` (`grant`, `resume`, `pause`, `ack`, `lit`, `guard`, `supervisor`, `start`) and `detail`; more by `what` ([Policies and holds](#policies-and-holds)) |
| `grant.created`, `grant.ended` | the plan, if scoped | `grant`, `kinds`, `level`, `expires_at`, `why`; for a lane grant also `lane` and `light` |
| `lane.opened` | none | `lane`, `light`, `grant` and `until` (null when it set the lane Lit), `by` (`schedule` or `start`), `revoked[]`; for a schedule also `window`, `late`, `missed`; for a later start also `command`, `starts_at` |
| `lane.skipped` | none | `lane`, `why`; for a schedule `window`, for a later start `command` and `starts_at`; `by` unless the owner skipped it; `command` of the `lane.skip` when the owner did; `grant`, the owner's switch that stands, for `owner` |
| `fact.changed` | as the fact | `source`, `subject`, `head` |
| `rule.fired`, `rule.skipped` | none | `rule`, `why`, `command`, … |
| `notice.raised` | as its cause | `kind`, `text`; more by kind ([Notices](#notices)) |
| `file.written` | the plan, if any | `path` of a generated file |
| `spool.rejected` | the command and its session | `command`, `code`, `message` |
| `herdr.connected`, `herdr.lost`, `forge.ok`, `forge.failed` | none | `why` |
| `session.judged` | session | `incident`, `verdict` (null without an answer), `reason`, `error`, `ms`, `cost_usd` |
| `session.taken_over` | session | `by`, `from`, `parked[]`, `reason`; for herd's own hold of a restored agent also `terminal` |
| `session.handed_back` | session | `held_by`, `since`, `mode`, `dropped[]`, `reply` |
| `session.adopted` | session, and its plan and item | `role`, `name`, `pane`; `plan` and `item` when the role has them |
| `supervisor.decided` | as its signal | `signal`, `key`, `why`, `decision` (null without an answer), `mode`, `text`, `command`, `filed`, `error`, `reason`, `cost_usd`, `ms` |
| `linear.posted` | item | `issue` (its identifier), `session` (the Linear agent session), `activity` (`thought`, `elicitation`, `response` or `plan`) |
| `linear.stop_asked` | item | `issue`, `session`, `activity` (the stop's id in Linear), `by` (the Linear user who sent it), `owner` (whether it was the owner's), `closes[]` (`{session, command, status, reason}`, or `{session, error}`, for each worker herd asked to close) |
| `intake.posted` | item | `issue` (`owner/name#number`), `line` (`picked`, `pr` or `done`), `pr` (the pull request's number, with `pr`) |
| `phone.pushed`, `phone.acted` | as the card | herd never writes these; a log may still hold them, and readers skip them |

The sections below say what the longer payloads mean. The signal names are in [data.md](data.md) section 6.

#### Commands, grants and lanes

`cmd.*` events carry `by`, the session that submitted the command, if any.

`grant.ended` has `why` `revoked`; `clamped` when a tighter `[away]` (or, for a lane grant, a tighter or removed lane) leaves the grant nothing; or `demoted` when herd ended a lane's switch because the lane's grades are below the `[grades]` bar.

`lane.opened` says herd opened a lane by itself ([profile.md](profile.md) section 3, "Schedules" and "A later start"), by actor `herdd`. `by` is `schedule` for an opening of the lane's schedule, whose start is `window`, and `start` for a later start, with the `lane.switch` that set it in `command`. `late` says the schedule's opening came after its time, and `missed` counts the older openings that passed while herd wasn't running. A `notice.raised` of kind `lane` comes with it.

`lane.skipped` says an opening didn't happen. Every one but the owner's skip raises a `notice.raised` of kind `lane`.

| `why` | The opening didn't happen because |
| --- | --- |
| `skipped` | the owner sent `lane.skip` |
| `paused` | herd was paused at its time |
| `missed` | its time ended while herd wasn't running |
| `clock` | the clock jumped over the whole opening that night (daylight saving time: `from` and `until` both fell in the hour it skipped, so the opening had no length) |
| `gone` | `policy.toml` no longer has the lane |
| `owner` | the lane had a live switch that no opening of its schedule made (the owner's own, one the owner approved, or a later start's), which stands; `grant` names it |

#### Policies and holds

A `policy.tightened` with `what: "lit"` says a hold was put on an item, which forces it Lit. `detail` is the item, `reason` says why, `hold` is the hold's id, `source` what made it and `by` (`{kind, id}`) the caller it was made for. Some holds say more:

- A hard-stop or band hold also has `head`, the head commit of the pull request it was made for: herd holds an item for each once per head.
- A budget hold has `head` too, the whole `[budget] item` amount it was made at, such as `$20.00`: herd holds an item once per whole budget it spends. Its `reason` reads `budget: <item> spent <amount> in all, past <amount> at <budget> [budget] per item`.
- A breaker hold's `reason` reads `breaker on <signal>: <evidence>`, and a `notice.raised` of kind `breaker` comes with it in the same transaction. `signal` is `session.looping`, `session.no_progress`, `session.usage_limited`, `pr.foreign_commit`, `pr.out_of_scope`, `pr.base_red` or `item.fix_rounds`, `incident` the signal's incident (closed at once; the hold is what lasts) and `evidence` what herd saw. A rule waits on that notice for a trip; herd's supervisor wakes on the hold.

A `policy.loosened` with `what: "lit"` says the owner lifted holds of the item named in `detail`: `holds` lists them in full and `left` counts the holds still on the item, so the item is no longer forced Lit when `left` is 0.

A `policy.tightened` with `what: "guard"` says a session became `guarded`, a `policy.loosened` with it that it became `free`: `detail` is the session, `mode` the new mode, `from` the old one and `by` who set it.

A `policy.loosened` with `what: "supervisor"` puts the supervisor in a higher mode and a `policy.tightened` with it in a lower one. `detail` is `{mode, from, command}`, and for a switch up with an end also `until` and `then`, the mode herd puts it back in at `until`. When herd puts it back on call because a budget is spent, or back in `then` once `until` passed, the `policy.tightened` is herdd's and `detail` is `{mode, from, why}`.

A `policy.loosened` with `what: "start"` stores a later start: `detail` is the lane, with `light`, `starts_at`, `until` and `command`. A `policy.tightened` with it cancels one: `detail` is the lane, `why` (`lit`) and `command`, the later start's.

#### Sessions

`session.id_changed` carries `old` and `new` (null on the first id, or when the id is given up).

`session.taken_over` says who holds the session now (`by`, `{kind, id}`), the guard mode it had (`from`), the waiting acts herd parked at once (`parked`, command ids) and the `reason` when one was given. `session.handed_back` says who held it (`held_by`) and since when (`since`), the mode it has again (`mode`), the acts herd had parked, which stay dropped (`dropped`), and the `pane.reply` that carries the owner's note (`reply`, null without one).

`session.adopted` says herd adopted an agent it did not start (`session.adopt`, section 8): the row has `role` now, the agent's `name` as herdr lists it (the one herd gave it when it had none), in `pane`, and for a planner its `plan`, for a worker its `plan` and `item`. The session's news starts there.

`session.judged` is the judge's answer about one stretch of a stuck worker (the `session.idle_stuck` named by `incident`; [profile.md](profile.md) section 6, "The judge"). `verdict` is `done`, `continue`, `needs_user` or `blocked`. Without an answer `verdict` is null and `error` says why: `no_pane` (herd couldn't read the pane, so it didn't ask), `argv0`, `spawn`, `log`, `timeout`, `exit` or `malformed`; `reason` then says more. `ms` is how long the judge took, and `cost_usd` what its program reported the call cost, or null.

#### Rules and the supervisor

`rule.fired` says whether a `schedule` or an `event` fired it, and what it filed; `rule.skipped` says why (`missed`, `running` or `rate`).

`supervisor.decided` is one wake of the supervisor ([profile.md](profile.md) section 6, "The supervisor"), by actor `supervisor`:

- `signal` is `needs_user`, `breaker`, `ready_idle`, `pr_waiting`, `turn_done` or `judge_blocked`. `key` names the signal, and `why` is the line the supervisor got. `mode` is the mode it was woken in.
- `decision` is `silent`, `digest`, `tell` or `act`, with its `text` and, for `act`, the `command` it suggests.
- On shift, an `act` that names a kind has `filed`: `{kind, filed, params, command, status, reason}` when herd filed the command (`status` and `reason` as stored), or `{kind, filed: false, reason, message}` when it filed nothing, with `reason` `not_allowed`, `subject`, `held`, `breaker` (a breaker's or a `[budget] item` hold), `band`, `hard_stop`, `no_ci_failure`, `budget` or the error's reason.
- Without an answer `decision` is null and `error` says why, as for the judge. `cost_usd` is what the program reported, or null.

A `tell` or `act` also appends a `notice.raised` of kind `supervisor` with `decision`, `text` and `command`, except an `act` whose command herd filed and did not refuse: that command is on the board already.

#### Notices

A notice is nothing more than a `notice.raised` event. It is unseen while it lies after the owner's `inbox` cursor. Anything that needs a decision is a `suggested` command, never a notice with a button.

Every notice has `kind` and `text`. These kinds carry more:

| `kind` | Also in the payload |
| --- | --- |
| `breaker` | `signal`, `incident`, `evidence` ([Policies and holds](#policies-and-holds)) |
| `supervisor` | `decision` and `command`: a card of the supervisor |
| `shift` | `shift`, the summary of a shift (below) |
| `grades` | `lane`, `standing`; `ended` when herd ended switches; `light`, the light the lane earned, on the card that it meets the bar |
| `revert` | about the item: `lane`, `pr` and `commit` |
| `review` | about the item: `sha`, the head, and `capped: true` when the item had all its `[reviews] rounds` |
| `intake` | `thin: true` and `url`, the issue's, on the card of an issue with no acceptance criteria |

A `grades` notice says what herd did or saw about one lane's grades ([profile.md](profile.md) section 3, "`[grades]`"). `standing` is `below` when herd ended the lane's switches (their ids in `ended`) or when a lane it said meets the bar no longer does, and `meets` for the one card that says a lane has earned a darker light. That card changes nothing, and herd raises it again only after the lane fell below the bar.

A `revert` notice says a commit on the base branch (`commit`) reverted the merged pull request (`pr`) of a graded run of the lane, which the grades then count as a false positive; herd raises it once per run.

A `shift` notice is herdd's card that sums up a shift of the supervisor once the owner is back. `shift` is `{from, to, wakes, cards, filed, not_filed, needs_you}`: the first and last wake on shift, how many there were, the cards the supervisor posted, the commands herd filed for it by how they stand now (`{ran, waiting, refused, failed, other}`), how many acts it filed nothing for by `reason`, and what waits for the owner now (`{commands, questions, held}`: its commands waiting, open questions of sessions, and the items herd holds for the owner).

#### Where an event comes from

Events that a plan source appends (a folder of plan notes, [data.md](data.md) section 10a) carry `"source": "notes"` and actor `herdd`. Events of the Linear intake ([data.md](data.md) section 10b) carry `"source": "linear"` and actor `herdd`; the `session.close` an owner's stop from Linear files is the owner's, on the web. Events of the issue intake ([data.md](data.md) section 10c) carry `"source": "intake"` and actor `herdd`.

## 7. Methods

### Reads

| Method | Params | Result |
| --- | --- | --- |
| `hello` | `client`, `api`, `rev` | section 3 |
| `whoami` | none | `{"actor","session","role","item","plan","home","profile"}` |
| `board.get` | optional `plan` | the board (below); never reads the forge |
| `items.list` | optional `plan`, `state` (array), `startable` | `{"items":[Item]}` |
| `items.get` | `item`, or `note` and `key`; optional `threads` | the item and what belongs to it |
| `events.read`, `events.follow` | section 6 | section 6 |
| `cmd.get` | `id` | `{"command":Command}` |
| `policy.show` | optional `kind`, with optional `item`, `plan`, `session` | levels, grants and pending approvals |
| `contract.get` | `session`, or `role` with optional `plan`, `item`, `harness` | `{"role":"worker","text":"…","hash":"…"}` |

#### `contract.get`

`contract.get` with `session` answers the contract that session got at its start, from its contract file. With `role` and no `session` it renders the contract a session of that role would get if it started now, for the `plan` and `item` named (an item names its plan), on `harness` or the role's `default` in the approved `profile.toml`. That is the same text a start writes, for the placeholder session `preview`, and the answer adds `"preview":true`. Nothing is written. With neither, a caller that is a session gets its own contract.

| Problem | Answer |
| --- | --- |
| an unknown role | `bad_request` (`param` `role`) |
| a harness with no manifest | `bad_request` (`param` `harness`) |
| an unknown plan or item | `not_found` |
| no approved `profile.toml` | `precondition` (`profile`) |

#### `whoami` and `items.get`

`whoami` has `"session":null` for a caller that is not a session. The `artifacts` command reads `session.id`, `session.harness` and `session.harness_session` from `herd whoami --json` to record who published a page (section 12).

`items.get` addresses an item by `item`, or by `note` (the path of its plan note) and `key`. It answers `{"item":Item,"reports":[…],"sessions":[…],"incidents":[…],"commands":[…]}`, plus `"threads":[…]` when asked with `threads: true`: the ids of the review threads that count on the item's PR. `thread_list` then gives each one's `id`, `path`, `line` and the `url` of its first comment. Without a PR fact that holds them, it answers `unsupported` with `detail.needs = "forge"`.

#### What a reviewer reads

A reviewer's reads leave out what other sessions and the owner wrote about the work ([agents.md](../guide/agents.md#an-independent-review)). For a caller that is a reviewer session, herdd answers in the same shapes, without:

- in `items.get`, the `reports` (an empty array), and `blocked_text` of other sessions;
- in `items.get`, `cmd.get` and `cmd.list`, the `text`, `body` and `note` params and the `rendered` text of commands another caller submitted;
- in `board.get`, the `text` of every row that isn't about the reviewer itself;
- in `sessions.list`, `blocked_text` of other sessions.

Its `events.read` and `events.follow` are always `inbox` (section 6), so it never reads a report, a milestone note or a message meant for another session.

#### `policy.show`

`policy.show` answers `{"paused":false,"levels":{kind:level},"grants":[…],"pending":[…]}`. Each grant is `{id, origin, kinds, level, plan, repo, created_at, expires_at}`; a lane grant also has `lane` and `light`. Depending on the profile, the answer has more:

- With an approved profile it also has `away`: `{"kinds":[…],"new_work":[…],"max_hours":16,"until":null}`, the approved `[away]` and the end of the live away window, and also `hand_back` (additive): `{"parked":"cards"}`, what a hand back does with the acts herd parked ([profile.md](profile.md) section 3, "`[hand_back]`").
- While the approved `policy.toml` has lanes, also `lanes` (additive), in file order, and the presets ([Lanes in `policy.show`](#lanes-in-policyshow)).
- While it has `[grades]` and lanes, also `grades` (additive) ([Grades in `policy.show`](#grades-in-policyshow)).
- While paused with a reason, also `pause_reason` (additive); with `kind`, also the `decide()` trace ([The `decide()` trace](#the-decide-trace)).

#### Lanes in `policy.show`

```json
{"lanes":[{"name":"docs","match":{"repo":"example-org/docs"},
           "dim":{"nudge.continue":"click"},"dark":{"nudge.continue":"auto"},"max_hours":8,
           "light":"dark","grant":"c_01JF2Q8Z6T0V9W4K3M7N5P1R2T","until":"2026-11-28T07:00:00.000Z"}]}
```

| Lane field | Meaning |
| --- | --- |
| `light` | the lane's light now: `lit`, or the light of its darkest live grant |
| `grant`, `until` | that grant and its end; both null while lit |
| `match` | the lane's match as the file gives it, `paths` included |
| `max_risk`, `max_complexity`, `max_files`, `max_lines` | a lane with a band: each left out when the lane doesn't set it |
| `sandbox` | `false` (additive) for a lane with `sandbox = false`; left out while its starts run in their sandbox |
| `schedule` | a lane with a schedule (additive): `{days, from, until, light, timezone}` as the file gives them, `next` and `ends` (the next opening herd hasn't decided and its end), and `skipped`, the start of an opening the owner skipped while it is to come or under way |
| `start` | a lane with a later start (additive): `{light, from, until, command}` |

With the lanes, also `presets` (additive): the light each preset gives every lane, `today` always and each preset of `[presets]` by its name, as `{"today":{"docs":"lit"},"night":{"docs":"dark"}}`; and also `preset_lengths` (additive), each preset that has a length as `{"night":{"until":"07:00"}}` or `{"for":"8h"}`, left out while none has one.

#### Grades in `policy.show`

While the approved `policy.toml` has `[grades]` and lanes, `grades` holds the bar and the number of runs graded, and each lane has its `grade` ([profile.md](profile.md) section 3, "`[grades]`"):

```json
{"grades":{"runs":20,"pass":90,"false_positives":5,"overrides":10,"audit":50,"window":30},
 "lanes":[{"name":"docs","light":"lit",
           "grade":{"runs":22,"passed":21,"false_positives":0,"overrides":1,"reverts":0,"standing":"meets","done":41,
                    "why":"lane docs meets the bar over its last 22 runs: independent review passed 21 (95%), 0 false positives (0%), 1 override (4%)"},
           "shadow":{"would_run":6,"approved":4,"dismissed":1,"waiting":1}}]}
```

- `runs`, `passed`, `false_positives` and `overrides` count the lane's newest runs, at most `window`. `reverts` counts the false positives that were reverts of the run's merged pull request.
- `standing` is `few` (fewer runs than the bar asks), `meets` or `below`; `why` says it in a sentence.
- `done` is how many of the lane's items are done, which the audit counts.
- A lane with `shadow = true` also has `shadow`: of its newest commands (at most 30) whose trace has a `shadow` layer that would have run, how many the owner `approved`, `dismissed`, and how many are still `waiting`.

#### The `decide()` trace

Asked with `kind`, the answer names the kind, its class and level: with `kind`, also the `decide()` trace, which `herd policy show KIND` prints one step to a line:

```json
{"kind":"nudge.comments","class":"act","level":"click",
 "trace":[{"layer":"compiled","level":"suggest"},
          {"layer":"profile","level":"auto","file":"policy.toml","acknowledged":true},
          {"layer":"grants","none":true},
          {"layer":"cap","level":"click","why":"public repository: comment nudges stay at click"},
          {"layer":"pause","paused":false}]}
```

With `kind` and `item`, the decision is about a command of that kind for that item: the subject is the item, its plan, and a repository where a command of that kind takes one from its item.

- A `session.start` has its item's repository, and so has a `dispatch.next`, which starts the item's worker.
- `nudge.ci`, `nudge.conflict` and `nudge.comments` have the repository of the item's recorded PR, public or private as the forge last said (not known counts as public), and none while the item records no PR.
- No other kind takes a repository from its item, so `[deny]` and the public-repository cap are not in the answer for it.
- The command names no session, so `[caps]` and the `no_composer` check are not in the answer either.
- A `dispatch.next` is decided as one that a watched merge led to, for an item herd has no answer about, as it is without `item`: what led to an item is in the trace of each command.
- An `item` herd does not know is `not_found`.

While the approved `policy.toml` has lanes, the trace has a `lane` layer after `grants` that names the item's lane, the lane's light and the grant behind it:

```json
{"layer":"lane","lane":"docs","light":"dark","grant":"c_01JF2Q8Z6T0V9W4K3M7N5P1R2T","level":"auto"}
```

- `lane` is null with a `why` when the command names no item or the item is in no lane.
- When the item's pull request is outside the lane's band, the layer has `"light":"lit"` and a `band` that says why, and no grant raises the item.
- `holds` lists the item's holds when it is forced Lit, also when it is in no lane (the hold shape is in section 7, "Shapes"). When herdd could not read them, the layer has a `why` instead and the item counts as forced Lit.
- `level` is the level after the layer. When the lane's grant raised it, that is all. When another grant had given as much or more, `gives` holds what the lane's grant gives this kind and `level` is the level that stood.
- `none` says the lane's grant does not raise this kind, and `ignored` says why a grant that does was not applied (the file sets `off` or `observe`).

Without lanes in the file there is no `lane` layer.

For a command about an item of a lane in shadow that is not dark, the trace ends with a `shadow` layer when the dark light would have decided differently: the level dark would give, and `run`, whether herd would have run it by itself. It changes nothing; the decision is the one before it. The owner's own request on the board has none.

```json
{"layer":"shadow","lane":"docs","light":"dark","level":"auto","run":true}
```

While `[grades]` sets an `audit`, a `pr.merge` herd files itself for an item of a lane whose done items are fewer has a `cap` layer at `click` with `lane`, `done`, `audit` and `why`.

### Reads for the board

The board uses these. They change nothing, except `settings.set`, which writes this machine's board settings file, `presence.here`, which tells herdd you are at the board, `library.comment`, which keeps your comment on an artifact, and the `term.*` methods, which type into a pane the owner holds (section 11, "Terminal views"). `layout.get`, `pane.peek`, `ack.file`, `library.list`, `library.get`, `library.comment`, `settings.get`, `settings.set`, `prs.list`, `sessions.timeline`, `presence.here`, `rescues.list`, `term.control`, `term.input` and `term.release` answer only the owner on the web; on the socket they are `bad_request`. Agents read the artifacts store with the `artifacts` command instead.

| Method | Params | Result |
| --- | --- | --- |
| `sessions.list` | optional `states` (default `starting` and `live`), `plan` | `{"sessions":[Session]}`, oldest first, with every board field |
| `cmd.list` | optional `statuses`, `session`, `item`, `kinds`, `limit` (default 50, at most 200) | `{"commands":[Command],"more":false}`, newest first |
| `layout.get` | none | herdr's workspaces, tabs and panes |
| `pane.peek` | `panes` (1 to 24 ids), optional `lines` (1 to 12, default 12; up to 200 when `panes` names one pane) | the last lines of each pane |
| `sessions.timeline` | optional `sessions` (at most 200) | each session's last six hours |
| `ack.diff` | `id` of an `ack` command | what approving it installs, file by file |
| `ack.file` | `id` of an `ack` command, `file` | the live text of one file it lists |
| `library.list` | optional `q`, `category`, `session` | the artifacts, newest first |
| `library.get` | `path` (`<category>/<slug>`) | one artifact, the sessions that made it and its comments |
| `library.comment` | `path`, `text` | `{"comment":{…}}`: the comment as kept |
| `prs.list` | none | the PRs screen |
| `settings.get` | none | this machine's board settings |
| `settings.set` | `hidden`, `floor`, `seen`, or more than one | the `settings.get` result after the write |
| `presence.here` | none | `{}` |
| `rescues.list` | none | the rescues herd keeps of the worktrees it removed |
| `term.control` | `view` | `{"control":true}`: the view has the keyboard |
| `term.input` | `view`, `text` (at most 64 KiB) | `{}` |
| `term.release` | `view` | `{}` |

`layout.get` answers herdr's layout in terminal cells, from herdr's last snapshot: workspaces, their tabs (with `area`, `zoomed` and herdr's split tree in `splits`) and each tab's panes. A pane has its position and size, `focused`, `session` (the live or starting session bound to it, or null), `agent` (herdr's agent kind, null for a shell) and `label` (the name the owner gave it in herdr). While herdr is not connected, `at` is null and `workspaces` empty.

`pane.peek` answers `{"panes":[{"pane","session","text"}]}` with escape codes stripped. It reads only panes of live sessions herd started and bound in this herdr lifetime (since herdr last connected, or to a terminal herdr has listed since; [data.md](data.md) section 5); for any other pane `session` and `text` are null. It reads herdr's visible screen of the pane, and herdd answers the same pane and line count from a copy at most 2 seconds old. The board's live view of a session is a stream instead (section 11, "Terminal views").

`sessions.timeline` answers `{"since","until","bucket_s":300,"buckets":72,"sessions":[{"session","owner":[…],"agent":[…],"nudge":[…]}]}`: six hours in five-minute buckets, bucket 0 the oldest, marking when the owner wrote to the session, when it was working, and when herd typed a nudge or a wake.

`ack.diff` shows, per file, the hashes, a one-sentence `summary` per change and a unified `diff` from the approved copy to the live file. `matches: false` means approving installs nothing new for that file. `ack.file` gives the live `content` of one listed file, and the `live_hash` an edit names as `base_hash`.

`library.list` and `library.get` read the artifacts store for the board's Library: each artifact's path, title, dates, page URL and preview, and the sessions that made it, with a resume command where one can be built. Each artifact also has `version` (0 when the store has no count of its versions), `author`, who made that version (`{at, op, harness, session, herd}`, null when `version` is 0), and `comment_count`. Without an artifacts config, `library.list` answers `"available":false` with `why`, and `library.get` is `unavailable`.

`library.get` adds the artifact's `comments`, oldest first, and where a new one goes: `comment_to` is the open herd session that made the artifact (null when none is open), `comment_note` says why nothing will be sent when there is none, and `comment_quiet_s` is the quiet period below. A comment is `{id, at, author, text, delivery, state, note}`: `state` is `waiting`, `sent` or `not_sent`, and `note` says why a comment was not sent.

`library.comment` keeps the owner's comment on an artifact. `text` is trimmed and must be 1 to 4096 bytes with no control characters but line breaks, or it is `bad_request` with `param` `text`. An artifact that does not exist is `not_found`. The comment is kept in the artifacts store's state folder, never in the artifact's folder, so it is not served and never reaches the page.

When an open herd session made the artifact, the comment waits for the quiet period, 30 seconds by default: herdd waits until no new comment on that artifact has come for that long, then files one `message.post` as herdd to the session with every new comment and the artifact's folder. A burst that never goes quiet is sent anyway ten quiet periods (5 minutes) after its first comment. The message is news, so a resting session gets its `session.wake` under the usual rule (section 8, `session.wake`).

When no open session made the artifact, nothing is sent, and the comment is kept with a note that says why: the session that made it has ended, or herd started none that did. herdd sends comments left while it was stopped when it starts again.

A thread belongs to one artifact, not its name: the store files it by the `id` that `artifacts new` records in `meta.json`. So an artifact made again under a name whose old artifact is in the trash starts with no comments, and the old artifact's waiting comments are sent to nobody.

`prs.list` answers the PRs screen from herd's forge facts, never from the forge: the open PRs in `[forge].owners` that `[forge].account` wrote or an item tracks (`prs`), and those merged in the last seven days (`merged`), each with its item, session and waiting commands.

`settings.get` and `settings.set` read and write this machine's board settings in `state/board-settings.json`: the repositories the board hides, the Floor's view, and `seen`: `whats_new`, the version of the board's What's new list the owner marked read (one line of at most 64 bytes, or null), and `setup_hidden`, true once the owner hid Home's Get started card. Nothing acts on them, and `settings.set` writes no event.

`rescues.list` reads the rescues herd keeps before it removes a worktree ([profile.md](profile.md) section 3, "Rescues"): each folder under `state/rescue/` with a readable `rescue.json`, newest first. It answers `{"root","days","rescues":[…]}`: `root` the folder of every rescue, `days` how long herd keeps one (the approved `[cleanup] rescue_days`, else 30), and per rescue `{dir, made_at, expires_at, session, item, worktree, git_dir, ref, head, copied, left_out}`. `expires_at` is `made_at` plus `days`; herd drops the rescue at its next look after then, while `[cleanup]` is in `policy.toml`. `item` is null for a session without one. It reads nothing else and changes nothing.

`presence.here` says you are using the board, so herd knows you are back after a shift of its supervisor. The board sends it when it loads or its tab comes back into view, and at most every 30 seconds while you click, type or scroll in it. herdd keeps only the time, in memory. It writes no event, except the card that sums up the supervisor's shift when one is due ([profile.md](profile.md) section 6, "On shift").

### Writes

| Method | Params | Who | Result |
| --- | --- | --- | --- |
| `cmd.submit` | `id`, `kind`, `params`; optional `expires_at`, `wait_ms`, `dry_run` | anyone (section 5) | `{"command":Command}` |
| `cmd.approve` | `id`; `confirm` for a loosening a non-owner filed | the owner on the web | `{"command":Command}` |
| `cmd.dismiss` | `id` | the owner on the web, or the session that submitted it | `{"command":Command}` |
| `ack.approve_edited` | `id`, `edits`, `confirm: true` | the owner on the web | `{"command":Command}` |
| `profile.read` | optional `file` (default `policy.toml`) | the owner on the web | the file, its hash and what herd thinks of it |
| `profile.write` | `file`, `text`; `base_hash` (optional with `check`); optional `check` | the owner on the web | the check, or what was written |
| `profile.set` | `file`, and `path` (optional `value`) or `sets`; `base_hash` (optional with `check`); optional `check` | the owner on the web | as `profile.write`, with `path` or `sets`, the new `text`, `yours` and `already_waiting` |
| `events.ack` | section 6 | section 6 | section 6 |
| `session.report` | `harness`, `event`; optional `harness_session`, `source`, `blocked_kind`, `text`, `tool`, `perm`, `transcript`, `error` | hooks, herd's Pi extension, `herd ask` | `{}` |
| `session.gate` | `harness`, `tool`, `gate`; optional `harness_session`, `builtin`, `parent` | herd's Pi extension, on the socket | `{"decision":"allow"\|"ask"\|"deny","reason":"…"}` |
| `session.deliver` | `harness`, `hook` (`stop` or `wait`); optional `harness_session`, `stop_hook_active` | herd's Claude hooks and herd's Pi extension, on the socket | `{"text":"…"}`, or `{}` |
| `layout.tidy` | optional `apply` (default false) | the owner on the web, or a `local` caller | the plan, or what was done |
| `web.open` | none | the socket | `{}` |
| `web.signout` | none | the socket, but not an agent session | `{"ended":n}` |

#### `ack.approve_edited`

`ack.approve_edited` approves an `ack` with the owner's own version of some of its files ([profile.md](profile.md) section 4). `edits` holds `{file, base_hash, content}` for files the ack lists. The result lists the files `installed` and `edited`; the agent's version of an edited file is kept under `state/agent-versions/`. Any problem refuses the whole call and leaves the ack open:

| Problem | Answer |
| --- | --- |
| no `confirm` | `precondition`, `confirm` |
| a bad list of edits | `bad_request`, `param: edits` |
| a file changed since `base_hash` | `precondition`, `changed` |
| an edited copy that would not load | `bad_request`, `invalid`, with `detail.errors` as `[{file, line, key, message, suggestion}]` |

#### Hooks: `session.report`, `session.gate` and `session.deliver`

`session.report` is an observation, not a command: it updates the session and appends an event only when something changed. herdd drops a report from another harness than the session's. `event` is one of:

| `event` | What it says |
| --- | --- |
| `session_start` | the harness session id and how it started |
| `blocked` | opens a `blocked` incident, a question when it comes from `herd ask` |
| `turn_failed` | a model call ended in an error where herdr shows a finished turn. herd's Pi extension reports every such error, Claude Code's `StopFailure` hook only a usage limit, with `error`, its own name for it (such as `rate_limit`). It raises a `turn_failed` notice, or for a usage limit trips the item's breaker |
| `turn_start` | from herd's Pi extension: the next run started |

Any other `event` is `bad_request` (`param` `event`).

`session.gate` answers before every tool call of a Pi session herd started, and the extension refuses the call unless the answer is `allow` or `ask`. herdd says `deny` unless the call comes from a live session herd started, with that session's harness and harness session id and a known `gate`. Otherwise the mode is the stricter of the session's `perm` and `gate` (`off` counts as `unattended`):

| Mode | herdd answers |
| --- | --- |
| `unattended` | `allow` for every tool |
| `reviewed` | `allow` for the built-in `read`, `grep`, `find` and `ls`; `ask` for the rest |
| `ask` | `ask` for every tool |

`session.deliver` gives one of herd's Claude hooks, or the waiter herd's Pi extension runs, the session's next message ([harness.md](harness.md) section 5, "Hooks instead of keystrokes"), and the connection ends with the answer. herdd answers `{}` unless the call comes from a live session herd started, with that session's harness and harness session id, whose manifest has `deliver = "hook"`.

- With `hook: "stop"` it answers at once: the oldest nudge, wake or reply herd approved for the session and has not given yet, if it passes its checks now. It answers nothing when `stop_hook_active` is true and herd's stop hook blocked the session's last stop, so herd never blocks two stops in a row. Claude also sets `stop_hook_active` in a turn herd's waiter woke, and then the stop hook may give one.
- With `hook: "wait"` it waits until herd has a message for the session while it rests, and answers `{}` when a later `wait` of the same session replaces this one.

herdd counts the message as given once it has written the answer; a hook that went before then gets nothing, and herd types the message instead.

#### `layout.tidy`

`layout.tidy` regroups herd's own live planner, worker and reviewer panes into one tab per plan, as `herd layout tidy` describes ([cli.md](cli.md) section 3). Without `apply` it only reads herdr's layout and answers the plan: per workspace, each plan's tabs with the panes they will hold, where each pane comes from and which pane it goes next to, the panes left alone, and the counts `moves` and `renames`. With `apply` the answer adds what was done (`moved`, `renamed`, `closed`) and any `errors`.

A session caller is `refused` (`not_allowed`). While herdr is not connected the answer is `unavailable`, while it settles after a reconnect `precondition` (`herdr_not_settled`), and while it is read-only `refused` (`herdr_readonly`).

#### Editing the profile: `profile.read`, `profile.write` and `profile.set`

These three edit the profile from the board ([profile.md](profile.md) section 4, "Editing from the board"). Anyone but the owner on the web, a `local` shell and a session included, is `refused` (`not_allowed`), and nothing is read or written. `file` is `profile.toml`, `policy.toml`, `rules.toml` or `harness/<name>.toml` for a manifest the profile has; anything else (a path out of `profile/`, a template, `state/`) is `bad_request` with `param` `file`.

`profile.read` answers `{file, files, exists, hash, approved_hash, text, doc, approved_doc, class, pending, kinds}`:

| Field | Meaning |
| --- | --- |
| `files` | the files the board may edit |
| `hash`, `approved_hash` | the live text's `sha256:<hex>` (`absent` when there is no file), and the approved copy's |
| `doc`, `approved_doc` | the live and approved copies as JSON; null when one does not parse |
| `class` | what the live copy is against the approved one: `unchanged`, `free`, `tighten` or `guarded` |
| `pending` | `{content_hash, command}` when the file waits in an `ack`, else null |
| `error` | added when herd would not load the live copy |
| `kinds` | `policy.toml` only: each leveled kind with its compiled `default` and its ceiling `max` |

`profile.write` checks `text` as herd checks the profile when it loads it, at most 256 KiB.

- With `check: true` it writes nothing and answers `{file, base_hash, hash, check: true, ok, errors, changed, class, waits, changes, diff, diff_truncated}`. `errors` are `{file, line, column, key, message, suggestion}` (a TOML error has `line` and `column`). `class` and `waits` say what the new copy does against the approved one, and `diff` is a unified diff from the approved copy.
- `changes` has one entry per change, `{what, waits, loosens}`. `what` are sentences such as `nudge.ci from suggest to auto`; `waits: false` applies at once and `true` waits for your approval. In a file that waits every change waits, since one approval installs the whole file, and `loosens` says which changes would wait on their own.
- Without `check` it needs `base_hash`, the `hash` `profile.read` gave (or `absent`). A file that changed since is `precondition` (`changed`) with `detail.hash`, the hash now, and nothing is written. A copy with an error is `bad_request` (`invalid`) with `param` `text` and `detail.errors`.
- Otherwise herdd writes the file atomically with its mode kept, scans the profile and answers the check's fields with `written` (false when the text was the same), `applied` (true once the approved copy is this text) and `ack`, the `ack` command the change waits in, or null.

A loosening is never applied by a write: it waits in that `ack` like any other change to the profile.

`profile.set` changes one value of a TOML file and writes it as `profile.write` does, keeping the rest of the file, comments included. Like `profile.write`, a write needs `base_hash`.

- `path` is 1 to 8 parts, keys and indexes, such as `["levels", "nudge.ci"]`, `["merge", "queue"]` or `["lane", "docs", "dark", "pr.merge"]` (a `[[lane]]` is named by its `name` or its index). A path that is not a table is `bad_request` with `param` `path`.
- `value` is any JSON value TOML can hold. Leaving it out or `null` removes the key, and `{}` adds an empty table, such as `[reviews]`.
- A path that ends at a lane's name, such as `["lane", "docs"]`, sets that whole `[[lane]]` table. With an object it replaces the lane where it is (the comments above it stay) or adds it at the end of the file, the first `[[lane]]` included, with `name` first; with `null` it removes the lane.
- `sets`, a list of 1 to 16 `{path, value}`, changes several keys as one change instead of `path` and `value`. Each is applied in order, then the result is checked and written once, so one dry run shows them together and a loosening among them files one `ack`. Giving both `path` and `sets`, neither, or an empty `sets` is `bad_request`.
- A missing `policy.toml` or `rules.toml` is started as `schema = 0`.

The answer adds `path` and `text`, the new copy. Its top-level `class`, `waits` and `changes` are the whole file against the approved copy, a change that was already waiting in it included. Two more fields split the owner's change from the rest:

- `yours` is the owner's change alone. When every key it sets has the same value in the live and the approved copy (and no path names a lane by its index), herdd makes the same change on the approved copy and answers what that does, `{class, waits, changes, diff, diff_truncated}`; otherwise it is null and the change waits with the rest of the file.
- `already_waiting`, in the same shape, is what else waits in the file, which this change didn't make, or null when nothing does.

When `yours` doesn't wait and something else does, the write installs the approved copy with only the owner's change in it, as herdd's own install (`policy.tightened` by herdd), and `yours.applied` is true. The top-level `applied` stays false while the rest of the file waits in its `ack`.

#### `web.open` and `web.signout`

`web.open` makes herdd open the browser with a fresh sign-in, and `web.signout` ends every web sign-in (section 11). Both are served on the socket only; `web.signout` from an agent session is `owner_required`.

### Shapes

An item:

```json
{"id":"demo/3b","plan":"demo","key":"3b","title":"Add the widget","done_rule":"pr_merged",
 "state":"draft","repo":"example-org/app","ticket":"ACME-123","branch":"user/acme-123-widget",
 "pr":12,"head_sha":"9f2c1ab","land_sha":null,"verdict":null,"depends_on":["demo/3a"],"startable":false,
 "note_path":"/home/user/notes/plans/Demo/PR 3.md","session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S",
 "updated_at":"2026-11-27T10:15:02.123Z"}
```

`head_sha` is read from the forge facts (the PR's head, else the branch's), not stored on the item; `null` while herd has read neither.

While the approved `policy.toml` has lanes, or the item is forced Lit, an item also has `lane` (left out otherwise): its lane, its light and why.

```json
{"lane":{"name":"docs","light":"dark","why":"lane docs is dark until 2026-11-28T07:00:00.000Z",
         "grant":"c_01JF2Q8Z6T0V9W4K3M7N5P1R2T","until":"2026-11-28T07:00:00.000Z"}}
```

`name` is null for an item in no lane, which is always `lit`. `light` is `lit`, `dim` or `dark`. `grant` and `until` are there only while the lane's light is `dim` or `dark`. An item outside its lane's band is `lit`, and `why` says why (`example-org/app#12 is labelled risk:70, above the 50 lane tasks takes`). `holds` is there only while the item is forced Lit, which is while it has at least one hold; `why` then reads `forced Lit: <reason>` for one hold and `forced Lit: <n> holds` for several. The holds are listed oldest first:

```json
{"lane":{"name":"docs","light":"lit","why":"forced Lit: 2 holds","holds":[
  {"id":"move","source":"move","reason":"moved into lane docs when its repository changed",
   "by":{"kind":"session","id":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2T"},"at":"2026-11-28T05:10:00.000Z"},
  {"id":"force:owner","source":"force","reason":"the worker asked a question",
   "by":{"kind":"owner","id":""},"at":"2026-11-28T05:40:00.000Z"}]}}
```

| Field | Meaning |
| --- | --- |
| `id` | names the hold among the item's holds: `move`, `hard_stop`, `band`, `breaker`, `budget`, `force:` and the caller (`force:owner`, `force:local`, `force:session:<id>`, `force:supervisor`), or `takeover:` and the session taken over (`takeover:<session id>`). A hold made again in the same place keeps its id |
| `source` | what made it: `move` (herd, when a change moved the item into a lane), `hard_stop` (herd, when the item's pull request changed a hard-stop file), `band` (herd, when the item's pull request went past its lane's band), `breaker` (herd, when a breaker tripped on the item), `budget` (herd, when the item spent another whole `[budget] item`), `force` (a `lit.force`) or `takeover` (the owner's `session.take_over` of a session of the item) |
| `reason` | why, as one line |
| `by` | the caller it was made for, `{kind, id}`: for `force` the caller of the `lit.force`, for `move` the caller whose change moved the item (`herdd` for a plan note), for `hard_stop`, `band`, `breaker` and `budget` always `herdd`, for `takeover` the owner or `local` caller who took the session over |
| `at` | when it was made or last replaced |

A session:

```json
{"id":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S","harness":"claude","harness_session":"0b5c…","role":"worker",
 "name":"demo-3b","plan":"demo","item":"demo/3b","state":"live","status":"idle","blocked_kind":null,
 "pane":"w1:p3","where":"Work › Demo","perm":"reviewed","contract_via":"flag",
 "resume":["claude","--resume","0b5c…"]}
```

`sessions.list` adds the board's fields, each left out when absent (or false):

- `blocked_text`: the agent's text, shown as plain text
- `status_at`, `created_at`, `last_milestone_at`
- `last_turn_at`: when someone last gave the session a prompt (its newest change to `working`)
- `model`, `composer_dirty`
- `restored`: the pane holds an agent herd did not start, so herd does not read, type into or close it
- `has_news`: news for the session lies past its cursor; the board offers Wake
- `focusable`: the owner's `pane.focus` of it would pass now
- `unavailable`: why an act on the session would be refused now, by kind: `pane.focus` (for example `lifetime`), `pane.reply` and `session.wake` (`no_composer`), `session.restart` (`no_harness_session` or `no_resume`)
- `adopt_roles`: for a live agent herd did not start, the roles `session.adopt` may give it: those of `planner`, `worker` and `desk` its harness manifest lists
- `delivery`: for a live session herd started, how herd's messages reach it now: `hook` while its harness's hooks take them ([harness.md](harness.md) section 5, "Hooks instead of keystrokes"), else `keys`, typed once the pane rests
- `guard`: the session's guard while it is not `free` (section 8, "Take over and hand back"): `mode` (`guarded` or `held`), `by` (`{kind, id}`, who set it; for `held`, who holds it: the owner, or `herdd` for a session herdr restored outside its sandbox), `since`, and `reason` when the take over gave one. While it is held, `parked` counts the acts herd parked since. A guard herdd cannot read shows as `held`, with `by` and `since` empty.

```json
{"mode":"held","by":{"kind":"owner","id":""},"since":"2026-12-20T09:50:00.000Z",
 "reason":"fixing the config by hand","parked":2}
```

- `judged`: the judge's latest answer about the session, from its newest `session.judged` event ([profile.md](profile.md) section 6, "The judge"): `verdict` (`done`, `continue`, `needs_user` or `blocked`, null without an answer), `reason`, `error` when there was no answer, and `at`. Left out while the judge never answered about it. `reason` is the program's text, shown as plain text.

```json
{"verdict":"blocked","reason":"the tests need a database it can't reach",
 "at":"2026-12-20T10:12:00.000Z"}
```

`sessions.list` also fills `where` (the workspace and tab labels in herdr) and `resume` (the command that resumes it, once the harness session id is known). Other methods may leave these fields out.

A command:

```json
{"id":"c_01JF2QA1B2C3D4E5F6G7H8J9K0","kind":"nudge.ci","class":"act","params":{"session":"s_01JF…"},
 "actor":{"kind":"herdd","id":""},"channel":"internal","cause":"7f3a9c21.b4e10c55.1040",
 "status":"suggested","level":"click","reason":"level click: waiting for the owner",
 "rendered":"CI is failing on this PR. Find out why from the failing checks, fix it and push.",
 "created_at":"2026-11-27T10:14:00.000Z","expires_at":"2026-11-27T18:14:00.000Z","result":null}
```

A `session.start` command shows `harness`, `perm`, `model` and `force` in its params, so the owner sees them before approving.

An act command that is `approved`, or was when it ran, also has `approved_by` (left out otherwise): `"owner"` when you approved it on the board or sent it there yourself, `"herd"` when its level was `auto` and nobody was asked. A command that went back to waiting has none until you approve it.

`cmd.get` also gives `trace` when herd stored one with the command (left out otherwise): the `decide()` trace from when the command was last decided, whether or not that gave it a level, in the shape `policy.show` gives one. It is the decision about this command, so it names the lane of the command's item and the grant that raised it. The lists and the other answers leave it out.

When herd sent a command back to wait right before acting (section 8, "Right before herd acts"), that decision is the stored one, and its trace has a last layer that says so:

```json
{"layer":"sent_back","level":"click","from":"auto","approved_by":"herd",
 "why":"its level fell from auto to click before herd acted: the away window that raised it has ended"}
```

`level` is the level the command has now, `from` the level it was approved at, `approved_by` who had approved it, and `why` the command's `reason`.

### The board

`board.get` gives one row per session or per item, never both.

<details>
<summary>A whole <code>board.get</code> answer</summary>

```json
{"schema":1,"cursor":"b4e10c55:1042","profile":"example","paused":false,"away_until":null,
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
 "unseen":2}
```

</details>

A row goes into the first section whose rule holds:

| Section | Holds |
| --- | --- |
| `needs_you` | what the owner must act on (the `why` table below) |
| `safe_to_close` | a resting worker or reviewer herd started whose item is `done` or `closed`, or a routine that finished |
| `finished` | a live session whose turn ended |
| `working` | a live session that is working |
| `idle` | any other live session |

| `why` in `needs_you` | The row appears when |
| --- | --- |
| `blocked` | a session waits on a permission prompt, or asked a question with `herd ask` |
| `milestone_blocked`, `milestone_ready` | a worker reported `blocked` or `ready` |
| `suggestion` | a command is `suggested`: an act, a record the owner confirms, a loosening, a profile approval |
| `unknown` | a command ended `unknown` and needs a look |
| `perm_unknown` | a session runs in a permission mode its manifest does not map |
| `turn_failed` | herd's Pi extension saw a model call fail where herdr showed a finished turn |
| `breaker` | a breaker tripped on an item: herd handed it back to you ([profile.md](profile.md) section 3, "`[breakers]`") |
| `unread` | a session has had unread news for longer than the profile's limit, and no wake is pending |
| `unconfirmed` | a session was restored without herd's flags, so herd cannot confirm its contract reached it |

A finished turn goes in `finished`, never in `needs_you`.

A `needs_you` row that asks you to decide also has `card`, its decision card (below): a command waiting for your click, or a question a session asked with `herd ask`. Other rows leave it out.

`sections.notices` lists the unseen notices, newest first, at most 50, each with its `text`, subject and `since`; `unseen` counts them all. Notices that already have a row in `needs_you` are left out. Some notices carry what the board needs for a button, and other rows leave these out:

- A card of herd's supervisor also has `supervisor`: `{"decision":"act","command":"herd spawn demo/3c"}`, with `command` only for `act`.
- herd's card that a lane meets the `[grades]` bar also has `promote`: `{"lane":"docs","light":"dark"}`, the light the lane earned. The board shows a button for it that submits `lane.switch` as the owner, with that light until the default end; herd never submits it.
- A notice the board offers a button for also has `notice`: `{"kind":"review","sha":"…"}` when an item had all its `[reviews] rounds` and herd started no reviewer for that head (the board's button submits `review.start` with that `sha` as the owner), and `{"kind":"intake","url":"…"}` for an item made from an issue with no acceptance criteria (the board links the issue and its Start a session).

Marking notices seen moves the owner's `inbox` cursor, which marks every older event seen, so the board never moves it past a `needs_you` row that came from the inbox.

The rest of the board:

- `schema`: the version of the read-only bridge, 1 for now ([cli.md](cli.md) section 6). It goes up only when a field the bridge lists is renamed, removed or changes meaning.
- `orphans`: items whose PR the forge reads as open, with no live or starting worker or reviewer.
- `plans`: each plan with its `state`, a count for every item state, and its startable items.
- `forge`: `ok` (the last read answered), `failed` (it did not; the facts are the last good ones) or `off` (no approved profile, a forge other than GitHub, no `forge.account` or `forge.owners`, or no `gh` on herdd's `PATH`), with `forge_why` saying why when it is not `ok`.
- `away_until`: the end of the live away window, or null.
- `supervisor`: herd's supervisor, left out while it is `off` and none is set up and it decided nothing without the owner in the last day (fields below).
- `backpressure`: review backpressure, left out while the approved `policy.toml` has no `[backpressure]` table (fields below).
- `costs`: the cost ledger rolled up, left out while it is empty and no budget or supervisor is set ([data.md](data.md) section 3, "The cost ledger"; fields below).
- `stale` is always empty.

<details>
<summary>The board's <code>supervisor</code></summary>

```json
{"mode":"on_shift","until":"2026-12-21T05:00:00.000Z","then":"on_call","configured":true,
 "budget_usd":2.0,"max_wakes":40,"max_tells":6,"today":{"wakes":3,"usd":0.0042},
 "tells_hour":1,"quiet_until":null,"stopped":false,"decided":[]}
```

- `mode` is `off`, `on_call` or `on_shift`; `until` is when a switch with an end ends and `then` the mode herd puts it back in, both null without an end.
- `configured` says whether the approved `rules.toml` has a `[supervisor]` (`budget_usd`, `max_wakes` and `max_tells` are null without one).
- `today` counts the wakes and cost of the local day, and `stopped` is true once either reached its limit.
- `tells_hour` counts the cards it put in front of the owner in the last hour, and `quiet_until` is when the fuse lets it wake again, null while it does not hold its wakes.
- `decided` is the "decided without you" list, newest first, at most 50: each command the supervisor filed in the last 24 hours that ran without the owner's click (`approved`, `running`, `done`, `failed` or `unknown`, not approved by the owner), as `{command, kind, at, status, item, session, text, undo, undone, why_not}`.
- `undo` is `{kind, label, params}`, the command the owner files to take it back: `lit.clear` naming the supervisor's hold in full, or `session.start` with `resume` for a worker or planner it closed. It is null when `undone` is true (the hold is gone, or the session's item or plan has a live worker or planner again) or when it can't be undone, and `why_not` then says why.

</details>

<details>
<summary>The board's <code>backpressure</code></summary>

```json
{"waiting":5,"on":true,"queue":[{"item":"demo/3b","pr":"example-org/app#12","why":"ready"}]}
```

- `waiting` is the table's number, and `on` is true while the queue holds at least that many.
- `queue` lists what waits for you, ordered by plan and key: one entry per pull request, with the first item that records it, and one per item with none (`pr` null).
- `why` is `ready` (the item is `ready`), `verdict` (a `draft` with a counted `merge` verdict for its head) or `approved` (the forge reads the pull request as open and ready to merge) ([profile.md](profile.md) section 3, "`[backpressure]`").

</details>

<details>
<summary>The board's <code>costs</code></summary>

Amounts are US dollars, priced with the owner's `[prices]`.

| Field | Meaning |
| --- | --- |
| `today_usd`, `total_usd` | the local day so far, and everything the ledger holds |
| `reading` | false while `[transcripts]` names no folder |
| `lanes` | `lane`, `today_usd`, `total_usd`, `budget_usd` and `warn_usd` (null without a budget), `state` and `unpriced` (the models with tokens today that `[prices]` doesn't name) |
| `total` | the day's total against `[budget] total`: `budget_usd`, `warn_usd` and `state` as a lane's, or null without one; `today_usd` above is what it counts |
| `item_budget_usd` | `[budget] item`, or null |
| `roles`, `plans`, `items` | `role`, `plan`, or `item` with `plan` and `lane`; each with `today_usd` and `total_usd` |
| `models` | `model`, `input`, `output`, `cache_read` and `cache_write` in tokens, and `usd` (null for a model with no price) |
| `uncounted` | the sessions that ran today and herd couldn't read: `session`, `name`, `role`, `harness`, `item`, `lane`, `status` (`missing`, `unreadable`, `unsupported` or `off`) and `why` |
| `uncounted_total` | how many such sessions there are |
| `supervisor` | its spend today as its program reported it, with `budget_usd`, or null ([profile.md](profile.md) section 6); it is in no lane |

A lane's `state` is `ok`, `warn` (at `warn_percent`), `over` (a start of new work there waits) or `unread` (herd hasn't counted the lane today, so its starts wait too). Each item also has `hold_at_usd`, what it will have spent in all when herd holds it next (null without `[budget] item`), and `held`, true while a budget hold stands on it.

herd's own calls are the roles `judge` and `supervisor`, with `own: true` and `unknown_calls`, today's calls whose program reported no cost. They are in `today_usd` and `total_usd` above and in no plan, item or lane.

</details>

### Decision cards

A decision card says what herd asks you, the answers it takes, where the board says more and until when it takes one, as the board's Inbox row shows it:

```json
{"key":"command:c_01JF2QA1…","kind":"approval","title":"Approve session.start for demo/3b?",
 "ask":"level click: waiting for the owner","options":["approve","deny"],"link":"/#cmd/c_01JF2QA1…",
 "expires_at":"2026-11-28T07:24:00.000Z","command":"c_01JF2QA1…","session":null,"item":"demo/3b"}
```

| Field | Meaning |
| --- | --- |
| `key` | `command:<id>` for an approval, `ask:<incident id>` for a question |
| `kind` | `approval`: an act command waits at `click`. `question`: a live session asked with `herd ask` |
| `title` | one short line in herd's own words, made only from herd's ids and names |
| `ask` | what is asked: the question as the agent wrote it, or why the command waits |
| `options` | `approve` and `deny` for an approval, `reply` and `later` for a question |
| `link` | where the board says more: `/#cmd/<id>` or `/#home` |
| `expires_at` | when the command expires, or null |
| `command`, `session`, `item` | what the card is about, or null |

A loosening (an `ack`, a grant, a lane switch), a command at `suggest` and a permission prompt never get a card. You approve a loosening at the board, and answer a permission prompt in its pane.

## 8. Commands

Every write a client asks for is a command: a stored row with a client-made id, a kind and params ([data.md](data.md) section 7). Submitting an id again with the same kind and params returns the stored command, whoever repeats it; anything else is `id_conflict`. What herdd observes on its own (facts, session status, incidents) and the files it generates are not commands.

### A command's life

```mermaid
sequenceDiagram
    participant C as Client
    participant D as herdd
    participant O as Owner on the board
    participant T as Pane, forge or herdr
    C->>D: cmd.submit with id, kind and params
    D->>D: check the params and the caller, weigh the level
    alt checks say no
        D-->>C: refused, with a reason
    else runs at once
        D->>T: the act, for an act kind
        D-->>C: done or failed
    else waits for the owner
        D-->>C: suggested, exit 8
        O->>D: cmd.approve
        D->>D: check and weigh the level again
        D->>T: the act
    end
    C->>D: cmd.get with the id
    D-->>C: the final status
```

A record, a tightening and the owner's own loosening are `done` as soon as they are valid (a few records wait for the owner, as [Record kinds](#record-kinds) lists). An act is weighed against its level: at `auto` it is `approved` and runs, at `click` or `suggest` it is `suggested` and waits for the owner, at `observe` it is stored `observed` and never runs, and at `off` it is `refused`. A loosening from anyone but the owner on the web waits as `suggested` too. Right before herd acts, it weighs the level once more ([Right before herd acts](#right-before-herd-acts)).

```mermaid
stateDiagram-v2
    [*] --> done: a record or a tightening
    [*] --> suggested: waits for the owner
    [*] --> approved: its level runs it
    [*] --> refused: the checks say no
    suggested --> approved: the owner approves
    suggested --> dismissed
    suggested --> expired
    approved --> suggested: its level fell
    approved --> refused: level observe or off
    approved --> running
    running --> done
    running --> failed
    running --> unknown
```

`unknown` means herd can't tell whether the act happened, as when an answer was lost; the board puts it in front of you for a look. The CLI's exit code follows the final status ([section 10](#10-error-codes-and-cli-exit-codes)).

### Submitting

| `cmd.submit` param | Meaning |
| --- | --- |
| `id` | the command id the client made |
| `kind`, `params` | a kind from the tables below, and its params |
| `expires_at` | for `act` and `loosen` kinds except `ack`; default 10 minutes from now. herdd never runs a command after it |
| `wait_ms` | how long to wait for a final status before answering |
| `dry_run` | decide and render, but store and do nothing; the result has `"dry_run":true` |

Every value that reaches an argv or a template is validated first; a bad one is `bad_request`.

| Class | What it changes | Level |
| --- | --- | --- |
| `record` | herd's own tables only | none; runs once valid |
| `act` | something outside herd: a pane, herdr's layout, a worktree, the forge, a process | per kind |
| `tighten` | policy, towards less autonomy | none; runs at once |
| `loosen` | policy, towards more autonomy | none; the owner on the web only |

Four kind names are reserved for features herd does not have: `item.done`, `item.reopen`, `pane.answer` and `merge` (herd's merge is `pr.merge`). Submitting one answers `unsupported` (exit 7) with `detail.kind`. The [limits](../guide/limits.md) guide says what herd leaves out.

### Kind index

Every kind herd runs, with its compiled default level. `policy.toml` changes a level up to the kind's max ([Act kinds](#act-kinds)); a kind with no level runs as soon as its checks pass.

| Kind | Class | What it does | Default level |
| --- | --- | --- | --- |
| [`plan.register`](#record-kinds) | record | makes the calling session a plan's planner | none |
| [`plan.import`](#record-kinds) | record | brings in a whole plan in one go | none |
| [`item.create`](#record-kinds) | record | adds an item to a plan | none |
| [`item.set`](#record-kinds) | record | changes an item's fields or dependencies | none |
| [`item.milestone`](#record-kinds) | record | a worker says `draft`, `blocked`, `unblocked` or `ready` | none |
| [`item.report`](#record-kinds) | record | stores a report on an item | none |
| [`item.verdict`](#record-kinds) | record | a reviewer's or planner's `merge` or `fix` | none |
| [`item.close`](#record-kinds) | record | closes an item herd will never finish | none |
| [`message.post`](#record-kinds) | record | leaves a message for a session | none |
| [`session.finish`](#record-kinds) | record | a session without an item says it is finished | none |
| [`facts.refresh`](#record-kinds) | record | asks the forge and git to read again | none |
| [`session.start`](#sessionstart) | act | starts a planner, worker, reviewer, desk or routine | `click` |
| [`dispatch.next`](#dispatchnext) | act | starts a ready item's worker | `suggest` |
| [`pr_session.start`](#pr_sessionstart) | act | starts a session on a PR, for CI, a conflict, comments or a review | `click` |
| [`review.start`](#reviewstart) | act | starts a reviewer for a ready item's head | `suggest` |
| [`pr.merge`](#prmerge) | act | merges an item's PR, or adds it to the merge queue | `click` |
| [`session.restart`](#sessionrestart) | act | starts a resting session again in a new pane | `suggest` |
| [`session.close`](#sessionclose) | act | closes a live session | `click` |
| [`close.done`](#closedone) | act | herd's own close of a finished session | `suggest` |
| [`worktree.remove`](#worktreeremove) | act | removes an ended session's worktree, after keeping a rescue | `suggest` |
| [`nudge.ci`, `nudge.conflict`, `nudge.comments`, `nudge.continue`, `nudge.report`](#nudges) | act | gives a session one of the profile's nudges | `suggest` |
| [`session.wake`](#sessionwake) | act | points a resting session at its unread news | `click` |
| [`pane.reply`](#panereply) | act | gives a session the owner's own words | none |
| [`pane.focus`, `pane.move`, `pane.swap`, `pane.resize`](#pane-kinds) | act | focus or arrange herdr panes | none |
| [`rule.exec`](#ruleexec) | act | runs a command rule's program | none |
| [`policy.pause`](#policypause-and-policyresume) | tighten | pauses herd | none |
| [`grant.revoke`](#grantcreate-and-grantrevoke) | tighten | ends grants | none |
| [`lit.force`](#litforce-and-litclear) | tighten | holds an item Lit | none |
| [`lane.skip`](#laneswitch-and-laneskip) | tighten | skips a lane's next scheduled opening | none |
| [`session.take_over`](#take-over-and-hand-back) | tighten | the owner holds a session | none |
| [`policy.resume`](#policypause-and-policyresume) | loosen | resumes herd | none |
| [`grant.create`](#grantcreate-and-grantrevoke) | loosen | raises act kinds for a while | none |
| [`lit.clear`](#litforce-and-litclear) | loosen | lifts an item's holds | none |
| [`lane.switch`](#laneswitch-and-laneskip) | loosen | sets the lights of lanes | none |
| [`session.hand_back`](#take-over-and-hand-back) | loosen | hands a held session back | none |
| [`session.guard`](#take-over-and-hand-back) | loosen | sets a session `free` or `guarded` | none |
| [`session.adopt`](#sessionadopt) | loosen | makes an agent herd did not start a planner, worker or desk, in place | none |
| [`supervisor.mode`](#supervisormode) | loosen | switches herd's supervisor | none |
| [`ack`](#ack) | loosen | approves the profile files that wait | none |

### Record kinds

| Kind | Params |
| --- | --- |
| `plan.register` | `plan`; optional `title`, `create`, `name`, `harness_session` |
| `plan.import` | `plan` (`id`, `title`, `source_kind`, `source_ref`), `items[]`, `sessions[]`, `reports[]`; optional `unmapped[]`, `overwrite` |
| `item.create` | `plan`, `key`; optional `title`, `kind` (`pr`, `direct`, `research`, `task`) or `done_rule`, `repo`, `depends_on[]`, `note_path`, `harness`, `perm`, `model` |
| `item.set` | `item`, or `note` and `key`; `set` (any of `title`, `repo`, `ticket`, `branch`, `pr`, `commit`, `harness`, `perm`, `model`, or another key); optional `deps_add[]`, `deps_remove[]`, `create` |
| `item.milestone` | `milestone` (`draft`, `blocked`, `unblocked`, `ready`); optional `item`, `text`, `commit`, `force` with `reason` |
| `item.report` | `body`; optional `item` |
| `item.verdict` | `item`, `verdict` (`merge` or `fix`), `sha`; optional `note`, `evidence` |
| `item.close` | `item`; optional `reason` (one line) |
| `message.post` | `to`, `text` |
| `session.finish` | optional `text`, `body` |
| `facts.refresh` | `plan` or `item` |

Where `item` is optional, it defaults to the caller's item. Some records wait for the owner: `plan.register` over a live planner, `plan.import` with `overwrite`, `item.milestone` with `force`, and `item.verdict` from a `local` caller.

- `plan.register` makes the calling session the plan's planner; `create` makes the plan first. From a `local` caller whose `ctx.pane` holds a live agent herd did not start, herdd also files that agent's `session.adopt` as the plan's planner, as the same caller, so it waits for the owner. What came of it is the registration's `result.adopt`: `{command, status}`, or `{error: {code, message, reason}}` when the adoption was refused. A registration sent again files nothing more.
- `plan.import` brings in a whole plan in one go. Items have `key`, `state` and optional `title`, `blocked_from`, `repo`, `ticket`, `branch`, `pr_number`, `note_path`, `started_at`, `updated_at` and `extra`. Sessions have `role` (`planner` or `worker`), `item`, `name` and `harness_session`. Reports have `item`, `body` and `created_at`. `unmapped` lists, one line each, what could not be mapped.
- `item.create`: `kind` picks the done rule. Only a `pr` item (`pr_merged`) reaches `done` on its own; without a kind the rule is `manual`.
- `item.set` with `note` and `key` names an item by its plan note; `create` then makes the item if the note lies under a plan source. `commit` names the landed commit of a direct item. When a new `repo` lands the item in a lane it was not in and the caller is not the owner on the web, herd puts a hold of source `move` on the item in the same transaction, which forces it Lit, and `result.forced_lit` holds the reason of the move ([profile.md](profile.md) section 3, "Lanes"). It replaces the hold of an earlier move and no other hold. A plan note that changes an item's `repo` is held the same way, and so is a `plan.import` with `overwrite` that anyone but the owner on the web filed: its waiting command's `reason` names each new `repo` and the lane it lands the item in, and once approved its `result.forced_lit` lists the items it forced Lit as `{key, reason}`.
- `item.verdict` comes from a reviewer started for the item, the plan's planner or the owner, and not on a `done` or `closed` item. It counts only while `sha` is the item's head, or a prefix of it at least 7 characters long. A counted `fix` moves `ready` back to `draft`; one that does not count is recorded with `counted: false` and changes nothing. The result is `{counted, head}`.
- `evidence` is the verdict's table, at most 64 rows of `{criterion, proof, result}`: `criterion` and `proof` are one line each (at most 1000 and 2000 characters), `result` is `pass` or `fail`. A reviewer's `merge` holds only when `evidence` has a row for every "Done when" bullet of the item's note (read when the verdict comes) and no row fails; without a note, or a note without "Done when", it needs one row. A passing row's `proof` must also cite only what is in the tree at `sha`: a file and line (`tests/cart.rs:40`), or a test by name in backticks; herd reads them from git at that commit ([agents.md](../guide/agents.md#evidence-for-a-verdict)). Otherwise herd records `fix`, and the result adds `verdict: "fix"` and `downgraded`, why. The event keeps the verdict given in `given`. The owner's and the planner's verdicts are taken as given.
- `item.close` closes an item herd will never finish ([data.md](data.md) section 4, "Closing an item"). Only the owner on the web and a `local` caller may send it; a session, its plan's planner included, is `refused` (`not_allowed`). Like the other records it has no level: it runs at once, also while herd is paused. A `done` item is `precondition` (`state`). An item with a `starting` or `live` session, or with a start of it `approved` or `running`, is `precondition` (`live_session`), with `detail.sessions` (the sessions) or `detail.commands` (the starts) and, for a session, `next`: `herd close <session>`. Otherwise the item goes to `closed` with `item.state`, whose `why` is `reason`, or `closed by hand` without one. The result is `{from, dependants}`: the state it left, and the items that depend on it and are neither `done` nor `closed`. An item that is closed already stays as it is: the result is `{already: true, dependants}` and nothing is appended.
- `message.post` leaves a message for a session; herd never types it into a pane. `to` is a session, an item (its live worker) or a plan (its planner). `text` is at most 8 KiB. A session may post only within its own plan, the owner and herdd anywhere (herdd posts the owner's comments on an artifact, "Reads for the board"), and a `local` caller nowhere (`refused`, `not_allowed`). Of the sessions, only the plan's planner may post to a reviewer; any other is `refused` with the reason `not_allowed: a reviewer gets messages only from its plan's planner and the owner`. The target must be a live session herd started; an item with no worker or a plan with no planner is `precondition` (`no_worker`, `no_planner`).
- `session.finish` says a session without an item, such as a routine, is finished; `body` is stored as its report.
- `facts.refresh` asks the sources to read again, at most once per subject per freshness limit.

### Act kinds

| Kind | Who may submit | Default | Max |
| --- | --- | --- | --- |
| `session.start` | owner; `local`; a planner, for its plan; a rule, for a routine | `click` | `auto`, for some callers |
| `dispatch.next` | herdd, owner on the web, the supervisor on shift | `suggest` | `auto` |
| `pr_session.start` | owner; `local`; a planner, for a PR of any plan; a rule | `click` | `auto` |
| `session.restart` | herdd, owner, `local`, the supervisor on shift | `suggest` | `auto` |
| `session.close` | owner; `local`; a planner, for its plan; herdd on `session.over_time`; the supervisor on shift | `click` | `auto` |
| `close.done` | herdd, owner | `suggest` | `auto` |
| `worktree.remove` | herdd, owner | `suggest` | `auto` |
| `nudge.ci`, `nudge.conflict`, `nudge.comments`, `nudge.continue`, `nudge.report` | herdd, owner; `nudge.ci` and `nudge.continue` also the supervisor on shift | `suggest` | `auto` |
| `session.wake` | herdd, owner on the web | `click` | `auto` |
| `pr.merge` | herdd, owner, `local` | `click` | `auto`, for herdd's own |
| `review.start` | herdd, owner on the web | `suggest` | `auto` |
| `pane.reply` | owner on the web | none | |
| `pane.focus` | owner, `local` | none | |
| `pane.move`, `pane.swap`, `pane.resize` | owner on the web | none | |
| `rule.exec` | its own rule | none | |

The default levels are compiled in, and `policy.toml` changes them up to the max ([profile.md](profile.md) section 3). A kind with no level runs as soon as its checks pass. A kind's checks run again when it is approved and when herdd records that it is about to act, together with pause, deny-lists, caps and expiry.

#### Rules for every act

- A worker, reviewer or routine cannot submit `session.start`, `session.close` or `pr_session.start` (`refused`, `not_allowed`).
- From anyone but the owner on the web, a `harness` the role does not allow in `[roles]`, a `perm` above the role's, or a role the manifest does not list is `refused` (`not_allowed`).
- The kinds that type into a pane (`nudge.*`, `session.wake`, `pane.reply`) are `refused` (`no_composer`) for a harness version that has no tested composer pattern.
- Wherever a kind takes `session`, the value may be a herd session id, a herdr agent name or a pane id ([cli.md](cli.md) section 1). herdd resolves it once, before the kind runs, and stores the resolved id. A name finds only a `live` or `lost` session herd started and bound itself; a pane finds only a `live` session herd bound whose binding is current, which means herdr is past its reconnect grace or the binding is of this herdr lifetime ([data.md](data.md) section 5). Anything else is `not_found`, and two matches are `precondition` (`ambiguous`). An id finds its row, and the kind's own checks then refuse a session herd did not start.

#### Right before herd acts

Right before herd acts, herdd also decides the command's level again, and who approved the command counts (`approved_by`, section 7, "Shapes"). This is one rule for every act kind:

| The level now | You approved it | herd approved it by itself at `auto` |
| --- | --- | --- |
| `auto` | runs | runs |
| `click` | runs | goes back to `suggested` at `click`, with an approve button |
| `suggest` | goes back to `suggested` at `suggest` | goes back to `suggested` at `suggest` |
| `observe`, `off` | `refused` (`level_observe`, `level_off`) | `refused` |

So a command that herd let run by itself never acts after its level has fallen: not when the away window or the lane's switch that raised it ended or was revoked, not when its item was forced Lit, not when `policy.toml` lowered the kind or took `max_workers` out, and not when herd can no longer match the approved `policy.toml` to an approval of yours. It waits for your click instead. Its `reason` says what happened, for example `its level fell from auto to click before herd acted: the switch of lane docs has ended`, the stored level and trace are those of this decision, and `approved_by` is gone. herd approves no stored command a second time, so it stays there until you approve or dismiss it, or it expires. A command you approved is your decision and runs at `click`. Your own request on the board runs at every level but `off`. Pause sends every approved command back with reason `paused` and leaves its stored level as it was.

An `approved` command with no `approved_by` counts as herd's own: at `click` it waits for you. When its level did not fall (it was approved at `click`), the reason is `herd has no record of who approved this, so it waits for you`.

#### session.start

Params: `role`; optional `plan`, `item`, `harness`, `perm`, `model`, `resume` (a harness session id), `repo` and `force`; for a `routine`, also `prompt` (a profile prompt template) and `cwd`. `workspace` and `focus` are accepted and ignored: the profile places the pane.

The max is `auto` for a planner's start, and for a `local` caller's when `policy.toml` sets `[local] start = "auto"`; for anyone else but the owner on the web it is `click`. While backpressure is on, a start of a `todo` item in a dim or dark lane stops at `suggest`, with a `cap` line in the trace ([profile.md](profile.md) section 3, "`[backpressure]`"). Once a lane's sessions spent its `[budget]` for the day, a start of a `todo` item in that lane stops at `suggest` too, in any light, with a `cap` line that has `lane`, `budget_usd` and `spent_usd` ([profile.md](profile.md) section 3, "`[budget]`"). Once herd counted `[budget] total` for the day, a start of a `todo` item in any lane or none stops there as well, with a `cap` line that has `total: true`. A start runs the duplicate-work preflight of [data.md](data.md) section 4. One that meets Claude's folder-trust dialog ends `failed` with reason `trust`, for the owner to answer.

A start for an item whose lane is dim or dark runs a harness with `sandbox_args` inside its own sandbox, and any other harness inside `srt`, with a token in the pane's environment ([profile.md](profile.md) section 5, "Sandbox"). Its `steps` say so with `{"sandbox": {"lane": "docs", "light": "dim"}}`. A lane that says `sandbox = false` starts as a lit one does. A start of a session whose last start ran in a sandbox runs in it again, with that start's lane and light and `"kept": true`, unless the owner took the session over since. When herd can't make the settings, find `srt` or read the token, the start ends `failed` with reason `sandbox` and a notice that says what is missing, before any pane is made. When the pane ran the harness outside srt, herd closes the pane and the start ends `failed` with reason `sandbox` too. A lit start's arguments and steps are as they were. A narrower network list that reaches running srt sessions raises a notice of kind `sandbox`.

A worker whose profile sets `git.create = "herd"`, and any harness that starts in the worktree, gets a worktree from `wt new`. The branch is the item's `branch`, else `[git].branch_template` rendered with `{user}`, `{ticket}`, `{ticket_lower}`, `{slug}`, `{key}` and `{plan}`, and is recorded on the item. If that fails, the start ends `failed` (`worktree`) with a notice. herd asks herdr before it makes a worktree: when herdr isn't connected, or doesn't answer a `ping`, the start ends `failed` (`herdr_unavailable`), no worktree is made and no branch is recorded. When herdr goes away after it answered, the start ends the same way with the worktree made and the branch recorded, and the item's next start uses both ([data.md](data.md) section 4, "Starting"). Planners and desks start in `worker_cwd`.

A start of any role that loses herdr before its `agent.start` is sent ends `failed` (`herdr_unavailable`).

<details>
<summary>How herd tells that herdr went away during a start</summary>

herd decides that in one place: whenever a request or a check of the start comes to nothing before `agent.start` is sent, it asks whether herdr went away. herdd's connection to herdr answers: herdr went away when herdd holds it for not connected, or for connected anew (a restart). herdd may learn that a moment after the start's request failed, so herd has herdd read herdr again and waits until herdd has lost herdr or connected anew (it went away), or has read it twice more over the connection it had (it is there). Then, if herdr went away, the start ends `herdr_unavailable`, whichever of these it was at:

- reading herdr's layout or asking for the pane (`workspace.create`, `tab.create`, `pane.split`), whether herd could not connect or the request got no answer;
- waiting for the shell of the pane it made (2 seconds);
- checking, right before `agent.start`, that the pane is still the one herd made and holds no agent;
- asking again after herdr refused the `agent.start` as `agent_pane_busy`, which starts nothing. herd sends a second `agent.start` only after herdr has said the pane is still herd's and holds no agent; with herdr there and that question unanswered, the refusal stands.

Two endings count as herdr being away without that question, because nothing reached herdr: a `ping` that got no answer (only a start that makes a worktree asks it), and a request that could not connect to herdr, the `agent.start` included, which was never sent. Such a start ends `herdr_unavailable` even while herdd holds herdr connected. No agent was started. A pane made before herdr went away is named in the result's `steps`, and herd sends nothing more to it. A request for the pane that got no answer may have made a pane herd doesn't know of, and herd leaves that one alone too.

When herdr is there, and the request reached it, the start ends with its own reason: `herdr_error` when herdr refused the request for the pane or left the last check unanswered, `pane_lost` when the pane isn't the one herd made or holds an agent herd didn't start, `no_shell` when no shell came up, and `unknown` when herdr took the request for the pane (herd's reading of herdr's layout before it included) and never answered it. An `agent.start` that herdr took and never answered always ends the start `unknown`.

herd waits up to 7 seconds for herdd's answer; normally it comes in a moment. If herdd has neither lost herdr nor read it twice more by then, herdr counts as there.

</details>

#### dispatch.next

Params: `item` (as `plan/key`); optional `harness`, `perm`, `model` and `why`. It starts the item's worker: once its checks pass it is a `session.start` with role `worker` for that item, with the same harness and permission rules, deny list, worktree, layout and first prompt, and the stored command shows the `harness`, `perm` and `model` it will start with.

herdd files one when an item becomes ready, but only while the approved `policy.toml` has a `[dispatch]` table ([profile.md](profile.md) section 3, `[dispatch]`). It sets `why` to one line about what made the item ready ("3a merged; 3b can start") and names the harness, permission mode and model the item records, if any. A `session.start` doesn't read what the item records: it uses its own params, else the role's defaults. You can send it yourself on the board, with or without the table. From anyone else it is `refused` (`not_allowed`): a planner starts workers with `session.start`.

Its level has two ceilings of its own, each with its own `cap` line in the trace. Above `click` it runs by itself only while the approved `policy.toml` has a `[dispatch]` table that sets `max_workers` to 1 or more; with the table and no `max_workers` herdd files cards. And above `click` it runs by itself only when a merge herd watched led to it: herd saw the pull request of an item the item depends on open and then merged, that was the last of the item's dependencies to become `done`, and the item and its dependencies haven't changed since. It also needs an item herd has no answer about yet: no earlier `dispatch.next` of it that you dismissed, that ran, or that was refused for good ([data.md](data.md) section 4). Otherwise `decide()` stops it at `click`, and the trace says so. Your own request on the board is capped by neither. Backpressure is a third ceiling, at `suggest`, for an item in a dim or dark lane ([profile.md](profile.md) section 3, "`[backpressure]`"); it doesn't cap your own request either, and a card it held is filed again by itself once the queue drains. A lane's `[budget]` is a fourth, at `suggest`, for an item in a lane that spent its budget today, whatever its light; it lifts at local midnight, doesn't cap your own request, and a card it held is filed again by itself then. `[budget] total` is a fifth, the same for an item in any lane or none once everything herd counts spent the total today.

Before the start's own checks, it answers `precondition` with one of these reasons:

| Reason | When |
| --- | --- |
| `state` | the item isn't `todo` |
| `plan_archived` | the item's plan isn't active |
| `deps` | an item it depends on isn't `done`, or its note names a dependency herd can't see done: a key no item has yet, one herd made no edge for (it would close a cycle), or one given in words |
| `thin` | the item came from an issue that lists no acceptance criteria (`extra.intake_thin`, [data.md](data.md) sections 10b and 10c). Filling in the issue clears it; you can still start the item with `herd spawn` |
| `worker_exists` | a worker for the item is `starting` or `live` |
| `start_waiting` | a `session.start` for the item waits for you, is approved or runs, or another `dispatch.next` for it is approved or runs |
| `start_unknown` | the last `session.start` or `dispatch.next` of the item that ran ended `unknown`: an agent may be in its pane. A later start of the item that runs to an end clears it |
| `cap` | a `[dispatch]` limit is reached |
| `herdr_down` | herdr isn't connected, so a start could only fail. Checked after the rows above, for herdd's command and for yours |

These run again when the command is approved and right before herd acts, so of two starts for one item the second is refused, whoever asked first. One that is past a limit when it would run goes back to waiting (reason `cap`) instead of failing, and herdd files it again when there is room, also after it expired there. An approval that meets `herdr_down` changes nothing: the card stays `suggested`. Right before herd acts, `herdr_down` ends the command `refused`.

herdd files none while herdr isn't connected, and files what became ready when herdr is back ([data.md](data.md) section 4). A `dispatch.next` that was `refused` with `herdr_down`, or whose start ended `failed` with `herdr_unavailable` (herdr went away before the start's `agent.start`, so no agent was started; `session.start` above), is no answer about its item: herdd files the item again. A worktree that start had made is used by the item's next start, which is not refused `worktree_exists` for it, also when another outage came in between ([data.md](data.md) section 4, "Starting").

herdd withdraws a waiting `dispatch.next` that it filed when its item is no longer ready (`dismissed`, reason `not_ready`), when the `[dispatch]` table is gone from the approved `policy.toml` (`dispatch_off`), and, to file it again, when what it would do has changed (`superseded`): a card herd may now run itself, or one that waited to run by itself and may not any more (`max_workers` is gone, or its level fell). One that herd had approved and was about to run when its level fell needs no withdrawing: it went back as a card itself ("Right before herd acts" above), and herdd leaves that card alone like any other.

When one that herdd filed is `refused` or ends `failed`, herdd raises a notice about the item (`notice.raised`, `kind: "dispatch"`) with the reason. It raises none when the command was refused only for its level (`level_off`, or `level_observe` right before herd acts), when the item was only not ready any more, or when herdr wasn't connected (`herdr_down`, `herdr_unavailable`). It is the one notice of that start: when the start has something of its own to say about its session (no worktree or no pane was made, the pane isn't herd's any more, the first prompt wasn't typed), this notice ends with it and names the session as well as the item. One that ends `unknown` gets the notice every `unknown` act gets.

#### pr_session.start

Params: `repo`, `pr`, `task` (`ci`, `conflict`, `comments` or `review`); optional `harness`, `perm`, `model`, and `workspace`, which is accepted and ignored as for `session.start`. Task `review` starts a reviewer, the others a worker, in a worktree that `wt open` makes on the PR's branch. `[local] start` does not apply. Without an approved profile it is `precondition` (`no_profile`).

The repository's owner must be in `[forge].owners` (`refused`, `invalid`). herdd reads the PR first when its fact is missing or old; with no fact the answer is `precondition` (`facts_stale`), and for a PR that is not open `precondition` (`state`). The item that tracks the PR is used, else herdd makes `adhoc/<repository name>-<n>`, with the PR's title as its title and the PR in `extra.pr_ref` (`example-org/app#7`): whoever opened the PR wrote that title, so an agent's `{item_title}` names the PR in herd's words instead (profile.md section 5). A live session of the same role on that item is `precondition` (`worker_exists`). The first prompt is `prompts/pr-<task>.md` (`prompts/reviewer.md` for a review), with `{worktree}` filled in just before it is typed.

#### pr.merge

Params: `item` (as `plan/key`); optional `sha`. It merges the item's pull request, or adds it to the merge queue, as `[merge]` in the approved `policy.toml` says for its repository ([profile.md](profile.md) section 3, "`[merge]`"), on the head the item's ready gate passed. The stored command shows that head in full as `sha`. A `sha` you give must be that head, or a prefix of it at least 7 characters long.

herdd, the owner and a `local` caller may send it; a session or a rule is `refused` (`not_allowed`). herdd files one for each head that passes the gate in a repository `[merge]` names (on the queue path, once the PR is approved), and withdraws its card when the item isn't ready at that head any more (`dismissed`, `not_ready`), or when a breaker, a band or a `lit.force` holds the item (`dismissed`, `held`). Once the owner lifts that hold, herdd files the same head again. Its level has three ceilings of its own, each with its own `cap` line in the trace: above `click` it runs by itself only when herdd filed it, only while no hard stop is in play on the PR (a file it changes matches `[hard_stops]`, or herd hasn't read all its files), and only while the owner holds no session of the item (a `takeover` hold; the line has `taken_over`, the hold's reason). Your own request on the board is capped by none of them.

herdd reads the PR from the forge before it checks. Then it answers `precondition` with one of these reasons:

| Reason | When |
| --- | --- |
| `done_rule`, `state`, `pr` | the item isn't a `pr` item, isn't `ready`, or records no PR |
| `held` | a breaker, a band or a `lit.force` holds the item, or a hold herd doesn't know: no one's merge runs until the owner lifts it. The message names each such hold and the `herd item lit` that lifts it |
| `merge_off` | `[merge]` doesn't name the PR's repository |
| `gate` | the ready gate hasn't passed a head since the item last changed state (a forced `ready` passes none) |
| `sha` | `sha` isn't the head the gate passed |
| `facts_stale` | herd hasn't read the PR |
| `state`, `draft` | the PR isn't open, or is a draft |
| `head_moved` | the PR's head isn't the one the gate passed |
| `checks` | GitHub hasn't reported checks on the head, or they aren't green |
| `threads`, `changes_requested` | a review thread counts, or a change was requested |
| `not_approved` | on the queue path, the PR isn't approved |

These run again when it is approved and right before herd acts. Then herd reads the PR from GitHub once more and checks the same on that answer, and only then writes: `enqueuePullRequest` or `mergePullRequest`, each with `expectedHeadOid` set to the head, so GitHub refuses too when the head moved in between. The result is `{act, head}` with `queued` and `position` on the queue path (`already` when the PR was in the queue), or `merged`, `method` and `merge_sha` on the direct one. It ends `failed` with one of the reasons above when GitHub's answer disagrees, `no_queue` when the base has no merge queue, `method` when the repository allows several methods and GitHub names none of them as the default, and `forge` when GitHub refused the write or couldn't be read. A write whose answer was lost ends `unknown` and is not retried.

#### review.start

Params: `item` (as `plan/key`), `sha`. It starts a reviewer for the item's pull request at `sha`, the head the item's ready gate passed: once its checks pass it is a `pr_session.start` with task `review` on the PR the item records, with the same checks, worktree, harness (`[roles.reviewer]`), first prompt and layout. `sha` is that head in full, or a prefix of it at least 7 characters long.

herdd files one for each head of a `ready` item that has no verdict yet, but only while the approved `policy.toml` has a `[reviews]` table and `review.start` isn't `off` ([profile.md](profile.md) section 3, "`[reviews]`"). You can send it yourself on the board. From anyone else it is `refused` (`not_allowed`): a planner or a shell starts a reviewer with `pr_session.start`.

Before the start's own checks, it answers `precondition` with one of these reasons:

| Reason | When |
| --- | --- |
| `done_rule`, `state`, `pr` | the item isn't a `pr` item, isn't `ready`, or records no PR |
| `held` | a breaker, a band or a `lit.force` holds the item, or a hold herd doesn't know: no one's merge runs until the owner lifts it. The message names each such hold and the `herd item lit` that lifts it |
| `gate` | the ready gate hasn't passed a head since the item last changed state |
| `head_moved` | herd reads the PR at another head than the one the gate passed |
| `reviewed` | a verdict for that head was given |
| `sha` | `sha` isn't the head the gate passed |
| `reviewer_busy` | a reviewer of the item is `starting`, or `live` and not resting |
| `herdr_down` | herdr isn't connected |
| `item` | another item tracks the PR |

A reviewer of the item that rests (an earlier round's, its verdict given) doesn't count as `worker_exists` here, as it does for `pr_session.start`: the new reviewer starts beside it. These run again when the command is approved and right before herd acts. When herdd filed the command, `item` and what the start's own checks refuse are stored, so herdd's rule sees the answer and files no other for that head.

herdd withdraws a waiting `review.start` that it filed when its head isn't due any more (`dismissed`, reason `not_due`): the item left `ready`, the PR moved to another head, or a verdict for that head came. It withdraws them all when the `[reviews]` table is gone from the approved `policy.toml` or `review.start` is `off` (`reviews_off`). When one that herdd filed is `refused` for another reason than its level, herdd raises a notice about the item (`notice.raised`, `kind: "review"`) with the reason.

#### session.restart

Param: `session`. Closes the pane of a resting session herd bound and starts the same session again in a new pane, with the harness's resume arguments and no prompt; a `lost` session is only started. A working session is `precondition` (`busy`), one whose pane holds an agent herd did not start `precondition` (`in_use`), and one with no harness session id `precondition` (`no_harness_session`). The one exception to `in_use` is a session herd holds because herdr restored it outside its sandbox ("Take over and hand back" below): herd closes that pane without typing, starts the session in the permission mode it last started it in, and ends its hold. A session that last started in a sandbox starts in it again ("`session.start`" above). If the new start fails, the session ends `lost` and a notice gives the resume line to run by hand.

#### session.close

Params: `session`; optional `force`, to close the pane without waiting for the agent to exit. The session must be live.

#### close.done

Param: `session`. herd's own close of a finished session, which herdd files under `[cleanup]` ([profile.md](profile.md) section 3). It closes the pane as `session.close` does without `force`. The session must be live, a worker or reviewer herd started, resting, with its item `done` or `closed`; otherwise `precondition` (`not_done`).

#### worktree.remove

Param: `session`. Removes the worktree of a session that has ended, with `wt rm PATH --json`, which never deletes the branch. herdd files it under `[cleanup]` only for a session a `close.done` closed.

| Answer | When |
| --- | --- |
| `precondition` (`state`) | the session is live or starting |
| `precondition` (`no_worktree`) | the session has no worktree |
| `refused` (`outside_root`) | the worktree is outside `[paths].worktrees_root` |

herd reads the worktree's row from `wt ls NAME --json --offline`, and keeps the worktree for the first of these that holds, each a `precondition` with that reason: `live_agent`, `unknown`, `gone`, `in_use`, `dirty`, `open_pr`, `after_merge`, `unpushed`, `not_merged` (profile.md section 3, "`[cleanup]`", says what each means). `gone`, `dirty`, `after_merge`, `unpushed` and `not_merged` are stored, so herdd files no second one for the session; the others are not.

Before `wt rm`, herd keeps a rescue of the worktree (profile.md section 3, "Rescues"): a ref `refs/herd/rescue/<item>/<head>` and a copy of its ignored files under `state/rescue/`. The result is `{session, path, branch, removed, rescue}`, with `rescue` `{ref, head, dir, copied, left_out}` (null when only `wt`'s registration was left).

- When herd can't keep the rescue, it removes nothing: the command ends `failed` (`rescue`) and a `cleanup` notice says why.
- When the rescue left out anything but what a build makes again (`left_out` above 0), a `cleanup` notice says so and names its `left-out.txt`.
- When `wt rm` keeps the worktree after all, the command ends `failed` (`wt`) with `wt`'s answer (its code, message and, in brackets, the hint that says what to do), and a `cleanup` notice says so.

#### Nudges

A nudge gives one of the profile's templates to a session: through the typing gate, or through the session's hooks when its harness takes messages that way ([harness.md](harness.md) section 5). Params: `session`; optional `incident`, which must be open and about the session's item (`precondition`, `incident`).

| Kind | Template | herdd files one for an open |
| --- | --- | --- |
| `nudge.continue` | `nudges/continue.txt` | `session.idle_stuck` |
| `nudge.report` | `nudges/report.txt` | `report.missing` |
| `nudge.ci` | `nudges/ci.txt` | `pr.ci_failed` |
| `nudge.conflict` | `nudges/conflict.txt` | `pr.conflict` or `pr.behind` |
| `nudge.comments` | `nudges/comments.txt` | `pr.threads` or `pr.changes_requested` |

With a judge in `rules.toml`, herdd asks it before it files `nudge.continue`, and files the nudge only when the judge answers `continue` or gives no answer ([profile.md](profile.md) section 6, "The judge"). herdd never asks it about a session the owner holds: it files the nudge as without a judge, and herd parks it.

The PR nudges go to the item's worker, need an item with a PR (`precondition`, `no_pr`), and check the repository against `[deny]` (`refused`, `deny_list`); herdd files none for an incident that opened before the worker started, and none for an item a breaker or its `[budget] item` holds ([profile.md](profile.md) section 3, "`[breakers]`" and "`[budget]`"). A nudge never passes an open `blocked`, not even a `herd ask` question. `[caps]` limits nudges per kind and session (`refused`, `cap`). `nudge.comments`, and `pr_session.start` with task `comments`, stay at `click` on a public repository unless the profile sets `review.public_auto`.

#### session.wake

Param: `session`. Gives one fixed pointer line (`nudges/pointer.txt`) to a resting session that has unread news, typed or through its hooks as a nudge is; with none it is `precondition` (`already_read`). herdd files one when a resting session's news is older than `watch.wake_grace_s`, once per batch of news, so a session that does not read gets one pointer, not one per turn. `[caps]` counts the wakes given per session, typed or through hooks (`refused`, `cap`). A wake whose news was read in the meantime is withdrawn, or ends `done` with `result.already_read`. A wake may pass an open `herd ask` question.

#### pane.reply

Params: `session`, `text`: the owner's own words, at most 4 KiB. Only the owner on the web may send one. The reply goes through the typing gate, or through the session's hooks as a nudge does unless it starts with `/`, and waits, `approved`, while the session works or the pane is busy, until it expires. It may pass an open `blocked` only when that is a `herd ask` question; if the owner answers the question in the pane instead, the replies not yet typed are withdrawn (`dismissed`, `answered`). For Codex, text ending in a `$word` or `@word` token is `refused` (`sigil_token`). The result is `{session, typed}`, and `hook` (`stop` or `wait`) when a hook carried it; a nudge's and a wake's results are the same.

#### Pane kinds

`pane.focus` takes `session` or `pane` (a herdr pane id) and focuses it, sending it nothing else. For herd's own session herdd first checks that the pane still holds the agent herd started (`failed`, `stale_binding` or `no_agent`). A pane herd did not start may be focused only by the owner or a `local` caller. The result is `{pane, focused}`.

The board's Map arranges herdr panes, herd's own or not, with three kinds only the owner on the web may send. They run at once unless herd is paused:

| Kind | Params | Result |
| --- | --- | --- |
| `pane.move` | `pane`, `tab`, `split` (`right` or `down`); optional `target` (a pane of `tab`), `ratio` (0.1 to 0.9) | `{pane, tab, changed}` |
| `pane.swap` | `pane`, `target`: two panes of one tab | `{pane, target, changed}` |
| `pane.resize` | `pane`, `direction` (`left`, `right`, `up`, `down`), `amount` (0.01 to 0.5) | `{pane, direction, amount, changed}` |

herdd first checks that the panes and the tab exist (`failed`, `no_pane` or `no_tab`). A move stays inside the pane's workspace (`failed`, `other_workspace`), because herdr would give the pane a new id. When herdr changes nothing the command ends `failed` with herdr's reason, except a resize with nothing to resize, which ends `done` with `changed: false`. A lost answer ends `unknown` and is not retried.

#### rule.exec

Params: `rule`; optional `event` or `period`, whichever fired it. Only the rule itself may submit it, only while the approved `rules.toml` holds an `argv` rule with that id (`precondition`, `untrusted_ack`, otherwise), and within the rule's `rate`. The result is `{exit, log}`; a failure has reason `exit`, `timeout` or `argv0`.

### Tighten and loosen kinds

| Kind | Class | Params |
| --- | --- | --- |
| `policy.pause` | `tighten` | optional `reason` |
| `grant.revoke` | `tighten` | `grant`, or `origin` to revoke every live grant of that origin |
| `lit.force` | `tighten` | `item`, `reason` |
| `lane.skip` | `tighten` | `lane` |
| `session.take_over` | `tighten` | `session`; optional `reason` (one line) |
| `grant.create` | `loosen` | `origin` (`away` or `lane`) and `expires_at`; for an away grant `kinds[]` (at least one) and optional `plan`, `repo`; for a lane grant `lane`, `light` and optional `kinds[]`; optional `level` |
| `lit.clear` | `loosen` | `item`; optional `holds`: `[{id}]`, each with optional `source`, `reason`, `by`, `at` |
| `lane.switch` | `loosen` | `lights`: `{lane: light}`; `expires_at` when a light is `dim` or `dark`, unless the `preset` has a length; optional `preset`, `starts_at` |
| `session.hand_back` | `loosen` | `session`; optional `note` (at most 4 KiB) |
| `session.guard` | `loosen` | `session`, `mode` (`free` or `guarded`) |
| `session.adopt` | `loosen` | `session` (a session id) or `pane`, exactly one; `role` (`planner`, `worker` or `desk`); `plan` for a planner, `item` for a worker, and neither for a desk |
| `policy.resume` | `loosen` | none |
| `supervisor.mode` | `loosen` | `mode`: `off`, `on_call` or `on_shift`; optional `until`, an RFC 3339 time |
| `ack` | `loosen` | `files`: `[{file, content_hash}]`, or one `file` and `content_hash` |

#### policy.pause and policy.resume

`policy.pause` pauses herd for every caller, with an optional `reason` that `policy.show` gives as `pause_reason`. While herd is paused, a new act is stored `suggested` with reason `paused`, and every approved command goes back to waiting with reason `paused` ("Right before herd acts" above); records still run. `policy.resume` is a loosening: it runs at once from the owner on the web, and from anyone else it waits for the owner.

#### grant.create and grant.revoke

`grant.revoke` runs for every caller and answers `result.revoked`, the ids it ended.

`grant.create` is checked against the approved `[away]` for every caller, the owner too: each kind must be in `away.kinds` or `away.new_work`, and `expires_at` at most `max_hours` away (`bad_request`). `level` is `click` or `auto`, the default. Without an approved profile it is `precondition` (`not_acknowledged`). From the owner on the web it is `done` at once; from anyone else it waits, and approving it needs `confirm`.

A lane grant is a `grant.create` with `origin: "lane"`, the `lane` it switches and the `light` (`dim` or `dark`) it switches it to. It takes no `plan` or `repo`: the lane's match is its scope. It is checked against that lane of the approved `policy.toml` for every caller, the owner too: the lane must be there, each kind must be in the lane's table for that light, and `expires_at` at most the lane's `max_hours` away (`bad_request`, with `detail.param` `lane`, `kinds` or `expires_at`). Without `kinds` it takes every kind of that table, and when the table has none it is `bad_request` with `detail.param` `light`. It raises a kind to the level the table gives it, and to at most `level`. [profile.md](profile.md) section 3 says what a lane grant reaches.

#### lane.switch and lane.skip

`lane.switch` sets the light of each lane it names, all at once. `lights` names 1 to 64 lanes of the approved `policy.toml`, each `lit`, `dim` or `dark`. Each named lane's live grants end, and a lane set `dim` or `dark` gets a new lane grant of every kind in that table, at the levels the table gives, ending at `expires_at` or at the lane's `max_hours` from now, whichever comes first. `expires_at` is required when a light is `dim` or `dark` and refused when every light is `lit`. A lane that is not there, or a `dim` or `dark` whose table is empty, is `bad_request` with `detail.param` `lights`. With `preset` (`today`, or a preset of `[presets]` by its name), `lights` must be exactly what that preset gives every lane in `policy.show` (`bad_request` with `detail.param` `lights`, or `preset` when `[presets]` has no such preset). Without `expires_at`, a preset's switches end at the preset's length (`bad_request` with `detail.param` `expires_at` when it has none). Without an approved profile it is `precondition` (`not_acknowledged`). It answers `result.lights`, `[{lane, light, grant, until}]` (`grant` and `until` null for `lit`), and `result.revoked`, the grants it ended.

With `starts_at`, a time later than now, it is a later start: nothing changes now. herdd stores the lights per lane (`policy.loosened`, `what: "start"`), replacing the lane's earlier later start, and at `starts_at` opens each lane as it would have now, with `lane.opened` and a notice; `expires_at` and a preset's length count from `starts_at`. It is refused when every light is `lit` (`bad_request`, `detail.param` `starts_at`). It answers `result.lights`, `[{lane, light, from, until}]`, `result.starts_at` and an empty `result.revoked`. A `lane.switch` that sets a lane `lit`, a preset's included, cancels that lane's later start (`policy.tightened`, `what: "start"`).

A `lane.switch` where every light is `lit` only tightens, so it runs at once for every caller. Otherwise it runs at once from the owner on the web; from anyone else it waits, approving it needs `confirm`, and herdd checks it again against the profile of that moment. Each grant it ends or makes appends its events as `grant.revoke` and `grant.create` do. A switch the owner approves for someone else raises a notice; the owner's own raises none. `grant.create` with `origin: "lane"` stays as it was: one grant, with no change to the lane's other grants.

`lane.skip` skips the next opening of a lane's schedule that herd hasn't decided: the one under way that hasn't opened, else the next one to come that has a length. herd finds that opening in the same transaction that skips it, so an opening herd opens meanwhile is never the one skipped: the skip goes to the one after it. It only takes away, so it runs at once for every caller, and appends `lane.skipped` with `why: "skipped"`. It answers `{lane, window, until}`, the opening's start and end. A lane the approved `policy.toml` doesn't have, or one with no schedule, is `bad_request` with `detail.param` `lane`; without an approved profile it is `precondition` (`not_acknowledged`).

#### supervisor.mode

`supervisor.mode` switches herd's supervisor ([profile.md](profile.md) section 6). The modes rank `off`, `on_call`, `on_shift`. A lower mode only tightens, so it runs at once for every caller; `off` stops the next wake, and a wake already running records its decision and posts no card. A higher mode runs at once from the owner on the web; from anyone else it waits, approving it needs `confirm`, and approving it raises a notice. `on_call` or `on_shift` without a `[supervisor]` in the approved `rules.toml` is `precondition` (reason `no_supervisor`), also when it is approved. A switch to the mode already set appends nothing.

`until` gives a switch up an end: at that time herd puts the supervisor back in the mode it had before the switch, with a `policy.tightened` by herdd. An `until` that is not in the future is `bad_request` (`param: until`); with a mode not above the current one it is `precondition` (reason `not_higher`), and with `off` it is `bad_request`. A waiting switch with `until` expires at `until` at the latest. Any switch to another mode drops an end; a fall back to on call keeps one that goes lower still.

On shift the supervisor files commands as actor `supervisor`, channel `internal`, through `cmd.submit`'s own checks and `decide()` with the owner's levels: `dispatch.next` (whose start is checked as herd's own), `session.close`, `lit.force`, `session.restart`, `nudge.continue` and `nudge.ci`, and nothing else (`refused`, `not_allowed`). It never approves or dismisses a command.

#### lit.force and lit.clear

`lit.force` puts the caller's hold on an item, which forces it Lit: no lane grant applies to the item while it has a hold (the hold shape is in section 7, "Shapes"). It runs for every caller. Each caller has one hold of its own per item (`force:owner`, `force:local`, `force:session:<id>`, `force:supervisor`), so a caller's later `lit.force` replaces that caller's hold and never another caller's, the hold of a move or the hold of a hard stop. It answers `result.hold`, the caller's hold, and `result.forced`, false when that hold read so already.

`lit.clear` lifts holds and answers `result.cleared`, the holds it lifted, and `result.holds`, the ones still on the item. Without `holds` it lifts every hold of the item. With `holds` it lifts the ones named by `id`, and each of `source`, `reason`, `by` and `at` given with a name must equal the hold as it is now. If a named hold is gone or reads differently, the clear is `precondition` (reason `changed`) and lifts nothing, not even the other holds it names. An empty `holds` or an id named twice is `bad_request`.

From the owner on the web a clear is `done` at once; for an item with no hold and no `holds` it answers `cleared: []`. From anyone else it waits, and approving it needs `confirm`; it is `precondition` (reason `state`) when it would lift nothing. `holds` names at most 64 holds, so a clear without `holds` of an item that has more is `precondition` (reason `too_many_holds`) from anyone but the owner on the web, and nothing is stored: name the holds to lift. herdd writes the holds a waiting clear would lift into its params, in full and as herdd reads them at that moment (for a clear without `holds`, every hold then in force), so the waiting command shows exactly what approving it lifts. Nothing the caller said about a hold is stored. Approving lifts those holds and no other: a hold made after the clear was filed stays, and if one of the stored holds is gone or reads differently (also when it was made again with the same reason, since its `at` changed), the approval answers `changed` and lifts nothing; the command stays until it is dismissed or runs out. A clear that lifts a hold appends one `policy.loosened`, and raises a notice unless it is the owner's own.

#### ack

`ack` approves the guarded profile files it lists ([profile.md](profile.md) section 4). herdd files one `ack` for every file that waits, with no expiry, and replaces it with a new one when another file starts to wait or a listed file changes again.

#### Take over and hand back

Each session herd started has a guard mode: `free` (herd acts on it at its levels), `guarded` (herd asks first) or `held` (the owner took it over, and herd types nothing into it). Only the owner sends these kinds, on the web or from a `local` shell (section 5). `session` is a session id, agent name or pane, as for the act kinds; `session.take_over` and `session.guard` need a live session herd started (`not_found`; `refused`, `not_allowed`; `precondition`, `state`).

`session.take_over` holds the session. It runs at once and is `done`; `result.guard` is the guard and `result.parked` the waiting acts it parked. While the session is held:

- herd types nothing into it and gives its hooks nothing, whoever asks: a nudge, a wake, a `session.close` without `force`, a `session.restart` and the owner's own `pane.reply` are `refused` with reason `held`. The owner types in the pane.
- every other act on it from anyone but the owner on the web is `refused` (`held`) too. The owner on the web may still focus it, arrange its pane, and close it with `force`.
- what herdd would file for it (a nudge for an incident, a wake for news, a close when a routine runs over time) is filed and stored `refused` with reason `held`. That is a parked act: herdd counts it as filed and doesn't file it again for the same incident or news while the session is held. herdd asks no judge about the session.
- the acts on the session that waited when it was taken over (a card, or approved and waiting for the pane to rest) end `dismissed` with reason `held`. They are parked too. An act that already started typing may finish.
- the session's item, when it has one, is forced Lit by a hold of source `takeover` and id `takeover:<session id>` ([profile.md](profile.md) section 3, "Lanes"), made with the take over and its own `policy.tightened`. No lane's switch reaches the item's other commands.
- herd's supervisor is not woken about the session or its item, and files nothing about them ([profile.md](profile.md) section 6, "The supervisor").

Taking over a session that is held already changes nothing and answers `result.already: true`. A guard herdd cannot read counts as held.

herd holds a session itself in one case: herdr restored it outside its sandbox ([profile.md](profile.md) section 5, "Sandbox"). The guard's `by` is `herdd`, and its `session.taken_over` names the restored agent's `terminal`. It is held as above, except that `session.restart` goes on at its level, herdd files that restart itself, and its item is not forced Lit. The restart ends the hold, and so does the owner's hand back, which leaves the agent running as herdr restored it; either appends `session.handed_back` with `held_by` `herdd`. herd holds each restored agent once. `session.take_over` of such a session is `refused` (`not_allowed`), as for any restored pane.

`session.hand_back` ends the hold. The session goes back to the mode it had before it was taken over. Nothing parked runs as it was: each parked command stays as it ended. The take over's hold on the item is lifted, with its own `policy.loosened`, when it is still there; every other hold of the item stays. With `note`, herdd then files a `pane.reply` of the note as the owner on the web, so it is the session's next message, given through the session's hooks or typed through the typing gate once the pane rests. The result is `{mode, dropped, reply}`: the mode the session has now, the parked acts, and the reply's command id (null without a note). If the reply cannot even be stored, `result.reply_error` says why.

`session.hand_back` ends the hold. The session goes back to the mode it had before it was taken over. Nothing parked runs as it was: each parked command stays as it ended. The take over's hold on the item is lifted, with its own `policy.loosened`, when it is still there; every other hold of the item stays.

With `note`, herdd then files a `pane.reply` of the note as the owner on the web, so it is the session's next message, given through the session's hooks or typed through the typing gate once the pane rests. The result is `{mode, dropped, reply}`: the mode the session has now, the parked acts, and the reply's command id (null without a note). If the reply cannot even be stored, `result.reply_error` says why.

A session that is not held is `precondition` (`state`). From the owner on the web the hand back is `done` at once and raises no notice. From a shell it waits, approving it needs `confirm`, and once approved it raises a notice; the note is typed then. The waiting command shows the note as its `rendered` text.

After a hold of the owner's, herdd then looks again at the parked acts it filed itself (actor `herdd`), oldest first, as the approved `[hand_back] parked` says ([profile.md](profile.md) section 3, "`[hand_back]`"):

| `parked` | What herdd does with each parked act |
| --- | --- |
| `drop` | files none of them again: each is withdrawn with reason `dropped`, at once, and the note is all the session gets |
| `cards` (the default) | decides each anew under the policy of now; one that `decide()` would run by itself waits at `click` for the owner instead, with a reason that says so, so nothing is typed after the note until the owner approves it |
| `type` | decides each anew under the policy of now, and one may run by itself |

With a note, herdd first waits until the note's `pane.reply` has ended, so the note stays the session's next message. Then, with `cards` or `type`:

- A parked act that went stale is withdrawn and nothing is filed for it: its item is `done` (`item_done`) or `closed` (`item_closed`), the pull request's head moved past the head its incident was about (`head_moved`), or its incident closed for another reason (`incident_closed`).
- A nudge that answered a stuck stretch (`session.idle_stuck`) of the session that opened before the note was typed counts as closed too (`incident_closed`): the note gave the session a new turn, though herd closes the incident only when it sees that turn finish.
- The same act parked twice is filed once (`duplicate`).
- Every other one is filed again as a new command from herdd, with the parked one as its `cause`. It goes through the act check and `decide()` like any act, so it may wait for the owner or be refused, and herd checks it once more right before it acts.

Anyone else's parked act stays as it ended: it was answered `held` where its sender saw it. So does what herd parked while it held a restored session itself.

What came of each is added to the result as `again`, in the same order: `{parked, kind, command, status}` for an act filed again (`status` as it was filed), or `{parked, kind, withdrawn, why}` for one withdrawn, where `withdrawn` is the reason above, or the act check's reason when it turned the act away. `result.parked_acts` is the `[hand_back] parked` it ran under. If herdd stops before it has looked, nothing is filed again and the result has no `again`.

`session.guard` sets a session that is not held to `free` or `guarded`; `held` is `bad_request`, and a held session is `precondition` (`held`). To `guarded`, and to the mode it has already, runs at once for the owner on the web and a `local` caller. To `free` runs at once from the owner on the web; from a shell it waits, approving it needs `confirm`, and once approved it raises a notice. While a session is guarded, every act on it from anyone but the owner on the web waits for the owner at `click` at most, whatever its level, grants and lanes. The result is `{mode, from}`.

#### session.adopt

`session.adopt` makes an agent herd did not start one of herd's own, in place: the row herd keeps for it gets a role, and the agent keeps running in its pane. `session` names that row by its id, or `pane` the herdr pane it runs in; herdd stores the command with the row's id in `session`.

Who may send it is in section 5: the owner on the web runs it at once; a `local` caller's waits, and approving it needs `confirm`. Before it stores anything, and again when the owner approves it, herdd checks, in this order:

| Check | Refusal |
| --- | --- |
| the row is there | `not_found` (`session`, or `pane` when no live agent is in it) |
| its harness manifest lists the role | `refused` (`not_allowed`) |
| the row has no role, and is `live` and bound | `precondition` (`state`) |
| a planner's plan exists, a worker's item exists | `not_found` (`plan`, `item`) |
| the item is not `done` or `closed` | `precondition` (`state`) |
| the plan has no `starting` or `live` planner, the item no `starting` or `live` worker, and there is no other `starting` or `live` desk (a restored one does not count) | `precondition` (`in_use`) |
| a worker's item is not in a lane that is dim or dark now | `precondition` (`sandbox`), with `next`: `herd spawn <item>` |
| herdr lists the same kind of agent in the row's pane and terminal now | `precondition` (`state`) |
| the role's contract renders | `precondition` (`render`) |
| herdr lists the agent with a name, or renames it (below) | `precondition` (`rename`) |

A worker in a dim or dark lane runs in herd's sandbox, which an agent herd did not start lacks: `herd spawn` starts one that has it.

herd finds the agents it types into by their herdr name. An agent herdr lists without one gets the name a start gives the role ([harness.md](harness.md) section 2, "Agent names"), past the names herdr's agents hold now: `{plan}-plan`, `{plan}-{item_key}` or `desk`, with `-2`, `-3` and so on when it is taken. herd asks herdr's `agent.rename` for it, by pane, when the adoption runs: at the owner's submit on the web, or at the approval. A dry run and a stored suggestion rename nothing. herd waits until herdr lists the agent by the new name, then stores the adoption. If herdr refuses the rename, or doesn't list the name within 5 seconds, the adoption fails with `precondition` (`rename`) and nothing is stored; herd asks herdr to take a name it gave back.

Adopting changes the row in one transaction:

- `role` is set, with the plan (planner) or the plan and item (worker). `name` is the agent's name as herdr lists it now, or the one herd gave it.
- `perm` stays unknown, and `contract_via` is `first_prompt`. herd gave the agent no flags: no hooks, no contract flag, no sandbox. A later `session.restart` starts it again with herd's argv, which needs `harness_session`; herd takes it from herdr when herdr reports one.
- A binding herd counted as restored becomes herd's own, with a new `session.bound` for the same pane and terminal, so herd reads, types into and closes the pane from now on.
- A planner becomes its plan's planner (`plan.registered`). A worker's `todo` item goes to `running` (`item.state`, why `worker live`).
- `session.adopted` is appended, and the session's news starts at it. An adoption the owner did not file on the web raises a `notice.raised` of kind `loosened`.

Then herd writes the role's contract where a start writes it, so `herd contract` prints it, and files the profile's `nudges/adopted.txt` as a `pane.reply` of the owner's on the web. Without that file, or with an empty one, herd files its built-in line, the example profile's: ``Run `herd contract` and follow it.`` herd types it through the typing gate once the pane rests and its composer is empty. The result is `{session, role, name, plan, item, reply}`, `reply` being that `pane.reply`'s id. When the contract can't be written, herd types nothing and `result.contract_error` says why; when the reply can't be stored, `result.reply_error` does.

## 9. Spool

When herdd cannot answer, because it is not running or runs another `rev`, the CLI may write a request to disk instead of failing. herdd replays spooled requests through the normal path later, so a spooled request can still be refused.

| | |
| --- | --- |
| Directory | `$HERD_HOME/state/spool/` (`0700`) |
| File | `<command id>.json`, mode `0600`, written under a temporary name and renamed |
| Content | one `cmd.submit` request (section 2) plus `"spooled_at":"<time>"`; no `expires_at` |
| Kinds | `item.set`, `item.report`, `session.finish`, and `item.milestone` except `ready` and `force` |
| Replay | at start, before the socket opens, and whenever the directory changes; by `spooled_at`, then id |
| Removal | once the command reaches a final status |

A spooled `item.report` or `item.milestone` names its item, because nothing is resolved at replay: by then the pane may be gone. A replayed request arrives on channel `spool`, and its event carries `spooled_at`.

A file that is malformed, misnamed, of another kind, older than the profile's `spool_max_age_d`, or refused moves to `spool/rejected/` and is never replayed. herdd then appends `spool.rejected`, addressed to the session that wrote it, and raises a notice. Reads, acts, `loosen` and `tighten` kinds and hook reports are never spooled.

## 10. Error codes and CLI exit codes

| `error.code` | Meaning | `detail` | Exit |
| --- | --- | --- | --- |
| `internal` | herdd failed unexpectedly | | 1 |
| `bad_request` | a malformed line, an unknown or wrongly typed param, or a value that failed validation | `param` | 2 |
| `refused` | policy or validation said no | `reason` | 3 |
| `owner_required` | only the owner may do this | | 3 |
| `unauthorized` | HTTP only: a missing or wrong session, `Host`, `Origin` or token | | 3 |
| `unavailable` | herdd, herdr or the forge cannot be reached | `what` | 4 |
| `not_found` | no such item, plan, session, command or rule | the key looked up | 5 |
| `precondition` | the state does not allow it | `reason` | 6 |
| `id_conflict` | the command id exists with other params | | 6 |
| `unknown_method` | this daemon has no such method | `method` | 7 |
| `unsupported` | this daemon cannot do that: a reserved kind, or an answer that needs facts herd does not have | `kind`, or `needs` | 7 |
| `api_mismatch` | the client speaks another `api` or `rev` | `server_api`, `server_rev` | 7 |
| `gap` | the cursor is stale | `reason`, `oldest`, `head` | 9 |

`refused` reasons include `level_off`, `deny_list`, `cap`, `no_composer`, `held`, `not_allowed` and `invalid`. `precondition` reasons include `state`, `gate`, `facts_stale`, `expired`, `in_use`, `held`, `worker_exists`, `worktree_exists`, `live_session` and `ambiguous`; a failed gate adds `failed[]`, and `needs = "forge"` when the answer needs forge or git facts herd does not have. `unavailable` names `what`: `herdd`, `herdr`, `forge`, or `sandbox` when a sandbox refused the connect. Section 8 names more reasons with each kind. Reasons are an open set: new ones may appear.

> [!NOTE]
> Pause is not an error: a paused act is stored `suggested` with reason `paused`.

The last column is the `herd` CLI's exit code. A command's final status sets one too:

| Final status | Exit |
| --- | --- |
| `done` | 0 |
| `failed`, `unknown` | 1 |
| `refused`, `dismissed`, `observed` | 3 |
| `expired` | 6 |
| `suggested`, `approved`, `running`: still waiting | 8 |

`herd events --wait` exits 10 when nothing came. Codes above 10 are not used. [cli.md](cli.md#exit-codes) lists every exit code with its meaning.

## 11. Transport: loopback HTTP and SSE

This transport is for the web board only. herdd listens on `127.0.0.1` at the profile's `[web].port` (default 4848) and writes the port to `$HERD_HOME/run/web.port`. The one port serves two host names, routed by `Host` before anything else:

- `127.0.0.1:<port>` is the app: the board and its API.
- `localhost:<port>` is the content origin, for the pages agents made (W3). herdd binds it on `[::1]` too, so no other program can take those links over IPv6.

Any other `Host` gets `403`. Cookies belong to a host name, not a port, so the app's cookie never reaches the content origin.

| Request | What it does |
| --- | --- |
| `GET /`, `/v2` | the board's page, embedded in herdd |
| `GET /auth` | the sign-in page: the same page, which reads the one-time code from the URL fragment |
| `GET /v2.css`, `/v2.js`, the board's three fonts | the board's stylesheet, script and fonts |
| `POST /api/session` | spends a one-time code; sets the cookie and returns the write token |
| `POST /api/rpc` | one request object (section 2) in, one response object out |
| `GET /api/events` | the event stream |
| `GET /api/term/<session>` | a live view of the session's terminal ("Terminal views" below) |
| `GET /api/thumb/<category>/<slug>` | an artifact page's preview picture |

The app's files come from one fixed table in the binary: they answer `GET` and `HEAD` (any other method is `405`), and any path that is neither in the table nor a route below is `404`. They hold no data and no token. A request head is at most 16 KiB and a body at most 1 MiB, sent with `Content-Length` (no chunked bodies).

`POST /api/session` takes `{"code":"…"}` with the app's `Origin`, `Content-Type: application/json` and, when the browser sends it, `Sec-Fetch-Site: same-origin`. A code works once, for 60 s, and the answer is `{"write_token":"…","expires_at":"…","profile":"…","machine":"…"}`. The cookie alone never buys the token: `GET /api/session` is `405`.

`POST /api/rpc` ignores `ctx` and answers HTTP `200` for every protocol answer, errors included. `events.follow` is not served there (`bad_request`); the board reads events from `GET /api/events`.

`GET /api/events?since=<cursor>&kinds=a,b&plan=<id>` is a `text/event-stream`. Each event is `id: <cursor>`, `event: <kind>`, `data: <event JSON>`; a comment line every 15 s keeps it open, and `Last-Event-ID` works as `since`. A gap arrives as `event: gap` with the error object, and then the stream ends.

Every `/api/*` request needs `Host` `127.0.0.1:<port>` and a valid session cookie. A `POST` also needs the app's `Origin` (`http://127.0.0.1:<port>`), `Content-Type: application/json` and the write token in the `X-Herd-Token` header (W4). Otherwise the answer is `401` or `403` with an `unauthorized` error. `GET /api/thumb/…` needs only the cookie, because an `<img>` sends no header. Every accepted request is actor `owner` on channel `web`.

The content origin hands every request to the `artifacts` library (section 12): the pages under `/a/<category>/<slug>/`, and the few routes the `artifacts` command needs. It has no API route, no cookie, no token and no CORS header, answers only `GET` and `HEAD`, and sends the app's paths to the app with `308`. Every answer carries `Content-Security-Policy: sandbox …` without `allow-same-origin`, and only the content origin itself and the app may frame a page.

The web origin holds the owner's authority, yet most of the text it shows was written by agents or copied by them from the forge. Four rules follow:

| Rule | |
| --- | --- |
| W1 | Every response carries `Content-Security-Policy: default-src 'self'; script-src 'self'; frame-src <content origin>; object-src 'none'; base-uri 'none'; frame-ancestors 'none'`, `Cross-Origin-Resource-Policy: same-origin` and `X-Content-Type-Options: nosniff`. The app's own files add a stricter policy (no inline script or style, trusted types) and `Referrer-Policy: no-referrer`. No `GET` changes state. |
| W2 | Text from agents and the forge (milestones, reports, titles, messages) is shown as text; markdown is rendered without raw HTML. |
| W3 | Files agents made are never served from the app's host, only from the content origin, and the board shows them in a sandboxed frame. |
| W4 | A write needs the token in a header as well as the cookie. The token lives in `sessionStorage`, and the cookie alone never yields it, so another server on `127.0.0.1` that receives the cookie still cannot act. |

### Signing in

```mermaid
sequenceDiagram
    participant Y as You, in a shell
    participant D as herdd
    participant B as Browser
    Y->>D: herd web open, over the socket
    D->>B: open /auth with a one-time code in the fragment
    B->>D: POST /api/session with the code
    D-->>B: the cookie, and the write token in the answer
    B->>D: POST /api/rpc with the cookie and X-Herd-Token
```

1. `herd web open` sends `web.open` over the socket.
2. herdd makes a one-time code and opens your browser at `/auth#code=…`. A browser never sends the URL fragment to a server.
3. The page spends the code at `POST /api/session`, which sets an `HttpOnly; SameSite=Strict` cookie and returns the write token. The page keeps the token in `sessionStorage` and may share it with its other tabs, never in a URL, `localStorage` or a readable cookie.
4. The sign-in lasts the profile's `session_days` and survives herdd restarts: herdd keeps hashes of the cookie and the token in `state/web-sessions.json` (mode `0600`). `herd web signout` ends every session.

Only the web channel may use `cmd.approve`, the owner's `inbox` cursor, the `loosen` kinds and `pane.reply`.

### Terminal views

`GET /api/term/<session>` is a `text/event-stream` of herdr's `terminal session observe` of the session's pane, with the same checks as `/api/events`. It shows only the panes `pane.peek` reads (section 7), and herdd asks herdr about no other pane. Its events:

| Event | Data |
| --- | --- |
| `hello` | `{"view","session","pane","cols","rows"}`: the view's id and the size herdr draws it at, herdr's layout size of the pane |
| `frame` | `{"seq","cols","rows","full","data"}`: one frame of herdr's, its ANSI bytes in base64, as herdr sent them; `full` redraws the whole screen |
| `control` | `{"control","reason"}`: the view got or lost the keyboard, and why it lost it |
| `closed` | `{"reason"}`: the view ended, or never opened (a pane herd doesn't show, herdr unreachable, herdr refusing the stream); then the stream ends |

A comment line every 15 s keeps it open. It ends when the sign-in ends, when herdr ends the stream, or when the board closes it. herdd never draws a frame; the board draws the bytes with its terminal emulator, as text, never as markup. herdr's frames have no scrollback.

The keyboard is herdr's `terminal session control` of the pane, with takeover. `term.control` gives it to the view while the owner holds the session (section 8, "Take over and hand back"; `precondition`, `reason` `not_held`, otherwise). `term.input` sends `text` to the pane as typed: keys as a terminal sends them, a paste as one bracketed paste. `term.release` lets go. A view has the keyboard until it lets go, the view closes, herdr gives the terminal to another controller, or the session stops being held by the owner, which herdd checks every second; the view then gets `control` with `false` and the reason. An unknown view is `not_found`, `reason` `no_view`; `term.input` without the keyboard is `precondition`, `reason` `no_control`. While a view has the keyboard, herdr keeps the pane at the view's size. Nothing typed is stored.

herdd reaches herdr's terminal streams on herdr's client socket, next to its API socket (`herdr-client.sock` beside `herdr.sock`), in herdr's own binary protocol, version 22 (herdr 0.9.5). A herdr that speaks another version refuses the stream at its hello, and the view is `closed` with herdr's words.

## 12. `wt` and `artifacts`

herdd runs `wt` as a program and links the `artifacts` library. It never runs the `artifacts` command; agents do.

herdd never creates or deletes a worktree itself. It runs `wt` with `--json` after the command (`wt new REPO BRANCH --json`) and with `WT_REPOS_DIR` and `WT_ROOT` set from the profile's `[paths].repos_root` and `worktrees_root`, so its worktrees stay under the `[paths]` roots (invariant I10), and it reads `wt`'s JSON answer ([crates/wt/README.md](../../crates/wt/README.md)). Agents run `wt` with your own wt config.

| Used by | Call | Then |
| --- | --- | --- |
| `session.start`, when herd makes the worktree | `wt new` for the checked branch | the path comes from `wt`; herd builds none |
| `pr_session.start` | `wt open` for the PR's branch, which is on the remote | the same |
| the start preflight | `wt ls --json --offline` | `worktree_exists` |
| `worktree.remove`, its checks | `wt ls NAME --json --offline` | the worktree's row: unsaved work, what holds it, whether its branch is merged |
| `worktree.remove`, the act | `wt rm PATH --json` | removes the worktree; the branch stays |

From the `artifacts` library, herdd uses `Store::made_by([herd session id, harness session id])` to learn what a session made (`{path, title, updated_at}` per artifact, `path` = `<category>/<slug>`), `serve::Embedded` to serve the content origin on its own web port, `Store::list` and `Store::get` for the Library, `Store::add_comment`, `Store::comments`, `Store::note_delivery` and `Store::undelivered` for the owner's comments, and `thumbs::Thumbs` for the page previews. It follows artifacts' `log.jsonl` to learn that something was published. The `artifacts` command learns who is publishing from `herd whoami --json`; it never calls herdd's socket.

herdd and the agents it starts read the same artifacts config: the profile's `[paths].artifacts_config`, which herdd also exports as `ARTIFACTS_CONFIG` into every pane it starts (empty means artifacts' default). The `artifacts` command prints links from its own `serve.url_host` and `serve.port`; their defaults, `localhost` and 4848, match herd's. `artifacts serve` is the fallback when herd is not running; started while herd holds the port, it exits 4.

## Known limits

1. The pane and session ids in `ctx` come from variables the caller controls. herdd does not check the calling process against herdr's pane processes.
2. Any process of the same user can read a browser's storage, so the web token guards against mistakes, not against a hostile local process.
3. The CLI does not wait for starts and closes: `herd spawn`, `herd plan`, `herd desk` (when it starts one), `herd pr-session` and `herd close` exit 8 at once, even when the command runs at `auto`. `herd cmd show ID` gives the end.
4. A command rule's program that calls `herd` is a `local` caller. Its run token (`HERD_RULE_RUN`, sent as `ctx.rule_run`) does not make it actor `rule`: herdd only records the run as the cause of what the call files, so rules cannot loop on it. A call replayed from the spool after the run ended has no cause.
