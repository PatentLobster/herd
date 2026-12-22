// The mock's lanes (profile.md section 3, "Lanes"): it answers as herdd does for an item's lane
// and light, for a switch (a grant of origin lane, held to its lane) and for forced Lit, so the
// board's screens can be driven without a herd.
//
//   bun test crates/herdd/web/dev/

import { test, expect } from "bun:test";
import { createMock } from "./mock.ts";
import { laneWords, noAwayText } from "../v2/src/settings.tsx";
import { clearedWords, laneNow, lightWhy } from "../v2/src/plans.tsx";
import { storedTrace } from "../v2/src/command.tsx";
import { hhmm } from "../v2/src/away.ts";
import { describe, holdMade, holdsOf, holdWords, litSentence, resultSummary, yesText } from "../v2/src/attention.ts";
import { allLitParams, laneItems, lanesNotLit, notLitWords, scheduleWords, skippedWords } from "../v2/src/lanes.ts";
import type { CmdFull, Hold, Lane } from "../v2/src/types.ts";

/** A hold as herdd sends it; by default the owner's own lit.force. */
const hold = (id: string, reason: string, source = "force", by = { kind: "owner", id: "" }): Hold => ({ id, source, reason, by, at: "2026-11-28T07:00:00.000Z" });

let n = 0;
const cid = () => "c_01M8J9" + String(++n).padStart(20, "0");
const later = (h: number) => new Date(Date.now() + h * 3600000).toISOString();

function mock() {
  const m = createMock({ scenario: "default", tickMs: 0, actMs: 0 });
  const r = (method: string, params: Record<string, unknown> = {}) => m.rpc({ id: "l" + ++n, method, params });
  const lane = (item: string) => r("items.get", { item }).result.item.lane;
  const submit = (kind: string, params: Record<string, unknown>) => r("cmd.submit", { id: cid(), kind, params });
  return { m, r, lane, submit };
}

test("an item says its lane, its light and why; an item in no lane is always lit", () => {
  const { m, r, lane } = mock();
  try {
    expect(lane("docs-refresh/4")).toEqual({ name: "docs", light: "lit", why: "lane docs is Lit: no switch is on" });
    expect(lane("checkout/5")).toEqual({ name: null, light: "lit", why: "in no lane, so always Lit" });
    const lanes = r("policy.show").result.lanes;
    expect(lanes.map((l: any) => [l.name, l.light, l.grant, l.until])).toEqual([["docs", "lit", null, null], ["infra", "lit", null, null]]);
    expect(r("items.list").result.items.every((i: any) => i.lane && ["lit", "dim", "dark"].includes(i.lane.light))).toBe(true);
  } finally { m.stop(); }
});

test("a switch turns its lane's items dark and nothing else, and is held to the lane", () => {
  const { m, r, lane, submit } = mock();
  try {
    const until = later(2);
    const bad = (params: Record<string, unknown>) => submit("grant.create", { origin: "lane", lane: "docs", light: "dark", expires_at: until, ...params }).error;
    expect(bad({ lane: "other" }).detail.param).toBe("lane");
    expect(bad({ kinds: ["session.close"] }).detail.param).toBe("kinds");
    expect(bad({ light: "dim", kinds: ["session.wake"] }).detail.param).toBe("kinds");
    expect(bad({ expires_at: later(9) }).detail.param).toBe("expires_at");
    expect(bad({ light: "lit" }).detail.param).toBe("light");
    // Nothing was stored for any of them (the sample data's away window is the only grant).
    const switches = () => r("policy.show").result.grants.filter((x: any) => x.origin === "lane");
    expect(switches()).toEqual([]);
    const g = submit("grant.create", { origin: "lane", lane: "docs", light: "dark", expires_at: until }).result.command;
    expect(g.status).toBe("done");
    expect(lane("docs-refresh/4")).toEqual({ name: "docs", light: "dark", grant: g.id, until, why: `lane docs is dark until ${until}` });
    expect(lane("checkout/5").light).toBe("lit");
    const shown = r("policy.show").result;
    expect(switches().map((x: any) => [x.origin, x.lane, x.light, x.kinds])).toEqual([["lane", "docs", "dark", ["nudge.continue", "session.wake"]]]);
    expect(shown.grants.filter((x: any) => x.origin === "away").every((x: any) => !("lane" in x))).toBe(true);
    expect([shown.lanes[0].light, shown.lanes[0].grant, shown.lanes[0].until]).toEqual(["dark", g.id, until]);
    // A switch is not an away window: the window's end is its own grant's.
    expect(shown.away.until).not.toBe(until);
    expect(submit("grant.revoke", { grant: g.id }).result.command.result.revoked).toEqual([g.id]);
    expect(lane("docs-refresh/4").light).toBe("lit");
  } finally { m.stop(); }
});

