// The board's end-to-end check: the debug herd daemon on the fake
// herdr, driven in headless Chrome over the DevTools protocol with Bun's own WebSocket.
//
//   bun --no-env-file crates/herdd/web/e2e/run.ts [shots-dir]
//
// It never touches a real herdr, ~/.herd or port 4848 or 4849: the fake is story-herdr, the
// home is target/board-<n>/home, the web port is a free port picked at the start (never 4848 or
// 4849, fixed so a restarted herdd keeps the page's origin), and every HERDR_* and HERD_*
// variable is left out of the children's environment. herdd reads GitHub through herd-testkit's
// GitHub twin's `gh`, on a free local port.
// Every process it starts is stopped and the home is deleted at the end, unless KEEP=1 is set.
//
// The board is board v2, the only one herdd serves (at /, /auth and /v2; /v1 is gone). The
// sign-in URL opens it at /auth, where it spends the code and lands on Home at /#home; every
// step then drives its screens by their hash routes in the same tab (#home, #floor, #plans,
// #prs, #library, #activity, #settings, #start, #cmd/<id>), and at the end a second tab's
// sign-in reaches it over the BroadcastChannel. From the live section on, the page is never
// reloaded: a marker set on the window would be lost on a reload, and every step checks it is
// still there. That proves the stream keeps Home, the Floor and the banners current on its own.

import { mkdirSync, readFileSync, writeFileSync, existsSync, rmSync, cpSync, chmodSync, symlinkSync } from "node:fs";
import { join, resolve } from "node:path";
import { findChrome, chromeArgs, chromeHelp, inContainer } from "../dev/chrome.ts";

const ROOT = resolve(import.meta.dir, "../../../..");
const SHOTS = resolve(process.argv[2] || join(ROOT, "target/board-e2e-shots"));
const CHROME = findChrome() || "";

/** This environment without any herdr or herd variable (HERDR_*, HERD_*), plus `extra`. */
function cleanEnv(extra: Record<string, string> = {}): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(process.env)) if (v != null && !/^HERDR?_/.test(k)) env[k] = v;
  return Object.assign(env, extra);
}

let n = 2;
while (existsSync(join(ROOT, `target/board-${n}`))) n++;
const S = join(ROOT, `target/board-${n}`);
const HOME = join(S, "home");
const HERD = join(ROOT, "target/debug/herd");
const ARTIFACTS = join(ROOT, "target/debug/artifacts");
const STORE = join(S, "store");
const ART_CONFIG = join(S, "artifacts.toml");
const started: { name: string; proc: any }[] = [];
const log = (...a: unknown[]) => console.log("[e2e]", ...a);
const checks: string[] = [];
const pass = (m: string) => { checks.push(m); log("ok:", m); };

async function cleanup() {
  for (const { name, proc } of started.reverse()) {
    try { proc.kill("SIGTERM"); } catch { /* gone */ }
    const code = await Promise.race([proc.exited, Bun.sleep(5000).then(() => "timeout")]);
    if (code === "timeout") { try { proc.kill("SIGKILL"); } catch { /* gone */ } }
    log("stopped", name, "exit", code);
  }
  if (!process.env.KEEP) rmSync(S, { recursive: true, force: true });
}

function fail(m: string): never { throw new Error(m); }

async function sh(argv: string[], opts: { env?: Record<string, string>; cwd?: string; ok?: boolean } = {}) {
  const p = Bun.spawn(argv, { cwd: opts.cwd || ROOT, env: opts.env || cleanEnv(), stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text(), p.exited]);
  if (opts.ok !== false && code !== 0 && code !== 8) fail(`${argv.join(" ")} exited ${code}: ${err || out}`);
  return { out, err, code };
}

// herd as the owner's terminal (a local caller), and as an agent in a pane of herd's.
const herdEnv = () => cleanEnv({ PATH: `${join(S, "stub")}:${join(ROOT, "target/debug")}:/usr/bin:/bin` });
const h = (...a: string[]) => sh([HERD, "--home", HOME, ...a], { env: herdEnv() });
const hj = async (...a: string[]) => JSON.parse((await h("--json", ...a)).out);
const asPane = (pane: string, session: string, ...a: string[]) =>
  sh([HERD, "--home", HOME, ...a], { env: Object.assign(herdEnv(), { HERDR_PANE_ID: pane, HERD_SESSION: session }) });
const events = async () => (await h("events", "--since", "0", "--jsonl")).out.trim().split("\n").filter(Boolean).map(l => JSON.parse(l));

async function until<T>(what: string, fn: () => Promise<T | null | undefined | false>, ms = 15000): Promise<T> {
  const end = Date.now() + ms;
  let last: unknown = null;
  while (Date.now() < end) {
    try { const v = await fn(); if (v) return v as T; } catch (e) { last = e; }
    await Bun.sleep(150);
  }
  fail(`timed out waiting for ${what}${last ? ": " + last : ""}`);
}

/** A command id as board v2 makes them: c_ and a ULID. */
function cmdId(): string {
  const B32 = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
  let ms = Date.now(), ts = "";
  for (let i = 0; i < 10; i++) { ts = B32[ms % 32] + ts; ms = Math.floor(ms / 32); }
  let rnd = "";
  for (const b of crypto.getRandomValues(new Uint8Array(16))) rnd += B32[b & 31];
  return "c_" + ts + rnd;
}

// ------------------------------------------------------------------ chrome over CDP

let ws: WebSocket;
let nid = 0;
const waits = new Map<number, (v: any) => void>();
const pageErrors: string[] = [];
const send = (method: string, params: any = {}) =>
  new Promise<any>(r => { const id = ++nid; waits.set(id, r); ws.send(JSON.stringify({ id, method, params })); });
async function js<T = any>(expr: string): Promise<T> {
  const r = await send("Runtime.evaluate", { expression: expr, returnByValue: true, awaitPromise: true });
  if (r.result?.exceptionDetails) fail("page script failed: " + (r.result.exceptionDetails.exception?.description || r.result.exceptionDetails.text));
  return r.result?.result?.value;
}
/** Clicks the first enabled element matching sel whose text includes text, waiting up to 5 s
 * for it (React renders after the change that brings it). */
async function click(sel: string, text = "") {
  const expr = `(() => { const el = [...document.querySelectorAll(${JSON.stringify(sel)})].find(e => e.textContent.includes(${JSON.stringify(text)}) && !e.disabled); if (!el) return false; el.scrollIntoView({block:'center'}); el.click(); return true; })()`;
  const end = Date.now() + 5000;
  while (Date.now() < end) { if (await js<boolean>(expr)) return; await Bun.sleep(100); }
  fail(`nothing to click: ${sel} "${text}"`);
}
const text = (sel: string) => js<string>(`[...document.querySelectorAll(${JSON.stringify(sel)})].map(e => e.innerText).join('\\n')`);
const has = (sel: string) => js<boolean>(`!!document.querySelector(${JSON.stringify(sel)})`);
/** Sets a form control's value the way typing does, so React sees it (the native setter, then
 * the event React listens to). */
async function setValue(sel: string, value: string) {
  const ok = await js<boolean>(`(() => { const el = document.querySelector(${JSON.stringify(sel)}); if (!el) return false;
    const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : el.tagName === 'SELECT' ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    if (el.tagName === 'SELECT' && ![...el.options].some(o => o.value === ${JSON.stringify(value)})) return false;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, ${JSON.stringify(value)});
    el.dispatchEvent(new Event(el.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true })); return true; })()`);
  return ok;
}
/** A key the way a person presses it, with modifiers (2 Ctrl). */
async function key(k: string, code: string, vk: number, modifiers = 0) {
  await send("Input.dispatchKeyEvent", { type: "keyDown", key: k, code, windowsVirtualKeyCode: vk, modifiers });
  await send("Input.dispatchKeyEvent", { type: "keyUp", key: k, code, windowsVirtualKeyCode: vk, modifiers });
}

/** A row of Home's Inbox of `kind` (approve, left, suggest, reply) whose title has `title`. */
const row = (kind: string, title: string) => `[...document.querySelectorAll('#inbox .ib.k-${kind}')].find(r => r.querySelector('h4').textContent.includes(${JSON.stringify(title)}))`;
const rowThere = (kind: string, title: string) => js<boolean>(`!!(${row(kind, title)})`);
async function clickInRow(kind: string, title: string, label: string) {
  await until(`${label} on the Inbox row "${title}"`, () => js<boolean>(`(() => { const r = ${row(kind, title)}; const b = r && [...r.querySelectorAll('.acts .btn')].find(b => b.textContent === ${JSON.stringify(label)} && !b.disabled); if (!b) return false; b.click(); return true; })()`), 5000);
}

