// The plain functions of what a shell does, on the board: an item's edit, a merge's check, the
// supervisor's end, a rescue's commands, who merges by itself, the notices' links, the Start
// form a link fills and the two closes of a session.
//
//   bun test crates/herdd/web/v2/

import { expect, test } from "bun:test";
import { changedSet, issueUrl, itemFields, listOf, mergeCheckWords, mergeWay, movedWords, refreshWords } from "./edit";
import { closeKey } from "./panel";
import { supervisorUntil } from "./settings";
import { linkedForm } from "./start";
import { laneMergeWords, restoreCommands } from "./tidy";
import type { Command, Lane, Rescue } from "./types";
import { START_BLANK } from "./work";

test("an item's edit sends only what the owner changed, and keys once", () => {
  const from = itemFields({ title: "Card form", repo: "acme/shop-api", ticket: null, branch: null, pr: 415 });
  expect(changedSet(from, from, { title: "Card form", repo: " acme/web ", ticket: "", branch: "x", pr: "415" })).toEqual({ set: { repo: "acme/web", branch: "x" }, moved: [] });
  // A planner renamed the item and set its ticket after the form opened; the owner changed only
  // the repository. The old title and the empty ticket are not sent back.
  const now = { ...from, title: "Card form, by the planner", ticket: "SHOP-9" };
  expect(changedSet(from, now, { ...from, repo: "acme/web" })).toEqual({ set: { repo: "acme/web" }, moved: [] });
  // The owner changed the title too: it is sent, and the form names it as changed meanwhile.
  const both = changedSet(from, now, { ...from, repo: "acme/web", title: "Mine" });
  expect(both).toEqual({ set: { repo: "acme/web", title: "Mine" }, moved: ["title"] });
  expect(movedWords(both.moved, now)).toBe('Since you opened this form, the title is "Card form, by the planner" now. Save puts yours over it.');
  expect(movedWords(["title", "ticket"], { ...now, ticket: "" })).toBe('Since you opened this form, the title is "Card form, by the planner" now and the ticket is empty now. Save puts yours over it.');
  // The same change made meanwhile is no change.
  expect(changedSet(from, now, { ...from, ticket: "SHOP-9" }).set).toEqual({});
  expect(listOf("1a, 2b 1a,,checkout/3")).toEqual(["1a", "2b", "checkout/3"]);
});

test("Merge… names the path of the approved [merge], not of the file waiting for approval", () => {
  const approved = { merge: { queue: ["acme/docs"] } };
  expect(mergeWay(approved, "acme/docs")).toBe("queue");
  expect(mergeWay(approved, "acme/web")).toBeNull();
  expect(mergeWay(null, "acme/docs")).toBeNull();
});

test("a refresh says why it read nothing", () => {
  expect(refreshWords({ refreshed: true }, "acme/shop-api#415")).toBe("herd read acme/shop-api#415 from the forge again.");
  expect(refreshWords({ refreshed: false, forge: "off", why: "no [forge] in profile.toml" }, "x")).toBe("herd did not read x now: no [forge] in profile.toml.");
});

test("a merge check names the path and the head, or the refusal", () => {
  const c = { status: "approved", reason: null, result: { sha: "e2d93aa5c0ffee" } } as unknown as Command;
  expect(mergeCheckWords(c, "queue", "acme/shop-api#415")).toContain("adds acme/shop-api#415 at e2d93aa to its merge queue");
  expect(mergeCheckWords({ ...c, status: "suggested", reason: "paused" }, "direct", "r")).toContain("wait for you: paused");
});

test("only a switch up takes an end", () => {
  const now = Date.parse("2026-12-22T08:00:00Z");
  expect(supervisorUntil("8", "off", "on_shift", now)).toBe("2026-12-22T16:00:00.000Z");
  expect(supervisorUntil("8", "on_shift", "on_call", now)).toBeUndefined();
  expect(supervisorUntil("8", "on_call", "on_call", now)).toBeUndefined();
  expect(supervisorUntil("", "off", "on_call", now)).toBeUndefined();
});

test("a rescue's commands are quoted for a shell", () => {
  const r: Rescue = { dir: "/s/rescue/1-s", made_at: "", expires_at: "", session: "s_1", item: "checkout/1a", worktree: "/w/it's", git_dir: "/r/.git", ref: "refs/herd/rescue/checkout/1a/4c1e", head: "4c1e9b07aa", copied: 2, left_out: 0 };
  const c = restoreCommands(r);
  expect(c.branch).toBe("git --git-dir '/r/.git' branch 'rescue/checkout/1a-4c1e9b0' 'refs/herd/rescue/checkout/1a/4c1e'");
  expect(c.files).toBe("cp -R '/s/rescue/1-s/files/.' '/w/it'\\''s'");
  expect(restoreCommands({ ...r, copied: 0 }).files).toBeNull();
});

