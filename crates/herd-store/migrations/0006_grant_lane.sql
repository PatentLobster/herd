-- Lanes (profile.md section 3): a switch is a grant that names a lane and the light it
-- switches the lane to ('dim' or 'dark'). Both are NULL for every other grant, so the
-- grants made before this migration read as they did.
ALTER TABLE grants ADD COLUMN lane TEXT;
ALTER TABLE grants ADD COLUMN light TEXT;

-- Forced Lit (profile.md section 3, "Lanes"): an item is forced Lit while it has a row here,
-- and no switch reaches it. One row is one hold. `source` says what made it; the sources are
-- a list compiled into herd, so a new one needs no migration. `holder` tells the holds of one
-- source apart: empty where an item has one hold of that source, and the caller where every
-- caller has its own. `by_kind` and `by_id` say who made it, as an event's actor does.
CREATE TABLE lit_holds (
  item_id   TEXT NOT NULL REFERENCES items (id),
  source    TEXT NOT NULL,
  holder    TEXT NOT NULL DEFAULT '',
  reason    TEXT NOT NULL,
  by_kind   TEXT NOT NULL,
  by_id     TEXT NOT NULL DEFAULT '',
  made_at   INTEGER NOT NULL,
  cause_seq INTEGER NOT NULL,
  PRIMARY KEY (item_id, source, holder)
) STRICT;
