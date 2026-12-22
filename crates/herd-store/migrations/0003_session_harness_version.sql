-- The harness version a session was started with. The typing gate checks the composer set of
-- this version, not of whatever binary is on disk now, so a harness that updates itself
-- in the background does not turn a running session into an untested one, also after a
-- herdd restart. NULL for a session herd did not start (or started before this
-- migration): the gate then probes the binary on disk.
ALTER TABLE sessions ADD COLUMN harness_version TEXT;
