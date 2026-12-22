-- Every incident records who opened it: 'herdr' (the observer saw it), 'report'
-- (herd's hook, extension or `herd ask`) or 'herd' (herd's own evaluation of facts
-- and rows). An open set, validated by the store (data.md R5). Incidents opened
-- before this migration read 'herd'.
ALTER TABLE incidents ADD COLUMN source TEXT NOT NULL DEFAULT 'herd';
