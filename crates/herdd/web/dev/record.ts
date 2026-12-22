// Records real herdd answers for the dev mock's drift test (contract.test.ts).
//
//   bun --no-env-file crates/herdd/web/dev/record.ts [label prefix ...]
//
// Needs Rust: it builds the debug herd and the story-herdr fake, starts herdd on the fake as
// e2e/run.ts does, signs in through POST /api/session, runs a fixed set of calls and writes each
// answer to crates/herdd/web/dev/recorded/<label>.json. Tokens, cookies, the machine id and
// every local path are scrubbed before anything is written.
//
// It never touches a real herdr, ~/.herd or port 4849: the fake is story-herdr, the home is
// target/rec-<n>/home, the web port is a free port that is never 4849, and every herdr and herd
// variable is left out of the children's environment. Everything it starts is stopped and the
// home is deleted at the end, unless KEEP=1 is set.
//
// With label prefixes (for example `ack.file ack.approve_edited`) every call still runs, but
// only the recordings whose label starts with one of them are written; the others in recorded/
// stay as they are. Without any, every old recording is replaced.

import { mkdirSync, readFileSync, writeFileSync, existsSync, rmSync, cpSync, chmodSync, readdirSync } from "node:fs";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "../../../..");
const ONLY = process.argv.slice(2);
const OUT = join(import.meta.dir, "recorded");
// The harness session variables (the manifests' `id_env`) go too: herd would record the id of the
// session that runs this script.
const DROP = ["HERDR_SOCKET_PATH", "HERDR_PANE_ID", "HERDR_SESSION", "HERDR_ENV", "HERD_SESSION", "HERD_HOME", "CLAUDE_CODE_SESSION_ID", "CODEX_THREAD_ID", "PI_SESSION_ID"];

function cleanEnv(extra: Record<string, string> = {}): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(process.env)) if (v != null && !DROP.includes(k)) env[k] = v;
  return Object.assign(env, extra);
}

let n = 1;
while (existsSync(join(ROOT, `target/rec-${n}`))) n++;
const S = join(ROOT, `target/rec-${n}`);
const HOME = join(S, "home");
const HERD = join(ROOT, "target/debug/herd");
const started: { name: string; proc: any }[] = [];
const log = (...a: unknown[]) => console.log("[record]", ...a);
function fail(m: string): never { throw new Error(m); }

async function cleanup() {
  for (const { name, proc } of started.reverse()) {
    try { proc.kill("SIGTERM"); } catch { /* gone */ }
    const code = await Promise.race([proc.exited, Bun.sleep(5000).then(() => "timeout")]);
    if (code === "timeout") { try { proc.kill("SIGKILL"); } catch { /* gone */ } }
    log("stopped", name, "exit", code);
  }
  if (!process.env.KEEP) rmSync(S, { recursive: true, force: true });
}

