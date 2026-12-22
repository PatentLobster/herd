// The work screens' pure parts: plan lines and stations, PR groups and reasons, the Library's
// filter, the hash parameters and the addresses taken from data.

import { describe, expect, test } from "bun:test";
import type { ArtifactFull, Board, Item, PrFull } from "./types";
import {
  byKey, canClose, closedWords, commentState, hashParams, href, libFilter, linesOf, needOf, pageUrl, planCode, prFilter, prGroups, prReason, prTasks, prUrl, runText,
  sentence, startTask, stationOf, thumbUrl, versionWords,
} from "./work";

const item = (id: string, state: string, o: Partial<Item> = {}): Item => {
  const [plan, key] = id.split("/") as [string, string];
  return { id, plan, key, title: key, done_rule: "pr_merged", state, repo: null, ticket: null, branch: null, pr: null, head_sha: null, land_sha: null, verdict: null, depends_on: [], startable: false, note_path: null, session: null, updated_at: "2026-11-30T10:00:00Z", ...o };
};
const board = (plans: string[], needs: { session: string; why: string }[] = []): Board => ({
  cursor: "e:1", profile: "p", paused: false, herdr: "connected", forge: "ok", web_session: true, unseen: 0,
  sections: { needs_you: needs.map(n => ({ key: "k", why: n.why, text: null, session: { id: n.session }, item: null, commands: [] })), notices: [], finished: [], working: [], safe_to_close: [], stale: [], idle: [] },
  plans: plans.map(id => ({ id, title: id.toUpperCase(), planner: null, counts: {}, startable: [] })),
});
const pr = (n: number, o: Partial<PrFull> = {}): PrFull => ({
  repo: "acme/app", number: n, url: `https://github.com/acme/app/pull/${n}`, title: "T" + n, state: "open", draft: false,
  checks: { state: "success", failed: [] }, mergeable: "yes", behind: false, review: "none", threads: { unresolved: 0, counted: 0 },
  branch: "b" + n, base: "main", ticket: null, need: "review", additions: 1, deletions: 1, created_at: "2026-11-29T10:00:00Z", updated_at: "2026-11-29T10:00:00Z",
  item: null, session: null, commands: [], ...o,
});

describe("plan lines", () => {
  test("keys sort with numbers as numbers", () => {
    expect(["10", "2a", "1b", "1a", "r1"].map(k => item("p/" + k, "todo")).sort(byKey).map(i => i.key)).toEqual(["1a", "1b", "2a", "10", "r1"]);
  });
  test("done and closed items fold into the run; the rest are the frontier, in key order", () => {
    const items = [item("p/3", "todo"), item("p/1", "done"), item("p/2", "running"), item("p/4", "closed"), item("q/1", "ready")];
    const [p, q] = linesOf(board(["p", "q", "adhoc"]), items);
    expect(p!.run.map(i => i.key)).toEqual(["1", "4"]);
    expect(p!.frontier.map(i => i.key)).toEqual(["2", "3"]);
    expect(runText(p!.run)).toBe("1 – 4 · 1 done, 1 closed");
    expect(q!.run).toEqual([]);
    // An empty Ad hoc plan is left out; a plan only items name gets a line.
    expect(linesOf(board(["adhoc"]), [item("x/1", "todo")]).map(l => l.plan.id)).toEqual(["x"]);
  });
  test("a station is coloured by its state, its worker waiting on the owner, or its PR failing", () => {
    const needs = new Set(["s1"]);
    expect(stationOf(item("p/1", "running", { session: "s1" }), needs, undefined, undefined)).toBe("you");
    expect(stationOf(item("p/1", "draft"), new Set(), pr(1, { checks: { state: "failure", failed: ["lint"] } }), undefined)).toBe("bad");
    expect(stationOf(item("p/1", "draft"), new Set(), undefined, undefined)).toBe("review");
    expect(stationOf(item("p/1", "blocked"), new Set(), undefined, undefined)).toBe("you");
    expect(stationOf(item("p/1", "closed"), needs, undefined, undefined)).toBe("merged");
    expect(needOf(item("p/1", "ready"), needs)).toBe("Waiting on checks or review");
    expect(needOf(item("p/1", "todo", { session: "s1" }), needs)).toBe("Needs you");
  });
  test("an item that is not done or closed may be closed; the toast reads the answer", () => {
    expect(["todo", "running", "ready", "blocked", "done", "closed"].filter(st => canClose(item("p/1", st)))).toEqual(["todo", "running", "ready", "blocked"]);
    expect(closedWords({ from: "todo", dependants: [] })).toBe("Closed. herd never starts it again.");
    expect(closedWords({ from: "todo", dependants: ["p/3"] })).toBe("Closed. herd never starts it again. p/3 depends on it and won't start while it is closed.");
    expect(closedWords({ already: true, dependants: ["p/3", "p/4", "q/1"] })).toBe("It was closed already. p/3, p/4 and q/1 depend on it and won't start while it is closed.");
    expect(closedWords(null)).toBe("Closed. herd never starts it again.");
  });
  test("plan codes", () => {
    expect(planCode("Checkout payments")).toBe("CP");
    expect(planCode("ops")).toBe("OPS");
  });
});

