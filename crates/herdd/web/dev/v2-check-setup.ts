// Drives board v2's Get started on the dev server in headless Chrome over the DevTools
// protocol, under herdd's real headers, from the bare scenario (no lane, no [merge], [reviews]
// or [cleanup], GitHub off, no supervisor), and saves screenshots. No herd, no herdr, no Rust.
// The harness is v2-check.ts's.
//
//   bun crates/herdd/web/dev/v2-check-setup.ts [shots-dir]    (default target/dev-shots-v2-setup)
//
// HERD_DEV_PORT sets the first port tried (default 4866; the next free one is used).
//
// Steps: Home's Get started card counts what is on and links each row; What's new is marked
// read and stays read, kept by herd (settings `seen`), not in the browser; Settings › Get
// started lists every capability with its state; reviews turned on: the dry run under its row
// says it waits, Save, Approve, and the row says on; a first lane added from its form: dry run,
// Save, Approve, and the lane shows under Autopilot › Lanes; GitHub connected with three keys as
// one change (profile.set sets); the supervisor's example put into the rules.toml editor; the
// Settings index on desktop and its select on a phone, a part opened by its link; the command
// bar's Set up entries. It fails on a CSP violation, a page error or a page that scrolls
// sideways, at 1440 and 390 px, dark and light.

import { mkdirSync, writeFileSync, existsSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { startDevServer } from "./server.ts";
import { findChrome, chromeArgs, chromeHelp } from "./chrome.ts";

const ROOT = resolve(import.meta.dir, "../../../..");
const SHOTS = resolve(process.argv[2] || join(ROOT, "target/dev-shots-v2-setup"));
const CHROME = findChrome();
const log = (...a: unknown[]) => console.log("[v2-setup]", ...a);
const checks: string[] = [];
const pass = (m: string) => { checks.push(m); log("ok:", m); };
function fail(m: string): never { throw new Error(m); }

async function until<T>(what: string, fn: () => Promise<T | null | undefined | false>, ms = 10000): Promise<T> {
  const end = Date.now() + ms;
  let last: unknown = null;
  while (Date.now() < end) {
    try { const v = await fn(); if (v) return v as T; } catch (e) { last = e; }
    await Bun.sleep(120);
  }
  fail(`timed out waiting for ${what}${last ? ": " + last : ""}`);
}

let ws: WebSocket;
let nid = 0;
const waits = new Map<number, (v: any) => void>();
const pageErrors: string[] = [];
const send = (method: string, params: any = {}) => new Promise<any>(r => { const id = ++nid; waits.set(id, r); ws.send(JSON.stringify({ id, method, params })); });
async function js<T = any>(expr: string): Promise<T> {
  const r = await send("Runtime.evaluate", { expression: expr, returnByValue: true, awaitPromise: true });
  if (r.result?.exceptionDetails) fail("page script failed: " + (r.result.exceptionDetails.exception?.description || r.result.exceptionDetails.text));
  return r.result?.result?.value;
}
const text = (sel: string) => js<string>(`[...document.querySelectorAll(${JSON.stringify(sel)})].map(e => e.innerText).join('\\n')`);
const count = (sel: string) => js<number>(`document.querySelectorAll(${JSON.stringify(sel)}).length`);
async function click(sel: string, label = "") {
  const expr = `(() => { const el = [...document.querySelectorAll(${JSON.stringify(sel)})].find(e => e.textContent.includes(${JSON.stringify(label)}) && !e.disabled); if (!el) return false; el.scrollIntoView({block:'center'}); el.click(); return true; })()`;
  await until(`something to click: ${sel} "${label}"`, () => js<boolean>(expr), 5000);
}
const go = (hash: string) => js(`(() => { location.hash = ${JSON.stringify(hash)}; return true; })()`);
/** Sets a form control's value the way a person does, so React sees it. */
async function setValue(sel: string, value: string, proto = "HTMLSelectElement") {
  const ok = await js<boolean>(`(() => { const el = document.querySelector(${JSON.stringify(sel)}); if (!el) return false; const set = Object.getOwnPropertyDescriptor(${proto}.prototype, 'value').set; set.call(el, ${JSON.stringify(value)}); el.dispatchEvent(new Event(${JSON.stringify(proto === "HTMLSelectElement" ? "change" : "input")}, { bubbles: true })); return true; })()`);
  if (!ok) fail("no control " + sel);
}

let shotNo = 0;
const shots: string[] = [];
async function shoot(name: string) {
  await js("(() => { window.scrollTo(0, 0); return true; })()");
  for (const scheme of ["dark", "light"]) {
    await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: scheme }] });
    for (const w of [1440, 390]) {
      shotNo++;
      const mobile = w < 500;
      await send("Emulation.setDeviceMetricsOverride", { width: w, height: mobile ? 860 : 1000, deviceScaleFactor: mobile ? 2 : 1, mobile });
      await Bun.sleep(300);
      if (await js<boolean>("document.documentElement.scrollWidth > window.innerWidth + 1")) fail(`${name} at ${w} (${scheme}): the page scrolls sideways`);
      const lay = await send("Page.getLayoutMetrics");
      const ht = Math.min(Math.ceil(lay.result.cssContentSize.height), 4000);
      const shot = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: true, clip: { x: 0, y: 0, width: w, height: ht, scale: 1 } });
      const file = join(SHOTS, `${String(shotNo).padStart(2, "0")}-${name}-${w}-${scheme}.png`);
      writeFileSync(file, Buffer.from(shot.result.data, "base64"));
      shots.push(file);
    }
  }
  await send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: "dark" }] });
  await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });
  await Bun.sleep(150);
}