test("an item is forced Lit while it has a hold, and the owner clears one hold or all", () => {
  const { m, lane, submit } = mock();
  try {
    // The sample data holds one item of the docs lane twice: herd's hold of a move, and its
    // worker's own lit.force.
    const [moved, asked] = lane("docs-refresh/3").holds as Hold[];
    expect([moved!.id, moved!.source, moved!.reason]).toEqual(["move", "move", "moved into lane docs when its repository changed"]);
    expect([asked!.id, asked!.source, asked!.reason]).toEqual([`force:session:${asked!.by.id}`, "force", "the worker asked a question"]);
    expect(lane("docs-refresh/3")).toEqual({ name: "docs", light: "lit", holds: [moved, asked], why: "forced Lit: 2 holds" });
    submit("grant.create", { origin: "lane", lane: "docs", light: "dark", expires_at: later(1) });
    expect(lane("docs-refresh/3").light).toBe("lit");
    expect(lane("docs-refresh/4").light).toBe("dark");
    // The owner's lit.force is the owner's own hold: it replaces neither of the others.
    const f = submit("lit.force", { item: "docs-refresh/3", reason: "hands off" }).result.command;
    expect([f.status, f.result.forced, f.result.hold.id, f.result.hold.by]).toEqual(["done", true, "force:owner", { kind: "owner", id: "" }]);
    expect(submit("lit.force", { item: "docs-refresh/3", reason: "hands off" }).result.command.result.forced).toBe(false);
    expect(submit("lit.force", { item: "docs-refresh/3", reason: "hands off, still" }).result.command.result.forced).toBe(true);
    expect(lane("docs-refresh/3").holds.map((h: Hold) => [h.id, h.reason])).toEqual([["move", moved!.reason], [asked!.id, asked!.reason], ["force:owner", "hands off, still"]]);
    // A clear of one hold lifts that one: the item stays Lit while another is on it.
    const one = submit("lit.clear", { item: "docs-refresh/3", holds: [asked] }).result.command;
    expect([one.status, one.result.cleared, one.result.holds.map((h: Hold) => h.id)]).toEqual(["done", [asked], ["move", "force:owner"]]);
    expect(lane("docs-refresh/3").light).toBe("lit");
    // A clear that names a hold that is gone, or one that reads differently now, lifts nothing.
    for (const holds of [[asked], [moved, { id: "force:owner", reason: "hands off" }]]) {
      const stale = submit("lit.clear", { item: "docs-refresh/3", holds });
      expect([stale.error.code, stale.error.detail.reason]).toEqual(["precondition", "changed"]);
    }
    expect(lane("docs-refresh/3").holds.length).toBe(2);
    expect(submit("lit.clear", { item: "docs-refresh/3", holds: [] }).error.detail.param).toBe("holds");
    expect(submit("lit.clear", { item: "docs-refresh/3", reason: "hands off" }).error.detail.param).toBe("reason");
    // A clear that names none lifts them all, and the switch reaches the item.
    const all = submit("lit.clear", { item: "docs-refresh/3" }).result.command;
    expect([all.result.cleared.map((h: Hold) => h.id), all.result.holds]).toEqual([["move", "force:owner"], []]);
    expect(lane("docs-refresh/3").light).toBe("dark");
    expect(lane("docs-refresh/3").holds).toBeUndefined();
    expect(submit("lit.clear", { item: "docs-refresh/3" }).result.command.result).toEqual({ cleared: [], holds: [] });
    expect(submit("lit.force", { item: "docs-refresh/4" }).error.detail.param).toBe("reason");
    expect(submit("lit.force", { item: "nope/1", reason: "x" }).error.code).toBe("not_found");
  } finally { m.stop(); }
});

