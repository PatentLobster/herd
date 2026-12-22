-- Migration 0001: the schema of docs/reference/data.md section 3 (revision 2).
-- src/contract_check.rs compares the result of this file with the first sql
-- block of data.md, so the two cannot drift apart unnoticed.
-- No PRAGMA here (data.md R7): the store sets them on open.

CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;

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
