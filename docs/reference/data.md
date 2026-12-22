# The herd data model

herdd keeps its state in one SQLite database, `~/.herd/state/herd.db`, which only the store crate (`crates/herd-store`) opens. This page is that database's reference: its tables and columns, how items, sessions and commands move between states, and what herd reads from plan notes, Linear and GitHub issues. Everything else, `herd` and the board included, uses the socket operations in [wire.md](wire.md).

**On this page**

1. [Rules](#1-rules) and [backups](#backups)
2. [Identifiers](#2-identifiers)
3. [Schema](#3-schema): [the tables](#the-tables-at-a-glance), [the schema version](#the-schema-version), [the cost ledger](#the-cost-ledger), [column notes](#column-notes), [counters](#counters)
4. [Work items](#4-work-items): [item states](#item-states), [who may write](#who-may-write-an-item), [closing](#closing-an-item), [the ready gate](#ready-gate), [starting](#starting), [dispatching](#dispatching-the-next-item)
5. [Sessions](#5-sessions): [session states](#session-states), [finished turns](#finished-turns)
6. [Facts, incidents and what they lead to](#6-facts-incidents-and-what-they-lead-to): [incidents](#incidents), [who has news](#who-has-news), [the wake rule](#the-wake-rule)
7. [Commands](#7-commands)
8. [Statement shapes](#8-statement-shapes)
9. [How this page is checked](#9-how-this-page-is-checked)
10. [Plan notes](#10-plan-notes), [plan sources](#10a-plan-sources), [the Linear intake](#10b-linear-intake), [the issue intake](#10c-issue-intake)
11. [Known limits](#known-limits)

> [!IMPORTANT]
> The `sql` blocks on this page are part of the store's tests (section 9), so change the migrations and this page together.

## 1. Rules

- R1. Tables are the truth. Every state change appends its event in the same transaction. Events are the audit trail and the bus; tables are never rebuilt from them. A fact refresh that only moves `fetched_at`, a reader's cursor, the rows written at open, session status changes that wire.md section 6 doesn't list, a reading of herdr's `completion_seq` (section 5) and the cost ledger herd reads from transcripts (section 3, "The cost ledger") have no event.
- R1a. Event rows are never updated. Pruning removes events from the oldest end only, never the newest row, and never touches commands or incidents. herdd doesn't prune (Known limits, item 4).
- R1b. Every write a client asks for is a command row ([wire.md](wire.md) section 8). What herdd observes itself (facts, session status, incidents, counters, plan notes) it writes directly.
- R2. herdd is the only writer, with one write connection on its own thread, and never cancels a write halfway. The store `flock`s the database's directory, which must be on a local file system.
- R3. The SQL must run on both SQLite and Turso 0.8.4. So: WAL only, and no recursive CTEs, `lag`/`lead` or custom window frames, `AUTOINCREMENT`, `NULLS FIRST/LAST`, `WITHOUT ROWID`, generated columns, triggers, views, partial indexes, `ATTACH`, FTS, row-value comparisons, MVCC or `BEGIN CONCURRENT`.
- R4. Times are `INTEGER` Unix milliseconds, UTC, one per transaction, never earlier than the newest event's. JSON is `TEXT` in canonical form: keys sorted at every depth, no whitespace. Booleans are 0 or 1.
- R5. `CHECK` constraints only for closed sets: item state, done rule, session state and status, command status, booleans. Sets that can grow (kinds, roles, levels, sources and so on) are `TEXT`, checked on write against a Rust enum. A value this build doesn't know can still be read.
- R6. Migrations are numbered `.sql` files tracked by `PRAGMA user_version`. Before migrating, herdd saves `state/backups/herd.db.v<from>-to-v<to>.backup`. A database from a newer herd is refused: herdd writes `run/herdd.refused` and exits.
- R7. On open the store sets `journal_mode = WAL`, `synchronous = FULL` and `foreign_keys = ON`. The migration files set no pragmas.
- R8. A backup is one transactional snapshot, checked before it gets its final name: first its pages, then the rules (no gap in the event log, every command, item and session named by an event, no `cmd.*` event without its command). A copy that breaks exactly the rules its source breaks is kept, with the problems listed. Any other difference deletes it.

### Backups

Once a day herdd writes `state/backups/herd.db.nightly-<date>.backup`, checked as R8 says, and keeps the newest 14. The migration backups (R6) sit beside them and are never removed.

There's no restore command. To restore by hand, stop herdd, delete any `herd.db-wal` and `herd.db-shm` beside `state/herd.db`, and copy the backup over it. The restored database keeps its old epoch, so a reader holding a cursor from after the backup can miss events. [Back up herd](../guide/operating.md#back-up-herd) covers the rest of `~/.herd`.

## 2. Identifiers

| Thing | Form | Made by |
| --- | --- | --- |
| machine id | 8 random lowercase hex characters, one per `HERD_HOME` | herdd |
| db epoch | 8 random lowercase hex characters | herdd |
| event id | `<machine>.<epoch>.<seq>`, such as `7f3a9c21.b4e10c55.1042` | herdd |
| cursor | `<epoch>:<seq>`, such as `b4e10c55:1042` | herdd |
| plan id | `[a-z0-9][a-z0-9-]{0,39}` | you or a planner |
| item id | `<plan id>/<key>`, such as `demo/3b`; the key matches `[A-Za-z0-9][A-Za-z0-9._-]{0,31}` | you or a planner |
| session id | `s_` and a 26-character ULID | herdd |
| command id | 8 to 64 characters of `[A-Za-z0-9_.-]`; the CLI uses `c_` and a ULID | the client |

The machine id is kept in `meta` and in `state/machine-id`. A new database gets a new epoch, and so does one copied from another `HERD_HOME`, where the two ids differ and herdd keeps the file's. `seq` keeps counting across epochs.

An item belongs to one plan for life and has at most one PR. A database keeps one profile name for life.

## 3. Schema

### The tables at a glance

| Table | One row is |
| --- | --- |
| `meta` | a fact about the database itself: its machine id, epoch, profile and when it was made |
| `plans` | a plan; the `adhoc` plan holds items that belong to no plan |
| `items` | a work item of a plan (section 4) |
| `item_deps` | one dependency edge between two items |
| `reports` | a report filed on an item, or the text of a finished session with no item |
| `sessions` | an agent herd started or saw (section 5) |
| `events` | one entry of the event log: the audit trail and the bus |
| `commands` | one write a client asked for, with how it was decided and how it ended (section 7) |
| `facts` | the latest snapshot of one subject, such as a pull request (section 6) |
| `incidents` | one episode of a signal, opened once (section 6) |
| `grants` | an away window or a lane's switch: kinds raised to a level until a time |
| `policy_state` | one live policy value: the pause, an acknowledged file, a guard, the supervisor's mode, a lane's later start |
| `counters` | a count in a time window, for caps, rules, breakers, the supervisor and the intakes ([counters](#counters)) |
| `consumers` | a reader's saved cursor |
| `lit_holds` | one hold that forces an item Lit |
| `ledger`, `ledger_reads`, `lane_spend` | the cost ledger ([below](#the-cost-ledger)) |

The tables that point at each other, with their foreign keys. The `plan_id`, `item_id` and `session_id` of events, commands and incidents aren't checked against their tables, so they're left out.

```mermaid
erDiagram
  plans ||--o{ items : "holds"
  items ||--o{ item_deps : "depends on"
  items |o--o{ reports : "has"
  plans |o--o{ sessions : "runs"
  items |o--o{ sessions : "worked on by"
  items ||--o{ lit_holds : "forced Lit by"
  sessions ||--o{ ledger : "spent"
  sessions ||--o| ledger_reads : "last read"
```

### The schema version

`PRAGMA user_version` is the number of the last migration applied, and this build's is 8. herdd migrates an older database when it opens it, after a backup (R6), and refuses one from a newer herd.

| Migration | Version | Adds |
| --- | --- | --- |
| `0001_init` | 1 | the tables of the block below |
| `0002_incident_source` | 2 | `incidents.source`, `TEXT NOT NULL DEFAULT 'herd'` |
| `0003_session_harness_version` | 3 | `sessions.harness_version`, nullable `TEXT` |
| `0004_commands_by_session` | 4 | the index `commands_by_session`, which the block holds |
| `0005_session_completion` | 5 | `sessions.completion_seq` and `sessions.last_turn_done_at`, nullable `INTEGER` |
| `0006_grant_lane` | 6 | `grants.lane` and `grants.light`, nullable `TEXT`, and the table `lit_holds` |
| `0007_command_approved_by` | 7 | `commands.approved_by`, nullable `TEXT` |
| `0008_cost_ledger` | 8 | the tables `ledger`, `ledger_reads` and `lane_spend` |

The block shows the schema of migrations 0001 and 0004 only; the others are listed above, and their tables below it.

<details>
<summary>The schema in SQL (migrations 0001 and 0004)</summary>

```sql
CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;
-- keys: machine_id, db_epoch, profile, created_at

CREATE TABLE plans (
  id                 TEXT PRIMARY KEY,
  title              TEXT NOT NULL,
  state              TEXT NOT NULL DEFAULT 'active'
                     CHECK (state IN ('active', 'archived')),
  source_kind        TEXT NOT NULL DEFAULT 'none',
  source_ref         TEXT,
  planner_session_id TEXT,
  created_at         INTEGER NOT NULL,
  updated_at         INTEGER NOT NULL
) STRICT;
-- a row with id 'adhoc' always exists: items that belong to no plan live there

CREATE TABLE items (
  id           TEXT PRIMARY KEY,
  plan_id      TEXT NOT NULL REFERENCES plans (id),
  key          TEXT NOT NULL,
  title        TEXT NOT NULL DEFAULT '',
  done_rule    TEXT NOT NULL
               CHECK (done_rule IN ('pr_merged', 'commit_on_default', 'report_accepted', 'manual')),
  state        TEXT NOT NULL DEFAULT 'todo'
               CHECK (state IN ('todo', 'running', 'draft', 'blocked', 'ready', 'done', 'closed')),
  blocked_from TEXT CHECK (blocked_from IN ('running', 'draft')),
  repo         TEXT,
  ticket       TEXT,
  branch       TEXT,
  pr_number    INTEGER,
  base_sha     TEXT,
  land_sha     TEXT,
  done_ref     TEXT,
  verdict      TEXT CHECK (verdict IN ('merge', 'fix')),
  verdict_sha  TEXT,
  note_path    TEXT,
  extra        TEXT NOT NULL DEFAULT '{}',
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL,
  started_at   INTEGER,
  done_at      INTEGER,
  UNIQUE (plan_id, key)
) STRICT;
CREATE INDEX items_by_state ON items (state);
CREATE INDEX items_by_pr ON items (repo, pr_number);
CREATE INDEX items_by_note ON items (note_path);

CREATE TABLE item_deps (
  item_id    TEXT NOT NULL REFERENCES items (id),
  depends_on TEXT NOT NULL REFERENCES items (id),
  note       TEXT,
  PRIMARY KEY (item_id, depends_on),
  CHECK (item_id <> depends_on)
) STRICT;
CREATE INDEX item_deps_rev ON item_deps (depends_on);

CREATE TABLE reports (
  id         INTEGER PRIMARY KEY,
  item_id    TEXT REFERENCES items (id),
  session_id TEXT,
  body       TEXT NOT NULL,
  created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX reports_by_item ON reports (item_id, created_at);

CREATE TABLE sessions (
  id                   TEXT PRIMARY KEY,
  harness              TEXT NOT NULL,
  harness_session_id   TEXT,
  harness_session_path TEXT,
  role                 TEXT,
  name                 TEXT,
  plan_id              TEXT REFERENCES plans (id),
  item_id              TEXT REFERENCES items (id),
  cwd                  TEXT,
  worktree             TEXT,
  perm                 TEXT,
  model                TEXT,
  state                TEXT NOT NULL DEFAULT 'starting'
                       CHECK (state IN ('starting', 'live', 'exited', 'lost')),
  status               TEXT NOT NULL DEFAULT 'unknown'
                       CHECK (status IN ('idle', 'working', 'blocked', 'done', 'unknown')),
  blocked_kind         TEXT CHECK (blocked_kind IN ('question', 'permission', 'unknown')),
  blocked_text         TEXT,
  status_at            INTEGER,
  last_milestone_at    INTEGER,
  terminal_id          TEXT,
  pane_id              TEXT,
  bound_at             INTEGER,
  contract_via         TEXT,
  composer_dirty       INTEGER NOT NULL DEFAULT 0 CHECK (composer_dirty IN (0, 1)),
  created_at           INTEGER NOT NULL,
  ended_at             INTEGER
) STRICT;
CREATE UNIQUE INDEX sessions_by_harness_id ON sessions (harness, harness_session_id);
CREATE UNIQUE INDEX sessions_by_terminal ON sessions (terminal_id);
CREATE INDEX sessions_by_item ON sessions (item_id);
CREATE INDEX sessions_by_state ON sessions (state);

CREATE TABLE events (
  seq        INTEGER PRIMARY KEY,
  machine_id TEXT NOT NULL,
  epoch      TEXT NOT NULL,
  ts         INTEGER NOT NULL,
  kind       TEXT NOT NULL,
  actor_kind TEXT NOT NULL,
  actor_id   TEXT NOT NULL DEFAULT '',
  channel    TEXT NOT NULL,
  cause      TEXT,
  plan_id    TEXT,
  item_id    TEXT,
  session_id TEXT,
  payload    TEXT NOT NULL DEFAULT '{}'
) STRICT;
CREATE INDEX events_by_item ON events (item_id, seq);
CREATE INDEX events_by_session ON events (session_id, seq);

CREATE TABLE commands (
  id          TEXT PRIMARY KEY,
  kind        TEXT NOT NULL,
  params      TEXT NOT NULL DEFAULT '{}',
  actor_kind  TEXT NOT NULL,
  actor_id    TEXT NOT NULL DEFAULT '',
  channel     TEXT NOT NULL,
  cause       TEXT,
  plan_id     TEXT,
  item_id     TEXT,
  session_id  TEXT,
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER,
  level       TEXT,
  trace       TEXT,
  status      TEXT NOT NULL
              CHECK (status IN ('observed', 'refused', 'suggested', 'approved', 'running',
                                'done', 'failed', 'unknown', 'expired', 'dismissed')),
  reason      TEXT,
  rendered    TEXT,
  started_at  INTEGER,
  finished_at INTEGER,
  result      TEXT
) STRICT;
CREATE INDEX commands_by_status ON commands (status, expires_at);
CREATE INDEX commands_by_item ON commands (item_id, created_at);
CREATE INDEX commands_by_session ON commands (session_id, kind, created_at);

CREATE TABLE facts (
  source     TEXT NOT NULL,
  subject    TEXT NOT NULL,
  head       TEXT NOT NULL DEFAULT '',
  snapshot   TEXT NOT NULL,
  fetched_at INTEGER NOT NULL,
  PRIMARY KEY (source, subject)
) STRICT;

CREATE TABLE incidents (
  id         INTEGER PRIMARY KEY,
  kind       TEXT NOT NULL,
  subject    TEXT NOT NULL,
  head       TEXT NOT NULL DEFAULT '',
  item_id    TEXT,
  session_id TEXT,
  opened_at  INTEGER NOT NULL,
  opened_seq INTEGER NOT NULL,
  closed_at  INTEGER,
  closed_seq INTEGER,
  UNIQUE (kind, subject, head)
) STRICT;
CREATE INDEX incidents_open ON incidents (closed_at, kind);

CREATE TABLE grants (
  id         TEXT PRIMARY KEY,
  origin     TEXT NOT NULL,
  plan_id    TEXT,
  repo       TEXT,
  kinds      TEXT NOT NULL,
  level      TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  revoked_at INTEGER,
  cause_seq  INTEGER NOT NULL
) STRICT;

CREATE TABLE policy_state (
  key       TEXT PRIMARY KEY,
  value     TEXT NOT NULL,
  set_at    INTEGER NOT NULL,
  cause_seq INTEGER NOT NULL
) STRICT;
INSERT INTO policy_state (key, value, set_at, cause_seq) VALUES ('pause', '0', 0, 0);

CREATE TABLE counters (
  name         TEXT NOT NULL,
  window_start INTEGER NOT NULL DEFAULT 0,
  n            INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (name, window_start)
) STRICT;

CREATE TABLE consumers (
  name       TEXT PRIMARY KEY,
  epoch      TEXT NOT NULL,
  seq        INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
```

</details>

This is `lit_holds`, from migration 0006:

```text
lit_holds (item_id TEXT NOT NULL REFERENCES items (id), source TEXT NOT NULL,
           holder TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL, by_kind TEXT NOT NULL,
           by_id TEXT NOT NULL DEFAULT '', made_at INTEGER NOT NULL, cause_seq INTEGER NOT NULL,
           PRIMARY KEY (item_id, source, holder))
```

And these are the cost ledger's, from migration 0008:

```text
ledger (session_id TEXT NOT NULL REFERENCES sessions (id), day INTEGER NOT NULL,
        model TEXT NOT NULL, input INTEGER NOT NULL, output INTEGER NOT NULL,
        cache_read INTEGER NOT NULL, cache_write INTEGER NOT NULL,
        PRIMARY KEY (session_id, day, model))
ledger_reads (session_id TEXT PRIMARY KEY REFERENCES sessions (id), status TEXT NOT NULL,
              why TEXT, files TEXT NOT NULL DEFAULT '[]', read_at INTEGER NOT NULL)
lane_spend (lane TEXT PRIMARY KEY, day INTEGER NOT NULL, until INTEGER NOT NULL,
            micros INTEGER NOT NULL, read_at INTEGER NOT NULL)
```

### The cost ledger

What herd's sessions spent, read from their own transcripts ([profile.md](profile.md) section 2, "`[transcripts]` and `[prices]`"). Every 30 seconds herdd looks at each session it started, finds its files by the harness's session id, and reads the ones whose size or time changed since its last read. herd stores tokens, never dollars: prices come from `[prices]` each time the board or a budget reads the ledger, so a new price applies to everything already read.

- `ledger` holds one row per session, local day and model: `day` is the local midnight the day starts at, by the time each response was written, and `input`, `output`, `cache_read` and `cache_write` are tokens. A good read replaces every row of its session; a transcript that goes missing later keeps the rows it had.
- `ledger_reads` says how the last read of each session went: `status` is `ok`, `missing` (no file, or no harness session id yet), `unreadable` (a file herd couldn't open, or no line of it reads as the harness's transcript), `unsupported` (Cursor, or a harness herd reads no transcript of) or `off` (`[transcripts]` names no folder for its harness), `why` says more, and `files` is a JSON array of `{mtime, path, size}`, the files read. herd keeps a file it found under an earlier harness session id while the file is there, since a Claude Code `/clear` changes the id. A session that ended 10 minutes before a good read, or a day before a failed one, is settled and not looked at again.
- `lane_spend` has one row per lane with a `[budget]`: what the lane's sessions spent on the local day from `day` to `until` (the next local midnight), in millionths of a dollar, as herdd last counted it. herdd replaces the rows on every look. `decide()` holds a start of new work in a lane whose row says it spent its budget ([profile.md](profile.md) section 3, "`[budget]`"). With `[budget] total` the lane named `*` holds the day's total, everything herd counted, herd's own calls included, and holds starts of new work anywhere the same way. A row whose `until` has passed counts as a new day with nothing spent; a lane with a budget and no row, or a row herd can't read, counts as over (fail closed).
- herd's own calls, the judge's and the supervisor's, have no transcript to read. What their program reported they cost is in the counters `judge-usd` and `supervisor-usd`, and a call that reported nothing in `judge-unpriced` and `supervisor-unpriced`, per local day (below). The ledger adds them to the day's total and to the roles `judge` and `supervisor`.

### Column notes

| Column | Meaning |
| --- | --- |
| `plans.state` | no command sets `archived` |
| `plans.source_kind`, `source_ref` | where herd reads the plan from: `none`, `markdown_dir` (a `[[plans]]` folder, section 10a), `linear` (the Linear intake, section 10b; `source_ref` is the team key) or `intake` (the issue intake, section 10c; `source_ref` is `label:` and the label) |
| `items.blocked_from` | the state a blocked item returns to |
| `items.base_sha` | the default branch's head when the item went `running` |
| `items.land_sha` | the commit named as the landed change |
| `items.done_ref` | what made the item done, such as the merge commit |
| `items.verdict`, `verdict_sha` | the latest counted review verdict, and the commit it was given for |
| `items.note_path` | the plan note the item comes from (section 10) |
| `items.extra` | JSON for keys with no column: `harness`, `perm`, `model`, what plan notes leave (section 10), what the Linear intake keeps (section 10b) and what the issue intake keeps (section 10c) |
| `item_deps.note` | `'note'` on an edge a plan note made |
| `reports.item_id` | NULL for a `session.finish` text with no item |
| `sessions.role` | NULL for an agent herd didn't start; herd never acts on those until you adopt one (`session.adopt`) |
| `sessions.state` | `starting`, `live`, `exited` or `lost` ([section 5](#session-states)) |
| `sessions.harness_session_id`, `harness_session_path` | the harness's own conversation id, or its file path |
| `sessions.perm` | the last known permission mode, from the start and from hooks |
| `sessions.status` | herdr's last status; `idle` and `done` both mean resting |
| `sessions.blocked_kind`, `blocked_text` | from a hook, herd's Pi extension or `herd ask`; kind `unknown` from screen detection |
| `sessions.terminal_id`, `pane_id` | where the session runs; one session per terminal |
| `sessions.contract_via` | `first_prompt` for an agent herd adopted: herd types the line that sends it to `herd contract`; NULL otherwise, and again after its `session.restart` |
| `sessions.composer_dirty` | herd typed text and no turn started, so it types nothing more ([harness.md](harness.md) T5) |
| `sessions.harness_version` | the version the session started with, whose composer patterns apply |
| `sessions.completion_seq` | herdr's `completion_seq` for the agent as herd last read it: `0` when herdr reported none, NULL until the first reading, and after a restored binding until the first reading at rest (section 5, "Finished turns") |
| `sessions.last_turn_done_at` | when herd last saw the session finish a turn |
| `events.cause` | the command or event that led to the event |
| `events.actor_*`, `channel` | set by herdd, never taken from the caller |
| `commands.level`, `trace` | what `decide()` returned, and why |
| `commands.approved_by` | who let an `approved` act command run: `owner` when you approved it on the board or sent it there yourself, `herd` when `decide()` approved it at `auto` with no click. Set when the command becomes `approved`, cleared when it goes back to `suggested`, and kept from then on. NULL for a command that was never approved, and for one stored before the column: herd counts that one as its own (section 7) |
| `commands.rendered` | the exact text to be typed, fixed when the command is made |
| `commands.started_at` | committed with `running` before any side effect |
| `facts.head`, `incidents.head` | the subject's head commit, or an episode marker (section 6) |
| `incidents.source` | `herdr`, `report` (a hook, the extension or `herd ask`) or `herd` |
| `grants.plan_id`, `repo` | scope: both NULL for everything, both set for one plan on one repository |
| `grants.kinds`, `level` | the act kinds a grant raises, and to what level (`click` or `auto`) |
| `grants.lane`, `light` | for a lane grant (`origin` `lane`): the lane it switches and the light, `dim` or `dark`; `plan_id` and `repo` are NULL then, the lane's match is the scope. NULL for every other grant |
| `policy_state` | `pause` (`0` or `1`; a missing row means paused), `ack:<file>` (the acknowledged copy's hash), `guard:<session>` (a session's guard mode as JSON: `mode` `free`, `guarded` or `held`, `by` `{kind, id}`, `since` in ms, `reason`, and `back_to`, the mode a hand back returns it to; no row means `free`, and a row that doesn't read as a guard counts as `held`; [wire.md](wire.md) section 8, "Take over and hand back") `supervisor` (`off`, `on_call` or `on_shift`, or for a switch with an end JSON: `mode`, `until` in ms and `back_to`, the mode herd puts it back in then; a missing row means `off`, and a row that reads as neither counts as `off`; `set_at` is when it was last switched) and `start:<lane>` (a lane's later start as JSON: `light`, `starts_at` and `until` in ms, and `command`, the `lane.switch` that set it; the row goes when the lane opens or the start is cancelled; [wire.md](wire.md) section 8) |
| `lit_holds` | one row per hold of a forced Lit; an item is forced Lit while it has a row. `source` is what made the hold (`move`, `hard_stop`, `band`, `breaker`, `budget`, `force` or `takeover`). `holder` is empty for a source with one hold per item (`move`, `hard_stop`, `band`, `breaker`, `budget`), the caller for a source with one hold per caller (`force`: `owner`, `local`, `session:<id>`, `supervisor`), and the session's id for `takeover`, one hold per session taken over. `by_kind` and `by_id` are the caller the hold was made for, `made_at` when, and `cause_seq` the `policy.tightened` event that made it. A hold made again in the same place replaces its row; `lit.clear` deletes the rows it lifts, and a hand back its session's `takeover` row |
| `consumers` | saved cursors: `inbox` (what you've seen on the board), `herdd:rules`, `herdd:notices` (the last notice given to the `[notices]` program), one per session (named by its id), and `local:<name>` for your shells (`herd events --ack`, `local:default` without `--consumer`) |

The `plan_id`, `item_id` and `session_id` of events and commands aren't checked against their tables. What each kind of event carries in `payload` is in [wire.md, "Event kinds"](wire.md#event-kinds).

A command id sent again with the same kind and params returns the stored command. Anything else with that id is `id_conflict`. `expires_at` is set on every act command, and on a loosen command stored `suggested` unless herdd filed it as an `ack`.

### Counters

A counter row is a name, a window start (Unix ms) and a count `n`. herd adds to it with S11 and reads it back to cap, to remember that something happened once, and to sum up a day. "Local day" means the window is the local midnight the day starts at.

| Counter | Counts | Window |
| --- | --- | --- |
| `rule:<rule id>` | the rule fired in that period (`n = 1`) | the period's start; 0 for a rule that fires once |
| `rule-skipped:<rule id>` | a period the rule skipped | the period |
| `rate:<rule id>`, `rate-skipped:<rule id>` | the rule's runs against its rate, and a run the rate held back | the rate's window |
| `digest` | the morning digest was written | local day |
| `judge:<session>` | one stretch the judge was asked about | when its `session.idle_stuck` opened |
| `judge-usd`, `judge-unpriced` | what the judge's program reported it cost, in millionths of a dollar, and its calls that reported no cost | local day |
| `head:<item>` | the breakers: one row per head of the item's PR | when herd first read that head |
| `tree:<item>:<tree>` | the heads that held that tree | |
| `ci:<item>:<hash>` | the heads that failed CI with one failure signature (`hash`: the first 16 hex digits of its SHA-256) | |
| `fix-head:<item>:<head>`, `fix:<item>` | a reviewer asked to fix that head, and one row per such head | |
| `supervisor:<signal key>` | the signal woke the supervisor or was dropped, so it never wakes it again | 0 |
| `supervisor-wakes`, `supervisor-usd`, `supervisor-unpriced` | its wakes, what its program reported it cost (millionths of a dollar), and its calls that reported no cost | local day |
| `supervisor-stopped`, `supervisor-filed` | the notice that the day's budget is spent, and the commands it filed on shift | local day |
| `supervisor-tells` | one row per card it put in front of the owner; its fuse counts the last hour | the card's time |
| `supervisor-summary` | one row per card that summed up a shift; the next card starts after it | when herd posted it |
| `review-cap:<item>:<sha>` | herd told the owner the item had all its `[reviews]` rounds when its ready gate passed that head, so it tells once a head | 0 |
| `newer:<harness>:<version>:<checks>` | herd typed into that harness version on another version's checks, and said so once (`harness_version` notice) | |
| `budget-warn:<lane>`, `budget-over:<lane>`, `budget-uncounted:<lane>` | the budget notices of a lane, and with `*` for the lane, of the day's total; one row each | local day |
| `grades-meets:<lane>`, `grades-below:<lane>` | herd told the owner the lane meets the bar, or fell below it; the newer of the two is what herd said last ([profile.md](profile.md) section 3, "`[grades]`") | when herd said it |
| `revert:<item>` | herd counted a revert of the item's merged pull request; one row, so it counts once | when herd counted it |
| `lane-open:<lane>` | an opening of the lane's schedule herd opened, or passed over while paused, after it ended or because it had no length ([profile.md](profile.md) section 3, "Schedules") | the opening's start |
| `lane-skipped:<lane>` | an opening you skipped | the opening's start |
| `linear-took:<agent session>`, `linear-ask:<agent session>:<incident>`, `linear-end:<agent session>` | herd put that activity on the Linear agent session; one row each (section 10b) | the time |
| `linear-stop:<activity>`, `linear-stopped:<agent session>` | herd answered that stop, and puts nothing more on that session | the time |
| `intake-picked:<item>`, `intake-pr:<item>:<pr number>`, `intake-done:<item>` | herd posted that line on the item's issue; one row each (section 10c) | the time |

The `[caps]` of `policy.toml` keep no counter: herd counts a session's commands of the kind in `commands` instead.

## 4. Work items

There is one kind of item. Its `done_rule` says how herd learns that it's done.

| `--kind` | `done_rule` | Repository | For |
| --- | --- | --- | --- |
| `pr` | `pr_merged` | required to start | a change that goes through a pull request |
| `direct` | `commit_on_default` | required to start | a change that lands straight on the default branch |
| `research` | `report_accepted` | optional | an investigation whose output is a report |
| `task` | `manual` | optional | anything else |

Only `pr_merged` is detected: herdd marks a `pr` item `done` when its PR merges. Items of the other kinds stop at `ready` (see [What herd doesn't do yet](../guide/limits.md)).

### Item states

An item is open while it is `todo`, `running`, `draft`, `blocked` or `ready`, and it ends `done` or `closed`. These are the moves herd makes:

```mermaid
stateDiagram-v2
  [*] --> Open
  state Open {
    [*] --> todo
    todo --> running : a worker starts
    running --> draft : milestone draft
    running --> blocked : milestone blocked
    draft --> blocked : milestone blocked
    blocked --> running : unblocked
    blocked --> draft : unblocked
    running --> ready : the ready gate passes
    draft --> ready : the ready gate passes
    ready --> draft : fix verdict or milestone draft
  }
  Open --> done : its PR merged
  Open --> closed : PR closed, issue left or closed by hand
  closed --> Open : its issue is handed back
```

| From | To | When |
| --- | --- | --- |
| `todo` | `running` | a worker session for the item becomes `live` (`why`: `worker live`) |
| `running` | `draft` | milestone `draft`: the PR is open, the branch pushed or a report filed |
| `running`, `draft` | `blocked` | milestone `blocked` |
| `blocked` | the state it left | milestone `unblocked`, or any later milestone, which first returns and then applies |
| `running`, `draft` | `ready` | milestone `ready`, if the ready gate passes |
| `ready` | `draft` | a counted `fix` verdict (`why`: `verdict fix`), or milestone `draft` |
| any but `done`, `closed` | `done` | the `pr` item's PR merged |
| any but `done`, `closed` | `closed` | the PR was closed without merging (`pr closed`), its issue left while it was `todo` (sections 10b and 10c), or you closed it (`item.close`, "Closing an item" below) |
| `closed` | `todo` | its issue was handed to herd again, for an item herd closed because the issue left (`why`: `issue handed to herd again`) |

Each transition appends `item.state` with `from`, `to` and `why`; a milestone's `why` is `milestone <name>`. Anything else is refused with `precondition`. For a merge, `why` is `pr merged while herd watched` when herd watched it happen (the snapshot it had stored for the pull request said `open`), and `pr already merged` when it didn't: the first snapshot it stored already said `merged`, or the item was recorded on a pull request stored as merged. A database can also hold `pr merged`, which doesn't say whether herd watched.

An item doesn't have to start at `todo`. A plan note's `prs:` entry (section 10) or a `plan.import` makes it in the state it names, and an import with `overwrite` sets that state on an item herd has, outside this table (`why`: `import overwrite`).

### Who may write an item

| Caller | May send |
| --- | --- |
| the item's worker | `item.set`, milestones and `item.report`, for its own item |
| a reviewer started for the item | `item.verdict` and `item.report`, for that item; its `merge` counts as `fix` without evidence for every "Done when" bullet |
| the plan's planner | `item.create`, `item.set` and `item.verdict`, in its own plan |
| you, on the board | everything |
| a `local` caller (no session matched) | `item.create`, `item.set`, `item.report`, milestones and `item.close`, marked `"unattributed": true` |

A milestone with `--force`, `item.verdict` from a `local` caller, `plan.register` over a live planner and `plan.import` with `overwrite` need your approval. From anyone but you they're stored `suggested` (the CLI exits 8). A verdict from the item's own worker is refused. `item.close` is yours alone, on the board or from a shell: no session sends it, the plan's planner included.

### Closing an item

Items herd will never finish stay where they are: one whose plan note went away (`note_lost`, section 10a), one whose worker was lost, one you dropped. `herd item close REF [--reason TEXT]`, or **Close item** on the board, closes one ([wire.md](wire.md) section 8, `item.close`). It's a record: it changes herd's own tables only and runs at once, like your other bookkeeping, so there's nothing to approve and no level to set.

- It refuses an item that a `starting` or `live` session works on, or that a start of it is on its way to (`precondition`, `live_session`). Close the session first, or let it be lost. A `lost` or `exited` session doesn't count.
- It refuses a `done` item (`precondition`, `state`). A closed item stays closed: closing it again changes nothing.
- It appends `item.state` to `closed`, with your reason as `why` (`closed by hand` without one). It stops no session, closes no pull request and removes no worktree. There's no command to reopen it ([What herd doesn't do yet](../guide/limits.md)).

What a closed item means elsewhere:

- **Items that depend on it** wait: an item is startable only when every item it depends on is `done`, so they aren't startable and herd dispatches none of them while the dependency stands. The answer lists them in `dependants`, and the CLI names them. Drop the dependency (`herd item set ITEM --depends-on -REF`) or close them too.
- **Dispatching**: a closed item is never startable, so herdd files no `dispatch.next` for it and withdraws one that waits (`dismissed`, `not_ready`). A `session.start` of it is refused (`state`) unless it resumes a conversation, so a card that waits for it is refused when you approve it.
- **The board**: it counts under `closed` in its plan, and drops out of `orphans` and of the backpressure queue ([profile.md](profile.md) section 3, "`[backpressure]`").
- **Grades**: a closed item is a run when a reviewer gave it a counted verdict, as a closed pull request makes one; one you closed by hand also counts as an override of yours ([profile.md](profile.md) section 3, "`[grades]`").
- **Linear**: herd answers the issue's agent session with its `response`, as for any closed item, and a stop or a change in Linear never opens it again. Only an item herd closed because its issue left (`extra.linear_closed`) comes back when the issue does (section 10b).
- **Issues**: herd posts no line on the issue of a closed item. Only an item herd closed because its issue left (`extra.intake_closed`) comes back when the issue does (section 10c).
- **The forge**: a merge seen later doesn't move it to `done`, and a pull request closed later changes nothing. herd never writes to GitHub for it.
- **Plan notes**: its note keeps it in step (title, repository, dependencies), and a note that comes back clears `note_lost`, but never its state.

### Ready gate

| `done_rule` | `ready` is accepted when |
| --- | --- |
| `pr_merged` | a PR is recorded and open, GitHub has reported the checks on its head and none is failing or pending, no counted review thread is open, and a report is filed |
| `commit_on_default` | never without `--force` (Known limits, item 2) |
| `report_accepted` | a report is filed |
| `manual` | always |

For a `pr_merged` item herdd reads the PR from GitHub right then, and answers `precondition` with reason `facts_stale` if that fails. Checks count only when they ran on the PR's head: while GitHub still shows the checks of an older commit, the gate fails and says so. A gate that passes records the head it passed in the milestone's result (`{"gate": {"head": ...}}`); the merge act names that head ([wire.md](wire.md) section 8, `pr.merge`). `--force --reason <text>` skips the gate, with your approval, and records no head.

### Starting

An item is startable when it's `todo`, every item it depends on is `done`, and no worker for it is `starting` or `live`. `item_deps` holds direct edges only, and an edge that would close a cycle is refused.

`session.start` and `pr_session.start` answer `precondition` with one of these reasons:

| Reason | When |
| --- | --- |
| `worker_exists` | a worker for the item is `starting` or `live` |
| `worktree_exists` | `wt` already has a worktree for the item's branch |
| `repo` | a `pr` or `direct` item has no repository, and the request names none |
| `state` | the item isn't `todo`; for a `pr_session.start`, the PR isn't open, or the `adhoc` item that tracks it is closed |
| `no_resume` | a resume, and the harness manifest has no resume arguments |
| `render` | the first prompt, or a routine's prompt, doesn't render |
| `facts_stale` | a `pr_session.start`, and herd hasn't read that PR from the forge |

`force` on `session.start` skips `worktree_exists` and nothing else. A resume skips `state` and `worktree_exists`: it continues the item's work where it was.

One worktree doesn't raise `worktree_exists`: the one a start of the item itself left behind when it met a herdr outage. That start ended `failed` with reason `herdr_unavailable` after its `worktree` step, it wasn't itself a `force` or a resume, and no `session.start` or `dispatch.next` of the item has run to an end since. A later start that ended `failed` with reason `herdr_unavailable` before its own `worktree` step isn't counted there: it started no agent and made no worktree, so the worktree is still the item's to use when herdr goes away twice in a row. No agent was started in that worktree, so the next start of the item runs in it.

#### Dispatching the next item

herdd dispatches only while the approved `policy.toml` has a `[dispatch]` table ([profile.md](profile.md) section 3). Without it herdd files no `dispatch.next`, and withdraws every one it filed that still waits (`dismissed`, reason `dispatch_off`). The rest of this section is what it does with the table. Whether a command it files runs by itself is the level's to say, and above `click` that needs `max_workers` in the table: without it every `dispatch.next` herdd files is a card ([profile.md](profile.md) section 3).

An item is ready when it's startable, no `session.start` for it waits or runs, the last start of it that ran didn't end `unknown`, its plan is active, and its note names no dependency herd can't see done. herdd looks every second and files `dispatch.next` for each ready item, as itself, at that kind's level ([wire.md](wire.md) section 8). An item with nothing to wait for is ready as soon as it's made. Items of the `adhoc` plan are never dispatched.

Three things a note's `depends_on` can hold make no edge (section 10), and each keeps the item from being dispatched:

- A key no item has yet (`extra.depends_on_pending`). The item waits until that key has an item, and then for that item to be `done`.
- A key herd refused to make an edge for, because the edge would close a cycle (`extra.depends_on_refused`). herd never dispatches the item while its note names that key.
- A dependency in words (`extra.depends_on_text`, unless it is `none` or empty). herd doesn't read it, so it never dispatches the item. Start it with `herd spawn`, or write the dependency as keys.

An item made from an issue that lists no acceptance criteria (`extra.intake_thin`, sections 10b and 10c) isn't ready either, until herd takes the issue again and it lists some. Start it with `herd spawn`.

`session.start` checks none of these: a planner or you can still start such an item.

A readiness begins when the item is made, or when the last item it depends on became `done`, whichever is later. Both are herd's own times, read from the event log: the time of the item's `item.created` event, and for each dependency the time of the event that made it `done` (its newest `item.state`, or the `item.created` it arrived `done` with). `created_at`, `updated_at` and `done_at` on the rows aren't used, because an import or a note writes them. Changing the item begins no readiness, and neither does removing a dependency or adding one and removing it again, so a card you dismissed doesn't come back. Adding a dependency that became `done` after the readiness began does begin a new one, and the item gets a new command. That command is capped at `click` when an earlier one was an answer (below).

- An item gets one `dispatch.next` for each readiness. Whatever became of that command, herdd files no second one at the same level: not after you dismissed it, not after it ran and failed, not after the deny list refused it. Only herdd's commands and yours count. One that another caller sent was refused (`not_allowed`) before herd looked at the item, and changes nothing.
- It files again when the level has risen since: a card that expired, or one stored `observed` or refused only for its level (`level_off`, or `level_observe` right before herd acted), is filed again when `decide()` now gives a higher level than it had then. A card that still waits is withdrawn (`dismissed`, reason `superseded`) and filed again when herd may now run it itself. The other way round as well: a command that waited to run by itself (stored at `auto`; a limit or pause sent it back) is withdrawn the same way and filed again as a card when `decide()` no longer lets it run, because `max_workers` is gone or the level fell. A command herd had approved that went back because its level fell right before herd acted (section 7) is a card already, stored at the level it has now: it is left alone like any card, and filed again only when herd may run it itself once more.
- A command the start's checks refused for something the item lacks (`repo`, `worktree_exists`) counts only until the item changes (its newest `item.created`, `item.changed` or `item.state` event is later than the refusal): then herdd files again. That change is later than any merge that led to the item, so the new command is capped at `click` (below). One `item.changed` is never counted as a change, here or below: the branch a start recorded on the item for the worktree it made (`git.create = "herd"`), when that start then ended `failed` with reason `herdr_unavailable`. The event names that start as its `cause`.
- A command that a `[dispatch]` limit or pause sent back to wait, and that expired there, doesn't count: it reached neither you nor a run.
- A command that ended because the item wasn't ready (someone else started it first) doesn't count: if that start fails and the item is still `todo`, herdd files again.
- A waiting `dispatch.next` whose item stopped being ready is withdrawn (`dismissed`, reason `not_ready`).
- A command that met a herdr outage doesn't count: one `refused` with reason `herdr_down`, or one whose start ended `failed` with reason `herdr_unavailable` (herdr went away before the start's `agent.start`, [wire.md](wire.md) section 8). herdd files the item again when herdr is back, and raises no notice for either. What the failed start had done by then costs the item nothing: its worktree is used by the next start ("Starting" above), and the branch it recorded on the item is no change of the item, so the new command runs by itself if the first one did.
- Nothing is filed while herd is paused, while another herd acts on the same herdr, while herdr isn't connected, or without room under a `[dispatch]` limit. Items are taken oldest readiness first. A readiness that began during a herdr outage is filed when herdr is back.
- A card waits `[watch].suggestion_ttl_h` hours, as a rule's suggestion does.
- herdd files at most 8 `dispatch.next` for one item in an hour, whatever became of them. The bound is there in case the rule ever disagrees with itself, and it never stops an item for good.

Above `click`, herd runs a `dispatch.next` by itself only when `[dispatch]` sets `max_workers` and a merge it watched led to the item. The item has at least one dependency. Of the events that made its dependencies `done`, the newest is an `item.state` to `done` with `why: "pr merged while herd watched"`, and that event is newer than the item's newest `item.created`, `item.changed` or `item.state` event (a dependency added or removed is an `item.changed`; the branch recorded by a start that met a herdr outage isn't counted, as above). Any other ready item is capped at `click` by `decide()` ([profile.md](profile.md) section 3, step 4).

So four kinds of finished dependency lead to no start: one whose pull request herd found already merged (`why: "pr already merged"`), one recorded with `why: "pr merged"`, which doesn't say whether herd watched it, one that arrived `done` from an import or a plan note (it has no `item.state` event), and one an import overwrote to `done` (`why: "import overwrite"`). Only the order of events in herd's log counts, never a date on a row.

An answer about an item outlasts the readiness it was given in. A `dispatch.next` of the item, from herdd or from you, is an answer when you dismissed it, when it ran (`done`, `failed` or `unknown`), or when it was `refused` for anything but its level (`level_off`, `level_observe`), the item not being ready, or something the item lacks (`repo`, `worktree_exists`). One that expired, was stored `observed`, or that herdd withdrew is no answer. Once an item has an answer, every later `dispatch.next` herdd files for it is capped at `click` by `decide()` as well, whatever led to the item. So a dependency that is added to an item whose card you dismissed, and that then merges, gives the item a card and never a start.

When a `dispatch.next` herdd filed is refused or fails, herdd raises a notice about the item with the reason, except when the command was refused only for its level, when the item was only not ready any more, and when herdr wasn't connected.

For the limits, a worker counts while its session is `starting` or `live` and its item is neither `done` nor `closed`, and so does an approved start of a worker that has no session yet. A `dispatch.next` that herd would run itself needs room among those. A new card needs room among those and the cards that already wait for you, so a waiting card holds back another card but never a start.

## 5. Sessions

herdd creates a session row when it starts an agent, and when it first sees an agent it didn't start (with `role` NULL), which it binds at once. A plan note or a `plan.import` can also make a row, `lost`, for a planner or worker that ran before herd knew of it.

You can adopt such an agent ([wire.md](wire.md) section 8, `session.adopt`): while its row is `live` and bound, it can become a planner, a worker or a desk in place. The row keeps its id, pane and terminal and gets the role, with its plan or item, and the agent's herdr name. Its `perm` stays NULL, since herd gave it no flags. A binding herd took for restored becomes herd's own with a new `session.bound`, so `bound_by_herd` holds for the row from then on, as for a session herd started. A planner becomes its plan's planner, and a worker's `todo` item goes to `running`, as when a worker herd started goes live.

### Session states

A session is `starting` (start issued, agent not seen yet), `live` (bound to a pane), `exited` (ended on purpose, never bound again) or `lost` (gone without herd closing it). A `lost` row keeps its `pane_id` and can be bound again. Each move appends `session.started`, `session.bound` or `session.ended`.

```mermaid
stateDiagram-v2
  [*] --> starting : herd starts or sees an agent
  [*] --> lost : a plan note or an import
  starting --> live : bound to its pane
  lost --> live : found again
  live --> starting : session.restart
  lost --> starting : resumed
  starting --> lost : never seen, or its resume failed
  live --> lost : gone from herdr
  starting --> exited : start failed, or closed
  live --> exited : closed
  lost --> exited : closed
  exited --> [*]
```

- A restart or a resume starts the row again in place, unbound, with the same plan, item, role and name. It never passes through `exited`.
- A restart that fails after the close ends the row `lost`, so it can be restarted again.
- A row ends `lost` when its agent is missing from two snapshots in a row, its pane can't be restored, another agent holds its terminal, or a start is never seen. It keeps its pane, the last place herd knew it (order 2c below).
- A `session.close` that runs ends the row `exited` and clears its pane.

### Matching agents to sessions

On each herdr snapshot herdd matches agents to sessions in this order, stopping at the first match:

| Order | Match |
| --- | --- |
| 1 | herdr's `agent_session` equals the stored harness session id or path |
| 2 | the same `terminal_id`, within one herdr lifetime |
| 2b | a call or hook report naming an unbound session, from a pane where herdr lists an agent of its harness |
| 2c | after a herdr restart, or for a `lost` row: an agent of its harness in the stored `pane_id` (the row bound last wins) |
| 3 | for a start herd issued: the agent name, in the pane and terminal herd made for it, within `ready_timeout_ms` plus one poll |

- herdr gives every terminal it opens a new id, made from the clock and a counter, also to each pane it brings back after a restart or a live handoff, and never gives an id out again. Pane ids survive a restart; terminal ids don't. So a binding is of this herdr lifetime when herd made it since herdd connected to herdr, or when herdr has listed its terminal since then.
- A herdd restart or a reconnect to the same herdr keeps every binding whose terminal herdr still lists. herd reads, focuses, types into and closes those panes as before, also within the reconnect grace. After a herdr restart no stored terminal is listed, and order 2c applies.
- The harness's reference can be missing or change ([harness.md](harness.md) section 3, step 7), so order 1 never unbinds a session that order 2 or 2b still matches. A Pi path counts once its file exists.
- A name alone or a pane alone never matches outside order 2c: you may run an agent of the same name, and herdr reuses a closed pane's id.
- A `starting` session not matched in time becomes `lost` and opens `session.gone`. So does a session whose terminal now holds a different agent; the new agent gets a row of its own.
- A binding herd didn't make itself (orders 1 to 2c, on an unbound or moved session) is marked `"restored": true`, sets `perm` to NULL and raises a notice suggesting `session.restart`. A restored pane has none of herd's flags ([harness.md](harness.md) section 3). When the agent is a new one (a terminal herd never bound the row to) and the session started in a sandbox or its lane is dim or dark, herd also holds the session until `session.restart` ([profile.md](profile.md) section 5, "Sandbox").
- A `session_start` report sets the harness session id when it's NULL, and replaces it only when its `source` is `clear`, `resume`, `compact`, `fork` or `new`. `ctx.harness_session` (the manifest's `id_env`) sets it when NULL, and replaces it only when herdr agrees. Any other different id is a nested run (`session.nested`) and changes nothing.
- Resuming uses the row that holds the id. A `lost` row starts again in place, keeping its plan, item and role. A `live` or `starting` one answers `precondition` (`in_use`). An `exited` one hands the id to a new row. `session.restart` restarts its own row in place. This is how `herd plan PLAN --resume SID` binds the planner row a hub note created (section 10).
- While herdr is unreachable, and for 30 seconds after it reconnects, statuses are `unknown` and no session changes state.

### Finished turns

A session can come to rest without having done anything. An agent that goes straight to rest when it starts, one that answers a dialog as it starts, a status herdr is unsure of for a moment and a reconnect all end in `idle`. herd counts none of them as a finished turn.

herdr gives each agent a `completion_seq`. It sets it when the agent comes to rest after herdr saw it work, and clears it at the agent's next change of state. herd stores the last value it read in `sessions.completion_seq` and compares:

| herdr reports | herd reads |
| --- | --- |
| a number that differs from the stored one | a finished turn, also one that started and ended between two polls |
| the same number again (a reconnect, a herdd restart, `idle` to `done` and back) | nothing |
| no number, the agent rests, and the stored status is `working` | a finished turn. herdr numbers every rest that follows work, so the agent's state changed again and cleared the number before herd read it |
| no number, in any other case | nothing: the agent works, or it came to rest without having worked |
| a number, and the stored one is NULL | nothing: that turn ended before herd watched. The number is stored and the next change counts |

The stored status is never older than herd's connection to herdr: every connect sets it to `unknown` first. herdr before 0.9.2 reports no `completion_seq`, so only the third row applies to it: a session that rests after `working` finished a turn.

herd can't tell a moment of `working` from a short turn. herdr numbers the rest that follows either one, and herd counts it.

The stored value is NULL until the first reading for an agent herd didn't start and for a session from before herd kept it.

Starting isn't a turn. An agent that loads a conversation when it starts shows `working` and then rests, and herdr marks that rest as completed work. Nothing was done, so herd doesn't count it:

- An agent herd starts, restarts or resumes is bound once it rests. herd stores the number of that rest with the binding, or `0` when it has none. Only a turn that finishes later counts, also a first turn that ends before herd's next reading.
- A restored agent is one that herdr or you started again with its resume command ([harness.md](harness.md) section 3). herd finds it in a terminal the row didn't have. After that binding the stored value stays NULL until herd first reads the agent at rest, and that reading is never a finished turn, whatever number it carries. The turn after it counts. If the restored agent was in a real turn when herd first read it, that one turn isn't counted.
- A pane that only moved keeps its terminal and its agent. Its binding is marked `restored` too, but the stored number stays, and the turn the agent is in counts when it ends.
- herd can't do this for a start it couldn't follow until the agent rested: one whose command ended `unknown` (order 3 binds it later, with `0`), or one that failed with the agent still listed, for example at a trust dialog. If that agent shows `working` before its first rest, the rest counts as a finished turn.

A finished turn sets `last_turn_done_at` and opens `session.turn_done` (section 6). It doesn't count while the session's `session.close` runs, or while a `session.turn_failed` is open.

## 6. Facts, incidents and what they lead to

A source gives herdd the whole current state of one subject. In one transaction herdd stores it, appends `fact.changed` when it differs from the last one, and opens or closes incidents. A source that fails keeps the last snapshot and appends `forge.failed`.

| Source | Subject | `head` |
| --- | --- | --- |
| `forge` | `pr:<owner>/<repo>#<n>` | the PR's head commit |
| `artifacts` | `session:<session id>` | the newest `updated_at` |

An `artifacts` snapshot lists the pages a session made ([wire.md](wire.md) section 12). A `forge` snapshot holds the PR's `state`, `draft`, `visibility`, `head`, `base`, `merged_sha`, `mergeable`, `behind`, `checks` (a `state`, the names of `failed` checks and of `pending` ones, `sha`, the commit they ran on, and, when a failed check says more than its name, `error`: the first line of the first such check by name, at most 200 characters), `review` (GitHub's review decision) and `threads` (`unresolved`; the `counted` open threads; the `newest` counted comment and its time; a `list` of counted threads). PRs read only for the board's PRs screen have `full: false`, and their `threads` holds only `unresolved`. A full read also holds the PR's `labels` (names) and `files`, the paths of the files it changes (at most 100), with `files_total`, how many it changes in all; when GitHub answers without the files or the labels, the snapshot leaves them out, which reads as "not read", never as none. Lanes and hard stops read them, and the bands read `additions` and `deletions` too ([profile.md](profile.md) section 3). It holds `commits`, the PR's last 20 commits, each with its `sha` and `by`, the account that made it (null when GitHub ties it to no account), and `base_checks`, the checks of the base branch's head in the shape of `checks`. The breakers read them. `tree` is the head commit's tree, when GitHub gives it: two heads with one tree hold the same files.

```json
{"source":"forge","subject":"pr:example-org/app#12","head":"9f2c1ab",
 "snapshot":{"state":"open","draft":false,"visibility":"private","head":"9f2c1ab","base":"main",
             "mergeable":"conflict","behind":true,"checks":{"state":"failure","failed":["build"],"sha":"9f2c1ab"},
             "review":"none",
             "threads":{"unresolved":2,"counted":["T_41"],"newest":"T_41","newest_at":"2026-11-27T10:02:11Z"},
             "merged_sha":null},
 "fetched_at":1795000980120}
```

herdd reads GitHub with one GraphQL query per poll, through `gh` with `[forge].account`. It polls every `forge.poll_active_s` while a session herd started is live or the board is open, otherwise every `forge.poll_quiet_s`, and at once after an acknowledgement. It reads your open PRs in `[forge].owners` briefly, and the PRs of open items in full. It finds the PR an item's worker opened by the item's repository and branch.

While the approved `policy.toml` has `[grades]` and a lane, the poll's query also reads the newest 100 commits of each branch that a graded run's merged PR went into, at most 10 branches a poll. A commit newer than the run's merge commit that reverts the PR ([profile.md](profile.md) section 3, "`[grades]`") counts once in `revert:<item>` and raises a notice of kind `revert` about the item, in the same transaction as the snapshots.

While the approved `policy.toml` has a lane and `[hard_stops]`, each full read of an open PR also checks its files against the hard stops, in the same transaction as the snapshot. A file that matches, more files than herd read, or a full read GitHub answered without files, puts a hold of source `hard_stop` on each open item recorded on that PR, once per head, and raises a notice. A later head that still changes such a file holds the item again, also after you cleared it.

While the approved `policy.toml` has a lane, each read of an open PR also checks it against the band of each open item's lane ([profile.md](profile.md) section 3, "Bands"), in the same transaction. A label above the band, or more files or lines than it takes, puts a hold of source `band` on the item, once per head, and raises a notice of kind `band`. A missing label, or one herd hasn't read, makes no hold.

Each read of an open PR that differs from the last also tells the breakers about the items recorded on it, in the same transaction ([profile.md](profile.md) section 3, "`[breakers]`"). The first read of a new head counts in `head:<item>` and its tree in `tree:<item>:<tree>`; a head whose `pr.ci_failed` opened counts in `ci:<item>:<hash>`, the hash of its failure signature (the failing checks' names and `checks.error`). A new head whose tree an earlier head held, other than the head just before it, or a signature that reaches `ci_rounds`, opens `session.looping` for the item's live worker.

On a new head, for an item a lane's switch reaches (its lane is dim or dark), herd also compares the head's `commits` with the last read's: a new one whose `by` is another account opens `pr.foreign_commit`. A file of the new head outside the `match.paths` of the lane the item was in at the last read opens `pr.out_of_scope`. On every full read, failing `base_checks` open `pr.base_red` for each such item. A counted `fix` verdict from a reviewer session counts its head in `fix-head:<item>:<head>` and each new head in `fix:<item>`; reaching `fix_rounds` opens `item.fix_rounds` while a switch reaches the item.

A review thread counts while it's unresolved and unanswered, and its first comment's author counts: `OWNER`, `MEMBER` or `COLLABORATOR`, anyone when `thread_authors = "anyone"`, and a bot only when `allow_bots` names it. It's answered when the PR's author has commented after the last counted comment. A thread the PR's author started stays counted until it's resolved, because your notes and the worker's replies come from the same account.

### Incidents

An incident is the tuple (`kind`, `subject`, `head`) and opens at most once, so `head` names the episode. `signal.<kind>` is appended when it opens. Whether the command it leads to is observed, suggested or run depends on that kind's level ([profile.md](profile.md) section 3).

| Signal | Opens when | Closes when | Leads to |
| --- | --- | --- | --- |
| `pr.ci_failed` | a check failed | checks pass, or the head changes | `nudge.ci` to the item's worker |
| `pr.conflict` | `mergeable = conflict` | mergeable, or the head changes | `nudge.conflict` |
| `pr.behind` | behind, after another item's PR merged into the same base | not behind, or the head changes | `nudge.conflict` |
| `pr.threads` | counted threads, the newest older than the quiet time | none counted, or the head changes | `nudge.comments` (capped per session) |
| `pr.changes_requested` | changes requested | the decision or the head changes | `nudge.comments` |
| `pr.merged` | merged | at once | the item becomes `done` |
| `pr.closed` | closed without merging | at once | the item becomes `closed`, and a notice |
| `plan.batch_done` | a merge made another item of the plan startable | at once | nothing by itself; with a `[dispatch]` table, `dispatch.next` is filed for each item that became ready, once herdr is connected (section 4) |
| `session.blocked` | status `blocked`, or a `blocked` report | not blocked any more | a Needs you row |
| `session.turn_done` | the session finished a turn (section 5, "Finished turns") | the next `working`, or the next finished turn | a Finished row |
| `session.turn_failed` | herd's Pi extension reports a failed model call, or Claude Code's `StopFailure` hook a usage limit | the next turn starts | a notice with the error, instead of `turn_done` |
| `session.looping` | the item's PR failed CI the same way at `breakers.ci_rounds` heads, or a new head holds the tree of an earlier one (above) | at once | a hold of source `breaker` on the worker's item and a `breaker` notice ([profile.md](profile.md) section 3) |
| `session.no_progress` | a worker finished `breakers.no_progress` turns (`session.turn_done`) since its last progress, and herd typed into it in that stretch (a nudge or wake that ran). Progress is a new commit on the item's branch, read with git, the first read of a new head of its PR, the session's start, restart or hand back, and for a research item a report of the worker's | at once | the same |
| `session.usage_limited` | the harness reports a usage limit (Claude Code's `rate_limit` or `billing_error`, or a Pi error that reads as one) | at once | the same, instead of the `turn_failed` notice |
| `pr.foreign_commit` | a new head brings a commit another account made, while a switch reaches the item (above) | at once | a hold of source `breaker` on the item and a `breaker` notice |
| `pr.out_of_scope` | a new head changes a file outside the paths of the item's lane, while a switch reached it | at once | the same |
| `pr.base_red` | the base branch's head fails its checks, while a switch reaches the item | at once | the same |
| `item.fix_rounds` | reviewers asked to fix `breakers.fix_rounds` heads of the item, while a switch reaches it | at once | the same |
| `session.idle_stuck` | a worker rests on a `running` or `draft` item, and the profile's limit has passed since its last milestone, its last finished turn or its start, whichever is latest | a milestone, a finished turn, the item leaving `running` and `draft`, or the session ending | `nudge.continue` (capped per session); with a judge, what the judge answers ([profile.md](profile.md) section 6) |
| `session.over_time` | a routine runs past its `max_minutes` | the session ends | `session.close` |
| `session.gone` | a live agent is missing from two snapshots in a row, its pane can't be restored, or a start is never seen | the session is bound again | an Orphans row |
| `report.missing` | the item is `done`, its worker is live, and there's no report | a report, or the session ends | `nudge.report`, once |

The store also knows the kind `item.landed`, which nothing opens: herd doesn't detect a landed `direct` item (Known limits, item 2).

`head` is the PR's head commit for `pr.*` signals, except `pr.threads`, whose head is `<commit>:<newest comment>` so each new counted comment is a new incident. For session signals it is the time the state began, and for `plan.batch_done` the event that made the item `done`. For `session.idle_stuck` that time is when the worker last made progress, so one stretch without progress is one incident, and so for `session.no_progress`, whose head is the time of the worker's last progress (for a commit, its committer time to the end of that second). `session.looping` has `ci:<commit>` or `tree:<commit>`, the head that looped, and `session.usage_limited` the time of the report. `pr.base_red` has `base:<commit>`, the base branch's head, and `item.fix_rounds` the head the last `fix` was for. The four breakers on an item have the subject `item:<id>`. A status change alone neither closes it nor opens another. A finished turn that reaches no milestone closes it, and the next incident needs the whole limit again. `session.over_time` and `report.missing` have an empty head, so they open once per session or item. A nudge with no live worker makes nothing, and the item shows under Orphans.

Besides incidents, these raise a notice: a command ending `unknown`, a loosening that isn't your own action on the board, a pending acknowledgement, a hard-stop hold, a band hold (kind `band`), a breaker that tripped (kind `breaker`, with `signal`, `incident` and `evidence`; one per hold, so a trip while the item's breaker already holds it adds only the signal), `spool.rejected`, the first time herd types into a harness version on another version's checks (`harness_version`, once per version, counted in `newer:<harness>:<version>:<checks>`), an approved srt template whose network lists reached running sessions, or widened so that they didn't (`sandbox`), a worktree herd keeps for you under `[cleanup]` or that `wt rm` kept after all (`cleanup`, [profile.md](profile.md) section 3), an item whose ready gate passed a new head after all its `[reviews]` rounds, or a `review.start` of herd's own that was refused (`review`), and a `[budget]` warned of or spent (`budget`, with `lane`, `total: true` for the day's total, or `item` for an item herd held). Any change to a plan's items rewrites the plan's status file (section 10a).

### Who has news

`inbox` reads ([wire.md](wire.md) section 6) and wakes ([harness.md](harness.md) section 5) both use this rule. An event is never news for the session that caused it, and a signal about a session, or a command typed into it, is never news for that session.

| Reader | Has news from |
| --- | --- |
| a plan's planner | `item.milestone`, `item.report`, `item.verdict`, and `item.state` to `done` or `closed`, for its plan's items; `signal.session.gone` for its plan's sessions |
| an item's live worker | `item.verdict` with `fix`, for its item |
| every session | `message.posted` to it, `spool.rejected` for what it wrote, `cmd.finished` of an act command it sent |
| you (`inbox` on `web`) | `notice.raised`, and `cmd.finished` with status `unknown` |

A reviewer reads only its inbox, whatever filters it asks for. Of the sessions, only its plan's planner may post to it.

### The wake rule

herdd files `session.wake` for a session herd started and bound (not a restored one) when it rests and its oldest unread news is older than `watch.wake_grace_s`. It files at most one per unread event, and none while another waits. `[caps]` limits the wakes given per session, typed or through hooks. When the session reads its news, a waiting wake is dismissed with reason `already_read`. While a breaker or its `[budget] item` holds the session's item herdd files none, and a breaker that trips dismisses the waiting wakes and nudges herdd filed for the item and its worker, and its `dispatch.next`, with reason `breaker`.

## 7. Commands

| Status | Meaning | Final |
| --- | --- | --- |
| `observed` | level `observe`: herd would have suggested it; nothing is shown or done | yes |
| `refused` | a level, rule, check, cap or the caller's rights said no; `reason` says which | yes |
| `suggested` | waiting for you | no |
| `approved` | approved, by you or by level `auto`; waiting for the executor | no |
| `running` | intent recorded; the executor is acting | no |
| `done` | acted or applied; `result` holds the outcome | yes |
| `failed` | acted and failed in a known way | yes |
| `unknown` | the outcome couldn't be established; never retried, and raises a notice | yes |
| `expired` | `expires_at` passed before it ran | yes |
| `dismissed` | withdrawn by you, by the session that sent it, or by herdd when nothing is left to do | yes |

This is the life of an act command, one that does something outside herd's tables:

```mermaid
stateDiagram-v2
  [*] --> suggested : level click
  [*] --> approved : level auto
  suggested --> approved : you approve
  approved --> suggested : paused, or the level fell
  approved --> running : intent recorded
  running --> done
  running --> failed
  running --> unknown
  suggested --> dismissed : withdrawn
  approved --> dismissed : herdd withdraws it
  suggested --> expired
  approved --> expired
```

| Move | When |
| --- | --- |
| (insert) to `refused`, `observed` or `done` | `decide()` says no, the level is `observe`, or the command is done at insert: a record, a tightening, or a loosening by the owner |
| `suggested` or `approved` to `refused` | a check fails at approval or right before herd acts, or the level is `observe` or `off` right then |
| `approved` to `suggested` | herd is paused, `decide()` gives less than `click` at approval or at intent, or a command herd approved by itself is below `auto` now |
| `approved` to `dismissed` | herdd only: a wake whose news was read, a reply whose question was answered, a `dispatch.next` whose item is no longer ready, whose `[dispatch]` table is gone, or that herdd files again because what it would do has changed |
| `suggested` or `approved` to `expired` | `expires_at` passed before it ran |

- A command is inserted with the status `decide()` gave it, together with an event naming it as the cause.
- Record, tighten and loosen commands are stored, applied and finished in one transaction, so they're never `running` or `unknown`. One that needs your approval is stored `suggested` and applied in the transaction that approves it.
- Act commands append `cmd.decided`, `cmd.approved`, `cmd.started` and `cmd.finished`. One a rule files, and a `dispatch.next` herdd files, expires after `[watch].suggestion_ttl_h` hours ([profile.md](profile.md) section 2); others after 10 minutes unless the request says otherwise.
- Only you approve, on the board. Approval and the start of the action both run `decide()` and the kind's checks again ([wire.md](wire.md) section 8). A level below `click` puts the command back to `suggested`, except that right before herd acts level `observe` or `off` ends it `refused`; a failed check ends it `refused` too. A `dispatch.next` past a `[dispatch]` limit goes back to `suggested` as well, with reason `cap`.
- Right before herd acts, who approved the command counts (`commands.approved_by`). One you approved runs at `click` or `auto`. One herd approved by itself at `auto` runs only while its level is still `auto`: when the level has fallen since, because an away window or a lane's switch ended, the item was forced Lit, or `policy.toml` changed, it goes back to `suggested` at the level it has now and waits for your click. Its `reason` says from which level to which and why, the stored `level` and `trace` become those of that decision, with a last trace layer `sent_back` ([wire.md](wire.md) section 8), and `approved_by` is cleared. Nothing but your approval moves it on: herd approves no stored command a second time.
- While paused, approved act commands are stored `suggested` with reason `paused`. `policy.pause` moves every `approved` act command back to `suggested`, and resuming approves nothing.
- At startup every `running` command becomes `unknown`, every unexpired `approved` one goes back to the executor, and the spool is replayed. On SIGTERM herdd stops taking act commands and waits a bounded time for running ones.

## 8. Statement shapes

The store runs these statements exactly as written: appending and reading events, finding startable items, storing and moving commands, snapshots, incidents, counters, grants, cursors, binding a session and setting a policy value.

<details>
<summary>Statement shapes S1 to S15</summary>

```sql
-- S1 append an event (seq is the previous maximum plus one, computed by the writer)
INSERT INTO events (seq, machine_id, epoch, ts, kind, actor_kind, actor_id, channel, cause,
                    plan_id, item_id, session_id, payload)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13);

-- S2 read events after a cursor
SELECT seq, machine_id, epoch, ts, kind, actor_kind, actor_id, channel, cause,
       plan_id, item_id, session_id, payload
FROM events
WHERE seq > ?1
ORDER BY seq
LIMIT ?2;

-- S3 startable items of a plan
SELECT i.id
FROM items i
WHERE i.plan_id = ?1
  AND i.state = 'todo'
  AND NOT EXISTS (
    SELECT 1
    FROM item_deps d
    JOIN items p ON p.id = d.depends_on
    WHERE d.item_id = i.id AND p.state <> 'done')
  AND NOT EXISTS (
    SELECT 1
    FROM sessions s
    WHERE s.item_id = i.id AND s.role = 'worker' AND s.state IN ('starting', 'live'))
ORDER BY i.key;

-- S4 store a command once, already decided (no row returned means the id already exists)
INSERT INTO commands (id, kind, params, actor_kind, actor_id, channel, cause,
                      plan_id, item_id, session_id, created_at, expires_at,
                      level, trace, status, reason, rendered)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
ON CONFLICT (id) DO NOTHING
RETURNING id;

-- S5 record intent before acting (pause is checked in the same statement)
UPDATE commands
SET status = 'running', started_at = ?2
WHERE id = ?1 AND status = 'approved' AND expires_at > ?2
  AND (SELECT value FROM policy_state WHERE key = 'pause') = '0'
RETURNING id;

-- S6 after a restart (one cmd.finished event per returned row, same transaction)
UPDATE commands
SET status = 'unknown', finished_at = ?1, reason = 'herdd stopped while this command was running'
WHERE status = 'running'
RETURNING id;

-- S7 expire (one cmd.finished event per returned row, same transaction)
UPDATE commands
SET status = 'expired', finished_at = ?1
WHERE status IN ('suggested', 'approved') AND expires_at <= ?1
RETURNING id;

-- S8 pause: nothing approved survives it (one cmd.decided per returned row, in the pause transaction)
UPDATE commands
SET status = 'suggested', reason = 'paused', approved_by = NULL
WHERE status = 'approved'
RETURNING id;

-- S9 store a snapshot
INSERT INTO facts (source, subject, head, snapshot, fetched_at)
VALUES (?1, ?2, ?3, ?4, ?5)
ON CONFLICT (source, subject) DO UPDATE
SET head = excluded.head, snapshot = excluded.snapshot, fetched_at = excluded.fetched_at;

-- S10 open an incident once (no row returned means it already fired)
INSERT INTO incidents (kind, subject, head, item_id, session_id, opened_at, opened_seq)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
ON CONFLICT (kind, subject, head) DO NOTHING
RETURNING id;

-- S11 count against a cap (?3 is 1, or an amount such as the supervisor's cost)
INSERT INTO counters (name, window_start, n)
VALUES (?1, ?2, ?3)
ON CONFLICT (name, window_start) DO UPDATE SET n = n + excluded.n
RETURNING n;

-- S12 live grants
SELECT id, origin, plan_id, repo, kinds, level, expires_at
FROM grants
WHERE revoked_at IS NULL AND expires_at > ?1;

-- S13 save a reader's cursor
INSERT INTO consumers (name, epoch, seq, updated_at)
VALUES (?1, ?2, ?3, ?4)
ON CONFLICT (name) DO UPDATE
SET epoch = excluded.epoch, seq = excluded.seq, updated_at = excluded.updated_at;

-- S14 bind a session to a terminal (the unique index refuses a terminal that is taken; never run for an exited session)
UPDATE sessions
SET terminal_id = ?2, pane_id = ?3, bound_at = ?4, state = 'live'
WHERE id = ?1
RETURNING id;

-- S15 set a policy value the owner confirmed
INSERT INTO policy_state (key, value, set_at, cause_seq)
VALUES (?1, ?2, ?3, ?4)
ON CONFLICT (key) DO UPDATE
SET value = excluded.value, set_at = excluded.set_at, cause_seq = excluded.cause_seq;
```

</details>

A worked example of R1 and R1b: a worker's `draft` milestone is one transaction that stores the command already finished, moves the item and appends its two events. A record gets no `cmd.*` event.

<details>
<summary>The worked example in SQL</summary>

```sql
INSERT INTO plans (id, title, created_at, updated_at)
VALUES ('demo', 'Demo plan', 1795000000000, 1795000000000);
INSERT INTO items (id, plan_id, key, title, done_rule, state, repo, created_at, updated_at)
VALUES ('demo/3b', 'demo', '3b', 'Add the widget', 'pr_merged', 'running', 'example-org/app',
        1795000000000, 1795000000000);

BEGIN;
INSERT INTO commands (id, kind, params, actor_kind, actor_id, channel, item_id, session_id,
                      created_at, status, finished_at)
VALUES ('c_01JCMD', 'item.milestone', '{"milestone":"draft"}', 'session', 's_01JDEMO',
        'socket', 'demo/3b', 's_01JDEMO', 1795000100000, 'done', 1795000100000);
UPDATE items
SET state = 'draft', updated_at = 1795000100000
WHERE id = 'demo/3b' AND state = 'running';
INSERT INTO events (seq, machine_id, epoch, ts, kind, actor_kind, actor_id, channel, cause,
                    plan_id, item_id, session_id, payload)
VALUES (1, '7f3a9c21', 'b4e10c55', 1795000100000, 'item.milestone', 'session', 's_01JDEMO',
        'socket', 'c_01JCMD', 'demo', 'demo/3b', 's_01JDEMO', '{"milestone":"draft"}');
INSERT INTO events (seq, machine_id, epoch, ts, kind, actor_kind, actor_id, channel, cause,
                    plan_id, item_id, session_id, payload)
VALUES (2, '7f3a9c21', 'b4e10c55', 1795000100000, 'item.state', 'session', 's_01JDEMO',
        'socket', 'c_01JCMD', 'demo', 'demo/3b', 's_01JDEMO',
        '{"from":"running","to":"draft","why":"milestone draft"}');
COMMIT;

SELECT machine_id || '.' || epoch || '.' || seq AS id, kind, json_extract(payload, '$.to') AS to_state
FROM events
ORDER BY seq;
SELECT status, (SELECT value FROM policy_state WHERE key = 'pause') AS pause
FROM commands;
```

</details>

## 9. How this page is checked

The store's `contract_check` test (`crates/herd-store/src/contract_check.rs`) runs every `sql` block on this page on an in-memory SQLite database. Run it with `cargo test -p herd-store contract`. It checks four things:

- The schema block, with the migrations listed in `schema::AWAITING_CONTRACT` (0002, 0003 and 0005 to 0008) run on top, is exactly what all the migrations produce: 18 tables, their columns, indexes and the rows they ship with. The schema version is the number of the last migration.
- S1 to S15 match the crate's statements word for word, and each compiles on the schema.
- The worked example runs and gives its result.
- The crate's SQL uses nothing R3 rules out.

The page has exactly three `sql` blocks, in that order; a fourth makes the test fail until it learns it. Nothing in the tests runs on Turso.

## 10. Plan notes

A plan source, a `[[plans]]` entry of your profile ([profile.md](profile.md) section 2), points herd at a folder of Markdown notes, such as a notes app's vault. Each folder in it is a plan:

```text
plans/                     the [[plans]] path
  Checkout revamp/         a plan folder
    Checkout revamp.md     the hub note ({plan}.md by default)
    cart-api.md            an item note
    payments.md            a note with a prs: block
    _status.md             written by herd
```

herd reads only the frontmatter: `key: value` lines between a first line `---` and the next `---`. Values may be quoted. The rest of a note is for the agents and for you, with one exception: when a reviewer gives `merge`, herd reads the bullets under the note's "Done when" heading as the item's acceptance criteria ([agents.md](../guide/agents.md#an-independent-review)).

### The hub note

| Key | Meaning |
| --- | --- |
| `slug` | the plan id |
| `planner` | the agent name of the plan's planner |
| `planner_session` | the planner's Claude Code session id |

Without a `slug`, the plan id is the initials of the folder name's words, leaving out short words like "and" and "the" ("Checkout revamp" becomes `cr`), or a single word in lower case, cut to 10 characters. The plan's title is the folder name. A hub that names a planner gets a planner session row (Claude Code, state `lost`), which herdr's restore or `herd plan PLAN --resume SID` then binds.

### Item notes

```markdown
---
id: cart-api
title: Move cart totals to the API
repo: example/shop-api
kind: pr
ticket: ABC-123
depends_on: [schema, auth]
---

What the work is, for the worker to read.

## Done when

- The cart total comes from the API.
- `make test` passes.
```

| Key | Meaning |
| --- | --- |
| `id` | the item key (required): up to 32 letters, digits, `.`, `_` and `-` |
| `title` | the title; the file name when absent |
| `repo` | `owner/name`, or a bare name when `[forge].default_owner` is set |
| `kind` | `pr` (the default), `direct`, `research` or `task`; read only when the item is created |
| `ticket` | the ticket id |
| `depends_on` | the items this one waits for |

A new item starts `todo`. A note with an invalid `id` or `kind` names no item.

### Notes with a `prs:` block

A note can track one or more PR items, with their progress, in a `prs:` block. herd reads the whole entry when it creates the item; after that, only the title, repository and dependencies follow the note.

```markdown
---
title: Payments
depends_on: [cart-api]
prs:
  - id: 4a
    repo: shop-api
    branch: abc-124-refunds
    pr: shop-api#41
    status: draft
    worker: cr-4a
    session: 5f0c2d1e-8a7b-4c3d-9e2f-1a2b3c4d5e6f
    started: 2026-11-20T09:30Z
  - id: 4b
    repo: shop-api
---

## Worker report: PR 4a (2026-11-21T14:02Z)

What the worker did.
```

| Entry key | Becomes |
| --- | --- |
| `id` | the item key (required); other characters become `-` |
| `repo`, `ticket`, `branch` | the item's repository, ticket and branch |
| `pr` | the PR, as `repo#12`, `owner/repo#12` or a URL |
| `status` | the state: `todo`, `running`, `draft`, `ready`, `blocked`, `merged` (`done`) or `closed` |
| `worker`, `session` | a worker session row with that agent name and Claude Code session id |
| `started`, `updated` | the item's times |
| `review` | its first word shows in the status file as `note: <word>`; never a counted verdict |
| anything else | kept in `items.extra` |

The note's `title` and `depends_on` apply to all its entries. A `## Worker report: PR <id> (<date>)` section becomes a report of that entry. Two entries with the same key are both left out. A value herd can't use is kept in `items.extra` and listed in the status file.

### `depends_on`

A list of item keys, or `plan/key` ids for another plan, makes dependency edges:

```yaml
depends_on: [schema, auth]
depends_on: schema, auth
depends_on:
  - schema
  - other-plan/auth
```

These edges are marked as the note's (`item_deps.note = 'note'`), and herd removes only those when the note changes, so an edge you add with `herd item set --depends-on` stays. A key with no item yet waits in `extra.depends_on_pending`. A key whose edge would close a cycle makes no edge, is listed under the plan's unmapped lines, and is kept in `extra.depends_on_refused` until the note stops naming it. Anything else, `none` included, is kept as text in `extra.depends_on_text` and makes no edge.

## 10a. Plan sources

herdd reads every `[[plans]]` folder of the acknowledged profile, and again whenever a note changes. It never writes a note. What it reads it writes directly, as its own observation (R1b), and its events carry `"source": "notes"`.

- Reading: herdd polls every 2 seconds. A folder whose notes changed is read whole, each note twice 500 ms apart, and a note is used only when both reads match. A note that's being written is skipped until the next poll.
- Skipped: files matching the entry's `skip` patterns (`*conflict*` skips a sync tool's conflict copies), files starting with `.`, the status file, any file with herd's generated header, `Context and Decisions.md` and `Agent Handoff Template.md`.
- Plans: a folder becomes a plan once its hub names a planner or a note names an item. It takes the plan whose source is that folder. Failing that, it takes the plan with its plan id if that plan has no source (made with `herd plan --create` or `herd item add`) or its folder is gone (a renamed folder), and otherwise creates the plan. If another existing folder holds that plan id, herd raises a notice and reads nothing.
- Items: a new key creates its item. herd keeps the title, repository, dependencies and `note_path` in step with the note, plus `ticket` for an item note. State, verdicts, branch, PR, sessions and reports are herd's. A `herd item set` of a field the note controls lasts until herd next reads the note. A note whose `repo` moves an item into a lane leaves a hold on that item, which forces it Lit ([profile.md](profile.md) section 3, "Lanes").
- One key, one note: a key two notes name is read from neither. A note takes over an item with no note (made with `herd item add`) or whose note is gone (a renamed note).
- Notes that go away: herd never deletes an item. If its note is removed, or stops naming it, on two polls in a row, the item gets `extra.note_lost` and a `note_lost` notice, which names `herd item close` for an item you've abandoned (section 4, "Closing an item"). The note coming back clears it.
- Problems herd couldn't map are listed in the plan's status file under "Needs a look". A source path herd can't read, or a failed read, raises a `plan_source` notice.

### The status file

Each plan from a plan source gets a generated Markdown file, herd's view of the plan, to read in your notes app. It shows the planner, one table row per item (key linked to its note, title, state, repository, PR, latest worker, verdict), the dependencies, what "Needs a look", and every report filed with `herd report`, by item.

- herd writes `status_file` inside the plan folder, or `state/generated/plans/<plan id>.md` when `status_file` is empty.
- It writes only under a `paths.write_roots` entry or `state/generated/`, and only over its own file: one whose first line is herd's header for this machine and profile. Otherwise it raises a `status_file` notice.
- It writes only when the text changed, through a temporary file renamed over the target, and appends `file.written`.

## 10b. Linear intake

With a `[linear]` team in the acknowledged profile ([profile.md](profile.md) section 2), herdd asks Linear's GraphQL API every `poll_s` seconds for the open issues of that team delegated or assigned to herd's agent user. Nothing of Linear's reaches herd any other way: herd opens no port for it. What herdd reads it writes directly, as its own observation (R1b), and its events carry `"source": "linear"`.

Linear is an adapter of the intake (section 10c): the plan, the items, the issue's text, thin issues and issues that leave follow the rules there, under Linear's own name, `linear`. This section says what differs, and what Linear has that a GitHub issue doesn't: its agent sessions.

- The token: herdd reads it from `[linear] token` at each poll, through the executor, and gives it only to `curl`'s standard input, as the `Authorization` header. It never goes into a file, an event, a log or the board. A source that fails, or a token of another user than `[linear] agent`, reads nothing and raises one `linear` notice that says why.
- The plan: `[linear] plan` (default `linear`), with `source_kind` `linear` and `source_ref` the team key. herd makes it, or takes a plan of that id with no source. A plan of another source makes one `linear` notice, and herd reads nothing.
- Items: one per issue. The key and `ticket` are the issue's identifier (`EX-123`), which is also how herd names the issue, so there is no `extra.linear_ref`. The item is of `[linear] kind` and `[linear] repo`, and `extra.linear_url` links the issue. An item of that key that is already in the plan is taken as the issue's item, and herd takes the issue's text for it then, as for an item it makes. herd keeps the ticket and the link in step. The title and note are frozen when herd takes the issue, as in section 10c. Everything else (state, branch, PR, sessions) is herd's, and an item starts the way any item does.
- The text: the issue's description is its body. herd cleans it and writes the item's note, `state/generated/intake/<plan>/<key>.md`, as in section 10c, and its acceptance criteria are the note's "Done when".
- Frozen text: a Linear issue says no time it was handed to herd, so herd keeps no `extra.linear_taken_at`, and can't tell an edit made between your delegation and its first read. Once it took the text, it takes it again only when the issue comes back to herd after it left (below) before the item started: take the issue off herd's agent until herd closes the item, then delegate or assign it again.
- Thin issues: an issue whose description lists no acceptance criteria gets `extra.intake_thin` and one `intake` notice, as in section 10c: the thin card is the intake's, whichever tracker the issue came from. herd doesn't dispatch the item until the issue is handed to it again with criteria.
- Issues that leave: an issue that is completed, canceled, no longer delegated or assigned to the agent, or gone, leaves its item in place with `extra.linear_lost` (`completed`, `canceled`, `undelegated` or `gone`) and a `linear` notice, also when the item has a pull request. An item still `todo` is also closed (`why` `issue <reason>`, `extra.linear_closed`). Work under way goes on until you stop its sessions or close the item (section 4, "Closing an item"). When the issue is back, herd clears both keys and makes an item it closed `todo` again (`why` `issue handed to herd again`); an item you closed stays closed. herd asks about up to 100 such issues in one read a poll, and only about items it made for an issue of `[linear] team`.
- Status lines: none. What herd posts in Linear is on the issue's agent session, below.
- What Linear shows: on the newest agent session of herd's app on the issue, once each, a `thought` when herd took the issue, an `elicitation` for each `herd ask` of the item's worker, and a `response` when the item is done or closed. The session's plan is herd's plan for the item: start a worker, a first version (or a pull request, or a report), the ready gate, finish, each `pending`, `inProgress`, `completed` or `canceled`. herd replaces it when it changes. Each post appends `linear.posted`. One that fails is tried again at the next poll, and the failure raises a notice.
- Stops: a prompt with the `stop` signal in such a session, newer than the item. From the account `[linear] owner` names it is your act on the web: herd files `session.close` (without `force`) of each live worker of the item as the owner, and each goes through every check a click on the board passes. From anyone else herd refuses it and raises a notice. Either way herd answers it with a `response`, appends `linear.stop_asked`, and puts nothing more on that session.
- Replies: herd passes nothing you write in Linear to an agent. Answer a question on the board.

## 10c. Issue intake

With an `[intake]` label in the acknowledged profile ([profile.md](profile.md) section 2), herdd asks GitHub every `poll_s` seconds for the open issues that carry the label in a repository under `[forge] owners`, through `gh` with the `[forge]` account, each with its newest 100 label events (who put a label on, and when), the time its body was last edited and the time its title was last changed. Nothing of GitHub's reaches herd any other way. What herdd reads it writes directly, as its own observation (R1b), and its events carry `"source": "intake"`.

herd's core names no tracker: it reads issues through a port (list the issues handed to herd, say what became of ones that left, post a line on one). Two adapters sit behind it: GitHub issues, below, and Linear (section 10b). The rules below hold for both, with each adapter's name (`intake` for GitHub, `linear` for Linear) in its plan's `source_kind`, its events' `source`, its notices' kind and its marks on an item. The thin-issue notice and `extra.intake_thin` are the intake's own and keep that name for both. Section 10b says what differs for Linear.

- The plan: `[intake] plan` (default `issues`), with `source_kind` `intake` and `source_ref` `label:` and the label. herd makes it, or takes a plan of that id with no source. A plan of another source makes one `intake` notice, and herd takes nothing.
- Who handed it over: herd takes an issue only when the newest event that put the label on it names the `[forge]` account or a login in `[intake] labellers` (any case). Otherwise, or with no such event or no account in it, herd makes no item, changes nothing of an item it has of that issue, and raises one `intake` notice per issue and reason that names the login and how to hand the issue over. It posts nothing on the issue.
- Items: one per issue, made once. The key and `ticket` are the repository's name and the issue's number (`app-12`), the item is of `[intake] kind` in the issue's own repository, and `extra.intake_ref` (`example-org/app#12`), `extra.intake_url` and `extra.intake_id` (GitHub's id of the issue) say which issue it is. herd keeps the link in step. The title and note are frozen when herd takes the issue (below). A key two issues would share is made for neither, and herd tells you once. Everything else (state, branch, PR, sessions) is herd's, and an item starts the way any item does.
- The text: the title and body are someone else's words. herd cleans them in this order: it drops characters nobody sees (controls, zero-width and direction marks, tag characters, variation selectors and the like), then HTML comments, then the at sign of every at-mention. The title, cut to one line of at most 200 characters, is the item's title, which the board shows. No contract, prompt or input of the judge or the supervisor holds it: an agent's `{item_title}` names the issue in herd's words (profile.md section 5), and a branch herd names for the item takes its `{slug}` from the key, not the title. The body, cut at 20,000 characters, goes only into the item's note, `state/generated/intake/<plan>/<key>.md`: herd's own words first, then a "Done when" section, then the issue as written, quoted and marked as coming from outside. Nothing in the issue sets the repository, the kind, a lane, a level or anything else herd decides.
- Frozen text: herd writes the title and note when it takes the issue, and keeps the time of the label event it took it at in `extra.intake_taken_at` and a hash of the note in `extra.intake_text`. An edit of the issue after that changes neither; herd raises one `intake` notice per new text (`changed after herd took it`), none for an item that is `done` or `closed`. herd takes the text again only when a newer label event by a trusted account appears while the item has not started (it is `todo`, or `closed` by herd because its issue left).
- Text edited after the label: herd takes no text that changed at or after the label event it would take the issue at, since the account that put the label on may not have read it. GitHub's time of the body's last edit and of the title's last change say when it changed; a time herd can't read counts as after. Such an issue makes no item, and when the label event is a newer one for an item herd has, nothing of that item changes. herd raises one `intake` notice per label event (`edited after it was handed to herd`). Put the label on again after the last edit to hand the issue over.
- A note that is gone: herd writes an item's note again only from the text it took, when the issue's text still has the hash in `extra.intake_text` (an item from before herd kept a hash takes the text it has now). When the issue changed since, herd writes nothing and raises one `intake` notice per new text (`The note of … is gone`), none for an item that is `done` or `closed`.
- Acceptance criteria: the bullets under a heading (or a line all in bold) called "Done when", "Acceptance criteria" or "Acceptance", up to the next heading; failing that, every checklist item (`- [ ]`, `- [x]`) in the body. Code blocks don't count. They are the note's "Done when" (section 10, "Item notes").
- Thin issues: an issue with no acceptance criteria makes its item with `extra.intake_thin` and one `intake` notice. herd doesn't dispatch the item (section 4, "Dispatching the next item"). When herd takes the issue again (above) and it lists criteria, herd clears the key. A start of yours, such as `herd spawn`, works as for any item.
- Status lines: on the issue, as the `[forge]` account, once each: `herd picked this up as item <item>.` once the item is work (not thin, or started), `Pull request:` and its link once the item has one, and `Done: item <item> is done.` when it is done. herd posts none for a closed item, and none that holds an at sign. Each post appends `intake.posted`. One that fails is tried again at the next poll, and the failure raises a notice.
- Issues that leave: herd reads again, up to 20 a poll, each issue whose item it holds and that left the list. A closed issue, one without the label, or one that's gone leaves its item in place with `extra.intake_lost` (`closed`, `taken_back` or `gone`) and an `intake` notice. An item still `todo` is also closed (`why` `issue <reason>`, `extra.intake_closed`). An issue closed while its item has a pull request raises no notice. Work under way goes on until you stop its sessions or close the item (section 4, "Closing an item"). When the issue is back, herd clears both keys and makes an item it closed `todo` again (`why` `issue handed to herd again`); an item you closed stays closed.
- Failures: a read that fails raises one `intake` notice that says why, and another only when the reason changes or a read has worked in between.

## Known limits

1. The writer sets an event's `seq` to `max(seq) + 1`, since R3 rules out `AUTOINCREMENT`. That's why pruning never removes the newest row.
2. `commit_on_default` isn't detected: herd reads no git facts, so a `direct` item's ready gate needs `--force` and herd never marks it `done`.
3. An item keeps only its latest counted verdict. Earlier ones are in its `item.verdict` events.
4. The log only grows: herdd prunes no events and removes no ended unmanaged session rows.
5. A free-text `depends_on` isn't parsed. Only a list of item keys makes edges (section 10), so give dependencies as keys, or add them with `herd item set --depends-on`. herd never dispatches an item whose note has one (section 4).
6. Event payloads carry no version. A field never changes meaning; a new meaning gets a new field.
7. An inbox read far behind the head walks at most 20,000 rows of the log, then answers `more: true`.
