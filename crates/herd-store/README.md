# herd-store

herdd's database layer, and the only code that opens herd's database. herdd opens one `Store` at
start-up and hands clones of it to herd-observe and herd-exec; everything else reads and writes
through the store's operations.

It runs SQLite through `rusqlite` (bundled, pinned exactly) in WAL mode with
`synchronous = FULL`. No `rusqlite` type appears in the public API, and the API exposes
operations, never SQL. Its one herd dependency is `herd-protocol`.

## The calls to know

- `Store::open(OpenOptions::new(db_path, machine_id, profile))`, once at start-up. It takes the
  lock, migrates, checks the database's identity, and recovers commands that were running when
  herdd stopped. A second open fails with `AlreadyOpen { pid, lock_path }`.
- `store.write(origin, |tx| { ... })` runs one write transaction. Every row change and the event
  that describes it commit together or not at all.
- `store.read(|view| ...)` runs a closure on one consistent snapshot, on a reader thread.
- `store.events(EventQuery::since(cursor))` reads the event log by cursor, the only way events
  are read. `wait_for_events` is the long-poll behind it.
- `store.record_intent(id, ...)` commits the intent to act before the caller acts, and
  `store.finish(run, outcome)` records the result.
- `store.backup(dest)` copies the database while the store keeps working, verifies the copy,
  and never replaces an existing file. `herd_store::restore` puts a backup back; herd has no
  command that calls it.

An act goes through the store twice, so a crash in the middle never leaves a half-known act:

```mermaid
sequenceDiagram
    participant X as herd-exec
    participant S as Store
    participant D as herd.db
    X->>S: record_intent(id, check)
    S->>D: commit, the command is running
    S-->>X: Started, with the run
    X->>X: act
    X->>S: finish(run, outcome)
    S->>D: commit the outcome and its event
```

```rust
use herd_store::model::*;
use herd_store::{Intent, IntentCheck, OpenOptions, Store};

let (store, report) = Store::open(OpenOptions::new("/home/user/.herd/state/herd.db", machine_id, "example"))?;

let stored = store
    .write(Origin::session(session_id, Channel::Socket), move |tx| {
        let cmd = NewCommand::new(command_id, CommandKind::ItemMilestone, Decided::Done).params(params);
        let submitted = tx.submit_command(cmd)?;
        if submitted.is_new() {
            tx.item_milestone("demo/3b", Milestone::Draft, Default::default())?;
        }
        Ok::<_, herd_store::Error>(submitted.command().clone())
    })
    .await?;

let page = store.events(EventQuery::since("0".parse()?).limit(200)).await?;

match store.record_intent(id, |_tx, _cmd| Ok(IntentCheck::Go)).await? {
    Intent::Started(run) => { let outcome = act(run.command()); store.finish(run, outcome).await?; }
    Intent::NotStarted(cmd) => { /* paused, expired, refused, or not approved */ }
}
```

Every call returns a `Pending`: await it, or call `.wait()` from a blocking thread. No async
runtime is needed. A closure given to `write` runs on the single writer thread, so a slow closure
delays every other write.

## The schema is the docs

[data.md](../../docs/reference/data.md) holds the schema, the rules and the statement shapes, and
`src/contract_check.rs` runs every `sql` block in it against the crate. If you change the schema
or a statement, change data.md in the same commit. A new migration that data.md doesn't describe
must be listed in `schema::AWAITING_CONTRACT`, or the test fails. Migrations live in
`migrations/`, one numbered SQL file each (`0001_init.sql` to `0008_cost_ledger.sql`), and
`schema::SCHEMA_VERSION` is the last one's number. `Store::open` refuses a database whose version
is newer than the build knows.

## Tests

From the repository root:

```sh
cargo test -p herd-store                         # about 15 s
crates/herd-store/scripts/kill-test.sh 1000      # the long kill test, about 4 minutes
crates/herd-store/scripts/break-and-check.py     # breaks the crate on purpose; a test must notice each
```

All tests work in temporary folders. Two use `/usr/bin/sqlite3` when it is there and print
`SKIPPED` when it isn't.

The kill test runs a writer that records each command id only after its commit returned, kills it
with SIGKILL at a random moment, and checks that no recorded id is missing and the database is
intact. `cargo test` runs a short version.

`break-and-check.py` applies small breaking changes to the source one at a time, runs the test
that should catch each, and restores the source. Don't run it while you are editing the crate: it
rewrites files. `break-and-check.py M3 M22` runs only the named changes.

## Performance

`herd-store-tool bench dir=<an empty temporary folder>` (from `cargo build --release -p
herd-store`) measures the store. On an Apple M4 Max with APFS, a small durable transaction takes
about 0.1 ms, reading 10,000 events by cursor about 5 ms, and a verified backup of a 100 MB
database under write load about 0.25 to 0.45 s. With `FullFlush` (`F_FULLFSYNC`), the only mode
that survives power loss on macOS, a transaction takes about 4 ms.

## Limits

- Only tested on macOS on arm64 with APFS. Power loss is not tested; SIGKILL kills the process,
  not the machine.
- Nothing prunes old events: `prune_events` exists, but only tests call it.
- A filtered event read walks the log, so an inbox far behind the head is slow until it catches
  up (20,000 rows take about 11 ms).
- herd's rules (who may do what, `decide()`, session matching) live in herdd and herd-profile,
  not here.