test("a clear from a shell waits with the holds it would lift, and approving lifts only those", () => {
  const { m, r, lane } = mock();
  try {
    const before = lane("docs-refresh/3").holds as Hold[];
    // The shell's own lit.force runs at once, as its own hold.
    const forced = m.shell("lit.force", { item: "docs-refresh/3", reason: "a release is out" }).result.command;
    expect([forced.status, forced.result.hold.id]).toEqual(["done", "force:local"]);
    const mine = forced.result.hold as Hold;
    // Its clear waits, and names in full the hold it asked for, as herd reads it.
    const c = m.shell("lit.clear", { item: "docs-refresh/3", holds: [{ id: "force:local" }] }).result.command;
    expect([c.status, c.params]).toEqual(["suggested", { holds: [mine], item: "docs-refresh/3" }]);
    // A clear that names no hold asks for all in force at that moment.
    const every = m.shell("lit.clear", { item: "docs-refresh/3" }).result.command;
    expect(every.params.holds).toEqual([...before, mine]);
    // The owner adds a hold; approving the first clear lifts the shell's hold and no other.
    r("cmd.submit", { id: cid(), kind: "lit.force", params: { item: "docs-refresh/3", reason: "hands off" } });
    expect(r("cmd.approve", { id: c.id }).error.detail.reason).toBe("confirm");
    const ok = r("cmd.approve", { id: c.id, confirm: true }).result.command;
    expect([ok.status, ok.result.cleared, ok.result.holds.map((h: Hold) => h.id)]).toEqual(["done", [mine], ["move", before[1]!.id, "force:owner"]]);
    // The other clear named a hold that is gone now: it lifts nothing, and still waits.
    const no = r("cmd.approve", { id: every.id, confirm: true });
    expect([no.error.code, no.error.detail.reason]).toEqual(["precondition", "changed"]);
    expect(lane("docs-refresh/3").holds.length).toBe(3);
    // Nothing to clear is nothing to ask for.
    expect(m.shell("lit.clear", { item: "docs-refresh/4" }).error.detail.reason).toBe("state");
  } finally { m.stop(); }
});

test("the lane layer of a trace reads as a sentence", () => {
  expect(laneWords({ layer: "lane", lane: "docs", light: "dark", grant: "c_1", level: "auto" })).toBe("lane docs is dark · switch c_1");
  expect(laneWords({ layer: "lane", lane: "docs", light: "lit" })).toBe("lane docs is lit");
  expect(laneWords({ layer: "lane", lane: "docs", light: "lit", holds: [hold("force:owner", "the worker asked")] })).toBe("lane docs is lit · forced Lit: the worker asked");
  expect(laneWords({ layer: "lane", lane: "docs", light: "lit", holds: [hold("move", "moved into lane docs"), hold("force:owner", "the worker asked")] })).toBe("lane docs is lit · forced Lit by 2 holds");
  expect(laneWords({ layer: "lane", lane: "docs", light: "dark", grant: "c_1", ignored: "the file sets off" })).toBe("lane docs is dark · switch c_1 · ignored: the file sets off");
  expect(laneWords({ layer: "lane", lane: "docs", light: "dim", grant: "c_1", none: true })).toBe("lane docs is dim · switch c_1 · it does not raise this kind");
  expect(laneWords({ layer: "lane", lane: null, light: "lit", why: "the item is in no lane" })).toBe("the item is in no lane");
  // herd could not read the holds of an item in a lane: the reason it stays Lit is said, not dropped.
  expect(laneWords({ layer: "lane", lane: "docs", light: "lit", why: "herd could not read the item's holds, so it stays Lit" })).toBe("lane docs is lit · herd could not read the item's holds, so it stays Lit");
  // Another grant gave as much or more: the switch is not credited with the level.
  expect(laneWords({ layer: "lane", lane: "docs", light: "dim", grant: "c_1", gives: "click", level: "auto" })).toBe("lane docs is dim · switch c_1 · it gives click, and the level was auto already");
  // Outside the lane's band: the label that keeps it Lit is said.
  expect(laneWords({ layer: "lane", lane: "docs", light: "lit", band: "example-org/app#12 is labelled risk:70, above the 50 lane docs takes" })).toBe("lane docs is lit · example-org/app#12 is labelled risk:70, above the 50 lane docs takes");
});

