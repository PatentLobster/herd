-- What herd last read of a session's finished turns. herdr gives an agent a
-- `completion_seq` when it comes to rest after working and clears it at its next change of
-- state; a reconnect or a status that flickers shows no new one. `completion_seq` holds the
-- last value read (0 when herdr reported none; NULL until the first reading of a binding
-- herd did not make for its own start, which is taken as it is; a restored binding waits
-- for the first reading at rest). `last_turn_done_at` is when herd last saw a turn finish:
-- with the last milestone it starts the clock of `session.idle_stuck`. Both are NULL for
-- sessions from before this migration, so their first reading tells nothing.
ALTER TABLE sessions ADD COLUMN completion_seq INTEGER;
ALTER TABLE sessions ADD COLUMN last_turn_done_at INTEGER;