describe("PRs", () => {
  test("tasks, the start task and the one reason", () => {
    const p = pr(1, { checks: { state: "failure", failed: ["unit", "lint", "e2e"] }, behind: true, need: "action" });
    expect(prTasks(p)).toEqual(["ci", "conflict"]);
    expect(startTask(pr(2))).toBe("review");
    expect(prReason(p)).toMatchObject({ st: "bad", text: "CI failing: unit, lint +1" });
    expect(prReason(pr(3, { review: "approved", need: "ready" }))).toMatchObject({ st: "rest", text: "Ready" });
    expect(prReason(pr(4, { threads: { unresolved: 3, counted: 2 }, need: "action" })).text).toBe("2 threads to answer");
  });
  test("groups by need in v1's order, by repository and by plan", () => {
    const list = [pr(1, { need: "draft" }), pr(2, { need: "action" }), pr(3, { repo: "acme/web", need: "ready", item: { id: "p/1", plan: "p", state: "ready", title: "" } })];
    expect(prGroups(list, "need", x => x).map(g => g[0])).toEqual(["Needs action", "Ready to merge", "Drafts"]);
    expect(prGroups(list, "repo", x => x).map(g => [g[0], g[1].length])).toEqual([["acme/app", 2], ["acme/web", 1]]);
    expect(prGroups(list, "plan", x => "Plan " + x).map(g => g[0])).toEqual(["Plan p", "Not in a plan"]);
    expect(prFilter(list, "acme/web#3").map(p => p.number)).toEqual([3]);
  });
});

describe("the Library", () => {
  const art = (path: string, o: Partial<ArtifactFull> = {}): ArtifactFull => ({
    path, category: path.split("/")[0]!, slug: path.split("/")[1]!, title: path, description: "", updated: "2026-11-29T10:00:00Z", created: "2026-11-28T10:00:00Z",
    url: null, has_page: true, thumb: null, thumb_state: "none", session: null, live_session: null, ...o,
  });
  test("search, category, open sessions and sort", () => {
    const list = [art("a/one", { title: "Zeta", updated: "2026-11-29T09:00:00Z" }), art("b/two", { title: "Alpha", live_session: { id: "s1", name: "worker-7" } })];
    expect(libFilter(list, "worker-7", "").map(a => a.path)).toEqual(["b/two"]);
    expect(libFilter(list, "", "a").map(a => a.path)).toEqual(["a/one"]);
    expect(libFilter(list, "", "", { open: true }).map(a => a.path)).toEqual(["b/two"]);
    expect(libFilter(list, "", "", { sort: "title" }).map(a => a.title)).toEqual(["Alpha", "Zeta"]);
    expect(libFilter(list, "", "", { sort: "oldest" }).map(a => a.path)).toEqual(["a/one", "b/two"]);
  });
  test("the version names who made it, and a comment says where it is", () => {
    const by = (o: object) => ({ at: null, op: "touch", harness: null, session: null, herd: null, ...o });
    expect(versionWords(art("a/one"))).toBe("");
    expect(versionWords(art("a/one", { version: 3, author: by({ harness: "claude", session: "0b5c1a2f-aaaa" }) }))).toBe("v3 by Claude 0b5c1a2f");
    expect(versionWords(art("a/one", { version: 2, author: by({ herd: "s_1" }) }))).toBe("v2 by herd s_1");
    expect(versionWords(art("a/one", { version: 1, author: null }))).toBe("v1");
    const c = (state: string) => ({ id: "k1", at: "", author: "owner", text: "t", state, note: null });
    expect(["waiting", "sent", "not_sent"].map(s => commentState(c(s)))).toEqual(["waiting to send", "sent to the session", "not sent"]);
  });
});