test("herd's hold for a hard stop says herd made it, and which file", () => {
  const nameOf = (id: string) => id;
  const why = "example-org/app#12 changes .github/workflows/ci.yml at bbb2222, a hard stop (.github/**)";
  const h = hold("hard_stop", why, "hard_stop", { kind: "herdd", id: "" });
  expect(holdMade(h, nameOf)).toBe("herd, when the item's pull request changed a hard-stop file");
  expect(laneWords({ layer: "lane", lane: "docs", light: "lit", holds: [h] })).toBe("lane docs is lit · forced Lit: " + why);
  expect(litSentence("policy.tightened", { what: "lit", detail: "demo/3b", reason: why, hold: "hard_stop", source: "hard_stop", head: "bbb2222" })).toBe("demo/3b was forced Lit by herd: " + why + ".");
});

test("herd's hold for a band says herd made it, and what went past", () => {
  const nameOf = (id: string) => id;
  const why = "example-org/app#12 is labelled risk:70, above the 50 lane docs takes";
  const h = hold("band", why, "band", { kind: "herdd", id: "" });
  expect(holdMade(h, nameOf)).toBe("herd, when the item's pull request went past its lane's band");
  expect(litSentence("policy.tightened", { what: "lit", detail: "demo/3b", reason: why, hold: "band", source: "band", head: "bbb2222" })).toBe("demo/3b was forced Lit by herd: " + why + ".");
});

test("herd's hold for a breaker says herd made it, and what tripped", () => {
  const nameOf = (id: string) => id;
  const why = "breaker on session.looping: example-org/app#12 failed CI the same way at 2 heads, the last bbb2222 (build: error[E0308]: mismatched types)";
  const h = hold("breaker", why, "breaker", { kind: "herdd", id: "" });
  expect(holdMade(h, nameOf)).toBe("herd, when a breaker tripped on the item");
  expect(laneWords({ layer: "lane", lane: "docs", light: "lit", holds: [h] })).toBe("lane docs is lit · forced Lit: " + why);
  expect(litSentence("policy.tightened", { what: "lit", detail: "demo/3b", reason: why, hold: "breaker", source: "breaker" })).toBe("demo/3b was forced Lit by herd: " + why + ".");
});

test("the board says a switch's end as a time of day, and a forced Lit as herd says it", () => {
  const until = "2026-11-28T07:00:00.000Z";
  expect(lightWhy({ name: "docs", light: "dark", grant: "c_1", until, why: `lane docs is dark until ${until}` })).toBe(`lane docs is dark until ${hhmm(until)}`);
  expect(lightWhy({ name: "docs", light: "lit", why: "lane docs is Lit: no switch is on" })).toBe("lane docs is Lit: no switch is on");
  expect(lightWhy({ name: "docs", light: "lit", holds: [hold("force:owner", "hands off")], why: "forced Lit: hands off" })).toBe("forced Lit: hands off");
  expect(lightWhy({ name: null, light: "lit", why: "in no lane, so always Lit" })).toBe("in no lane, so always Lit");
});