async function sh(argv: string[], opts: { env?: Record<string, string>; ok?: boolean } = {}) {
  const p = Bun.spawn(argv, { cwd: ROOT, env: opts.env || cleanEnv(), stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  if (opts.ok !== false && code !== 0 && code !== 8) fail(`${argv.join(" ")} exited ${code}: ${err || out}`);
  return { out, err, code };
}
const herdEnv = () => cleanEnv({ PATH: `${join(S, "stub")}:${join(ROOT, "target/debug")}:/usr/bin:/bin` });
const h = (...a: string[]) => sh([HERD, "--home", HOME, ...a], { env: herdEnv() });
const hj = async (...a: string[]) => JSON.parse((await h("--json", ...a)).out);
const asPane = (pane: string, session: string, ...a: string[]) =>
  sh([HERD, "--home", HOME, ...a], { env: Object.assign(herdEnv(), { HERDR_PANE_ID: pane, HERD_SESSION: session }) });

async function until<T>(what: string, fn: () => Promise<T | null | undefined | false>, ms = 20000): Promise<T> {
  const end = Date.now() + ms;
  let last: unknown = null;
  while (Date.now() < end) {
    try { const v = await fn(); if (v) return v as T; } catch (e) { last = e; }
    await Bun.sleep(150);
  }
  fail(`timed out waiting for ${what}${last ? ": " + last : ""}`);
}

// ------------------------------------------------------------------ the forge stub's answer

/** Two synthetic open PRs of `example-org`, written by `example-user`, in GitHub's shape. */
const ghPr = (n: number, f: (v: any) => void) => {
  const v: any = {
    number: n, title: `Change ${n}`, state: "OPEN", isDraft: false, createdAt: "2026-11-27T09:00:00Z", updatedAt: "2026-11-27T09:30:00Z",
    headRefName: `example-user/acme-${n}-change`, headRefOid: "9f2c1ab0000000000000000000000000000000aa", baseRefName: "main",
    additions: 10, deletions: 2, author: { login: "example-user" }, repository: { nameWithOwner: "example-org/app", visibility: "PRIVATE" },
    mergeable: "MERGEABLE", mergeStateStatus: "CLEAN", reviewDecision: null, mergeCommit: null,
    commits: { nodes: [{ commit: { oid: "9f2c1ab0000000000000000000000000000000aa", statusCheckRollup: { state: "SUCCESS", contexts: { nodes: [] } } } }] },
    reviewThreads: { nodes: [] },
  };
  f(v);
  return v;
};
const GH_ANSWER = { data: { search: { nodes: [
  ghPr(12, v => { v.commits.nodes[0].commit.statusCheckRollup = { state: "FAILURE", contexts: { nodes: [{ __typename: "CheckRun", name: "build", conclusion: "FAILURE", status: "COMPLETED" }] } }; }),
  ghPr(13, v => { v.reviewDecision = "APPROVED"; }),
] }, rateLimit: { cost: 1, remaining: 4999 } } };

// ------------------------------------------------------------------ scrubbing

const secrets: [string, string][] = [];
function scrubText(s: string): string {
  for (const [from, to] of secrets) if (from) s = s.split(from).join(to);
  // Where herd keeps an agent's version of an edited file is named by its 64-hex hash.
  return s.replace(/state\/agent-versions\/[0-9a-f]{64}/g, "state/agent-versions/<agent hash hex>");
}
function scrub(v: any): any {
  if (typeof v === "string") return scrubText(v);
  if (Array.isArray(v)) return v.map(scrub);
  if (v && typeof v === "object") {
    const o: any = {};
    for (const [k, x] of Object.entries(v)) o[k] = scrub(x);
    return o;
  }
  return v;
}

// Answers are written to the run's own folder first and moved into recorded/ only when every
// call worked, so a failed run leaves the old recordings as they were.
const STAGE = join(S, "recorded");
const written: string[] = [];
function save(label: string, method: string, params: unknown, response: unknown, extra: Record<string, unknown> = {}) {
  const file = join(STAGE, `${label}.json`);
  const body = scrub({ label, method, params, response, ...extra });
  const text = JSON.stringify(body, null, 1) + "\n";
  // A last check: nothing personal or secret survives the scrub.
  for (const bad of [ROOT, S, process.env.HOME, "/Users/", "/private/", "/var/folders/"]) {
    if (bad && text.includes(bad)) fail(`${label}: the recording still holds ${bad}`);
  }
  if (/[0-9a-f]{64}/.test(text.replace(/sha256:[0-9a-f]{64}/g, ""))) fail(`${label}: the recording holds a 64-hex value outside a content hash`);
  writeFileSync(file, text);
  written.push(file);
}

// ------------------------------------------------------------------ the run

async function main() {
  mkdirSync(STAGE, { recursive: true });
  log("home", S);
  log("building herd and story-herdr");
  await sh(["cargo", "build", "-p", "herd", "--bins", "--examples"]);

  const fake = Bun.spawn([join(ROOT, "target/debug/examples/story-herdr")], { cwd: ROOT, env: cleanEnv(), stdin: "pipe", stdout: "pipe", stderr: "ignore" });
  started.push({ name: "story-herdr", proc: fake });
  const reader = fake.stdout.getReader();
  let sockLine = "";
  while (!sockLine.includes("\n")) {
    const { value, done } = await reader.read();
    if (done) fail("story-herdr ended before printing its socket");
    sockLine += new TextDecoder().decode(value);
  }
  const SOCK = sockLine.trim();
  if (!SOCK.startsWith("/") || /\.config\/herdr/.test(SOCK)) fail("unexpected fake socket " + SOCK);
  log("fake herdr at", SOCK);

  mkdirSync(HOME, { recursive: true });
  mkdirSync(join(S, "repos"), { recursive: true });
  await sh(["git", "init", "-q", join(S, "repos")]);
  cpSync(join(ROOT, "profiles/example"), join(HOME, "profile"), { recursive: true });
  const pf = join(HOME, "profile/profile.toml");
  let t = readFileSync(pf, "utf8");
  const set = (key: string, val: string) => {
    const re = new RegExp(`^${key}\\s*=.*$`, "m");
    if (!re.test(t)) fail("profile.toml has no " + key);
    t = t.replace(re, `${key} = ${val}`);
  };
  const repos = JSON.stringify(join(S, "repos"));
  set("repos_root", repos); set("worktrees_root", repos); set("worker_cwd", repos);
  // The Library's store: a copy of the dev sample store, read by herdd through its own
  // artifacts config under the run's folder.
  const STORE = join(S, "store");
  cpSync(join(import.meta.dir, "sample-store"), STORE, { recursive: true });
  const artConfig = join(S, "artifacts.toml");
  let PORT = 4849;
  while (PORT === 4849 || PORT === 4848) { const probe = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: () => new Response("") }); PORT = probe.port; probe.stop(true); }
  // The Library's page previews: a fake browser that writes one fixed picture, so a recording
  // never waits on a real Chrome and never changes with the machine.
  const fakeChrome = join(S, "fake-chrome");
  writeFileSync(fakeChrome, `#!/bin/sh\nfor a in "$@"; do case "$a" in --screenshot=*) cp ${JSON.stringify(join(import.meta.dir, "sample-thumbs/reviews__widget-review.png"))} "\${a#--screenshot=}";; esac; done\n`);
  chmodSync(fakeChrome, 0o755);
  writeFileSync(artConfig, `[store]\nroot = ${JSON.stringify(STORE)}\nstate = ${JSON.stringify(join(S, "artifacts-state"))}\n\n[history]\nmode = "off"\n\n[serve]\nport = ${PORT}\n\n[check]\nchrome = ${JSON.stringify(fakeChrome)}\n`);
  set("write_roots", "[]"); set("artifacts_config", JSON.stringify(artConfig)); set("path", repos);
  set("port", String(PORT)); set("herdr_socket", JSON.stringify(SOCK));
  writeFileSync(pf, t);
  mkdirSync(join(S, "stub"));
  writeFileSync(join(S, "stub/claude"), '#!/bin/sh\necho "2.1.351 (Claude Code)"\n');
  chmodSync(join(S, "stub/claude"), 0o755);
  // herdd reads the forge through `gh` on its PATH: a stub with synthetic PRs of the example
  // profile's owner and account (never the network, never a real account).
  writeFileSync(join(S, "stub/gh-answer.json"), JSON.stringify(GH_ANSWER));
  writeFileSync(join(S, "stub/gh"), `#!/bin/sh\nif [ "$1" = auth ]; then echo gho_example; exit 0; fi\ncat > /dev/null\ncat '${join(S, "stub/gh-answer.json")}'\n`);
  chmodSync(join(S, "stub/gh"), 0o755);

  // Longest first, so a path inside another is replaced whole.
  secrets.push([join(S, "repos"), "/work/repos"], [HOME, "/work/herd-home"], [S, "/work"], [ROOT, "/work/herd"], [SOCK, "/work/herdr.sock"]);
  if (process.env.HOME) secrets.push([process.env.HOME, "/work/user"]);

  const d = Bun.spawn([HERD, "--home", HOME, "daemon", "--web-code-file", join(S, "web-code")], { cwd: ROOT, env: herdEnv(), stdout: "ignore", stderr: Bun.file(join(S, "herdd.err")) });
  started.push({ name: "herdd", proc: d });
  await until("herdd's socket", async () => existsSync(join(HOME, "run/herdd.sock")));
  const port = readFileSync(join(HOME, "run/web.port"), "utf8").trim();
  if (port === "4849" || port === "4848" || port !== String(PORT)) fail("web port " + port);
  const BASE = `http://127.0.0.1:${PORT}`;

  // Sign in as the page does: the one-time code from the fragment, spent with POST /api/session.
  await h("web", "open");
  const url = readFileSync(join(S, "web-code"), "utf8").trim();
  const code = /#code=([0-9a-f]+)$/.exec(url)?.[1] || fail("sign-in URL " + url);
  const sr = await fetch(`${BASE}/api/session`, { method: "POST", headers: { Origin: BASE, "Content-Type": "application/json" }, body: JSON.stringify({ code }) });
  if (!sr.ok) fail("POST /api/session: " + sr.status);
  const session = await sr.json();
  const setCookie = sr.headers.get("set-cookie") || fail("no cookie");
  const cookie = setCookie.split(";")[0];
  const token: string = session.write_token;
  const machine: string = session.machine;
  secrets.unshift([token, "<write token>"], [cookie.split("=")[1], "<cookie>"], [code, "<code>"]);
  // The machine id names the cookie: replace it with a fixed one everywhere.
  secrets.push([machine, "0000feed"]);
  save("api.session", "POST /api/session", { code: "<code>" }, session);

  let rid = 0;
  const call = async (method: string, params: any = {}) => {
    const r = await fetch(`${BASE}/api/rpc`, {
      method: "POST",
      headers: { Origin: BASE, "Content-Type": "application/json", "X-Herd-Token": token, Cookie: cookie },
      body: JSON.stringify({ id: "r" + ++rid, method, params }),
    });
    if (r.status !== 200) fail(`${method}: HTTP ${r.status}`);
    return r.json();
  };
  const rec = async (label: string, method: string, params: any = {}) => {
    const resp = await call(method, params);
    save(label, method, params, resp);
    return resp;
  };
  const result = async (label: string, method: string, params: any = {}) => {
    const r = await rec(label, method, params);
    if (r.error) fail(`${label}: ${JSON.stringify(r.error)}`);
    return r.result;
  };
  const cid = () => {
    const B32 = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let ms = Date.now(), ts = "";
    for (let i = 0; i < 10; i++) { ts = B32[ms % 32] + ts; ms = Math.floor(ms / 32); }
    let rnd = "";
    for (const b of crypto.getRandomValues(new Uint8Array(16))) rnd += B32[b & 31];
    return "c_" + ts + rnd;
  };

  // ---- A fresh install: the first profile acknowledgement waits, herdr is off.
  const hello = await result("hello", "hello", { client: "herd-web" });
  await result("board.get.fresh", "board.get", {});
  await result("sessions.list.fresh", "sessions.list", {});
  await result("layout.get.off", "layout.get", {});
  const pending = await result("cmd.list.pending", "cmd.list", { statuses: ["suggested", "approved", "running"], limit: 200 });
  const ack = pending.commands.find((c: any) => c.kind === "ack") || fail("no ack waits");
  await result("ack.diff", "ack.diff", { id: ack.id });
  // Approving with the owner's changes: the live text, then two refusals that write
  // nothing and leave the ack open.
  const pol = await result("ack.file", "ack.file", { id: ack.id, file: "policy.toml" });
  const editOf = (content: string, base: string) => ({ id: ack.id, edits: [{ file: "policy.toml", base_hash: base, content }], confirm: true });
  const older = "sha256:" + new Bun.CryptoHasher("sha256").update("an older copy").digest("hex");
  const changed = await rec("ack.approve_edited.changed", "ack.approve_edited", editOf(pol.content, older));
  if (changed.error?.detail?.reason !== "changed") fail("a stale base_hash answered " + JSON.stringify(changed));
  const polLines: string[] = pol.content.split("\n");
  const at = polLines.findIndex(l => l.startsWith('"nudge.report"'));
  if (at < 0) fail("policy.toml has no nudge.report line");
  polLines[at] = polLines[at].replace('"suggest"', '"suggest');
  const invalid = await rec("ack.approve_edited.invalid", "ack.approve_edited", editOf(polLines.join("\n"), pol.live_hash));
  if (invalid.error?.detail?.reason !== "invalid" || invalid.error.detail.line !== at + 1) fail("broken TOML answered " + JSON.stringify(invalid));
  await result("policy.show.pending", "policy.show", {});
  await result("events.read.fresh", "events.read", { since: "0", limit: 250 });
  // Before the acknowledgement no artifacts config is in use: the Library says so.
  await result("library.list.unavailable", "library.list", {});
  const unk = await rec("unknown_method", "board.nothing", {});
  if (unk.error?.code !== "unknown_method") fail("unknown method answered " + JSON.stringify(unk));
  await result("cmd.approve.ack", "cmd.approve", { id: ack.id });
  await until("herdr connected", async () => (await call("board.get", {})).result?.herdr === "connected");
  // The forge read the stub's PRs once the profile was acknowledged.
  await until("the forge read", async () => (await call("board.get", {})).result?.forge === "ok");
  await until("the PRs listed", async () => (await call("prs.list", {})).result?.prs?.length === 2);
  await result("prs.list", "prs.list", {});

  // ---- A planner, approved as the owner; its item and worker, made from its pane.
  await h("register", "demo", "--create");
  const plan = (await hj("plan", "demo")).command;
  await result("cmd.get.suggested", "cmd.get", { id: plan.id });
  await result("board.get.suggestion", "board.get", {});
  await result("cmd.approve.start", "cmd.approve", { id: plan.id });
  const planner = await until("the planner live", async () => {
    const c = (await hj("cmd", "show", plan.id)).command;
    return c.status === "done" && c.result?.session ? c.result : null;
  });
  await asPane(planner.pane, planner.session, "register", "demo");
  await asPane(planner.pane, planner.session, "item", "add", "demo", "3b", "--title", "Add the widget", "--kind", "task");
  const spawn = JSON.parse((await asPane(planner.pane, planner.session, "--json", "spawn", "demo/3b")).out).command;
  const worker = await until("the worker live", async () => {
    const c = (await hj("cmd", "show", spawn.id)).command;
    return c.status === "done" && c.result?.session ? c.result : null;
  });
  // A resting worker gives the richest rows; a working one still records every shape.
  try {
    await until("the worker resting", async () => {
      const s = (await call("sessions.list", {})).result.sessions.find((x: any) => x.id === worker.session);
      return s && (s.status === "idle" || s.status === "done");
    }, 30000);
  } catch { log("the worker did not rest within 30 s; recording it working"); }

  // ---- The Library and the content host. A page the worker made, as the
  // artifacts command records it, so the session filter finds it.
  mkdirSync(join(STORE, "reviews/worker-notes"), { recursive: true });
  writeFileSync(join(STORE, "reviews/worker-notes/meta.json"), JSON.stringify({ title: "Worker notes", category: "reviews", created: "2026-11-28T08:00:00Z", updated: "2026-11-28T08:00:00Z", harness: "claude", sessions: [{ id: "c1d2-worker-3333", harness: "claude", herd: worker.session, cwd: "/work/repos" }] }));
  writeFileSync(join(STORE, "reviews/worker-notes/index.html"), "<!doctype html><title>Worker notes</title><p>Notes.</p>\n");
  // Listing queues the page previews; the fake browser makes them in a moment.
  const lib = await until("the library with its previews", async () => {
    const r = (await call("library.list", {})).result;
    return r?.available && r.artifacts.some((a: any) => a.thumb_state === "ready") && !r.artifacts.some((a: any) => a.thumb_state === "making") ? r : null;
  });
  save("library.list.all", "library.list", {}, { id: "r", result: lib });
  await result("library.list.session", "library.list", { session: worker.session });
  await result("library.list.filtered", "library.list", { q: "widget", category: "reviews" });
  await result("library.get.page", "library.get", { path: "reviews/widget-review" });
  await result("library.get.worker", "library.get", { path: "reviews/worker-notes" });
  await rec("library.get.not_found", "library.get", { path: "reviews/nothing-here" });
  // A comment on a page no herd session made: kept, sent nowhere, and in the page's thread.
  await result("library.comment.not_sent", "library.comment", { path: "designs/onboarding-flow", text: "Three screens is one too many" });
  await result("library.get.thread", "library.get", { path: "designs/onboarding-flow" });
  // The content host's headers, the port written as <port>, for the dev server's drift check.
  const contentGet = async (label: string, path: string) => {
    const r = await fetch(`http://127.0.0.1:${PORT}${path}`, { headers: { Host: `localhost:${PORT}` }, redirect: "manual" });
    const keep = ["content-security-policy", "x-content-type-options", "referrer-policy", "permissions-policy", "cache-control", "cross-origin-resource-policy", "location", "set-cookie", "access-control-allow-origin"];
    const headers: Record<string, string> = {};
    for (const k of keep) { const v = r.headers.get(k); if (v != null) headers[k] = v.split(String(PORT)).join("<port>"); }
    await r.arrayBuffer();
    save(label, "GET content", { path }, { status: r.status, headers });
  };
  await contentGet("content.page", "/a/reviews/widget-review/");
  await contentGet("content.folder", "/a/reviews/widget-review");
  await contentGet("content.missing", "/a/reviews/nothing-here/");
  await contentGet("content.root", "/");
  await contentGet("content.api", "/api/rpc");
  // A page preview on the board's host, for the cookie: its headers, and the answer for a page
  // with no picture.
  const thumbGet = async (label: string, path: string, src: string) => {
    const r = await fetch(`http://127.0.0.1:${PORT}${src}`, { headers: { Cookie: cookie } });
    const keep = ["content-type", "content-security-policy", "x-content-type-options", "referrer-policy", "cache-control", "cross-origin-resource-policy", "set-cookie", "access-control-allow-origin"];
    const headers: Record<string, string> = {};
    for (const k of keep) { const v = r.headers.get(k); if (v != null) headers[k] = v.split(String(PORT)).join("<port>"); }
    await r.arrayBuffer();
    save(label, "GET thumb", { path }, { status: r.status, headers });
  };
  const widget = lib.artifacts.find((a: any) => a.path === "reviews/widget-review");
  if (!widget?.thumb) fail("the widget review has no preview: " + JSON.stringify(widget));
  await thumbGet("thumb.get", "reviews/widget-review", widget.thumb);
  await thumbGet("thumb.missing", "notes/scratch", "/api/thumb/notes/scratch");

  // ---- The live board.
  const board = await result("board.get.live", "board.get", {});
  const sessions = (await result("sessions.list.live", "sessions.list", {})).sessions;
  const layout = await result("layout.get.live", "layout.get", {});
  await result("pane.peek", "pane.peek", { panes: sessions.map((s: any) => s.pane).filter(Boolean), lines: 12 });
  await result("cmd.list.all", "cmd.list", { limit: 200 });
  await result("cmd.list.session", "cmd.list", { session: worker.session, limit: 50 });
  await result("cmd.get.done", "cmd.get", { id: spawn.id });
  await rec("cmd.get.not_found", "cmd.get", { id: "c_01JFA1B2C3D4E5F6G7H8J9KZZZ" });
  await result("items.list", "items.list", {});
  await result("items.get", "items.get", { item: "demo/3b" });
  // This machine's board settings: read, hide one repository, then show everything again.
  await result("settings.get", "settings.get", {});
  await result("settings.set", "settings.set", { hidden: ["acme/example"] });
  await call("settings.set", { hidden: [] });
  const [epoch, headSeq] = board.cursor.split(":");
  await result("events.read.recent", "events.read", { since: `${epoch}:${Math.max(0, Number(headSeq) - 200)}`, limit: 250 });
  await result("events.read.session", "events.read", { since: `${epoch}:0`, session: worker.session, limit: 250 });
  await rec("events.read.gap", "events.read", { since: "ffffffff:5", limit: 10 });
  await result("policy.show.kind", "policy.show", { kind: "session.close" });
  await result("events.ack", "events.ack", { consumer: "inbox", cursor: board.cursor });

  // ---- A herd ask question from the planner's pane: a blocked row on the board.
  await asPane(planner.pane, planner.session, "ask", "-m", "Which file should the widget live in?");
  await until("the planner blocked", async () => (await call("board.get", {})).result.sections.needs_you.some((r: any) => r.why === "blocked"));
  await result("board.get.blocked", "board.get", {});
  await result("sessions.list.blocked", "sessions.list", {});

  // ---- Writes the board makes.
  await result("cmd.submit.message", "cmd.submit", { id: cid(), kind: "message.post", params: { to: worker.session, text: "The spec moved to docs/spec.md." } });
  await result("sessions.list.news", "sessions.list", {});
  // Board v2's strips: the worker's turns and the owner's message just posted to it.
  await result("sessions.timeline", "sessions.timeline", {});
  await result("cmd.submit.reply", "cmd.submit", { id: cid(), kind: "pane.reply", params: { session: worker.session, text: "Use the second option, please." } });
  await result("cmd.submit.focus", "cmd.submit", { id: cid(), kind: "pane.focus", params: { session: worker.session } });
  // The owner's focus of a pane herd did not start (the fake's first shell), by pane id.
  const shell = (layout.workspaces || []).flatMap((w: any) => w.tabs.flatMap((t: any) => t.panes)).find((p: any) => !p.session);
  if (!shell) fail("no pane herd did not start on the layout");
  await result("cmd.submit.focus_pane", "cmd.submit", { id: cid(), kind: "pane.focus", params: { pane: shell.pane } });
  await rec("cmd.submit.unsupported", "cmd.submit", { id: cid(), kind: "merge", params: { item: "demo/3b", sha: "9f2c1ab" } });
  await rec("cmd.submit.not_found", "cmd.submit", { id: cid(), kind: "pane.focus", params: { session: "w9:p9" } });
  await rec("cmd.submit.bad_kind", "cmd.submit", { id: cid(), kind: "nothing.here", params: {} });
  await result("cmd.submit.pause", "cmd.submit", { id: cid(), kind: "policy.pause", params: { reason: "lunch break" } });
  await result("policy.show.paused", "policy.show", {});
  await result("board.get.paused", "board.get", {});
  const pausedAct = await result("cmd.submit.paused_act", "cmd.submit", { id: cid(), kind: "session.close", params: { session: planner.session, force: false } });
  // Approving an act while paused: herdd hands the command back as it was, still suggested.
  await result("cmd.approve.paused", "cmd.approve", { id: pausedAct.command.id });
  await result("cmd.submit.resume", "cmd.submit", { id: cid(), kind: "policy.resume", params: {} });
  // A shell on this machine pauses and asks to resume; the owner approves it with the second
  // confirmation. That loosening is not the owner's own, so its notice is under `notices`
  // while the owner's own resume above raised none.
  await h("pause", "--reason", "from a shell");
  const shellResume = (await hj("resume")).command;
  if (shellResume.status !== "suggested") fail("herd resume from a shell: " + shellResume.status);
  const approved = await call("cmd.approve", { id: shellResume.id, confirm: true });
  if (approved.result?.command?.status !== "done") fail("approving the shell's resume answered " + JSON.stringify(approved));
  const noticed = await result("board.get.notice", "board.get", {});
  if (noticed.sections.notices[0]?.text !== "herd resumed" || noticed.sections.needs_you.some((r: any) => r.why === "notice")) fail("the shell's resume notice is not under notices: " + JSON.stringify(noticed.sections));
  // ---- An away window: the owner opens one on the web, it shows on the board and in
  // policy.show, then the owner ends it. A kind outside [away] is refused.
  const awayEnd = new Date(Date.now() + 2 * 3600000).toISOString();
  await rec("cmd.submit.grant_bad", "cmd.submit", { id: cid(), kind: "grant.create", params: { origin: "away", kinds: ["session.close"], expires_at: awayEnd } });
  const opened = await result("cmd.submit.grant_create", "cmd.submit", { id: cid(), kind: "grant.create", params: { origin: "away", kinds: ["nudge.ci", "close.done"], level: "auto", expires_at: awayEnd } });
  if (opened.command.status !== "done") fail("the owner's grant.create: " + opened.command.status);
  const awayBoard = await result("board.get.away", "board.get", {});
  if (!awayBoard.away_until) fail("board.get has no away_until while a window is live");
  await result("policy.show.away", "policy.show", {});
  await result("cmd.submit.grant_revoke", "cmd.submit", { id: cid(), kind: "grant.revoke", params: { origin: "away" } });
  await rec("cmd.submit.grant_revoke_not_found", "cmd.submit", { id: cid(), kind: "grant.revoke", params: { grant: "c_01JFA1B2C3D4E5F6G7H8J9KZZZ" } });
  const close = (await hj("close", worker.session)).command;
  await result("cmd.dismiss", "cmd.dismiss", { id: close.id });
  await rec("cmd.dismiss.not_suggested", "cmd.dismiss", { id: close.id });
  await result("events.read.after_writes", "events.read", { since: board.cursor, limit: 250 });

  // ---- The stream: a few frames as sent, and the gap frame.
  const sse = async (headers: Record<string, string>, q: string, ms: number) => {
    const ctl = new AbortController();
    const r = await fetch(`${BASE}/api/events${q}`, { headers: { Cookie: cookie, Accept: "text/event-stream", ...headers }, signal: ctl.signal });
    const meta = { status: r.status, contentType: r.headers.get("content-type"), cacheControl: r.headers.get("cache-control") };
    let text = "";
    const rd = r.body!.getReader();
    const end = Date.now() + ms;
    try {
      while (Date.now() < end) {
        const res = await Promise.race([rd.read(), Bun.sleep(end - Date.now()).then(() => null)]);
        if (!res || res.done) break;
        text += new TextDecoder().decode(res.value);
      }
    } finally { ctl.abort(); }
    const frames = text.split("\n\n").filter(Boolean).map(block => {
      const f: any = {};
      for (const line of block.split("\n")) {
        if (line.startsWith(":")) { f.comment = line.slice(1).trim(); continue; }
        const i = line.indexOf(":");
        const k = line.slice(0, i), v = line.slice(i + 1).replace(/^ /, "");
        if (k === "data") f.data = (f.data ? f.data + "\n" : "") + v; else f[k] = v;
      }
      if (f.data) f.data = JSON.parse(f.data);
      return f;
    });
    return { meta, frames };
  };
  const live = await sse({ "Last-Event-ID": `${epoch}:${Math.max(0, Number(headSeq) - 3)}` }, "", 1500);
  save("sse.events", "GET /api/events", { "Last-Event-ID": "<cursor>" }, live.frames.slice(0, 6), { http: live.meta });
  const gap = await sse({}, "?since=ffffffff:5", 1500);
  save("sse.gap", "GET /api/events", { since: "ffffffff:5" }, gap.frames, { http: gap.meta });

  // ---- An agent changes policy.toml; the owner approves it with their own version.
  const livePolicy = join(HOME, "profile/policy.toml");
  const before = readFileSync(livePolicy, "utf8");
  const agent = before.replace(/^("nudge\.ci"\s*=\s*)"suggest"/m, '$1"click"');
  if (agent === before) fail("policy.toml has no nudge.ci at suggest");
  writeFileSync(livePolicy, agent);
  const second = await until("an ack listing the agent's policy.toml", async () => {
    const open = (await call("cmd.list", { statuses: ["suggested"], kinds: ["ack"], limit: 50 })).result.commands;
    for (const c of open) {
      if (!c.params.files.some((f: any) => f.file === "policy.toml")) continue;
      const f = (await call("ack.file", { id: c.id, file: "policy.toml" })).result;
      if (f && f.matches && f.content === agent) return { id: c.id, base: f.live_hash as string };
    }
    return null;
  });
  const owner = agent.replace(/^("nudge\.report"\s*=\s*)"suggest"/m, '$1"click"');
  const done = await result("ack.approve_edited.done", "ack.approve_edited", { id: second.id, edits: [{ file: "policy.toml", base_hash: second.base, content: owner }], confirm: true });
  if (done.command.status !== "done" || done.command.result?.edited?.[0]?.file !== "policy.toml") fail("approve with changes answered " + JSON.stringify(done));

  log("recorded against herdd", hello.daemon, "api", hello.api, "rev", hello.rev);
}

let code = 0;
try {
  await main();
  // Old recordings go, so a call that is no longer made leaves no stale file; with label
  // prefixes only the matching recordings are written and the rest stay.
  mkdirSync(OUT, { recursive: true });
  const name = (f: string) => f.slice(STAGE.length + 1);
  const wanted = written.filter(f => !ONLY.length || ONLY.some(p => name(f).startsWith(p)));
  if (ONLY.length && !wanted.length) fail("no recording matches " + ONLY.join(", "));
  if (!ONLY.length) for (const f of readdirSync(OUT)) if (f.endsWith(".json")) rmSync(join(OUT, f));
  for (const f of wanted) cpSync(f, join(OUT, name(f)));
  log(`wrote ${wanted.length} files to ${OUT}`);
} catch (e) {
  code = 1;
  log("FAIL:", e instanceof Error ? e.message : e);
  if (existsSync(join(S, "herdd.err"))) log("herdd.err tail:\n" + readFileSync(join(S, "herdd.err"), "utf8").split("\n").slice(-30).join("\n"));
} finally {
  await cleanup();
}
process.exit(code);