let shotNo = 0;
const shots: string[] = [];
async function shoot(name: string) {
  shotNo++;
  // Every read the screen made answered: no error line from an RPC on it.
  const errs = await js<string[]>("[...document.querySelectorAll('main .line.bad')].map(e => e.textContent).filter(Boolean)");
  if (errs.length) fail(`${name}: the page shows an error: ${errs.join("; ")}`);
  await js("(() => { window.scrollTo(0, 0); return true; })()");
  for (const w of [1440, 400]) {
    const mobile = w < 500;
    await send("Emulation.setDeviceMetricsOverride", { width: w, height: mobile ? 860 : 1000, deviceScaleFactor: mobile ? 2 : 1, mobile });
    await Bun.sleep(400);
    const hscroll = await js<boolean>("document.documentElement.scrollWidth > window.innerWidth + 1");
    if (hscroll) fail(`${name} at ${w}: the page scrolls sideways`);
    const lay = await send("Page.getLayoutMetrics");
    const ht = Math.min(Math.ceil(lay.result.cssContentSize.height), 5000);
    const shot = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: true, clip: { x: 0, y: 0, width: w, height: ht, scale: 1 } });
    const file = join(SHOTS, `${String(shotNo).padStart(2, "0")}-${name}-${w}.png`);
    writeFileSync(file, Buffer.from(shot.result.data, "base64"));
    shots.push(file);
  }
  await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });
  await Bun.sleep(200);
}

async function go(url: string) { await send("Page.navigate", { url }); }
/** Another screen of the same page load: only the hash changes. */
const nav = async (hash: string) => { await js(`(() => { location.hash = ${JSON.stringify(hash)}; return true; })()`); await Bun.sleep(150); };
/** An RPC as the page makes it (same origin, the page's token). */
const pageRpc = (method: string, params: any) => js<any>(`fetch('/api/rpc', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Herd-Token': JSON.parse(sessionStorage.getItem('herd.web')).token }, body: JSON.stringify({ id: 'e2e', method: ${JSON.stringify(method)}, params: ${JSON.stringify(params)} }) }).then(r => r.json())`);
/** The live dot's title: live or reconnecting, herdr, the forge, paused or running, the profile. */
const liveTitle = () => js<string>("(document.querySelector('.status button.live') || {}).title || ''");
/** The page is live: the dot is on and no sign-in wall shows. */
const liveNow = () => js<any>("({ live: !!document.querySelector('.status .pulse') && !document.querySelector('.status .pulse.off'), pf: (document.querySelector('.status .pf') || {}).textContent || '', wall: /Sign in first|This sign-in ended|already used/.test((document.querySelector('main') || {}).innerText || '') })");
/** The nav's Home count (the Inbox's rows), 0 when it shows none. */
const homeCount = () => js<number>("Number((document.querySelector('.nav a[href=\"#home\"] sup') || {}).textContent || '0')");

// ------------------------------------------------------------------ the run