describe("the hash and addresses from data", () => {
  test("parameters round-trip", () => {
    expect(hashParams(href("plans", { item: "checkout/1c", q: null }))).toEqual({ item: "checkout/1c" });
    expect(hashParams("#prs&q=acme%2Fapp%2312&bad=%E0")).toEqual({ q: "acme/app#12" });
  });
  test("only herdd's shapes pass", () => {
    expect(pageUrl("http://localhost:4848/a/reviews/x/")).toBe("http://localhost:4848/a/reviews/x/");
    expect(pageUrl("javascript:alert(1)")).toBeUndefined();
    expect(pageUrl("http://localhost:4848/a/../api")).toBeUndefined();
    expect(thumbUrl("/api/thumb/reviews/x?v=12")).toBe("/api/thumb/reviews/x?v=12");
    expect(thumbUrl("https://evil.example/x.png")).toBeUndefined();
    expect(prUrl("https://github.com/acme/app/pull/12")).toBe("https://github.com/acme/app/pull/12");
    expect(prUrl("https://github.com/acme/app/pull/12/../../x")).toBeUndefined();
  });
});

test("an item's forced Lit and its clearing read as sentences", () => {
  const ev = (kind: string, payload: Record<string, unknown>) => ({ id: "e", cursor: "e:1", ts: "2026-11-28T07:00:00.000Z", kind, subject: { plan: "demo", item: "demo/3b" }, payload }) as unknown as Parameters<typeof sentence>[0];
  const name = () => "someone";
  expect(sentence(ev("policy.tightened", { what: "lit", detail: "demo/3b", reason: "the worker asked a question" }), name)).toBe("demo/3b was forced Lit: the worker asked a question.");
  expect(sentence(ev("policy.tightened", { what: "lit", detail: "demo/3b", reason: "moved into lane docs when its repository changed", hold: "move", source: "move" }), name)).toBe("demo/3b was forced Lit by herd: moved into lane docs when its repository changed.");
  expect(sentence(ev("policy.loosened", { what: "lit", detail: "demo/3b" }), name)).toBe("demo/3b is no longer forced Lit.");
  // Holds lifted while others are left: the item is still forced Lit, and the line says so.
  const h = { id: "move", source: "move", reason: "moved", by: { kind: "herdd", id: "" }, at: "2026-11-28T07:00:00.000Z" };
  expect(sentence(ev("policy.loosened", { what: "lit", detail: "demo/3b", holds: [h], left: 0 }), name)).toBe("demo/3b is no longer forced Lit.");
  expect(sentence(ev("policy.loosened", { what: "lit", detail: "demo/3b", holds: [h], left: 1 }), name)).toBe("1 hold of demo/3b was lifted; 1 other still holds it Lit.");
  expect(sentence(ev("policy.loosened", { what: "lit", detail: "demo/3b", holds: [h, { ...h, id: "force:owner" }], left: 2 }), name)).toBe("2 holds of demo/3b were lifted; 2 others still hold it Lit.");
  expect(sentence(ev("policy.tightened", { what: "grant", detail: "c_1" }), name)).toBe("policy.tightened for demo/3b.");
});