test("a switch or a clear that waits for the owner says what approving it lets through", () => {
  const nameOf = (id: string) => id;
  const cmd = (kind: string, params: Record<string, unknown>) => ({ kind, params, level: null }) as unknown as CmdFull;
  const until = "2026-11-28T07:00:00.000Z";
  const dark = cmd("grant.create", { origin: "lane", lane: "docs", light: "dark", kinds: ["nudge.continue", "session.wake"], expires_at: until });
  expect(describe(dark, nameOf)).toBe(`Switch lane docs to dark until ${hhmm(until)}`);
  expect(yesText(dark, null)).toBe("while it is on, herd raises continue nudges, wakes for the items of lane docs, as far as that table allows.");
  const all = cmd("grant.create", { origin: "lane", lane: "docs", light: "dim", expires_at: until });
  expect(yesText(all, null)).toBe("while it is on, herd raises every kind in the lane's dim table for the items of lane docs, as far as that table allows.");
  const clear = cmd("lit.clear", { item: "docs-refresh/3" });
  expect(describe(clear, nameOf)).toBe("Clear the forced Lit of docs-refresh/3");
  expect(yesText(clear, null)).toBe("herd lifts every hold of the item. Once nothing holds docs-refresh/3, the switch of its lane reaches it again: while that lane is dim or dark, commands about it are raised as for the lane's other items.");
  // A waiting clear names the holds it would lift, so the owner reads them before approving.
  const moved = hold("move", "moved into lane docs when its repository changed", "move", { kind: "session", id: "s_1" });
  const one = cmd("lit.clear", { item: "docs-refresh/3", holds: [hold("force:owner", "hands off")] });
  expect(describe(one, nameOf)).toBe("Lift 1 hold of docs-refresh/3");
  expect(yesText(one, null)).toBe("herd lifts the hold listed here, and no other. If one of them has gone or reads differently by then, it lifts nothing. Once nothing holds docs-refresh/3, the switch of its lane reaches it again: while that lane is dim or dark, commands about it are raised as for the lane's other items.");
  const two = cmd("lit.clear", { item: "docs-refresh/3", holds: [moved, hold("force:owner", "hands off")] });
  expect(describe(two, nameOf)).toBe("Lift 2 holds of docs-refresh/3");
  expect(yesText(two, null)).toStartWith("herd lifts the 2 holds listed here, and no other.");
  // Each hold in words: its reason, what made it, who and when.
  const now = Date.parse("2026-11-28T09:00:00.000Z");
  expect(holdWords(moved, nameOf, now)).toBe(`moved into lane docs when its repository changed · made by herd, when a change by s_1 moved the item into a lane · today ${hhmm(moved.at)}`);
  expect(holdMade(hold("move", "x", "move", { kind: "herdd", id: "" }), nameOf)).toBe("herd, when a plan note moved the item into a lane");
  expect(holdMade(hold("force:owner", "hands off"), nameOf)).toBe("you, with lit.force");
  expect(holdMade(hold("force:local", "x", "force", { kind: "local", id: "" }), nameOf)).toBe("a shell on this machine, with lit.force");
  expect(holdMade(hold("force:session:s_1", "x", "force", { kind: "session", id: "s_1" }), nameOf)).toBe("s_1, with lit.force");
  // What a list on the wire names: only the entries that are holds.
  expect(holdsOf([moved, null, "x", {}])).toEqual([moved]);
  expect(holdsOf(undefined)).toEqual([]);
  expect(resultSummary({ status: "done", result: { cleared: [moved], holds: [] } })).toBe("1 hold lifted");
  expect(resultSummary({ status: "done", result: { cleared: [moved], holds: [hold("force:owner", "hands off")] } })).toBe("1 hold lifted, 1 still holds the item Lit");
  expect(describe(cmd("lit.force", { item: "docs-refresh/3", reason: "hands off" }), nameOf)).toBe("Force docs-refresh/3 Lit: hands off");
  // An away grant keeps the words it had.
  const away = cmd("grant.create", { origin: "away", kinds: ["nudge.continue"], expires_at: until });
  expect(describe(away, nameOf)).toBe("grant.create");
  expect(yesText(away, null)).toBe("herd runs it now.");
});