async function main() {
  mkdirSync(SHOTS, { recursive: true });
  log("home", S);

  log("building herd, story-herdr and the twins");
  await sh(["cargo", "build", "-p", "herd", "-p", "artifacts", "-p", "herd-testkit", "--bins", "--examples"]);

  // The fake herdr: it prints its socket path and runs until its input closes.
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

  // The home: the example profile, the scratch repo as worker_cwd, web port 0, the fake socket.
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
  // A free port, fixed for the whole run: the restart step needs the same origin.
  let FIXED = 4849;
  while (FIXED === 4849 || FIXED === 4848) { const probe = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: () => new Response("") }); FIXED = probe.port; probe.stop(true); }
  // The artifacts store herdd serves on the content host: a copy of the dev
  // sample store, with its own config under the run's folder, its port herd's web port.
  cpSync(join(ROOT, "crates/herdd/web/dev/sample-store"), STORE, { recursive: true });
  // The Library's page previews are made by the same Chrome this script drives.
  writeFileSync(ART_CONFIG, `[store]\nroot = ${JSON.stringify(STORE)}\nstate = ${JSON.stringify(join(S, "artifacts-state"))}\n\n[history]\nmode = "off"\n\n[serve]\nport = ${FIXED}\n\n[check]\nchrome = ${JSON.stringify(CHROME)}\n`);
  set("write_roots", "[]"); set("artifacts_config", JSON.stringify(ART_CONFIG)); set("path", repos);
  set("port", String(FIXED)); set("herdr_socket", JSON.stringify(SOCK));
  // The twin of GitHub (herd-testkit's `twins`): one line says where it is, and it runs until
  // its input closes.
  const twins = Bun.spawn([join(ROOT, "target/debug/examples/twins"), "example-user"], { cwd: ROOT, env: cleanEnv(), stdin: "pipe", stdout: "pipe", stderr: "ignore" });
  const closeTwins = (sig?: string) => { try { twins.stdin.end(); } catch { /* closed */ } if (sig === "SIGKILL") twins.kill("SIGKILL"); };
  started.push({ name: "twins", proc: { kill: closeTwins, exited: twins.exited } });
  const twinsOut = twins.stdout.getReader();
  let twinsLine = "";
  while (!twinsLine.includes("\n")) {
    const { value, done } = await twinsOut.read();
    if (done) fail("the twins ended before saying where they are");
    twinsLine += new TextDecoder().decode(value);
  }
  const TWINS: { github: string; gh: string } = JSON.parse(twinsLine.trim());
  log("twins at", TWINS.github);
  writeFileSync(pf, t);
  // herdd probes `claude --version`; against the fake a stub that prints the tested version stands in.
  mkdirSync(join(S, "stub"));
  writeFileSync(join(S, "stub/claude"), '#!/bin/sh\necho "2.1.351 (Claude Code)"\n');
  chmodSync(join(S, "stub/claude"), 0o755);
  // herdd reads the forge through `gh` on its PATH: the GitHub twin's, holding two PRs of the
  // example profile's owner and account (never the network, never a real account).
  symlinkSync(TWINS.gh, join(S, "stub/gh"));
  const seed = async (pr: object) => {
    const r = await fetch(TWINS.github.replace(/\/graphql$/, "/_twin/pr"), { method: "POST", body: JSON.stringify(pr) });
    if (!r.ok) fail("seeding the GitHub twin: " + (await r.text()));
  };
  const head = "9f2c1ab0000000000000000000000000000000aa";
  await seed({ repo: "example-org/app", number: 12, head, branch: "example-user/acme-12-change", mergeable: "CONFLICTING", checks: [{ name: "build", conclusion: "FAILURE" }] });
  await seed({ repo: "example-org/app", number: 13, head, branch: "example-user/acme-13-change", review: "APPROVED", checks: [{ name: "build", conclusion: "SUCCESS" }] });

  const startDaemon = async (n: number) => {
    const d = Bun.spawn([HERD, "--home", HOME, "daemon", "--web-code-file", join(S, "web-code")], { cwd: ROOT, env: herdEnv(), stdout: "ignore", stderr: Bun.file(join(S, `herdd-${n}.err`)) });
    started.push({ name: `herdd-${n}`, proc: d });
    await until("herdd's socket", async () => existsSync(join(HOME, "run/herdd.sock")));
    return d;
  };
  let daemon = await startDaemon(1);
  const PORT = readFileSync(join(HOME, "run/web.port"), "utf8").trim();
  if (PORT === "4849" || PORT === "4848" || PORT !== String(FIXED)) fail("web port " + PORT);
  const BASE = `http://127.0.0.1:${PORT}`;
  const codeUrl = async () => {
    rmSync(join(S, "web-code"), { force: true });
    await h("web", "open");
    const u = readFileSync(join(S, "web-code"), "utf8").trim();
    // The code is in the fragment, which the browser never sends to herdd.
    if (!new RegExp(`^http://127\\.0\\.0\\.1:${PORT}/auth#code=[0-9a-f]{32}$`).test(u)) fail("sign-in URL " + u);
    return u;
  };
  const URL = await codeUrl();
  pass(`herdd on web port ${PORT}, sign-in URL /auth#code= from --web-code-file`);

  // 0. herdd serves board v2 and nothing else: its page at /, /auth and /v2; the old board's
  // page and scripts are gone.
  for (const p of ["/", "/auth", "/v2"]) {
    const r = await fetch(BASE + p);
    const body = await r.text();
    if (r.status !== 200 || !body.includes('src="/v2.js"')) fail(`${p} answered ${r.status} and is not board v2's page`);
  }
  for (const p of ["/v1", "/app.js"]) {
    const r = await fetch(BASE + p);
    await r.arrayBuffer();
    if (r.status !== 404) fail(`${p} answered ${r.status}: the old board is still served`);
  }
  pass("herdd serves board v2 at /, /auth and /v2; /v1 and /app.js answer 404");

  const prof = join(S, "chrome");
  if (!CHROME) fail("no Chrome found: set CHROME to a Chrome or Chromium binary. In a container, install one first, for example `apt-get install -y chromium`");
  const chromeLog = join(S, "chrome.log");
  const chrome = Bun.spawn(chromeArgs(CHROME, prof), { env: cleanEnv(), stdout: "ignore", stderr: Bun.file(chromeLog) });
  started.push({ name: "chrome", proc: chrome });
  let dport: string;
  try {
    dport = await until("Chrome's DevTools port", async () => readFileSync(join(prof, "DevToolsActivePort"), "utf8").split("\n")[0]);
  } catch {
    fail(chromeHelp(existsSync(chromeLog) ? readFileSync(chromeLog, "utf8") : ""));
  }
  const targets = await (await fetch(`http://127.0.0.1:${dport}/json/list`)).json();
  const page = targets.find((x: any) => x.type === "page");
  ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise(r => ws.addEventListener("open", r, { once: true }));
  ws.addEventListener("message", ev => {
    const m = JSON.parse(String(ev.data));
    if (m.id && waits.has(m.id)) { waits.get(m.id)!(m); waits.delete(m.id); return; }
    if (m.method === "Runtime.exceptionThrown") pageErrors.push("exception: " + (m.params.exceptionDetails.exception?.description || m.params.exceptionDetails.text));
    if (m.method === "Runtime.consoleAPICalled" && m.params.type === "error") pageErrors.push("console.error: " + m.params.args.map((a: any) => a.value ?? a.description).join(" "));
  });
  await send("Runtime.enable"); await send("Page.enable"); await send("Network.enable");
  await send("Page.addScriptToEvaluateOnNewDocument", { source: "window.__v=[];document.addEventListener('securitypolicyviolation',e=>window.__v.push(e.violatedDirective+' '+e.blockedURI));" });
  await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });

  // 1. Sign in: the code URL opens board v2, which spends the code and lands on Home at /#home, live.
  await go(URL);
  await until("board v2's Home at /#home, signed in and live", async () => {
    const st = await js<any>("({ at: location.pathname + location.search + location.hash, token: !!sessionStorage.getItem('herd.web'), home: !!document.querySelector('nav.nav a[aria-current=page][href=\"#home\"]'), live: !!document.querySelector('.pulse') && !document.querySelector('.pulse.off'), wall: /Sign in first|already used/.test((document.querySelector('main') || {}).innerText || '') })");
    return st.at === "/#home" && st.token && st.home && st.live && !st.wall;
  });
  pass("sign-in opens board v2: the code leaves the address bar, is spent, and the page lands on Home at /#home, live");

  // 2. The profile acknowledgement waits in Home's Inbox; herdr waits for it (I13).
  await until("the Profile changes row in the Inbox", () => rowThere("approve", "Profile changes"));
  await until("the live dot saying herdr waits for profile approval", async () => (await liveTitle()).includes("herdr waits for profile approval"));
  pass("Home's Inbox lists Profile changes as an approval; the live dot says herdr waits for profile approval");
  await shoot("home-ack");
  // The cookie alone never gives the token back (W4): curl with the board's cookie gets none.
  const cookies = await send("Network.getCookies", { urls: [`${BASE}/`] });
  const herdCookie = (cookies.result?.cookies || []).find((c: any) => c.name.startsWith("herd_"));
  if (!herdCookie || !herdCookie.httpOnly) fail("no HttpOnly herd cookie after sign-in");
  for (const method of ["GET", "POST"]) {
    const r = await fetch(`${BASE}/api/session`, { method, headers: { Cookie: `${herdCookie.name}=${herdCookie.value}` } });
    const body = await r.text();
    if (r.ok || body.includes("write_token")) fail(`${method} /api/session with only the cookie answered ${r.status}: ${body}`);
  }
  pass("the board's cookie alone gets no write token from /api/session (GET or POST)");

  // 3. Open the review, read every file's diff, approve all.
  await clickInRow("approve", "Profile changes", "Review");
  await until("the profile changes review", async () => (await js<string>("location.hash")).startsWith("#cmd/c_") && (await js<number>("document.querySelectorAll('.ackv .file').length")) > 0);
  const files = await js<string[]>("[...document.querySelectorAll('.ackv .file')].map(b => b.dataset.file)");
  // Opening the files is the owner's choice: Approve is available before every file is opened.
  const approveOpen = await js<any>("(() => { const b = [...document.querySelectorAll('.ackbox .btn')].find(e => e.textContent === 'Approve all files'); return { on: !!b && !b.disabled, opened: document.querySelectorAll('.ackv .file .seen').length }; })()");
  if (!approveOpen.on || (files.length > 1 && approveOpen.opened >= files.length)) fail("Approve all files is not available before every file was opened: " + JSON.stringify(approveOpen));
  pass(`Approve all files is available before every file is opened (${approveOpen.opened} of ${files.length})`);
  for (const f of files) {
    await click(`.ackv .file[data-file=${JSON.stringify(f)}]`);
    await until(`the diff of ${f}`, async () => js<boolean>(`(() => { const b = document.querySelector('.ackv .fhead b.mono'); return !!b && b.textContent === ${JSON.stringify(f)} && document.querySelectorAll('.ackv .diff .d-add').length > 0; })()`));
  }
  pass(`the review shows a per-file diff for ${files.length} files: ${files.join(", ")}`);
  await click(`.ackv .file[data-file=${JSON.stringify(files[0])}]`);
  const boxFirst = await js<boolean>("(() => { const b = document.querySelector('.ackbox'), f = document.querySelector('.ackv .file'); return !!b && !!f && b.getBoundingClientRect().top < f.getBoundingClientRect().top; })()");
  if (!boxFirst) fail("the review's approve box is not above the file list");
  if (!new RegExp(`All ${files.length} files? opened`).test(await text(".ackbox")) || (await js<number>("document.querySelectorAll('.ackv .file .seen').length")) !== files.length) fail("the review does not mark every file opened: " + (await text(".ackbox")));
  pass("the review's approve box sits above the file list, and every file is marked opened with its progress line");
  await shoot("ack-review");
  await click(".ackbox .btn", "Approve all files");
  await until("the confirm step", async () => (await text(".ackbox .btn")).includes("Yes, approve all"));
  await shoot("ack-confirm");
  await click(".ackbox .btn", "Yes, approve all");
  await until("the ack approved", async () => /Approved\. herd now runs on these files/.test(await text(".ackbox")));
  pass("Approve all, confirmed: the ack is approved");

  // 4. herdr connects (the live dot says so) and nothing is pending.
  await until("herdr connected on the live dot", async () => (await liveTitle()).includes("herdr connected"), 20000);
  const pend = await hj("policy", "show");
  if ((pend.pending || []).length) fail("files still pending: " + JSON.stringify(pend.pending));
  pass("herdr connected on the live dot; policy.show has nothing pending");
  // The owner's own approve raises no notice: Home's Inbox says nothing waits and
  // shows no notice, not even under For your information.
  await nav("home");
  await until("Nothing waits for you", async () => (await text("#inbox .ibempty")).includes("Nothing waits for you."));
  const quiet = await js<any>("({ rows: document.querySelectorAll('#inbox .ib').length, fyi: (document.querySelector('#inbox .fyi summary') || {}).textContent || '', notices: document.querySelectorAll('#inbox .fyilist li').length })");
  if (quiet.rows || quiet.notices || !quiet.fyi.includes("no notices") || (await homeCount())) fail("after the owner approved the profile, Home shows something: " + JSON.stringify(quiet) + " " + (await text("main")).slice(0, 600));
  const ownNotices = (await events()).filter((e: any) => e.kind === "notice.raised" && e.payload?.kind === "loosened");
  if (ownNotices.length) fail("the owner's own approve raised a notice: " + JSON.stringify(ownNotices.map((e: any) => e.payload.text)));
  pass("after the owner approves the profile, Home says Nothing waits for you, with no notice and a Home count of 0; none was raised");
  await shoot("home-nothing-waits");
  await nav("floor");
  await Bun.sleep(800);
  await shoot("herdr-connected");

  // 4b. Approve with changes: an agent raises two levels in policy.toml; the
  // owner drops one raise in the review's edit box and approves the edited copy. Step 6's
  // spawn at auto then also proves the acknowledgement check accepts the owner's copy.
  const polFile = join(HOME, "profile/policy.toml");
  const polStart = readFileSync(polFile, "utf8");
  const raise = (txt: string, kind: string, from: string, to: string) => {
    const re = new RegExp(`^("${kind.replace(".", "\\.")}"\\s*=\\s*)"${from}"`, "m");
    if (!re.test(txt)) fail(`policy.toml has no ${kind} = ${from}`);
    return txt.replace(re, `$1"${to}"`);
  };
  const agentPol = raise(raise(polStart, "nudge.ci", "suggest", "click"), "nudge.conflict", "suggest", "click");
  writeFileSync(polFile, agentPol);
  await nav("home");
  await until("the new Profile changes row", () => rowThere("approve", "Profile changes"), 20000);
  await clickInRow("approve", "Profile changes", "Review");
  await until("the review of policy.toml", async () => has('.ackv .file[data-file="policy.toml"]'));
  await click('.ackv .file[data-file="policy.toml"]');
  await click(".ackv .fhead .btn", "Edit");
  await until("the edit box", async () => has(".ackedit textarea"));
  if ((await js<string>("document.querySelector('.ackedit textarea').value")) !== agentPol) fail("the edit box does not hold the agent's live policy.toml");
  // A broken copy first: herdd refuses it and the board shows the line next to the file.
  const ownerPol = raise(agentPol, "nudge.ci", "click", "suggest");
  await setValue(".ackedit textarea", ownerPol.replace(/^("nudge\.report"\s*=\s*)"suggest"/m, '$1"suggest'));
  await click(".ackbox .btn", "Approve with my changes");
  await click(".ackbox .btn", "Yes, approve with my changes");
  await until("herdd's problem shown with its line", async () => /herd did not accept this version/.test(await text(".ackedit .callout")) && /^Line \d+: /.test(await text(".ackedit .callout li")));
  if (!(await text('.ackv .file[data-file="policy.toml"]')).includes("needs a fix")) fail("the file list does not mark policy.toml as needing a fix");
  if (readFileSync(polFile, "utf8") !== agentPol) fail("a refused edit changed the live policy.toml");
  pass("an invalid edited policy.toml is refused with its line shown next to the file, nothing written");
  await shoot("ack-edit-refused");
  await setValue(".ackedit textarea", ownerPol);
  if (await has(".ackedit .callout.bad")) fail("herdd's problem stays shown after the owner changed the file");
  await until("the live diff of the edit", async () => { const d = await text(".ackedit .diff"); return d.includes('-"nudge.ci"') && d.includes('+"nudge.ci"'); });
  await click(".ackbox .btn", "Approve with my changes");
  await until("the confirm step listing the edited file", async () => { const t = await text(".ackbox"); return t.includes("You edited:") && t.includes("policy.toml"); });
  await shoot("ack-edit-confirm");
  await click(".ackbox .btn", "Yes, approve with my changes");
  await until("approved with changes", async () => /Approved with your changes to policy\.toml/.test(await text(".ackbox")));
  if (readFileSync(polFile, "utf8") !== ownerPol) fail("the live policy.toml is not the owner's version");
  if (readFileSync(join(HOME, "state/acked/policy.toml"), "utf8") !== ownerPol) fail("the acknowledged policy.toml is not the owner's version");
  await nav("settings");
  const levelOf = (kind: string) => js<string>(`(() => { const r = [...document.querySelectorAll('.lv')].find(x => x.querySelector('.k').textContent.replace(/^[▸▾]/, '') === ${JSON.stringify(kind)}); return r ? r.querySelector('.d').textContent.split(' · ')[0] : ''; })()`);
  await until("Settings › Autopilot with the owner's levels", async () => (await levelOf("nudge.ci")) === "suggest" && (await levelOf("nudge.conflict")) === "click");
  pass("Approve with my changes: the owner dropped one raise; Settings › Autopilot shows nudge.ci at suggest and nudge.conflict at click");
  if (/profile files acknowledged/.test(JSON.stringify((await pageRpc("board.get", {})).result.sections))) fail("approving with changes put a notice on the board");
  await shoot("autopilot-after-edit");

  // 5. A plan from the CLI; its planner approved in the UI.
  await h("register", "demo", "--create");
  const plan = (await hj("plan", "demo")).command;
  if (plan.status !== "suggested") fail("herd plan: " + plan.status);
  await nav("home");
  await until("the planner start in the Inbox", () => rowThere("approve", "demo"));
  const rowTitle = await js<string>(`(${row("approve", "demo")}).querySelector('h4').textContent`);
  if (/\bs_[0-9A-Z]{26}\b/.test(rowTitle) || !/planner/i.test(rowTitle)) fail("the planner start is titled " + JSON.stringify(rowTitle));
  pass(`the planner start is titled "${rowTitle}", not the reserved session id`);
  await shoot("planner-suggested");
  await clickInRow("approve", "demo", "Approve start");
  const planner = await until("the planner live", async () => {
    const c = (await hj("cmd", "show", plan.id)).command;
    if (["failed", "refused", "unknown", "expired", "dismissed"].includes(c.status)) fail("the planner start ended " + c.status + ": " + c.reason);
    return c.status === "done" && c.result?.session ? c.result : null;
  }, 20000);
  pass("herd plan from a local shell waits at click; Approve start in Home's Inbox starts the planner");
  const PANE: string = planner.pane || fail("no pane in the planner start's result");

  // 6. The planner adds an item and spawns its worker (auto for a planner's spawn).
  await asPane(PANE, planner.session, "register", "demo");
  await asPane(PANE, planner.session, "item", "add", "demo", "3b", "--title", "Add the widget", "--kind", "task");
  const spawn = JSON.parse((await asPane(PANE, planner.session, "--json", "spawn", "demo/3b")).out).command;
  const worker = await until("the worker live", async () => {
    const c = (await hj("cmd", "show", spawn.id)).command;
    if (["failed", "refused", "unknown", "expired", "dismissed"].includes(c.status)) fail("the spawn ended " + c.status + ": " + c.reason);
    return c.status === "done" && c.result?.session ? c.result.session : null;
  }, 20000);
  pass(`the planner's spawn ran at auto; worker ${worker} is live`);
  const WTILE = `.floor .tile[data-key="s:${worker}"]`;
  await nav("floor");
  const tile = await until("the worker tile on the Floor", async () => js<any>(`(() => {
    const t = document.querySelector(${JSON.stringify(WTILE)});
    return t && /^worker/.test(t.querySelector('.kind').textContent) ? { name: t.querySelector('.nm b').textContent, state: t.querySelector('.say b').textContent } : null; })()`), 20000);
  const workerRow = (await pageRpc("sessions.list", {})).result.sessions.find((x: any) => x.id === worker);
  Object.assign(tile, { pane: workerRow?.pane || fail("the worker has no pane in sessions.list") });
  pass(`worker tile on the Floor: ${tile.name}, ${tile.state}, pane ${tile.pane}`);
  await shoot("worker-tile");
  await click(WTILE);
  await until("the session panel", async () => (await text(".panel h2")) === tile.name);
  await shoot("worker-panel");

  // ------------------------------------------------------------------------------ the Library
  // The worker publishes a page with the artifacts command; the link it prints is herd's
  // content address, and herd's session panel lists the page.
  writeFileSync(join(S, "worker-notes.html"), "<!doctype html><title>Worker notes</title><p>WORKER-NOTES</p>\n");
  const added = await sh([ARTIFACTS, "add", "reviews", "worker-notes", join(S, "worker-notes.html"), "--title", "Worker notes", "--session", "c1d2-worker-3333", "--harness", "claude", "--json"],
    { env: cleanEnv({ ARTIFACTS_CONFIG: ART_CONFIG, HERD_SESSION: worker, HOME: S }) });
  const addedUrl = JSON.parse(added.out).result.url;
  if (addedUrl !== `http://localhost:${PORT}/a/reviews/worker-notes/`) fail("artifacts add printed " + addedUrl);
  pass(`artifacts add prints herd's content address ${addedUrl}`);
  await nav("library");
  await until("the Library cards", async () => { const t = await text(".lib .art h4"); return t.includes("Widget review") && t.includes("Worker notes") && t.includes("Sandbox probe"); });
  pass("the Library lists the sample artifacts and the worker's page");
  // Page previews: herdd queues a headless-browser screenshot of each page when it lists it,
  // loading the page from the content host, and serves the PNG on the board's own host for the
  // cookie. The cards fill in without a reload. Chrome's own sandbox cannot start in a
  // container, so there a preview may fail; it must still end in its placeholder.
  const previews = () => js<any[]>("[...document.querySelectorAll('.lib .art')].map(c => { const i = c.querySelector('.th img'); return { title: c.querySelector('h4').textContent, src: i ? i.getAttribute('src') : null, loaded: !!i && i.complete && i.naturalWidth > 0, note: (c.querySelector('.phnote') || {}).textContent || null }; })");
  const made = await until("the page previews", async () => {
    const p = await previews();
    const done = p.every(x => x.loaded || (x.note && x.note !== "Making a preview"));
    return done && (inContainer() || p.some(x => x.loaded)) ? p : null;
  }, 150000);
  for (const x of made.filter(x => x.src)) if (!/^\/api\/thumb\/[a-z-]+\/[a-z-]+\?v=\d+$/.test(x.src)) fail("a preview from elsewhere: " + JSON.stringify(x));
  if (made.find(x => x.title === "Scratch notes")?.note !== "No page") fail("the notes without a page: " + JSON.stringify(made));
  pass(`page previews made by herdd and served on the board's host: ${made.filter(x => x.loaded).map(x => x.title).join(", ") || "none (in a container)"}`);
  await shoot("library-cards");
  await click(".wk-lib .seg button", "List");
  await until("the Library list", async () => (await text(".wk-lrows")).includes("Worker notes"));
  await shoot("library-list");
  await click(".wk-lib .seg button", "Cards");
  // A page opens in the frame from the content host, with Open in new tab beside it; a probe
  // inside it cannot read the board: no fetch of /api/rpc, no sessionStorage, no parent.
  await js("(() => { window.__probe = null; addEventListener('message', e => { if (e.data && e.data.sandboxProbe) window.__probe = { origin: e.origin, results: e.data.sandboxProbe }; }); return true; })()");
  await nav("library&page=" + encodeURIComponent("probe/sandbox-probe"));
  const probeUrl = `http://localhost:${PORT}/a/probe/sandbox-probe/`;
  const frame = await until("the probe in its frame", async () => js<any>("(() => { const f = document.querySelector('.wk-viewer iframe'); const a = [...document.querySelectorAll('.wk-viewer a.btn')].find(x => x.textContent === 'Open in new tab'); return f ? { src: f.src, sandbox: f.getAttribute('sandbox'), tab: a ? a.href : null, target: a ? a.target : null } : null; })()"));
  if (frame.src !== probeUrl || frame.tab !== probeUrl || frame.target !== "_blank") fail("the frame or its tab link is not the content host's page: " + JSON.stringify(frame));
  if (/allow-same-origin/.test(frame.sandbox)) fail("the frame allows the same origin: " + frame.sandbox);
  let probe: any;
  try { probe = await until("the probe's report", async () => js<any>("window.__probe")); }
  catch (e) {
    await shoot("library-probe-failed").catch(() => {});
    log("frame tree:", JSON.stringify((await send("Page.getFrameTree")).result));
    throw e;
  }
  const reached = Object.entries(probe.results).filter(([, v]) => v !== "blocked");
  if (probe.origin !== "null") fail("the page in the frame has a real origin: " + probe.origin);
  for (const k of ["fetch /api/rpc", "fetch board /api/rpc", "sessionStorage", "parent.document", "document.cookie"]) if (!(k in probe.results)) fail("the probe did not try " + k);
  if (reached.length) fail("the page in the frame reached: " + JSON.stringify(reached));
  pass(`a page opens in a sandboxed frame from the content host (origin null); its probe could not reach the board: ${Object.keys(probe.results).join(", ")}`);
  const contentCookies = await send("Network.getCookies", { urls: [`http://localhost:${PORT}/`] });
  if ((contentCookies.result?.cookies || []).some((c: any) => c.name.startsWith("herd_"))) fail("the board's cookie is sent to the content host");
  pass("the board's cookie belongs to 127.0.0.1 only: the browser has none for the content host");
  await shoot("library-probe");
  // The session that made a page: its id, harness and resume command, and herd's panel.
  await nav("library&page=" + encodeURIComponent("plans/checkout-plan"));
  await until("the resume command", async () => (await text(".wk-viewer .wk-made")).includes("cd '/work/repos/checkout' && claude --resume 7d1e-plan-2222"));
  await nav("library&page=" + encodeURIComponent("reviews/worker-notes"));
  await until("the worker page's session", async () => { const t = await text(".wk-viewer .wk-made"); return t.includes("c1d2-worker-3333") && t.includes("Open session panel"); });
  await until("the worker page in its frame", async () => js<boolean>(`(document.querySelector('.wk-viewer iframe') || {}).src === ${JSON.stringify(`http://localhost:${PORT}/a/reviews/worker-notes/`)}`));
  await shoot("library-page");
  // The worker is still selected from step 6, from before it published: Open session panel
  // selects it again, and that reads its pages again.
  await click(".wk-viewer .wk-made a.btn", "Open session panel");
  await until("the worker's panel on the Floor", async () => (await js<string>("location.hash")) === "#floor" && (await text(".panel h2")) === tile.name);
  pass("a page shows the session that made it with its resume command, and Open session panel opens herd's worker on the Floor");
  await until("the worker's pages in its panel", async () => (await text(".panel .arts")).includes("Worker notes"));
  pass("the worker's session panel lists the page it made");

  // The other screens read the same herdd without an error.
  for (const [hash, name, ready] of [
    ["plans", "plans", ".track"],
    ["activity", "activity", "#stories .story"],
    ["settings", "settings", ".lv"],
    ["start", "start", "form.wk-form #st-role"],
    [`cmd/${spawn.id}`, "command-detail", ".cmdv .trace li"],
    ["library", "library", ".lib .art"],
    // The PRs screen (prs.list): the GitHub twin's two PRs.
    ["prs", "prs", ".prrow"],
  ] as const) {
    await nav(hash);
    await until(`the ${name} screen`, async () => has(ready));
    await Bun.sleep(300);
    await shoot(name);
    if (name === "activity") {
      await click(".act .seg button", "Events");
      await until("Activity's events", async () => has("#events .ev"));
      await shoot("activity-events");
      await click(".act .seg button", "Commands");
      await until("Activity's commands", async () => has("#commands a.cr"));
      await shoot("activity-commands");
      await click(".act .seg button", "Stories");
    }
  }
  // The failing PR (#12, CI failing and a conflict) is under Needs action.
  if (!(await js<boolean>(`[...document.querySelectorAll('.wk-group')].some(g => (g.getAttribute('aria-label') || '').startsWith('Needs action') && !!g.querySelector('.prrow[data-pr="example-org/app#12"]'))`))) fail("#12 is not under Needs action: " + (await text(".wk-prs")).slice(0, 400));
  await nav("plans");
  await click(".wk-plans .seg button", "All items");
  await until("the item link", async () => js<boolean>("[...document.querySelectorAll('.wk-table .wk-row.it a.k')].some(a => a.textContent === '3b')"));
  await click(".wk-table .wk-row.it a.k", "3b");
  await until("the item panel", async () => (await text(".wk-item h2")).includes("Add the widget"));
  await shoot("work-item");
  pass("Plans, the item panel, Activity (Stories, Events, Commands), Settings, Start, command detail, Library and PRs render with no error line; #12 is under Needs action");

  // ---------------------------------------------------------------- one page load from here
  await go(`${BASE}/#floor`);
  await until("the Floor", async () => has(WTILE));
  await js("(() => { window.__mark = 'one-load'; return true; })()");
  const sameLoad = async (step: string) => {
    if ((await js<string>("window.__mark || ''")) !== "one-load") fail(`${step}: the page reloaded`);
  };
  /** The names of the Floor's tiles of herd's sessions in `role`. */
  const tiles = (role: string) => js<string[]>(`[...document.querySelectorAll('.floor .tile')].filter(x => (x.querySelector('.kind') || {}).textContent.startsWith(${JSON.stringify(role + " ·")})).map(x => x.querySelector('.nm b').textContent)`);
  await h("register", "demo2", "--create");
  await h("register", "demo3", "--create");

  // L1. A start filed from the shell shows in Home's Inbox with no reload; approve it there,
  // and the planner's tile shows on the Floor.
  const plannersBefore = (await tiles("planner")).length;
  const plan2 = (await hj("plan", "demo2")).command;
  await nav("home");
  await until("the demo2 planner start in the Inbox", () => rowThere("approve", "demo2"));
  await sameLoad("L1");
  pass("herd plan from a shell shows the demo2 planner start in Home's Inbox with no reload");
  await shoot("inbox-live");
  await clickInRow("approve", "demo2", "Approve start");
  await until("the demo2 planner live", async () => (await hj("cmd", "show", plan2.id)).command.status === "done", 20000);
  await nav("floor");
  await until("the demo2 planner tile", async () => (await tiles("planner")).length > plannersBefore, 20000);
  await sameLoad("L1 tile");
  pass("Approve start in the Inbox: the planner's tile shows on the Floor with no reload");

  // L2. Start a planner from the Start form.
  await nav("start");
  await until("the Start form", async () => has("#st-role"));
  if (!(await setValue("#st-role", "planner"))) fail("the Start form has no planner role");
  await until("plan demo3 in the Start form", async () => setValue("#st-plan", "demo3"));
  await shoot("start-form");
  const plannersMid = (await tiles("planner")).length;
  await click(".wk-form button.pri", "Start");
  await until("back on the Floor with a new planner tile", async () => (await js<string>("location.hash")) === "#floor" && (await tiles("planner")).length > plannersMid, 20000);
  await sameLoad("L2");
  pass(`Start form: a planner for demo3 starts and its tile shows (${(await tiles("planner")).length} planner tiles)`);

  // L3. Close from the session panel, with its confirm.
  // The new planner's session, from the event stream as an agent would read it.
  const p3 = await until("the demo3 planner's session", async () => {
    const evs = await events();
    const st = evs.find((e: any) => e.kind === "session.started" && e.subject?.plan === "demo3");
    const bd = st && evs.find((e: any) => e.kind === "session.bound" && e.subject?.session === st.subject.session);
    return bd?.payload?.pane ? { id: st.subject.session as string, pane: bd.payload.pane as string } : null;
  }, 20000);
  const P3TILE = `.floor .tile[data-key="s:${p3.id}"]`;
  await click(P3TILE);
  const p3name = await until("the demo3 planner's panel", async () => { const n = await js<string>(`(document.querySelector(${JSON.stringify(P3TILE + " .nm b")}) || {}).textContent || ''`); return n && (await text(".panel h2")) === n ? n : ""; });
  await click(".panel .acts .btn", "Close");
  await until("the confirm step", async () => (await text(".panel .acts .btn.danger")).includes("Confirm close"));
  await shoot("panel-confirm-close");
  await click(".panel .acts .btn.danger", "Confirm close");
  await until("the demo3 planner tile gone", async () => !(await has(P3TILE)), 20000);
  await sameLoad("L3");
  pass(`Close from the session panel (${p3name}), confirmed: the tile goes with no reload`);

  // L4. Pause with a reason from the live dot's menu, then resume from the banner.
  await click(".status button.live");
  await click(".statusmenu button.switch", "Running");
  await until("the reason box", async () => setValue(".statusmenu .pausectl input", "lunch break"));
  await click(".statusmenu .pausectl .btn", "Pause now");
  await until("the paused banner with its reason", async () => (await text(".banner.b-paused")).includes("Reason: lunch break"));
  await click(".status button.live");
  await shoot("paused");
  await nav("activity");
  await click(".act .seg button", "Events");
  await until("the pause in Activity", async () => (await text("#events")).includes("herd was paused: lunch break."));
  await click(".banner.b-paused .btn", "Resume");
  await click(".banner.b-paused .btn.pri", "Resume");
  await until("the paused banner gone", async () => !(await has(".banner.b-paused")));
  await sameLoad("L4");
  pass("pause with a reason from the live dot: the banner and Activity show it; Resume on the banner, confirmed, clears it; no reload");

  // L4e. An away window: start one from Settings › Autopilot, the frame's banner shows it and
  // `herd away` agrees; End now in the banner ends it and Activity says the grant was revoked.
  await nav("settings");
  await until("the away form", async () => has("#away-start"));
  await js("(() => { const i = document.getElementById('away-until'); const d = new Date(Date.now() + 2 * 3600000); const v = String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0'); Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(i, v); i.dispatchEvent(new Event('input', { bubbles: true })); return true; })()");
  await shoot("away-form");
  await click("#away-start", "Start away window");
  await until("the away banner", async () => (await text(".banner.b-away")).includes("Away until"));
  await until("the grant in Autopilot", async () => has("#away-card .grant") && has("#away-end"));
  const awayGrants = (await pageRpc("policy.show", {})).result.grants.filter((g: any) => g.origin === "away");
  if (awayGrants.length !== 1 || awayGrants[0].level !== "auto") fail("the away window's grant: " + JSON.stringify(awayGrants));
  if (!(await h("away")).out.includes("away until")) fail("herd away does not show the live window");
  await shoot("away-window");
  await click("#away-end-banner", "End now");
  await until("the away banner gone", async () => !(await has(".banner.b-away")));
  await until("the away form back", async () => has("#away-start"));
  if ((await pageRpc("policy.show", {})).result.grants.length) fail("a grant is still live after End now");
  await nav("activity");
  await click(".act .seg button", "Events");
  await until("the revoke in Activity", async () => (await text("#events")).includes("was revoked."));
  await sameLoad("L4e");
  pass("away window: started from Settings › Autopilot, the banner and herd away show it, End now ends it, Activity records it; no reload");

  // L4a. The owner's own resume raised no notice; a shell's resume the owner approves with the
  // second step raises one, shown under For your information, never as a row of the Inbox.
  const fyiText = () => js<string>("(document.querySelector('#inbox .fyi') || {}).textContent || ''");
  await nav("home");
  await until("Home", async () => has("#inbox .fyi"));
  if (/herd resumed/.test(await js<string>("document.querySelector('main').textContent"))) fail("the owner's own resume shows a notice");
  await h("pause", "--reason", "from a shell");
  const shellResume = (await hj("resume")).command;
  if (shellResume.status !== "suggested") fail("herd resume from a shell: " + shellResume.status);
  await until("the shell's resume in the Inbox", () => rowThere("approve", "Resume herd"));
  const needBefore = await until("the Home count with the resume", async () => { const c = await homeCount(); return c > 0 ? c : 0; });
  await clickInRow("approve", "Resume herd", "Approve resume");
  await clickInRow("approve", "Resume herd", "Yes, approve");
  await until("the shell's resume done", async () => (await hj("cmd", "show", shellResume.id)).command.status === "done");
  await until("herd resumed under For your information", async () => (await fyiText()).includes("herd resumed"));
  if ([...(await js<string[]>("[...document.querySelectorAll('#inbox .ib')].map(r => r.textContent)"))].some(x => x.includes("herd resumed"))) fail("the shell's resume notice is a row of the Inbox");
  let needAfter = -1;
  try { await until("the Home count after the resume", async () => (needAfter = await homeCount()) === needBefore - 1, 5000); }
  catch { fail(`the Home count went from ${needBefore} to ${needAfter}: the notice counted`); }
  await js("(() => { document.querySelector('#inbox details.fyi').open = true; return true; })()");
  await shoot("home-fyi");
  await click("#inbox .fyi .acts .btn", "Mark all seen");
  await until("the notices marked seen", async () => (await js<string>("(document.querySelector('#inbox .fyi summary') || {}).textContent || ''")).includes("no notices"));
  await sameLoad("L4a");
  pass(`a shell's resume, approved with the second step, raises a notice under For your information (Home count ${needBefore} to ${needAfter}); Mark all seen clears it`);

  // L4b. Board actions on herd's own worker: Reply, Fix CI and Open pane from the Floor's
  // panel; a message and a wake, which board v2 files only from elsewhere, through the page's
  // own token.
  const finished = async (kind: string) => (await events()).filter((e: any) => e.kind === "cmd.finished" && e.payload?.kind === kind && e.subject?.session === worker);
  const restingNow = async () => {
    const r = await pageRpc("sessions.list", {});
    const s = (r.result?.sessions || []).find((x: any) => x.id === worker);
    return s && (s.status === "idle" || s.status === "done") ? s : null;
  };
  await nav("floor");
  await click(WTILE);
  await until("the worker's panel", async () => (await text(".panel h2")) === tile.name);
  await until("the worker resting", restingNow, 20000);
  const replyText = "Use the second option, please.";
  await until("the Reply box", async () => setValue(".panel .reply textarea", replyText));
  await click(".panel .acts .btn.pri", "Send reply");
  const replied = await until("the reply typed", async () => { const f = await finished("pane.reply"); return f.length ? f : null; }, 20000);
  if (replied.length !== 1 || replied[0].payload.status !== "done") fail("pane.reply ended " + JSON.stringify(replied.map((e: any) => e.payload.status)));
  const rc = (await hj("cmd", "show", replied[0].payload.command)).command;
  if (rc.result?.typed !== true || rc.params?.text !== replyText) fail("the reply was not typed: " + JSON.stringify(rc));
  await Bun.sleep(600);
  if ((await finished("pane.reply")).length !== 1) fail("the reply was typed more than once");
  if (await js<string>("document.querySelector('.panel .reply textarea').value")) fail("the reply draft stays after it was sent");
  await sameLoad("L4b reply");
  pass("Reply from the Floor's panel to a resting worker is typed once (pane.reply done, typed, one command) and the draft clears");
  await shoot("panel-reply");

  // A message (message.post, as Home's Send as message files it) and a wake (session.wake).
  await until("the worker resting again", restingNow, 20000);
  const note = "The spec moved to docs/spec.md.";
  const posted = await pageRpc("cmd.submit", { id: cmdId(), kind: "message.post", params: { to: worker, text: note } });
  if (posted.error || posted.result?.command?.status !== "done") fail("message.post: " + JSON.stringify(posted));
  await until("the message stored", async () => (await events()).some((e: any) => e.kind === "message.posted" && e.subject?.session === worker && e.payload?.text === note));
  if ((await finished("pane.reply")).length !== 1) fail("the message was typed into the pane");
  pass("message.post through the page's token stores a message for the worker, nothing typed");
  await pageRpc("cmd.submit", { id: cmdId(), kind: "session.wake", params: { session: worker } });
  const woke = await until("the wake done", async () => { const f = await finished("session.wake"); return f.find((e: any) => e.payload.status === "done") || null; }, 20000);
  const wc = (await hj("cmd", "show", woke.payload.command)).command;
  if (wc.result?.typed !== true) fail("the wake was not typed: " + JSON.stringify(wc));
  await Bun.sleep(600);
  if ((await finished("session.wake")).length !== 1) fail("the wake was typed more than once");
  // The worker reads the message with herd events.
  const read = (await asPane(tile.pane, worker, "events", "--jsonl")).out;
  const readMsgs = read.trim().split("\n").filter(Boolean).map(l => JSON.parse(l)).filter((e: any) => e.kind === "message.posted");
  if (!readMsgs.some((e: any) => e.payload?.text === note)) fail("the worker did not read the message: " + read);
  pass("the message is read by the worker with herd events; session.wake typed the pointer line once");

  // The forge nudges in the panel's Nudge menu: Fix CI is off while the item records no PR,
  // then on once the planner records the GitHub twin's #12 (CI failing); it types herd's ci line once.
  await click(".panel .acts .btn", "Nudge");
  await until("the Nudge menu", async () => has(".panel .menu"));
  const fixCiOn = () => js<boolean>("[...document.querySelectorAll('.panel .menu button')].some(b => b.firstChild.textContent === 'Fix CI' && !b.disabled)");
  if (await fixCiOn()) fail("Fix CI is on for an item with no PR");
  await asPane(PANE, planner.session, "item", "set", "demo/3b", "repo=example-org/app", "pr=12");
  await until("Fix CI on", fixCiOn, 20000);
  await until("the worker resting for the nudge", restingNow, 20000);
  await click(".panel .menu button", "Fix CI");
  const ci = await until("the CI nudge typed", async () => { const f = await finished("nudge.ci"); return f.find((e: any) => e.payload.status === "done") || null; }, 20000);
  const cc = (await hj("cmd", "show", ci.payload.command)).command;
  if (cc.result?.typed !== true || !String(cc.rendered).includes("example-org/app#12")) fail("the CI nudge: " + JSON.stringify(cc));
  pass("Fix CI in the panel's Nudge menu is off without a PR and types herd's nudge.ci line about example-org/app#12 once the item records it");

  // Open pane reaches herdr for herd's own pane: the layout then shows it focused.
  await click(".panel .acts .btn", "Open pane");
  await until("the focus done", async () => (await finished("pane.focus")).some((e: any) => e.payload.status === "done"), 20000);
  const panesNow = async () => ((await pageRpc("layout.get", {})).result?.workspaces || []).flatMap((w: any) => w.tabs.flatMap((t: any) => t.panes));
  const focusedIs = (pane: string) => async () => (await panesNow()).some((p: any) => p.pane === pane && p.focused);
  await until("herd's pane focused in herdr", focusedIs(tile.pane), 10000);
  // A pane herd did not start is never a session reference: neither Wake nor a focus by
  // session reaches it by its pane id.
  const foreign = (await panesNow()).find((p: any) => !p.session);
  if (!foreign) fail("no pane herd did not start on the layout");
  for (const [i, kind] of ["pane.focus", "session.wake"].entries()) {
    const r = await pageRpc("cmd.submit", { id: `c_01M8E2EF0RE1GN00000000000${i}`, kind, params: { session: foreign.pane } });
    if (r.error?.code !== "not_found") fail(`${kind} of the foreign pane ${foreign.pane}: ` + JSON.stringify(r));
  }
  await sameLoad("L4b actions");
  pass(`Open pane reaches herdr for herd's own pane (pane ${tile.pane} focused); ${foreign.pane} is no session reference (not found)`);
  await shoot("panel-actions");

  // L4b2. The worker's live view: herdr's observe stream of its pane, through herdd, drawn by
  // the board. Take over in the view holds it and takes herdr's keyboard of the pane; key
  // presses reach the fake, which echoes them; Hand back ends the keyboard and the hold.
  const termText = () => js<string>("(document.querySelector('.livesheet .term') || {}).innerText || ''");
  // story-herdr's agents show Claude Code 2.1.351's idle screen; a turn ending would draw it
  // again over the keys, so the worker rests first.
  const landmark = "Claude Code v2.1.351";
  await until("the worker resting before its live view", restingNow, 20000);
  await click(".panel .talk .watch", "Watch live");
  let viewSays = "";
  try {
    await until("the worker's screen in the live view", async () => { viewSays = (await text(".livesheet .says")) + "\n" + (await termText()); return /Read-only/.test(viewSays) && viewSays.includes(landmark); }, 20000);
  } catch { fail(`the worker's live view shows no ${JSON.stringify(landmark)}: ${JSON.stringify(viewSays)}`); }
  await click(".livesheet .btn", "Take over");
  await until("the view has the keyboard", async () => js<boolean>("!!document.querySelector('.livesheet.typing') && document.activeElement === document.querySelector('.livesheet .term')"), 20000);
  for (const ch of "zq7") await send("Input.dispatchKeyEvent", { type: "keyDown", key: ch, code: /\d/.test(ch) ? "Digit" + ch : "Key" + ch.toUpperCase(), text: ch });
  await until("the keys on the pane", async () => (await termText()).includes("zq7"), 20000);
  await shoot("live-view");
  for (let i = 0; i < 3; i++) await key("Backspace", "Backspace", 8);
  await until("the keys taken back", async () => !(await termText()).includes("zq7"), 20000);
  await click(".livesheet .btn", "Hand back");
  await until("the worker handed back and the view closed", async () => !(await has(".livesheet")) && !(await has(".panel .guard")), 20000);
  const liveEvents = await events();
  if (!liveEvents.some((e: any) => e.kind === "session.taken_over" && e.subject?.session === worker && e.actor?.kind === "owner")) fail("no take over by the owner in the log");
  if (!liveEvents.some((e: any) => e.kind === "session.handed_back" && e.subject?.session === worker)) fail("no hand back in the log");
  if (JSON.stringify(liveEvents).includes("zq7")) fail("a keystroke was stored in the event log");
  await sameLoad("L4b live view");
  pass(`the worker's live view draws herdr's picture of ${tile.pane} from the fake's observe stream; Take over in the view holds it, Type here's key presses reach the pane through herdr's control stream and none is stored; Hand back ends the hold and closes the view`);

  // L4c. The owner may bring forward a pane herd did not start (Open pane in its panel, by
  // pane id; the Map draws every pane), and herd's own tile opens on a double-click.
  const focusDone = async (n: number) => (await events()).filter((e: any) => e.kind === "cmd.finished" && e.payload?.kind === "pane.focus" && e.payload?.status === "done").length >= n;
  const before = (await events()).filter((e: any) => e.kind === "cmd.finished" && e.payload?.kind === "pane.focus" && e.payload?.status === "done").length;
  const FPANE = `.floor .pc[data-pane=${JSON.stringify(foreign.pane)}]`;
  const LAYOUT = 'section.view[aria-label="Floor"] .seg button';
  await click(LAYOUT, "Map");
  await until("the foreign pane on the Map", async () => has(FPANE));
  await click(FPANE);
  await until("the foreign pane's panel", async () => js<boolean>(`document.querySelector(${JSON.stringify(FPANE)}).getAttribute('aria-selected') === 'true' && !!document.querySelector('.panel .talk')`));
  if (await has(".panel .talk pre")) fail("the panel of a pane herd did not start shows its last words: " + (await text(".panel .talk")));
  await shoot("floor-map-foreign");
  await click(".panel .acts .btn", "Open pane");
  await until("the foreign focus done", () => focusDone(before + 1), 20000);
  await until("the foreign pane focused in herdr", focusedIs(foreign.pane), 10000);
  const fc = (await hj("cmd", "show", (await events()).filter((e: any) => e.kind === "cmd.finished" && e.payload?.kind === "pane.focus").pop().payload.command)).command;
  if (fc.params?.pane !== foreign.pane || fc.actor?.kind !== "owner" || fc.result?.pane !== foreign.pane) fail("the foreign focus: " + JSON.stringify(fc));
  // A double-click on herd's own worker tile brings it back.
  await click(LAYOUT, "Tiles");
  await until("the worker tile", async () => has(WTILE));
  await js(`(() => { document.querySelector(${JSON.stringify(WTILE)}).dispatchEvent(new MouseEvent('dblclick', { bubbles: true })); return true; })()`);
  await until("the double-click focus done", () => focusDone(before + 2), 20000);
  await until("herd's pane focused again", focusedIs(tile.pane), 10000);
  // And the foreign one once more, from its panel, still open beside the tiles.
  await click(".panel .acts .btn", "Open pane");
  await until("the second foreign focus done", () => focusDone(before + 3), 20000);
  await until("the foreign pane focused again", focusedIs(foreign.pane), 10000);
  await sameLoad("L4c");
  pass(`Open pane brings forward a pane herd did not start (${foreign.pane}, by pane id, no last words), and a double-click herd's own (${tile.pane})`);
  await shoot("floor-foreign-focus");

  // L4d. The worker's six-hour strip carries the owner's reply; the command bar opens its pane
  // from the keyboard; and Settings writes herdd's own file for this machine (never browser
  // storage).
  await until("the reply on the worker's strip", async () => (await js<number>(`document.querySelectorAll(${JSON.stringify(WTILE + " .hb .u")}).length`)) > 0, 20000);
  const doneNow = (await events()).filter((e: any) => e.kind === "cmd.finished" && e.payload?.kind === "pane.focus" && e.payload?.status === "done").length;
  await js("(() => { document.activeElement && document.activeElement.blur && document.activeElement.blur(); return true; })()");
  await key("k", "KeyK", 75, 2);
  await until("the command bar open", async () => js<boolean>("!!document.querySelector('dialog.cmd[open]') && document.activeElement === document.querySelector('dialog.cmd input')"));
  await send("Input.insertText", { text: tile.name });
  await until(`${tile.name} first in the command bar`, async () => js<boolean>(`(() => { const s = document.querySelector('dialog.cmd .i.sel .lb'); return !!s && s.firstChild.textContent === ${JSON.stringify(tile.name)}; })()`));
  await key("Enter", "Enter", 13, 2);
  await until("Ctrl+Enter opened the worker's pane", () => focusDone(doneNow + 1), 20000);
  await until("herd's pane focused from the command bar", focusedIs(tile.pane), 10000);
  await until("the command bar closed", async () => !(await has("dialog.cmd[open]")));
  // The worker's item names a repository (a shell's item.set): Settings › Repositories lists it;
  // its switch hides it and shows it again, each time through herdd's file for this machine.
  await h("item", "set", "demo/3b", "repo=acme/example");
  // The item's event makes the page read settings.get (with the repositories) again.
  await nav("settings");
  await click(".set nav button", "Repositories");
  await until("the repository on Settings", async () => has('.repo .tog[aria-label="Hide acme/example"]'), 20000);
  const settingsFile = join(HOME, "state/board-settings.json");
  const hiddenNow = () => (existsSync(settingsFile) ? JSON.parse(readFileSync(settingsFile, "utf8")).hidden : null);
  await click('.repo .tog[aria-label="Hide acme/example"]');
  await until("herdd wrote the hidden repository", async () => JSON.stringify(hiddenNow()) === JSON.stringify(["acme/example"]), 10000);
  await until("the frame says one is hidden", async () => js<boolean>("[...document.querySelectorAll('.nav a')].some(a => a.firstChild.textContent === 'Settings' && (a.querySelector('sup') || {}).textContent === '1')"));
  await shoot("settings");
  await click('.repo .tog[aria-label="Show acme/example"]');
  await until("herdd wrote an empty list", async () => JSON.stringify(hiddenNow()) === "[]", 10000);
  if (await js<number>("localStorage.length + Object.keys(sessionStorage).filter(k => k !== 'herd.web').length")) fail("the board kept settings in browser storage");
  await sameLoad("L4d");
  pass("the worker's six-hour strip shows the owner's reply; Ctrl+K, its name and Ctrl+Enter open its pane; Settings › Repositories hides and shows a repository through herdd's own file (state/board-settings.json), nothing in browser storage");

  // L5. A close filed from the owner's shell waits at click; approve it in the UI; the tile ends.
  const close = (await hj("close", worker)).command;
  if (close.status !== "suggested") fail("herd close: " + close.status);
  await nav("home");
  await until("the close in the Inbox", () => rowThere("approve", "Close " + tile.name));
  await shoot("close-suggested");
  await clickInRow("approve", "Close " + tile.name, "Approve close");
  await until("the close done", async () => (await hj("cmd", "show", close.id)).command.status === "done", 20000);
  await nav("floor");
  await until("the worker tile gone", async () => !(await has(WTILE)), 20000);
  await sameLoad("L5");
  pass("Approve close in the Inbox: the close is done and the worker tile is gone, no reload");
  await shoot("worker-closed");

  // L6. herdr goes away: the banner says so.
  fake.kill("SIGTERM");
  await until("the herdr lost banner", async () => has(".banner.b-lost"), 20000);
  await sameLoad("L6");
  pass("the fake herdr ended: the 'herdr lost' banner shows with no reload");
  await shoot("herdr-lost");

  // L7. herdd restarts on the same port and the sign-in outlives it: the live dot says
  // "reconnecting" while herdd is away and goes live again on its own, with no sign-in wall,
  // no reload and the same token.
  daemon.kill("SIGTERM");
  await Promise.race([daemon.exited, Bun.sleep(10000)]);
  rmSync(join(HOME, "run/herdd.sock"), { force: true });
  await until("the page reconnecting", async () => { const st = await liveNow(); return !st.live && st.pf === "reconnecting"; }, 20000);
  if ((await liveNow()).wall) fail("the sign-in wall shows while herdd is away");
  daemon = await startDaemon(2);
  await until("this tab live again after the restart", async () => { const st = await liveNow(); return st.live && !st.wall; }, 30000);
  const again = await pageRpc("hello", { client: "e2e" });
  if (!again.result) fail("the page's token after the restart: " + JSON.stringify(again));
  await sameLoad("L7 restart");
  pass("herdd restarted: the page reconnected on its own with the same sign-in, no sign-in wall and no reload");
  // The stream coming back makes the page read everything again: the Floor drops the error of
  // the layout read herdd's stop cut short ("herdd cannot be reached") with no other event.
  await nav("floor");
  await until("the Floor read again", async () => !(await js<number>("document.querySelectorAll('main .line.bad').length")), 20000);
  pass("after the restart the Floor reads again on its own");
  // A close filed from a shell after the restart shows the resumed stream delivers.
  const close2 = (await hj("close", planner.session)).command;
  if (close2.status !== "suggested") fail("herd close after the restart: " + close2.status);
  await nav("home");
  await until("the close filed after the restart in the Inbox", () => rowThere("approve", "Close "));
  pass("a close filed from a shell after the restart reaches the Inbox over the resumed stream");
  await shoot("restarted");

  // `herd web signout` ends the sign-in: the wall says so, and a sign-in in a second tab
  // brings this one back, still with no reload.
  await h("web", "signout");
  await until("the sign-in wall after herd web signout", async () => (await text("main")).includes("herd ended this page's sign-in"), 40000);
  await sameLoad("L7 signout");
  pass("herd web signout: the page shows the sign-in wall ('herd ended this page's sign-in')");
  await shoot("signed-out");
  const url2 = await codeUrl();
  const r2 = await fetch(`http://127.0.0.1:${dport}/json/new?${encodeURIComponent(url2)}`, { method: "PUT" });
  if (!r2.ok) fail("could not open a second tab: " + r2.status);
  const tab2 = await r2.json();
  // The second tab spends the code and lands on Home; its BroadcastChannel message reaches
  // this tab. Then it closes and this tab comes back to the front (a background tab does not
  // paint).
  await until("the second tab on Home", async () => {
    const t = (await (await fetch(`http://127.0.0.1:${dport}/json/list`)).json()).find((x: any) => x.id === tab2.id);
    return t && t.url === `${BASE}/#home`;
  });
  await Bun.sleep(1500);
  await fetch(`http://127.0.0.1:${dport}/json/close/${tab2.id}`);
  await send("Page.bringToFront");
  await until("this tab live again", async () => { const st = await liveNow(); return st.live && !st.wall; }, 30000);
  await sameLoad("L7 recovery");
  pass("herd web open in a second tab signs this tab in again with no reload");
  await shoot("signed-in-again");

  const v = await js<string[]>("window.__v || []");
  if (v.length) fail("CSP violations: " + v.join("; "));
  if (pageErrors.length) fail("page errors: " + pageErrors.join("; "));
  pass("no CSP violation and no page error");
}

let code = 0;
try {
  await main();
  log("PASS");
} catch (e) {
  code = 1;
  log("FAIL:", e instanceof Error ? e.message : e);
  for (const f of ["herdd-1.err", "herdd-2.err"]) if (existsSync(join(S, f))) log(`${f} tail:\n` + readFileSync(join(S, f), "utf8").split("\n").slice(-30).join("\n"));
} finally {
  try { ws?.close(); } catch { /* closed */ }
  await cleanup();
}
console.log(JSON.stringify({ pass: code === 0, checks, shots }, null, 1));
process.exit(code);
