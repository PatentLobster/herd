-- Review fixes of the board actions: herdd's rules, the caps and the wake merge read the
-- commands of one session and kind every rules tick. This index serves those reads
-- (session_id, then kind) instead of a load of every command row. data.md section 3
-- holds it.
CREATE INDEX commands_by_session ON commands (session_id, kind, created_at);