test("a switch that has run out reads Lit on the board, though no event says it ended", () => {
  const until = "2026-11-28T07:00:00.000Z", end = Date.parse(until);
  const dark = { name: "docs", light: "dark" as const, grant: "c_1", until, why: `lane docs is dark until ${until}` };
  // While the switch is on, the lane is as herd said it.
  expect(laneNow(dark, end - 1)).toBe(dark);
  // At its end and after, herd's last answer is stale: a grant that expires appends nothing.
  const lit = { name: "docs", light: "lit", why: `lane docs is Lit: its switch ran out at ${hhmm(until)}` };
  expect(laneNow(dark, end)).toEqual(lit);
  expect(laneNow(dark, end + 3600000)).toEqual(lit);
  expect(lightWhy(laneNow(dark, end))).toBe(lit.why);
  // Lit lanes, items in no lane and a forced Lit have no end to pass.
  const forced = { name: "docs", light: "lit" as const, holds: [hold("force:owner", "hands off")], why: "forced Lit: hands off" };
  expect(laneNow(forced, end + 1)).toBe(forced);
  const none = { name: null, light: "lit" as const, why: "in no lane, so always Lit" };
  expect(laneNow(none, end + 1)).toBe(none);
});

test("a command's page shows the trace stored with it, with its item's lane", () => {
  const { m } = mock();
  try {
    // The mock's cmd.get gives a trace for a command with a level, and none for the rest.
    const list = m.rpc({ id: "l1", method: "cmd.list", params: { limit: 200 } }).result.commands;
    const leveled = list.find((c: any) => c.level !== null), plain = list.find((c: any) => c.level === null);
    const get = (id: string) => m.rpc({ id: "g1", method: "cmd.get", params: { id } }).result.command;
    expect(list.every((c: any) => !("trace" in c))).toBe(true);
    expect(get(leveled.id).trace.map((t: any) => t.layer).slice(0, 2)).toEqual(["compiled", "profile"]);
    expect("trace" in get(plain.id)).toBe(false);
  } finally { m.stop(); }
  // The page prefers the stored trace: asking how the kind is decided now names no item,
  // and so would say "the command names no item" for a command a dark lane raised.
  const lane = { layer: "lane", lane: "docs", light: "dark", grant: "c_1", level: "auto" };
  expect(storedTrace({ trace: [{ layer: "compiled", level: "suggest" }, lane] })).toEqual([{ layer: "compiled", level: "suggest" }, lane]);
  expect(storedTrace({})).toBeNull();
  expect(storedTrace({ trace: [] })).toBeNull();
});

test("with only a switch live, the away card does not say every kind runs at its level", () => {
  // The switch is listed under Live grants right below that line, and it raises its kinds.
  expect(noAwayText(0)).toBe("No away window is open: every kind runs at its level from policy.toml.");
  expect(noAwayText(1)).toContain("No away window is open");
  expect(noAwayText(1)).not.toContain("every kind runs at its level");
});

