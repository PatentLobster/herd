// Adopting an agent herd did not start: when the panel's Adopt… is off and why, what its menu
// offers for each role, and what Home's card and Activity say about it.

import { expect, test } from "bun:test";
import { describe, needsConfirm, needsHerdr, sentence, yesText } from "./attention";
import type { BoardPlan, CmdFull, HerdEventFull, Item, Session } from "./types";
import { adoptAs, adoptBlock, adoptItems, adoptPlans, adoptRoleBlock, adoptable, type Tile } from "./words";

function sess(o: Partial<Session> = {}): Session {
  return {
    id: "s_01JFA0Q8Z6T0V9W4K3M7N5PAD1", harness: "claude", harness_session: null, role: null, name: "spike", plan: null,
    item: null, state: "live", status: "idle", blocked_kind: null, pane: "w7:p1", where: null, perm: null, contract_via: null,
    resume: null, adopt_roles: ["planner", "worker", "desk"], ...o,
  };
}
function tile(o: Partial<Session> = {}): Tile {
  const s = sess(o);
  return {
    key: "s:" + s.id, pane: s.pane, tab: null, session: s, kind: s.role != null && !s.restored ? "herd" : "foreign", agent: s.harness, name: s.name || "scratch", plan: null,
    st: "quiet", lead: "Not herd's", say: "", since: null, pr: null, gates: null, row: null, order: 0,
  };
}
const plan = (id: string, planner: string | null): BoardPlan => ({ id, title: id, planner, counts: {}, startable: [] });
const item = (id: string, state: string, o: Partial<Item> = {}): Item => ({
  id, plan: id.split("/")[0]!, key: id.split("/")[1]!, title: id, done_rule: "pr_merged", state, repo: null, ticket: null, branch: null, pr: null,
  head_sha: null, land_sha: null, verdict: null, depends_on: [], startable: false, note_path: null, session: null, updated_at: "", ...o,
});

test("Adopt… is for a live agent herd did not start that herdr names, with a role its harness lists", () => {
  expect(adoptable(tile())).toBe(true);
  expect(adoptBlock(tile(), "connected")).toBeNull();
  expect(adoptable(tile({ role: "worker" }))).toBe(false);
  expect(adoptable(tile({ role: "desk", restored: true }))).toBe(false);
  expect(adoptBlock(tile({ state: "lost" }), "connected")).toBe("Only a live agent can be adopted.");
  expect(adoptBlock(tile(), "unreachable")).toBe("Waits for herdr to come back.");
  expect(adoptBlock(tile({ name: null, unavailable: { "session.adopt": "no_name" } }), "connected")).toMatch(/without a name/);
  expect(adoptBlock(tile({ harness: "aider", adopt_roles: [] }), "connected")).toBe("Its harness, aider, lists no role herd can give it.");
});

test("the menu: plans with no live planner, items open for a worker, one desk", () => {
  const live = sess({ id: "s_planner", role: "planner" }), gone = sess({ id: "s_gone", role: "planner", state: "exited" });
  const plans = [plan("adhoc", null), plan("checkout", live.id), plan("docs", gone.id), plan("ops", null)];
  expect(adoptPlans(plans, [live, gone]).map(p => p.id)).toEqual(["docs", "ops"]);
  const items = [
    item("ops/1", "todo"), item("ops/2", "done"), item("ops/3", "closed"), item("ops/4", "running", { session: "s_w" }),
    item("docs/1", "todo", { lane: { name: "docs", light: "dim", why: "" } }), item("docs/2", "ready", { lane: { name: "docs", light: "lit", why: "" } }),
  ];
  expect(adoptItems(items).map(i => i.id)).toEqual(["ops/1", "docs/2"]);
  const pi = sess({ harness: "pi", adopt_roles: ["worker"] });
  expect(adoptRoleBlock(pi, "planner", plans, [], items)).toMatch(/cannot be herd's planner/);
  expect(adoptRoleBlock(pi, "worker", plans, [], null)).toBeNull();
  expect(adoptRoleBlock(pi, "worker", plans, [], [item("ops/2", "done")])).toMatch(/^No item waits/);
  expect(adoptRoleBlock(sess(), "planner", [plan("checkout", live.id)], [live], [])).toBe("Every plan has a live planner.");
  const desk = sess({ id: "s_desk", role: "desk", name: "desk" });
  expect(adoptRoleBlock(sess(), "desk", plans, [desk], [])).toBe("The desk is live already: desk.");
  expect(adoptRoleBlock(sess(), "desk", plans, [{ ...desk, restored: true }], [])).toBeNull();
  expect([adoptAs("planner", "demo", null), adoptAs("worker", null, "demo/1a"), adoptAs("desk", null, null)]).toEqual(["as planner of demo", "as worker of demo/1a", "as the desk"]);
});

test("Home's card for a shell's adoption and Activity's sentence", () => {
  const c: CmdFull = {
    id: "c_01JFA1B2C3D4E5F6G7H8J9KAD1", kind: "session.adopt", class: "loosen", params: { session: "s_01JFA0Q8Z6T0V9W4K3M7N5PAD2", role: "planner", plan: "docs-refresh" },
    actor: { kind: "local", id: "" }, channel: "socket", cause: null, status: "suggested", level: null, reason: "the owner confirms in the web app", rendered: null,
    created_at: null, expires_at: null, result: null,
  };
  const nameOf = (sid: string | null | undefined) => (sid === "s_01JFA0Q8Z6T0V9W4K3M7N5PAD2" ? "triage" : String(sid));
  expect(describe(c, nameOf)).toBe("Adopt triage as planner of docs-refresh");
  expect(needsConfirm(c)).toBe(true);
  expect(needsHerdr(c.kind)).toBe(true);
  expect(yesText(c, sess({ id: "s_01JFA0Q8Z6T0V9W4K3M7N5PAD2", name: "triage", pane: "w7:p2" }))).toMatch(/^herd makes triage \(Claude, pane w7:p2\) its planner of docs-refresh where it runs, with no restart/);
  const ev = (payload: Record<string, unknown>): HerdEventFull => ({ id: "e", cursor: "x:1", ts: "", kind: "session.adopted", actor: { kind: "owner", id: "" }, channel: "web", cause: c.id, subject: { session: "s_x" }, payload } as HerdEventFull);
  expect(sentence(ev({ role: "planner", name: "spike", pane: "w7:p1", plan: "demo" }), nameOf)).toBe("spike adopted as planner of demo.");
  expect(sentence(ev({ role: "worker", name: "spike", pane: "w7:p1", plan: "demo", item: "demo/1a" }), nameOf)).toBe("spike adopted as worker of demo/1a.");
  expect(sentence(ev({ role: "desk", name: "spike", pane: "w7:p1" }), nameOf)).toBe("spike adopted as the desk.");
});
