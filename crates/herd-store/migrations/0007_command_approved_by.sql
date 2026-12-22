-- Who let an act command run (data.md section 7): 'owner' when the owner approved it on the
-- board or asked for it there, 'herd' when herd approved it by itself because its level was
-- `auto`. Set when the command becomes `approved` and cleared when it goes back to
-- `suggested`. The decision right before herd acts reads it: a command herd approved by
-- itself does not run once its level is below `auto`. NULL for every command from before
-- this migration; one of those that still waits `approved` counts as herd's own.
ALTER TABLE commands ADD COLUMN approved_by TEXT;