// The toast of a clear says what the answer says. The panel may be a moment old: a hold made
// since is not named by the clear, so it stays, and "the switch applies again" would be wrong.
test("the toast of a clear is read from its answer", () => {
  const mine = hold("force:owner", "the worker asked"), move = hold("move", "moved into lane docs", "move", { kind: "herdd", id: "" });
  expect(clearedWords({ cleared: [mine], holds: [] })).toBe("Cleared. The switch of its lane applies to it again.");
  expect(clearedWords({ cleared: [mine], holds: [move] })).toBe("Lifted. The item stays Lit: another hold is on it.");
  expect(clearedWords({ cleared: [mine, move], holds: [hold("force:local", "a"), hold("force:session:s_1", "b")] })).toBe("Lifted. The item stays Lit: 2 other holds are on it.");
  expect(clearedWords({ cleared: [], holds: [] })).toBe("The item had no hold to clear.");
  expect(clearedWords(null)).toBe("The item had no hold to clear.");
  // The mock answers as herdd does. The panel was read, a shell forced the item Lit, and
  // the top button clears what the panel showed: the shell's hold stays.
  const { m, r, lane } = mock();
  try {
    const shown = lane("docs-refresh/3").holds as Hold[];
    m.shell("lit.force", { item: "docs-refresh/3", reason: "a release is out" });
    const top = r("cmd.submit", { id: cid(), kind: "lit.clear", params: { item: "docs-refresh/3", holds: shown } }).result.command;
    expect(top.result.holds.map((h: Hold) => h.id)).toEqual(["force:local"]);
    expect(clearedWords(top.result)).toBe("Lifted. The item stays Lit: another hold is on it.");
    const rest = r("cmd.submit", { id: cid(), kind: "lit.clear", params: { item: "docs-refresh/3", holds: top.result.holds } }).result.command;
    expect(clearedWords(rest.result)).toBe("Cleared. The switch of its lane applies to it again.");
  } finally { m.stop(); }
});

test("lane.switch sets a lane's light and ends its earlier switch; lit takes no end", () => {
  const { m, r, lane, submit } = mock();
  try {
    const until = later(2);
    const bad = (params: Record<string, unknown>) => submit("lane.switch", params).error.detail.param;
    expect(bad({ lights: { other: "dark" }, expires_at: until })).toBe("lights");
    expect(bad({ lights: { infra: "dark" }, expires_at: until })).toBe("lights");
    expect(bad({ lights: { docs: "dark" } })).toBe("expires_at");
    expect(bad({ lights: { docs: "lit" }, expires_at: until })).toBe("expires_at");
    expect(bad({ lights: { docs: "dark", infra: "lit" }, expires_at: until, preset: "night" })).toBe("lights");
    const dim = submit("lane.switch", { lights: { docs: "dim" }, expires_at: until }).result.command;
    expect(dim.status).toBe("done");
    const dark = submit("lane.switch", { lights: { docs: "dark" }, expires_at: later(30) }).result.command;
    // The earlier switch ended; the new one ends at the lane's max_hours.
    expect(dark.result.revoked).toEqual([dim.result.lights[0].grant]);
    expect(Date.parse(dark.result.lights[0].until)).toBeLessThanOrEqual(Date.now() + 8 * 3600000);
    expect(lane("docs-refresh/4").light).toBe("dark");
    expect(resultSummary(dark)).toBe("docs dark");
    const lit = submit("lane.switch", { lights: { docs: "lit" } }).result.command;
    expect([lit.status, lit.result.lights, lit.result.revoked]).toEqual(["done", [{ lane: "docs", light: "lit", grant: null, until: null }], [dark.result.lights[0].grant]]);
    expect(lane("docs-refresh/4").light).toBe("lit");
    expect(r("policy.show").result.lanes.map((l: any) => l.light)).toEqual(["lit", "lit"]);
  } finally { m.stop(); }
});