async function main() {
  if (!CHROME) fail("no Chrome found: set CHROME to a Chrome or Chromium binary");
  mkdirSync(SHOTS, { recursive: true });
  let port = Number(process.env.HERD_DEV_PORT || 4866);
  if (port === 4848 || port === 4849) fail("ports 4848 and 4849 belong to an installed herd");
  for (;;) { try { const p = Bun.serve({ port, hostname: "127.0.0.1", fetch: () => new Response("") }); p.stop(true); break; } catch { port++; } }
  const d = startDevServer({ port, scenario: "bare", tickMs: 0, actMs: 300, quiet: true });
  const B = d.base;
  log("dev server at", B);
  const prof = join(ROOT, "target/dev-check-v2-setup-chrome");
  rmSync(prof, { recursive: true, force: true });
  const chromeLog = join(ROOT, "target/dev-check-v2-setup-chrome.log");
  const chrome = Bun.spawn(chromeArgs(CHROME, prof), { stdout: "ignore", stderr: Bun.file(chromeLog) });
  try {
    let dport: string;
    try {
      dport = await until("Chrome's DevTools port", async () => (await Bun.file(join(prof, "DevToolsActivePort")).text()).split("\n")[0], 15000);
    } catch {
      fail(chromeHelp(existsSync(chromeLog) ? await Bun.file(chromeLog).text() : ""));
    }
    const page = (await (await fetch(`http://127.0.0.1:${dport}/json/list`)).json()).find((x: any) => x.type === "page");
    ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise(r => ws.addEventListener("open", r, { once: true }));
    ws.addEventListener("message", ev => {
      const m = JSON.parse(String(ev.data));
      if (m.id && waits.has(m.id)) { waits.get(m.id)!(m); waits.delete(m.id); return; }
      if (m.method === "Runtime.exceptionThrown") pageErrors.push("exception: " + (m.params.exceptionDetails.exception?.description || m.params.exceptionDetails.text));
      if (m.method === "Runtime.consoleAPICalled" && m.params.type === "error") pageErrors.push("console.error: " + m.params.args.map((a: any) => a.value ?? a.description).join(" "));
    });
    await send("Runtime.enable"); await send("Page.enable");
    await send("Page.addScriptToEvaluateOnNewDocument", { source: "window.__v=[];document.addEventListener('securitypolicyviolation',e=>window.__v.push(e.violatedDirective+' '+e.blockedURI));" });
    await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });
    const pageRpc = (method: string, params: any) => js<any>(`fetch('/api/rpc', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Herd-Token': JSON.parse(sessionStorage.getItem('herd.web')).token }, body: JSON.stringify({ id: 'chk', method: ${JSON.stringify(method)}, params: ${JSON.stringify(params)} }) }).then(r => r.json())`);
    const row = (cap: string) => `[data-cap="${cap}"]`;
    const stateOfRow = (cap: string) => js<string>(`(document.querySelector('${row(cap)}') || {}).dataset?.state || ''`);
    /** The dry run under a row: wait for it, Save, then Approve the ack it files, there. */
    async function saveAndApprove(origin: string, waits = true, look?: () => Promise<void>) {
      await until(`the dry run under ${origin}`, async () => /Waits for your approval|Applies at once/.test(await text(`[data-draft="${origin}"]`)));
      const words = await text(`[data-draft="${origin}"]`);
      if (waits !== /Waits for your approval/.test(words)) fail(`${origin}'s dry run: ${words}`);
      await click(`[data-draft="${origin}"] button.pri`, "Save");
      if (!waits) return;
      await until(`the approval under ${origin}`, async () => (await count(`[data-waits="${origin}"] .pack`)) === 1);
      if (look) await look();
      await click(`[data-waits="${origin}"] .pack button.you`, "Approve");
      await click(`[data-waits="${origin}"] .pack button.you`, "Yes, approve");
    }

    // 1. Home: Get started counts what is on, and What's new until it is read.
    await send("Page.navigate", { url: d.signIn });
    await until("board v2 at /#home, signed in", async () => js<boolean>("!!sessionStorage.getItem('herd.web') && location.pathname === '/' && location.hash === '#home'"));
    await until("Home's Get started card", async () => /Get started\s*0 of 6 on/.test(await text("#home-setup")));
    const homeRows = await js<string[]>("[...document.querySelectorAll('#home-setup .hs:first-child .hslist a')].map(a => a.getAttribute('href'))");
    if (!homeRows.includes("#settings&s=start&at=setup-lane") || !homeRows.includes("#settings&s=start&at=setup-forge")) fail("Home's rows: " + homeRows.join(", "));
    if (!(await count("#home-whatsnew"))) fail("What's new is not on Home");
    await shoot("home-get-started");
    await click("#home-whatsnew button", "Mark read");
    await until("What's new kept as read by herd", async () => (await pageRpc("settings.get", {})).result.seen.whats_new);
    await send("Page.reload");
    await until("Home after a reload", async () => (await count("#home-setup")) === 1 && (await count("#home-whatsnew")) === 0);
    pass(`Home's Get started card says 0 of 6 on and links ${homeRows.length} rows into Settings; What's new marked read stays read after a reload, kept by herd (settings seen)`);

    // 2. Settings › Get started: every capability and its state.
    await go("#settings&s=start");
    await until("every capability", async () => (await count(".srow[data-cap]")) >= 20);
    const states = await js<Record<string, string>>("Object.fromEntries([...document.querySelectorAll('.srow[data-cap]')].map(r => [r.dataset.cap, r.dataset.state]))");
    for (const c of ["forge", "lane", "merge", "reviews", "cleanup", "supervisor"]) if (states[c] !== "off") fail(`${c} is ${states[c]}: ${JSON.stringify(states)}`);
    if (states.hard_stops !== "on" || states.caps !== "on") fail("the bare profile's guard rails: " + JSON.stringify(states));
    await shoot("settings-get-started");
    pass(`Settings › Get started lists ${Object.keys(states).length} capabilities; forge, lane, merge, reviews, cleanup and supervisor off, hard stops and caps on`);

    // 3. Reviews on: the dry run under its row waits, Save, Approve, on.
    await click(`${row("reviews")} .acts button`, "Turn on");
    await until("the reviews form", async () => (await count("#setup-reviews-rounds")) === 1);
    await setValue("#setup-reviews-rounds", "3", "HTMLInputElement");
    await click(`${row("reviews")} form button.pri`, "Check");
    await until("the dry run's diff", async () => /\+rounds = 3/.test(await js<string>(`(document.querySelector('[data-draft="setup-reviews"] .diff') || {}).textContent || ''`)));
    await shoot("setup-reviews-dry-run");
    await saveAndApprove("setup-reviews");
    await until("reviews on", async () => (await stateOfRow("reviews")) === "on");
    const pol = (await pageRpc("profile.read", { file: "policy.toml" })).result;
    if (pol.approved_doc.reviews.rounds !== 3) fail("the approved [reviews]: " + JSON.stringify(pol.approved_doc.reviews));
    pass("reviews turned on from its row: the dry run under it waits for approval and shows +rounds = 3; Save, then Approve there, and the row says on");

    // 4. A first lane from its form.
    await click(`${row("lane")} .acts button`, "Add a lane");
    await until("the lane form", async () => (await count("#setup-lane-lane-name")) === 1);
    await setValue("#setup-lane-lane-name", "docs", "HTMLInputElement");
    await setValue("#setup-lane-lane-match", "acme/docs-site", "HTMLInputElement");
    await js(`(() => { document.querySelector('${row("lane")} input[type=radio][value=hands_off]').click(); return true; })()`);
    await shoot("setup-lane-form");
    await click("#setup-lane-lane-check", "Check");
    await until("the new lane in the dry run", async () => /name = "docs"/.test(await js<string>(`(document.querySelector('[data-draft="setup-lane"] .diff') || {}).textContent || ''`)));
    await saveAndApprove("setup-lane");
    await until("the lane on", async () => (await stateOfRow("lane")) === "on");
    await go("#settings&s=auto&at=lanes");
    await until("lane docs under Lanes", async () => (await count('#lanes-card .lanerow[data-lane="docs"]')) === 1 && (await count('#lane-tables .lanerow[data-lane="docs"]')) === 1);
    const darkTable = await text('#lane-tables .lanerow[data-lane="docs"] .ltable[data-light="dark"]');
    if (!/close\.done/.test(darkTable)) fail("the hands-off dark table: " + darkTable);
    await shoot("autopilot-with-lane");
    pass("a first lane added from Get started (Hands off, acme/docs-site): its [[lane]] in the dry run, Save, Approve; Autopilot's Lanes and Lane tables show it");

    // 4b. An agent's loosening waits in policy.toml; the owner's tightening applies apart from it.
    const live = (await pageRpc("profile.read", { file: "policy.toml" })).result.text as string;
    if (/^\[merge\]/m.test(live)) fail("the policy already has [merge]: " + live);
    const wrote = await fetch(`${B}/dev/profile/policy.toml`, { method: "POST", body: live + '\n[merge]\ndirect = ["example-org/app"]\n' });
    if (!wrote.ok) fail("the agent's write: " + (await wrote.text()));
    // The board reads policy.toml again a moment after the agent's write: until it has, the
    // dry run says the file changed on disk, and the owner makes the change again.
    const takeOut = () => click('#lane-tables .lanerow[data-lane="docs"] .ltable[data-light="dark"] button.x');
    await takeOut();
    await until("the tightening's dry run", async () => {
      const w = await text("#profile-draft");
      if (/changed on disk/.test(w)) { await takeOut(); return false; }
      return /Applies at once/.test(w) && (await count('#profile-draft [data-already="policy.toml"]')) === 1;
    });
    const draftWords = await text("#profile-draft");
    if (/Waits for your approval/.test(draftWords) || !/not from this change/.test(draftWords)) fail("the tightening's dry run: " + draftWords);
    await shoot("tighten-apart-from-waiting");
    await click("#profile-draft button.pri", "Save");
    await until("the save that applies", async () => (await count('#profile-waits[data-applied="yes"] [data-not-yours]')) === 1);
    const savedWords = await text("#profile-waits");
    if (/your change:/.test(savedWords) || !/\[merge\]/.test(await text("#profile-waits [data-already]"))) fail("the saved card: " + savedWords);
    const after = (await pageRpc("profile.read", { file: "policy.toml" })).result;
    const docsDark = after.approved_doc.lane.find((l: any) => l.name === "docs").dark;
    if ("close.done" in docsDark || after.approved_doc.merge) fail("the approved policy.toml: " + JSON.stringify(after.approved_doc));
    await shoot("tighten-applied-merge-waits");
    await go("#settings&s=start&at=setup-merge");
    await until("merge not approved", async () => (await stateOfRow("merge")) === "waits");
    const mergeWords = await text(row("merge"));
    if (!/not approved/.test(mergeWords) || !/may not be yours/.test(mergeWords) || !/Review the change/.test(mergeWords) || /Approve/.test(mergeWords)) fail("the merge row: " + mergeWords);
    await click("#profile-waits button", "×");
    pass("an agent's [merge] direct waits; taking close.done out of lane docs's dark table applies at once on the approved copy, the dry run and the saved card name the merge change as already waiting, not from this change; Get started says merge is not approved and may not be the owner's");

    // 5. GitHub: three keys as one change.
    await go("#settings&s=start&at=setup-forge");
    await until("the forge form, opened by the link", async () => (await count("#setup-forge-account")) === 1);
    await setValue("#setup-forge-kind", "github");
    await setValue("#setup-forge-account", "example-user", "HTMLInputElement");
    await setValue("#setup-forge-owners", "example-org", "HTMLInputElement");
    await click(`${row("forge")} form button.pri`, "Check");
    await until("the forge's dry run", async () => /account = "example-user"/.test(await js<string>(`(document.querySelector('[data-draft="setup-forge"] .diff') || {}).textContent || ''`)));
    await saveAndApprove("setup-forge", true, async () => {
      await until("the forge's ack split", async () => (await count('[data-waits="setup-forge"] [data-yours]')) === 1 && /policy\.toml/.test(await text('[data-waits="setup-forge"] [data-already]')));
      if (!/profile\.toml/.test(await text('[data-waits="setup-forge"] [data-yours]'))) fail("the forge's ack: " + (await text('[data-waits="setup-forge"]')));
    });
    await until("GitHub on", async () => (await stateOfRow("forge")) === "on");
    pass("Connect GitHub sends kind, account and owners as one profile.set (sets), one dry run and one approval, and the row says on; the approval names profile.toml as the owner's change and the agent's waiting policy.toml as already waiting, not from this save");

    // 6. The supervisor's example in the rules.toml editor.
    await click(`${row("supervisor")} .acts button`, "Insert example");
    await until("rules.toml in the editor with the example", async () => js<boolean>("location.hash.startsWith('#settings&s=files') && /\\[supervisor\\]/.test((document.querySelector('.peditor textarea') || {}).value || '')"));
    await shoot("files-supervisor-example");
    pass("the supervisor's Insert example opens rules.toml in the editor with [supervisor] added, unsaved");

    // 7. The index: parts under the section on a desktop, a select on a phone; a part by its link.
    await go("#settings&s=auto");
    await until("Autopilot's parts in the index", async () => (await count(".set > nav .parts a")) >= 10);
    await click(".set > nav .parts a", "Supervisor");
    await until("the supervisor in view", async () => js<boolean>("(() => { const r = document.getElementById('set-supervisor').getBoundingClientRect(); return r.top >= 0 && r.top < 300 && location.hash === '#settings&s=auto&at=supervisor'; })()"));
    await send("Emulation.setDeviceMetricsOverride", { width: 390, height: 860, deviceScaleFactor: 2, mobile: true });
    await Bun.sleep(300);
    const phone = await js<any>("({ nav: getComputedStyle(document.querySelector('.set > nav')).display, opts: [...document.querySelectorAll('.setjump option')].map(o => o.textContent.trim()) })");
    if (phone.nav !== "none" || !["Get started", "Autopilot", "Profile files", "Repositories", "Floor and panes", "Rescues"].every(x => phone.opts.includes(x))) fail("the phone's index: " + JSON.stringify(phone));
    await setValue(".setjump select", "rescues|");
    await until("Rescues from the phone's select", async () => js<boolean>("location.hash === '#settings&s=rescues'"));
    await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });
    pass(`the Settings index lists Autopilot's parts and scrolls to one by its link; on a phone a select with every section (${phone.opts.length} places) replaces it`);

    // 8. The command bar's Set up entries.
    await js("(() => { document.querySelector('.kbtn') ? document.querySelector('.kbtn').click() : document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true })); return true; })()");
    await until("the command bar", async () => js<boolean>("!!document.querySelector('dialog.cmd[open]')"));
    await setValue("dialog.cmd input", "set up budgets", "HTMLInputElement");
    await until("the Set up entry", async () => /Set up: Budgets/.test(await text("dialog.cmd .cmdlist")));
    await click("dialog.cmd .cmdlist [role=option]", "Set up: Budgets");
    await until("the budgets row", async () => js<boolean>("location.hash === '#settings&s=start&at=setup-budget' && !!document.getElementById('setup-budget')"));
    pass("the command bar finds Set up: Budgets and opens its row");

    for (const [h, name] of [["#settings&s=start", "settings-get-started-after"], ["#home", "home-after"]] as const) { await go(h); await Bun.sleep(400); await shoot(name); }

    const storage = await js<any>("({ local: (() => { try { return localStorage.length; } catch { return -1; } })(), keys: Object.keys(sessionStorage) })");
    if (storage.local > 0 || storage.keys.some((k: string) => k !== "herd.web")) fail("browser storage: " + JSON.stringify(storage));
    const v = await js<string[]>("window.__v || []");
    if (v.length) fail("CSP violations: " + v.join("; "));
    if (pageErrors.length) fail("page errors: " + pageErrors.join("; "));
    pass("no CSP violation, no page error, nothing in browser storage but the sign-in");
  } finally {
    try { ws?.close(); } catch { /* closed */ }
    chrome.kill("SIGTERM");
    await Promise.race([chrome.exited, Bun.sleep(3000)]);
    rmSync(prof, { recursive: true, force: true });
    d.stop();
  }
}

let code = 0;
try { await main(); log("PASS"); } catch (e) { code = 1; log("FAIL:", e instanceof Error ? e.message : e); }
console.log(JSON.stringify({ pass: code === 0, checks, shots: shots.length, dir: SHOTS }, null, 1));
process.exit(code);
