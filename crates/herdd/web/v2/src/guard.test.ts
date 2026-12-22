// Take over and hand back on the board: what the panel says about a held or guarded session,
// which of its actions are off and why, and the activity's sentences for the events.

import { expect, test } from "bun:test";
import { guardSentence, handedBack, herdHolds, ownBlock, takenOver, yesText } from "./attention";
import type { CmdFull, Session } from "./types";
import { closeBlock, deliveryWord, guardLine, heldOf, nudgeBlock, replyBlock, takeOverBlock, type Tile } from "./words";

const NOW = Date.parse("2026-12-20T10:00:00Z");

function tile(o: Partial<Session> = {}): Tile {
  const s: Session = {
    id: "s_01JFA0Q8Z6T0V9W4K3M7N5P1B2", harness: "claude", harness_session: null, role: "worker", name: "demo-3b", plan: "demo",
    item: "demo/3b", state: "live", status: "idle", blocked_kind: null, pane: "w1:p2", where: null, perm: null, contract_via: null,
    resume: null, ...o,
  };
  return {
    key: "s:" + s.id, pane: s.pane, tab: null, session: s, kind: "herd", agent: "claude", name: "demo-3b", plan: "demo",
    st: "rest", lead: "Idle", say: "", since: null, pr: null, gates: null, row: null, order: 0,
  };
}

const held = { mode: "held" as const, by: { kind: "owner", id: "" }, since: "2026-12-20T09:50:00Z", reason: "fixing the config", parked: 2 };

test("a held session: who holds it, since when, what herd parked; typing actions are off", () => {
  const t = tile({ guard: held });
  expect(heldOf(t.session)).toEqual(held);
  expect(guardLine(held, NOW)).toBe("Held by you for 10 min (fixing the config). herd parked 2 acts; after a hand back it looks at its own again.");
  expect(guardLine({ ...held, by: { kind: "local", id: "" }, reason: undefined, parked: 1 }, NOW)).toBe("Held by you, from a shell, for 10 min. herd parked 1 act; after a hand back it looks at its own again.");
  expect(replyBlock(t)).toMatch(/^You hold this session/);
  expect(nudgeBlock(t)).toMatch(/^You hold this session/);
  expect(closeBlock(t)).toMatch(/Hand it back first/);
});

test("a guarded or free session: herd asks first, or nothing is said; Take over only for herd's live sessions", () => {
  expect(guardLine({ mode: "guarded", by: { kind: "owner", id: "" }, since: "2026-12-20T09:59:30Z" }, NOW)).toBe("Guarded just now: herd asks you before it acts on it.");
  expect(guardLine(undefined, NOW)).toBeNull();
  const free = tile();
  expect(heldOf(free.session)).toBeNull();
  expect(replyBlock(free)).toBeNull();
  expect(takeOverBlock(free)).toBeNull();
  expect(takeOverBlock(tile({ state: "exited" }))).toBe("Only a live session can be taken over.");
  expect(takeOverBlock({ ...free, kind: "foreign" })).toMatch(/only sessions it started/);
});

test("the activity's sentences for taking over, handing back and the guard", () => {
  expect(takenOver("demo-3b", { by: { kind: "owner", id: "" }, from: "free", parked: ["c_1"], reason: "pairing" })).toBe("You took demo-3b over: pairing; herd parked 1 waiting act.");
  expect(takenOver("demo-3b", { by: { kind: "local", id: "" }, from: "guarded", parked: [] })).toBe("You (from a shell) took demo-3b over.");
  expect(handedBack("demo-3b", { mode: "free", dropped: ["c_1", "c_2"], reply: "c_3" })).toBe("demo-3b was handed back (herd looks again at 2 parked acts after your note); herd types your note next.");
  expect(handedBack("demo-3b", { mode: "guarded", dropped: [], reply: null })).toBe("demo-3b was handed back (nothing was parked).");
  expect(guardSentence("demo-3b", { what: "guard", mode: "guarded" })).toBe("herd asks you before it acts on demo-3b now.");
  expect(guardSentence("demo-3b", { what: "guard", mode: "free" })).toBe("herd acts on demo-3b at its levels again.");
});

test("how herd's messages reach a session: by hook, typed, or not at all while held", () => {
  expect(deliveryWord(tile({ delivery: "hook" }).session)).toBe("messages by hook");
  expect(deliveryWord(tile({ delivery: "keys" }).session)).toBe("messages typed");
  expect(deliveryWord(tile({ delivery: "hook", guard: held }).session)).toBeNull();
  expect(deliveryWord(tile().session)).toBeNull();
  expect(deliveryWord(null)).toBeNull();
});

test("herd's own hold of an agent herdr restored: what the panel says, and only its restart runs", () => {
  const why = "herdr restored it without herd's flags, outside the sandbox it started in; herd types nothing into it until session.restart starts it again";
  const g = { mode: "held" as const, by: { kind: "herdd", id: "" }, since: "2026-12-20T09:59:30Z", reason: why, parked: 0 };
  const s = tile({ guard: g, restored: true }).session as Session;
  expect(herdHolds(s)).toBe(true);
  expect(herdHolds(tile({ guard: held, restored: true }).session)).toBe(false);
  expect(guardLine(g, NOW)).toBe("Held by herd just now: herdr restored it without herd's flags, so outside its sandbox. herd types nothing into it until its restart starts it there again; a hand back leaves it running as it is.");
  expect(takenOver("demo-3b", { by: { kind: "herdd", id: "" }, from: "free", parked: [], reason: why })).toBe("herd holds demo-3b: " + why + ".");
  expect(handedBack("demo-3b", { held_by: { kind: "herdd", id: "" }, mode: "free", dropped: [], reply: null })).toBe("herd's hold of demo-3b ended (nothing was parked).");
  const c = (kind: string): CmdFull => ({ id: "c_1", kind, status: "suggested", level: "suggest", reason: null, result: null, class: "act", params: { session: s.id }, actor: { kind: "herdd", id: "" }, channel: "internal", cause: null, rendered: null, created_at: null, expires_at: null });
  expect(ownBlock(c("session.restart"), () => s)).toBeNull();
  expect(yesText(c("session.restart"), s)).toMatch(/^herd closes the pane herdr restored without typing into it, then starts it again in a new pane, in its sandbox/);
  expect(ownBlock(c("session.wake"), () => s)).toBe("herd did not start this agent, so it never acts on it.");
  expect(ownBlock(c("session.restart"), () => ({ ...s, guard: undefined }))).toBe("Close the restored pane yourself, then restart.");
});