test("a preset sets every lane at once; from a shell it waits, and Today runs at once", () => {
  const { m, r, lane } = mock();
  try {
    const presets = r("policy.show").result.presets;
    expect(presets).toEqual({ today: { docs: "lit", infra: "lit" }, recommended: { docs: "dim", infra: "lit" }, night: { docs: "dark", infra: "dim" } });
    const c = m.shell("lane.switch", { lights: presets.night, expires_at: later(2), preset: "night" }).result.command;
    expect([c.status, c.reason]).toEqual(["suggested", "the owner confirms in the web app"]);
    expect(lane("docs-refresh/4").light).toBe("lit");
    expect(r("cmd.approve", { id: c.id }).error.detail.reason).toBe("confirm");
    const ok = r("cmd.approve", { id: c.id, confirm: true }).result.command;
    expect(ok.result.lights.map((x: any) => [x.lane, x.light])).toEqual([["docs", "dark"], ["infra", "dim"]]);
    expect(lane("docs-refresh/4").light).toBe("dark");
    const today = m.shell("lane.switch", { lights: presets.today, preset: "today" }).result.command;
    expect([today.status, today.result.revoked.length]).toEqual(["done", 2]);
    expect(lane("docs-refresh/4").light).toBe("lit");
  } finally { m.stop(); }
});

test("the switchboard: a schedule's Skip next, a later start, a preset's own length, and the banner's All lit now", () => {
  const { m, r, lane, submit } = mock();
  try {
    const lanes = () => r("policy.show").result.lanes as Lane[];
    const docs = () => lanes().find(l => l.name === "docs")!;
    // The docs lane opens dark on weeknights; Skip next skips the opening shown as next.
    const first = docs().schedule!;
    expect([first.light, first.from, first.until]).toEqual(["dark", "22:00", "07:00"]);
    expect(scheduleWords(first)).toBe("opens dark on mon, tue, wed, thu, fri from 22:00 until 07:00");
    const skip = submit("lane.skip", { lane: "docs" }).result.command;
    expect([skip.status, skip.class, skip.result.window]).toEqual(["done", "tighten", first.next]);
    expect(skippedWords(skip.result)).toBe(`Lane docs won't open at ${hhmm(first.next)}.`);
    expect(docs().schedule!.skipped).toBe(first.next);
    expect(Date.parse(docs().schedule!.next!)).toBeGreaterThan(Date.parse(first.next!));
    expect(submit("lane.skip", { lane: "infra" }).error.detail.param).toBe("lane");
    // A later start is stored and changes nothing now.
    const later1 = later(1), later3 = later(3);
    const start = submit("lane.switch", { lights: { docs: "dark" }, starts_at: later1, expires_at: later3 }).result.command;
    expect([start.status, start.result.starts_at]).toEqual(["done", later1]);
    expect(docs().light).toBe("lit");
    expect(docs().start).toEqual({ light: "dark", from: later1, until: later3, command: start.id });
    expect(lanesNotLit(lanes(), Date.now())).toEqual([]);
    expect(submit("lane.switch", { lights: { docs: "lit" }, starts_at: later1 }).error.detail.param).toBe("starts_at");
    // Night has its own length: no end is sent, and the switch ends at the next 07:00 at most.
    const presets = r("policy.show").result.presets;
    const night = submit("lane.switch", { lights: presets.night, preset: "night" }).result.command;
    expect(night.status).toBe("done");
    expect(lane("docs-refresh/4").light).toBe("dark");
    const off = lanesNotLit(lanes(), Date.now());
    expect(off.map(l => l.name)).toEqual(["docs", "infra"]);
    expect(notLitWords(off)).toMatch(/^2 lanes aren't Lit: docs dark until \d\d:\d\d, infra dim until \d\d:\d\d\.$/);
    // All lit now: every lane Lit at once, and the later start gone with it.
    const all = submit("lane.switch", allLitParams(lanes())).result.command;
    expect([all.status, all.result.revoked.length]).toEqual(["done", 2]);
    expect(lanesNotLit(lanes(), Date.now())).toEqual([]);
    expect(docs().start).toBeUndefined();
    expect(lane("docs-refresh/4").light).toBe("lit");
    // The switchboard lists the lane's open items.
    const items = r("items.list").result.items;
    expect(laneItems(items, "docs").map(i => i.id)).toContain("docs-refresh/4");
    expect(laneItems(items, "docs").every(i => i.lane!.name === "docs")).toBe(true);
  } finally { m.stop(); }
});