test("who merges by itself: a lane whose light's table has pr.merge auto, in a repository [merge] lists, past the audit", () => {
  const lane = (light: string, auto: boolean, repo?: string, o: Partial<Lane> = {}) => ({ name: "docs", light, match: repo ? { repo } : {}, dim: {}, dark: auto ? { "pr.merge": "auto" } : {}, ...o }) as unknown as Lane;
  const merge = { queue: ["acme/docs"], direct: [] };
  const p = { levels: { "pr.merge": "click" } };
  expect(laneMergeWords(lane("dark", true, "acme/docs"), merge, p).on).toBe(true);
  expect(laneMergeWords(lane("dim", true, "acme/docs"), merge, p).on).toBe(false);
  expect(laneMergeWords(lane("dark", true, "acme/web"), merge, p).on).toBe(false);
  expect(laneMergeWords(lane("dark", false, "acme/docs"), merge, p).words).toContain("Neither its dim nor its dark table raises pr.merge");
  // The dim table counts too: herd applies the table of the lane's light.
  const dim = lane("dim", false, "acme/docs", { dim: { "pr.merge": "auto" } });
  expect(laneMergeWords(dim, merge, p)).toEqual({ on: true, words: "While it is dim herd merges by itself in acme/docs (queue). It is dim now, so it does." });
  expect(laneMergeWords(lane("dim", true, "acme/docs", { dim: { "pr.merge": "auto" } }), merge, p).words).toContain("While it is dim or dark");
  // The [grades] audit holds herd's merges in the lane for a click until enough of its items are done.
  const graded = (done: number) => lane("dark", true, "acme/docs", { grade: { runs: 0, passed: 0, false_positives: 0, overrides: 0, standing: "few", why: "", done } });
  const audit = { ...p, grades: { runs: 20, pass: 90, false_positives: 5, overrides: 10, audit: 50, window: 30 } };
  expect(laneMergeWords(graded(41), merge, audit)).toEqual({ on: false, words: "While it is dark herd merges by itself in acme/docs (queue). Not yet: the [grades] audit holds each of its merges for your click until 50 of its items are done, and 41 are." });
  expect(laneMergeWords(graded(50), merge, audit).on).toBe(true);
  expect(laneMergeWords(lane("dark", true, "acme/docs"), merge, audit).on).toBe(false);
  // [levels] pr.merge: auto merges at any light, off lets no lane raise it.
  expect(laneMergeWords(lane("lit", false, "acme/docs"), merge, { levels: { "pr.merge": "auto" } }).on).toBe(true);
  expect(laneMergeWords(lane("dark", true, "acme/docs"), merge, { levels: { "pr.merge": "off" } }).on).toBe(false);
});

test("a link fills the Start form from its defaults; a bare #start keeps it", () => {
  const used = { ...START_BLANK, role: "planner", plan: "old", item: "old/1", harness: "codex", perm: "unattended", model: "big", repo: "acme/x", workspace: "w2", focus: true, force: true };
  expect(linkedForm(used, { plan: "checkout", item: "checkout/3" })).toEqual({ ...START_BLANK, plan: "checkout", item: "checkout/3" });
  expect(linkedForm(used, { plan: "checkout", role: "planner" })).toEqual({ ...START_BLANK, role: "planner", plan: "checkout" });
  expect(linkedForm(used, {})).toBe(used);
  expect(linkedForm(used, { role: "reviewer" })).toBe(used);
});

test("Force close has its own command, apart from Confirm close", () => {
  // After a lost answer the board sends a key's command again with the same id; Force close
  // under Confirm close's key would resend that id with force, which herd refuses (id_conflict).
  expect(closeKey("s_1", true)).not.toBe(closeKey("s_1", false));
  expect(closeKey("s_1", false)).toBe("close:s_1");
});

test("a notice's issue link is https and nothing else", () => {
  expect(issueUrl("https://github.com/example-org/shop-api/issues/77")).toBe("https://github.com/example-org/shop-api/issues/77");
  expect(issueUrl("javascript:alert(1)")).toBeUndefined();
  expect(issueUrl("https://github.com/a/../b")).toBeUndefined();
  expect(issueUrl("https://x.com/a\"onmouseover=1")).toBeUndefined();
});
