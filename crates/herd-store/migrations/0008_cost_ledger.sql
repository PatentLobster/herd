-- The cost ledger (data.md section 3, "The cost ledger"): what herd read from each session's
-- own transcript. `ledger` holds the tokens of one session per model and local day (`day` is
-- that day's local midnight); a read replaces all of a session's rows, and a transcript that
-- goes missing later keeps the rows it had. `ledger_reads` says how the last read of each
-- session went: `status` is `ok`, `missing`, `unreadable`, `unsupported` or `off`, `why` says
-- more, and `files` (JSON) lists the files read with their size and time, so an unchanged file
-- is not read again. `lane_spend` is what each lane with a `[budget]` spent on the local day
-- that ends at `until`, in millionths of a dollar, for decide(). herdd writes all three with
-- no event (R1).
CREATE TABLE ledger (
  session_id  TEXT NOT NULL REFERENCES sessions (id),
  day         INTEGER NOT NULL,
  model       TEXT NOT NULL,
  input       INTEGER NOT NULL,
  output      INTEGER NOT NULL,
  cache_read  INTEGER NOT NULL,
  cache_write INTEGER NOT NULL,
  PRIMARY KEY (session_id, day, model)
) STRICT;

CREATE TABLE ledger_reads (
  session_id TEXT PRIMARY KEY REFERENCES sessions (id),
  status     TEXT NOT NULL,
  why        TEXT,
  files      TEXT NOT NULL DEFAULT '[]',
  read_at    INTEGER NOT NULL
) STRICT;

CREATE TABLE lane_spend (
  lane    TEXT PRIMARY KEY,
  day     INTEGER NOT NULL,
  until   INTEGER NOT NULL,
  micros  INTEGER NOT NULL,
  read_at INTEGER NOT NULL
) STRICT;
