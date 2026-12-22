// Drives board v2's work screens (Plans, PRs, Library, Start a session) on the dev server in
// headless Chrome over the DevTools protocol, under herdd's real headers, and saves
// screenshots. No herd, no herdr, no Rust. The harness is v2-check.ts's.
//
//   bun crates/herdd/web/dev/v2-check-work.ts [shots-dir]     (default target/dev-shots-v2-work)
//
// HERD_DEV_PORT sets the first port tried (default 4862; the next free one is used).
//
// Steps: sign in at /auth (board v2 lands on /#home), then #plans in the same page: a line per
// plan with its done run and frontier stations (a dot where a session works), the item panel
// (facts, a report as plain text, commands, events, the PR link, the session link to the
// Floor's panel), the run unfolded; an item's lane and light, the holds of a forced Lit listed
// and cleared one by one, a waiting clear's card, and a lane switched dark; Close item greyed
// while a session works on the item, then an item closed with a reason;
// All items by plan, need and repository with a search; PRs by need, repository and plan with a
// search, a nudge and a PR session started; the Library as cards with page previews and as a
// list, a search, a category, a page opened in its sandboxed frame and the session that made it;
// the Start form filled from an item and a session started; a plan registered and an item added,
// edited, its contract read, a merge checked (and opened from the PRs screen's Merge…) and the
// forge read again; herd's panes tidied, the
// rescues, who merges by itself, the supervisor switched up for 8 hours, and a review-cap and a
// thin-issue notice's buttons and a supervisor's herd spawn line's Start form; an agent herd
// did not start adopted as a planner from the Floor, and a shell's adoption approved on Home
// in two steps. It fails on a CSP violation, a page
// error or a page that scrolls sideways, at 1440 and 390 px, dark and light.

import { mkdirSync, writeFileSync, existsSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { startDevServer } from "./server.ts";
import { findChrome, chromeArgs, chromeHelp } from "./chrome.ts";

const ROOT = resolve(import.meta.dir, "../../../..");
const SHOTS = resolve(process.argv[2] || join(ROOT, "target/dev-shots-v2-work"));
const CHROME = findChrome();
const log = (...a: unknown[]) => console.log("[v2-work]", ...a);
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
  let port = Number(process.env.HERD_DEV_PORT || 4862);
  if (port === 4848 || port === 4849) fail("ports 4848 and 4849 belong to an installed herd");
  for (;;) { try { const p = Bun.serve({ port, hostname: "127.0.0.1", fetch: () => new Response("") }); p.stop(true); break; } catch { port++; } }
  const d = startDevServer({ port, scenario: "default", tickMs: 0, actMs: 300, quiet: true });
  const B = d.base;
  log("dev server at", B);
  const prof = join(ROOT, "target/dev-check-v2-work-chrome");
  rmSync(prof, { recursive: true, force: true });
  const chromeLog = join(ROOT, "target/dev-check-v2-work-chrome.log");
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
    const commands = async (p: any) => (await pageRpc("cmd.list", { limit: 50, ...p })).result.commands as any[];

    // 1. Sign in at /auth: board v2 lands on /#home; then #plans in the same page.
    await send("Page.navigate", { url: d.signIn });
    await until("board v2 at /#home, signed in", async () => js<boolean>("!!sessionStorage.getItem('herd.web') && location.pathname === '/' && location.hash === '#home'"));
    await send("Page.navigate", { url: B + "/#plans" });
    await until("the plans as lines", async () => (await count(".track")) >= 4 && (await count(".track .rail li")) > 10);
    pass("signed in at /auth (board v2 lands on /#home); #plans in the same page draws the plans as lines");

    // 2. The lines: each plan's done run folded, the frontier station by station, riders.
    const line = await js<any>(`(() => {
      const t = document.querySelector('.track[data-plan="checkout"]');
      const st = k => { const a = [...t.querySelectorAll('.rail li > a')].find(x => x.textContent === k); return a && a.parentElement.className; };
      return { run: t.querySelector('.rail .run').textContent, stations: [...t.querySelectorAll('.rail li > a')].map(a => a.textContent), s2a: st('2a'), s2b: st('2b'), s1c: st('1c'), s3: st('3'),
        count: t.querySelector('.count').textContent, pl: t.querySelector('.pl').textContent,
        plans: [...document.querySelectorAll('.track h3')].map(h => h.textContent), runs: document.querySelectorAll('.track .rail .run').length };
    })()`);
    if (line.run !== "1a – 4 · 2 done, 1 closed" || JSON.stringify(line.stations) !== JSON.stringify(["1c", "2a", "2b", "3", "5", "r1"])) fail("checkout's line: " + JSON.stringify(line));
    if (!/bad rider/.test(line.s2a) || line.s2b !== "you" || line.s1c !== "ready" || !/rider/.test(line.s3)) fail("checkout's stations: " + JSON.stringify(line));
    if (!line.plans.includes("Mobile release 4.2") || line.runs < 4 || line.count !== "2/9 done" || !/^planner checkout-planner/.test(line.pl)) fail("the lines: " + JSON.stringify(line));
    pass(`checkout folds "${line.run}" and draws ${line.stations.join(", ")}: 2a failing (its PR's CI) with a session's dot, 2b needs you, 1c ready; ${line.plans.length} plans, ${line.runs} with a done run`);
    await shoot("plans");

    // 3. The item panel: facts, a report as plain text, commands, events, the PR's link.
    await click('.track[data-plan="checkout"] .rail li > a', "1c");
    await until("1c's panel with its report and events", async () => /Retry failed card captures/.test(await text(".wk-item h2")) && /Captures retry/.test(await text(".wk-item .wk-report")) && (await count(".wk-item .wk-tl li")) > 0);
    const item = await js<any>(`(() => { const p = document.querySelector('.wk-item'); return {
      facts: [...p.querySelectorAll('.wk-facts dt')].map(x => x.textContent), bold: p.querySelectorAll('.wk-report b').length, report: p.querySelector('.wk-report').textContent,
      pr: p.querySelector('.wk-pr a') && p.querySelector('.wk-pr a').getAttribute('href'), gates: p.querySelectorAll('.wk-pr .gates i').length, cmds: p.querySelectorAll('.wk-cmd').length,
      current: !!document.querySelector('.rail li > a[aria-current="true"]') }; })()`);
    for (const f of ["Plan", "Done when", "Repo", "Branch", "PR", "Depends on", "Session", "Incidents"]) if (!item.facts.includes(f)) fail(`the panel lacks ${f}: ${JSON.stringify(item)}`);
    if (item.bold || !item.report.includes("<b>Not bold</b>") || item.pr !== "#prs&q=acme%2Fshop-api%23415" || item.gates !== 4 || !item.current) fail("1c's panel: " + JSON.stringify(item));
    pass(`a station opens the item panel: ${item.facts.length} facts, the report as plain text ("<b>" stays text), ${item.cmds} commands, the events, the PR's four gates and a link to it on the PRs screen`);
    await shoot("plans-item");

    // 4. The session link opens the Floor's panel; the PR link searches the PRs screen.
    await go("plans&item=checkout%2F2a");
    await until("2a's panel", async () => /Show saved cards/.test(await text(".wk-item h2")));
    await click(".wk-item .acts .btn", "Open its session");
    await until("the Floor's panel for checkout-2a", async () => js<boolean>("location.hash === '#floor' && !!document.querySelector('.panel h2') && document.querySelector('.panel h2').textContent === 'checkout-2a'"));
    await go("plans&item=checkout%2F1c");
    await click(".wk-item .wk-pr a", "on the PRs screen");
    await until("the PRs screen searching for #415", async () => js<boolean>("document.querySelectorAll('.wk-group .prrow').length === 1 && document.querySelector('.wk-group .prrow').dataset.pr === 'acme/shop-api#415'"));
    pass("the item panel's session link opens checkout-2a's panel on the Floor; its PR link shows that PR alone on the PRs screen");

    // 5. Unfold a run; a todo item's Start a session fills the Start form.
    await go("plans");
    await click('.track[data-plan="release-train"] .rail .run button', "done");
    await until("release-train's done items as stations", async () => (await count('.track[data-plan="release-train"] .rail li.merged')) === 5);
    await go("plans&item=checkout%2F3");
    await click(".wk-item .acts a.btn", "Start a session");
    await until("the Start form with the plan and item", async () => js<boolean>("location.hash.startsWith('#start') && document.querySelector('#st-plan') && document.querySelector('#st-plan').value === 'checkout' && document.querySelector('#st-item').value === 'checkout/3'"));
    const harn = await until("the harnesses from hello", async () => { const h = await js<string[]>("[...document.querySelectorAll('#st-harness option')].map(o => o.value).filter(Boolean)"); return h.length ? h : null; });
    if (JSON.stringify(harn) !== JSON.stringify(["claude", "codex", "pi"])) fail("harnesses from hello: " + harn.join(", "));
    await setValue("#st-harness", "codex");
    await setValue("#st-role", "routine");
    await until("the routine's prompt and folder", async () => (await count("#st-prompt")) === 1 && (await count("#st-cwd")) === 1);
    await setValue("#st-role", "worker");
    await shoot("start");
    await click(".wk-form button.pri", "Start");
    const started = await until("session.start filed", async () => (await commands({ kinds: ["session.start"] })).find(c => c.params.item === "checkout/3" && c.params.harness === "codex"));
    await until("the Floor after the start", async () => js<boolean>("location.hash === '#floor'"));
    pass(`a run unfolds into its done stations; a todo item's Start a session fills the form (plan, item, harnesses ${harn.join(", ")} from hello, a routine's prompt and folder); Start filed session.start (${started.status}) and went to the Floor`);

    // 6. All items: the old Work table by plan, need and repository, with a search.
    await go("plans");
    await click(".wk-plans .seg button", "All items");
    await until("the items table", async () => (await count(".wk-table .wk-row.it")) >= 20);
    const byPlan = await js<any>("({ rows: document.querySelectorAll('.wk-table .wk-row.it').length, groups: [...document.querySelectorAll('.wk-grp b')].map(b => b.textContent), bars: document.querySelectorAll('.wk-grp .wk-sbar i').length })");
    if (!byPlan.groups.includes("Checkout payments") || !byPlan.groups.includes("Mobile release 4.2") || byPlan.bars < 6) fail("by plan: " + JSON.stringify(byPlan));
    await shoot("plans-all-items");
    await click(".wk-plans .seg button", "By need");
    await until("by need", async () => /Needs you/.test(await text(".wk-grp")) && /Finished/.test(await text(".wk-grp")));
    await click(".wk-plans .seg button", "By repo");
    await until("by repository", async () => /acme\/docs-site/.test(await text(".wk-grp")));
    await setValue("#wk-search", "vault", "HTMLInputElement");
    await until("the search", async () => (await count(".wk-table .wk-row.it")) === 1 && /Store card tokens/.test(await text(".wk-table .wk-row.it")));
    pass(`All items lists ${byPlan.rows} items by plan (${byPlan.groups.length} groups with state bars), by need and by repository, and the search finds one`);
    await setValue("#wk-search", "", "HTMLInputElement");
    await click(".wk-plans .seg button", "Lines");

    // 6b. Lanes (policy.toml [[lane]]): an item's panel says its lane, its light and why; a
    // forced Lit is cleared (lit.clear); a switch of the lane turns its items dark, here and in
    // All items, and leaves the items of no lane alone.
    const fact = (k: string) => js<string>(`(() => { const dt = [...document.querySelectorAll('.wk-item .wk-facts dt')].find(x => x.textContent === ${JSON.stringify(k)}); return dt ? dt.nextElementSibling.textContent : ''; })()`);
    await go("plans&item=docs-refresh%2F3");
    // Two holds are on docs-refresh/3: the panel lists each in words, with what made it.
    const holdLines = () => js<string[]>("[...document.querySelectorAll('.wk-item .wk-holds ul.holds li > span')].map(e => e.innerText.replace(/\\s+/g, ' '))");
    await until("docs-refresh/3 forced Lit by two holds in its panel", async () => /forced Lit: 2 holds/.test(await fact("Light")) && (await count(".wk-item .wk-holds ul.holds li")) === 2 && (await count("#lit-clear")) === 1);
    if ((await fact("Lane")) !== "docs") fail("the lane of docs-refresh/3: " + (await fact("Lane")));
    const listed = await holdLines();
    if (!/^moved into lane docs when its repository changed made by herd, when a change by docs-3 moved the item into a lane · (today|\d+ [A-Z][a-z]+) \d\d:\d\d$/.test(listed[0] || "") || !/^the worker asked a question made by docs-3, with lit\.force · (today|\d+ [A-Z][a-z]+) \d\d:\d\d$/.test(listed[1] || "")) fail("the holds in the panel: " + JSON.stringify(listed));
    if (!/Clear all 2 holds/.test(await text("#lit-clear"))) fail("the clear of all holds: " + (await text("#lit-clear")));
    await shoot("plans-item-forced-lit");
    // A shell asks to clear the item: its request waits in the Inbox and on its own page,
    // and both list the holds it would lift.
    const asked = await fetch(B + "/dev/shell/clear/" + encodeURIComponent("docs-refresh/3"), { method: "POST" }).then(r => r.text());
    if (asked.trim() !== "lit.clear suggested") fail("the shell's clear: " + asked);
    const waiting = (await commands({ kinds: ["lit.clear"] })).find(c => c.status === "suggested");
    if (!waiting || waiting.params.holds.length !== 2) fail("the waiting lit.clear: " + JSON.stringify(waiting));
    await go("home");
    const card = `[...document.querySelectorAll('article.ib')].find(a => /Lift 2 holds of docs-refresh\\/3/.test(a.querySelector('h4').textContent))`;
    await until("the waiting clear's card listing two holds", () => js<boolean>(`(() => { const a = ${card}; return !!a && a.querySelectorAll('ul.holds li').length === 2; })()`));
    const cardText = await js<string>(`${card}.innerText.replace(/\\s+/g, ' ')`);
    if (!/moved into lane docs when its repository changed made by herd, when a change by docs-3 moved the item into a lane/.test(cardText) || !/the worker asked a question made by docs-3, with lit\.force/.test(cardText) || !/herd lifts the 2 holds listed here, and no other/.test(cardText)) fail("the waiting clear's card: " + cardText);
    await js(`(() => { ${card}.scrollIntoView({ block: 'center' }); return true; })()`);
    await shoot("home-lit-clear-card");
    await go("cmd/" + waiting.id);
    await until("the waiting clear's page listing two holds", async () => (await count(".cmdv ul.holds li")) === 2);
    await go("plans&item=docs-refresh%2F3");
    // Clear on one hold lifts that one: the other still holds the item Lit.
    await click(".wk-item .wk-holds ul.holds li:nth-child(2) .btn", "Clear");
    await until("one hold lifted, the other left", async () => /forced Lit: moved into lane docs when its repository changed/.test(await fact("Light")) && (await count(".wk-item .wk-holds ul.holds li")) === 1 && /Clear forced Lit/.test(await text("#lit-clear")));
    const one = (await commands({ kinds: ["lit.clear"] })).find(c => c.status === "done");
    if (!one || one.result.cleared.length !== 1 || one.result.cleared[0].source !== "force" || one.result.holds.length !== 1) fail("the clear of one hold: " + JSON.stringify(one));
    // The shell's clear named a hold that is gone now: approving it lifts nothing.
    const late = await pageRpc("cmd.approve", { id: waiting.id, confirm: true });
    if (!late.error || late.error.code !== "precondition" || late.error.detail.reason !== "changed") fail("approving the stale clear: " + JSON.stringify(late));
    if ((await count(".wk-item .wk-holds ul.holds li")) !== 1) fail("the stale clear lifted a hold");
    await click("#lit-clear");
    await until("the forced Lit cleared", async () => /lane docs is Lit: no switch is on/.test(await fact("Light")) && (await count("#lit-clear")) === 0 && (await count(".wk-item .wk-holds")) === 0);
    const cleared = (await commands({ kinds: ["lit.clear"] })).find(c => c.status === "done" && c.id !== one.id);
    if (!cleared || cleared.params.item !== "docs-refresh/3" || cleared.result.cleared.length !== 1 || cleared.result.cleared[0].id !== "move" || cleared.result.holds.length !== 0) fail("lit.clear: " + JSON.stringify(cleared));
    const dark = await pageRpc("cmd.submit", { id: "c_01M8J900000000000000000077", kind: "grant.create", params: { origin: "lane", lane: "docs", light: "dark", expires_at: new Date(Date.now() + 7200000).toISOString() } });
    if (!dark.result || dark.result.command.status !== "done") fail("the switch of lane docs: " + JSON.stringify(dark));
    await until("the lane dark in the panel", async () => /^dark lane docs is dark until/.test((await fact("Light")).replace(/\s+/g, " ")));
    await click(".wk-plans .seg button", "All items");
    await until("the lights in All items", async () => (await count(".wk-table .wk-row.it .wk-light.li-dark")) >= 3);
    const lights = await js<any>("({ marks: [...new Set([...document.querySelectorAll('.wk-table .wk-row.it .wk-light')].map(m => m.textContent))], why: document.querySelector('.wk-table .wk-row.it .wk-light').title, rows: document.querySelectorAll('.wk-table .wk-row.it').length, marked: document.querySelectorAll('.wk-table .wk-row.it .wk-light').length })");
    if (JSON.stringify(lights.marks) !== JSON.stringify(["docs · dark"]) || !/^lane docs is dark until/.test(lights.why) || lights.marked >= lights.rows) fail("the lights in All items: " + JSON.stringify(lights));
    await shoot("plans-lanes-dark");
    const off = await pageRpc("cmd.submit", { id: "c_01M8J900000000000000000078", kind: "grant.revoke", params: { grant: "c_01M8J900000000000000000077" } });
    if (!off.result || off.result.command.result.revoked.length !== 1) fail("revoking the switch: " + JSON.stringify(off));
    await until("the lane lit again", async () => (await count(".wk-table .wk-row.it .wk-light.li-dark")) === 0 && (await count(".wk-table .wk-row.it .wk-light.li-lit")) >= 3);
    pass(`an item's panel says its lane and light and why, and lists its 2 holds; a shell's clear waited with both listed; Clear on one hold lifted it alone, and Clear forced Lit filed lit.clear (${cleared.status}) for the last; a switch turned ${lights.marked} of ${lights.rows} items dark ("${lights.marks[0]}") and its revoke lit them again`);
    await click(".wk-plans .seg button", "Lines");
    await go("plans");

    // 6c. Close item (item.close): greyed while a session works on the item; on a todo item it
    // asks why, closes it at once and names the item that depends on it.
    await go("plans&item=docs-refresh%2F3");
    await until("Close item greyed while docs-3 works on it", () => js<boolean>("(() => { const b = document.querySelector('#item-close'); return !!b && b.disabled && /docs-3 works on it/.test(b.title); })()"));
    await go("plans&item=release-train%2F6");
    await until("release-train/6's panel", async () => /Submit to the stores/.test(await text(".wk-item h2")) && (await count("#item-close:not([disabled])")) === 1);
    await click("#item-close", "Close item");
    await until("the reason field", async () => (await count('.wk-item .pausectl input[aria-label="Why"]')) === 1);
    await setValue('.wk-item .pausectl input[aria-label="Why"]', "the stores take it by hand", "HTMLInputElement");
    await shoot("plans-item-close");
    await click(".wk-item .pausectl .btn.danger", "Close the item");
    await until("release-train/6 closed", async () => /^closed\./.test(await text(".wk-item .state")) && (await count("#item-close")) === 0);
    const toastText = await until("the toast naming the dependant", async () => { const t = await text(".toast"); return /release-train\/7 depends on it/.test(t) && t; });
    const shut = (await commands({ kinds: ["item.close"] })).find(c => c.params.item === "release-train/6");
    if (!shut || shut.status !== "done" || shut.params.reason !== "the stores take it by hand" || JSON.stringify(shut.result) !== JSON.stringify({ from: "todo", dependants: ["release-train/7"] })) fail("item.close: " + JSON.stringify(shut));
    pass(`Close item is greyed while a session works on the item; on release-train/6 it asked why and filed item.close (${shut.status}): "${toastText}"`);
    await go("plans");

    // 7. PRs: every group by need, gate lights and a reason, then by repository and by plan.
    await go("prs");
    await setValue("#wk-prq", "", "HTMLInputElement");
    await until("the PRs by need", async () => (await count(".wk-group .prrow")) >= 6);
    const prs = await js<any>(`({ groups: [...document.querySelectorAll('.wk-group .sect')].map(s => s.textContent), gates: document.querySelectorAll('.prrow .gates i').length, rows: document.querySelectorAll('.prrow').length,
      why: document.querySelector('.prrow[data-pr="acme/shop-api#418"] .why').textContent, ses: document.querySelector('.prrow[data-pr="acme/shop-api#418"] .ses').textContent,
      gh: document.querySelector('.prrow[data-pr="acme/shop-api#418"] a.t').getAttribute('href'), merged: !!document.querySelector('.wk-merged'), sum: document.querySelector('.wk-sum').textContent })`);
    for (const g of ["Needs action", "Ready to merge", "Waiting on review", "Drafts"]) if (!prs.groups.some((x: string) => x.startsWith(g))) fail(`no ${g} group: ${JSON.stringify(prs)}`);
    if (prs.gates !== prs.rows * 4 || !/CI failing: unit-tests, lint/.test(prs.why) || !/checkout\/2a/.test(prs.ses) || prs.gh !== "https://github.com/acme/shop-api/pull/418" || !prs.merged) fail("PR rows: " + JSON.stringify(prs));
    pass(`PRs by need: ${prs.groups.join(", ")}; every row has four gate lights and one reason ("${prs.why}"), its item and session, and links to GitHub; ${prs.sum.split("forge")[0].trim()}`);
    await shoot("prs");
    await click('.prrow[data-pr="acme/shop-api#418"] .acts button', "Fix CI");
    const nudge = await until("nudge.ci filed for checkout-2a", async () => (await commands({ kinds: ["nudge.ci"], session: "s_01JFA0Q8Z6T0V9W4K3M7N5P1B2" }))[0]);
    await click('.prrow[data-pr="acme/shop-api#420"] .acts button', "Start a session");
    const prs1 = await until("pr_session.start filed for #420", async () => (await commands({ kinds: ["pr_session.start"] })).find(c => c.params.pr === 420));
    pass(`Fix CI on #418 filed nudge.ci (${nudge.status}); Start a session on #420 filed pr_session.start with its first need as the task, ${prs1.params.task} (${prs1.status})`);
    await setValue(".wk-prs .ctl select", "repo");
    await until("by repository", async () => js<boolean>("[...document.querySelectorAll('.wk-group .sect')].some(s => s.textContent.startsWith('acme/shop-web'))"));
    await setValue(".wk-prs .ctl select", "plan");
    await until("by plan", async () => js<boolean>("(() => { const s = [...document.querySelectorAll('.wk-group .sect')].map(x => x.textContent); return s.some(x => x.startsWith('Checkout payments')) && s.some(x => x.startsWith('Not in a plan')) && s.some(x => x.startsWith('Mobile release 4.2')); })()"));
    await shoot("prs-by-plan");
    await setValue("#wk-prq", "SHOP-330", "HTMLInputElement");
    await until("the PR search", async () => (await count(".wk-group .prrow")) === 1);
    await setValue("#wk-prq", "", "HTMLInputElement");
    await setValue(".wk-prs .ctl select", "need");
    pass("PRs group by repository and by plan, and the search finds one by its ticket");

    // 8. The Library: cards with page previews, categories, a search, the list, a page.
    await go("library");
    const loaded = "[...document.querySelectorAll('.lib .art img')].filter(i => i.complete && i.naturalWidth > 0).length";
    await until("the Library cards with previews", async () => (await count(".lib .art")) >= 5 && (await js<number>(loaded)) >= 3);
    const lib = await js<any>(`({ chips: [...document.querySelectorAll('.wk-lib .chip')].map(c => c.textContent), noPage: [...document.querySelectorAll('.art .phnote')].map(n => n.textContent), own: [...document.querySelectorAll('.art .from.on b')].map(b => b.textContent) })`);
    if (!lib.chips.some((c: string) => /^reviews/.test(c)) || !lib.chips.some((c: string) => /^Open sessions/.test(c)) || !lib.noPage.includes("No page") || !lib.own.includes("checkout-r1")) fail("library: " + JSON.stringify(lib));
    await shoot("library");
    await setValue("#wk-libq", "pull requests", "HTMLInputElement");
    await until("the library search", async () => (await count(".lib .art")) === 1 && /Checkout plan/.test(await text(".lib .art h4")));
    await setValue("#wk-libq", "", "HTMLInputElement");
    await click(".wk-lib .chip", "designs");
    await until("the designs chip", async () => (await count(".lib .art")) === 1 && /Onboarding flow/.test(await text(".lib .art h4")));
    await click(".wk-lib .chip", "All");
    await click(".wk-lib .seg button", "List");
    await until("the list", async () => (await count(".wk-lrows .wk-lrow[data-path]")) >= 5);
    await shoot("library-list");
    await click(".wk-lib .seg button", "Cards");
    await click(".art h4 a", "Widget review");
    await until("the page in its sandboxed frame", async () => js<boolean>("(() => { const f = document.querySelector('.wk-viewer iframe'); return !!f && f.getAttribute('sandbox').includes('allow-scripts') && !f.getAttribute('sandbox').includes('allow-same-origin') && /^http:\\/\\/localhost:\\d+\\/a\\/reviews\\/widget-review\\/$/.test(f.src); })()"));
    const made = await text(".wk-viewer .wk-made");
    if (!/Claude/.test(made) || !/claude --resume 0b5c-review-1111/.test(made)) fail("made by: " + made);
    if (!/v2 by Claude 0b5c-rev/.test(await text(".wk-viewer header small"))) fail("the version: " + (await text(".wk-viewer header small")));
    // A comment: shown as text (markup in it stays text), waiting for the open session that made it.
    await setValue(".wk-comments textarea", "<b>Bold?</b> Is the second bug fixed?", "HTMLTextAreaElement");
    await click(".wk-comments button", "Comment");
    await until("the comment in the thread", async () => /waiting to send/.test(await text(".wk-comments li")));
    const said = await js<any>("(() => { const p = document.querySelector('.wk-comments li p'); return { text: p.textContent, html: p.innerHTML, box: document.querySelector('.wk-comments textarea').value, where: document.querySelector('.wk-comments .wk-desc').textContent }; })()");
    if (said.text !== "<b>Bold?</b> Is the second bug fixed?" || !said.html.includes("&lt;b&gt;") || said.box !== "" || !/to checkout-r1 as one message/.test(said.where)) fail("the comment: " + JSON.stringify(said));
    await shoot("library-page");
    await click(".wk-viewer .wk-made a.btn", "Open session panel");
    await until("the Floor's panel for checkout-r1", async () => js<boolean>("location.hash === '#floor' && !!document.querySelector('.panel h2') && document.querySelector('.panel h2').textContent === 'checkout-r1'"));
    pass(`the Library shows ${lib.chips.length} chips, cards with page previews (and "No page" for notes), searches, filters by category, lists, opens a page in a sandboxed frame from the content host with its resume command and version, takes a comment and shows it as text, and its session opens on the Floor`);

    // 9. What a shell does, from the board: a plan registered and its planner's Start form, an
    // item added and edited, its contract, a merge checked first, the forge read again, herd's
    // panes tidied, the rescues, who merges by itself, a supervisor switch with an end, and the
    // buttons of a review-cap and a thin-issue notice.
    const dev = (path: string) => fetch(B + path, { method: "POST" }).then(r => r.text());
    const input = (sel: string, v: string) => setValue(sel, v, "HTMLInputElement");
    const sent = async (kind: string, ok: (c: any) => boolean = () => true) => until(`a ${kind} filed`, async () => (await commands({})).find(c => c.kind === kind && ok(c)));
    await go("#plans");
    await click("#plan-new-btn", "New plan");
    await input("#plan-id", "mobile-app");
    await input("#plan-title", "Mobile app");
    await click("#plan-new button[type=submit]", "Register");
    await sent("plan.register", c => c.params.plan === "mobile-app" && c.params.create === true);
    await until("the Start form for its planner", async () => js<boolean>("location.hash.startsWith('#start') && location.hash.includes('plan=mobile-app') && location.hash.includes('role=planner')"));
    await until("the planner's role on the form", async () => js<boolean>("document.querySelector('#st-role') && document.querySelector('#st-role').value === 'planner'"));
    // A link fills the form from its defaults: the codex of step 5's start doesn't carry over,
    // nor force or a permission mode set on the form before.
    const harness = await js<string>("document.querySelector('#st-harness').value");
    if (harness !== "") fail("the planner's form kept the last start's harness: " + harness);
    await click("#st-force");
    await setValue("#st-perm", "unattended");
    await go("#start&plan=checkout&item=" + encodeURIComponent("checkout/3"));
    const defaults = "document.querySelector('#st-role').value === 'worker' && document.querySelector('#st-item').value === 'checkout/3' && !document.querySelector('#st-force').checked && document.querySelector('#st-perm').value === ''";
    await until("an item's Start form back to a worker, every other setting at its default", async () => js<boolean>(defaults));
    // The same link followed again after leaving the screen fills the form again.
    await setValue("#st-perm", "unattended");
    await go("#plans");
    await until("Plans", async () => (await count(".track")) > 0);
    await go("#start&plan=checkout&item=" + encodeURIComponent("checkout/3"));
    await until("the same link's form at its defaults again", async () => js<boolean>("!!document.querySelector('#st-perm') && " + defaults));
    pass("New plan registers the plan (plan.register with create) and opens the Start form for its planner; a link fills the form from its defaults (no harness, force or permission mode of an earlier start), also when it is followed again");

    await go("#plans");
    await click(".track[data-plan=checkout] button", "Add an item");
    await input("#item-new-checkout .item-key", "9z");
    await input("#item-new-checkout .item-title", "Retry the card form");
    await click("#item-new-checkout button[type=submit]", "Add the item");
    await until("checkout/9z listed", async () => (await pageRpc("items.list", { plan: "checkout" })).result.items.some((i: any) => i.id === "checkout/9z" && i.title === "Retry the card form"));
    await click(".track[data-plan=checkout] button", "Refresh from the forge");
    await sent("facts.refresh", c => c.params.plan === "checkout");
    pass("a plan's line adds an item (item.create) and reads its PRs from the forge again (facts.refresh)");

    await go("#plans&item=" + encodeURIComponent("checkout/1c"));
    await click("#tool-edit", "Edit");
    await input("#item-edit .ie-title", "Card form, retried");
    // Another change to the item while the form is open: the form says the title it would put
    // over, shows the new ticket the owner never touched, and doesn't send that back.
    await pageRpc("cmd.submit", { id: "c_01M8J900000000000000000079", kind: "item.set", params: { item: "checkout/1c", set: { title: "Card form, the planner's", ticket: "SHOP-9" } } });
    await until("the form's word on the title changed underneath", async () => /the title is "Card form, the planner's" now/.test(await text("#item-edit-moved")) && /Save anyway/.test(await text("#item-edit button[type=submit]")) && (await js<string>("document.querySelector('#item-edit .ie-ticket').value")) === "SHOP-9");
    await js("(() => { document.querySelector('#item-edit-moved').scrollIntoView({ block: 'center' }); return true; })()");
    await shoot("item-edit-moved");
    await input("#item-edit .ie-deps", "1a");
    await click("#item-edit button[type=submit]", "Save anyway");
    const edit = await sent("item.set", c => c.params.item === "checkout/1c" && c.params.set.title === "Card form, retried" && c.params.deps_add?.[0] === "1a");
    if ("ticket" in edit.params.set) fail("the edit sent back a ticket the owner never touched: " + JSON.stringify(edit.params));
    await until("the edit's events in words", async () => { const t = await text(".wk-item .wk-tl"); return /changed: title\./.test(t) && /changed: depends on checkout\/1a now\./.test(t) && !/changed: 0/.test(t); });
    await click("#tool-contract", "Contract");
    await until("the contract", async () => /You are herd's/.test(await text("#item-contract pre")));
    await click("#item-contract .seg button", "Reviewer");
    await until("the reviewer's contract", async () => /You are herd's reviewer/.test(await text("#item-contract pre")));
    await click("#tool-merge", "Merge");
    await click("#merge-check-btn", "Check merge");
    await until("the merge check's answer", async () => /herd would refuse it: .*\[merge\]/.test(await text("#merge-said")));
    if (await count("#merge-go")) fail("Merge offered for a merge herd refuses");
    await shoot("item-merge-check");
    // Forced Lit, the item is held: herd merges it for nobody, the owner included, until the
    // hold is lifted, and the check says so before anything else.
    await click("#tool-lit", "Force Lit");
    await input("#lit-force-reason", "hands off the card form");
    await click(".wk-item .pausectl button", "Force Lit");
    await until("the item forced Lit", async () => (await count("#lit-clear")) === 1);
    await click("#tool-merge", "Merge");
    await click("#merge-check-btn", "Check merge");
    await until("the held merge check's answer", async () => /herd would refuse it: item checkout\/1c is held by a lit\.force \(hands off the card form\).*--clear --hold force:owner/.test(await text("#merge-said")));
    if (await count("#merge-go")) fail("Merge offered for a held item");
    await click("#lit-clear");
    await until("the forced Lit cleared", async () => (await count("#lit-clear")) === 0);
    if ((await commands({})).some(c => c.kind === "pr.merge")) fail("the merge check stored a command");
    await click("#tool-refresh", "Refresh");
    await sent("facts.refresh", c => c.params.item === "checkout/1c");
    await go("#prs");
    await click('.prrow[data-pr="acme/shop-api#415"] a.btn', "Merge…");
    await until("the item's panel with its merge open", async () => js<boolean>("location.hash.startsWith('#plans') && !!document.querySelector('#merge-check') && document.querySelector('#tool-merge').getAttribute('aria-expanded') === 'true'"));
    pass("an item's panel edits it (item.set with only what the owner changed, a dependency added, a change made meanwhile named before Save; its events name what changed), shows its worker's and a reviewer's contract, checks a merge with a dry run that stores nothing and is refused while a lit.force holds the item, and reads its PR again");

    await go("#settings&s=floor");
    await click("#tidy-preview", "Preview");
    await until("the tidy plan", async () => /The plan: |in place|Everything is in place/.test(await text("#tidy-plan")));
    await shoot("settings-tidy");
    if (await count("#tidy-apply")) { await click("#tidy-apply", "Apply"); await until("the tidy done", async () => /herd moved/.test(await text("#tidy-plan"))); }
    await go("#settings&s=rescues");
    await until("the rescues", async () => (await count("#rescues .rescue")) === 2);
    const rescue = await text("#rescues .rescue");
    if (!/git --git-dir '\/home\/user\/src\/shop-api\/\.git' branch 'rescue\/checkout\/1a-4c1e9b0' 'refs\/herd\/rescue\/checkout\/1a\//.test(rescue) || !/cp -R/.test(rescue)) fail("the rescue's commands: " + rescue);
    await shoot("settings-rescues");
    await go("#settings&s=auto");
    await until("who merges by itself", async () => /pr\.merge is/.test(await text("#merge-who")));
    await setValue("#supervisor-for", "8");
    await click("#supervisor-card button[role=radio]", "On shift");
    const sup = await sent("supervisor.mode", c => c.params.mode === "on_shift");
    await until("the end on the card", async () => /until/.test(await text("#supervisor-card .lanerow small")));
    if (!sup.params.until || Math.abs(Date.parse(sup.params.until) - Date.now() - 8 * 3600000) > 120000) fail("the supervisor's end: " + JSON.stringify(sup.params));
    pass("Settings tidies herd's panes (layout.tidy, a preview then apply), lists the rescues with their commands, says who merges by itself, and switches the supervisor up for 8 hours");

    await dev("/dev/notices");
    await go("#home");
    await until("the notices", async () => js<boolean>("!!document.querySelector('details.fyi')"));
    await js("(() => { const d = document.querySelector('details.fyi'); if (!d.open) d.querySelector('summary').click(); return true; })()");
    await until("the notices' buttons", async () => (await count(".fyilist button.promote")) >= 1 && /Open the issue/.test(await text(".fyilist")));
    const issue = await js<string>("[...document.querySelectorAll('.fyilist a')].find(a => a.textContent.includes('Open the issue')).href");
    if (issue !== "https://github.com/example-org/shop-api/issues/77") fail("the issue link: " + issue);
    const spawn = await js<string>("(() => { const a = [...document.querySelectorAll('.fyilist a.btn')].find(a => a.textContent === 'Start it'); return a ? a.getAttribute('href') : ''; })()");
    if (spawn !== "#start&plan=docs-refresh&item=docs-refresh%2F4") fail("the supervisor's herd spawn line has no Start form: " + spawn);
    await shoot("home-notice-buttons");
    await click(".fyilist button.promote", "Start a reviewer");
    await sent("review.start", c => c.params.item === "checkout/1c" && c.params.sha === "e2d93aa5c0ffee11");
    pass("a review-cap notice starts a reviewer at its head (review.start), a thin-issue notice links the issue and the Start form, and a supervisor's herd spawn line the Start form too");

    // Adopt: an agent herd did not start becomes herd's planner where it runs; one herdr lists
    // without a name cannot be adopted; a shell's adoption waits on Home for a second step.
    const SPIKE = "s_01JFA0Q8Z6T0V9W4K3M7N5PAD1", TRIAGE = "s_01JFA0Q8Z6T0V9W4K3M7N5PAD2";
    const adoptBtn = "[...document.querySelectorAll('.panel .acts .btn')].find(b => b.textContent === 'Adopt…')";
    const pick = (name: string) => until(`the tile ${name}`, async () => js<boolean>(`(() => { const t = [...document.querySelectorAll('.tile')].find(t => t.querySelector('.nm b') && t.querySelector('.nm b').textContent === ${JSON.stringify(name)}); if (!t) return false; t.scrollIntoView({ block: 'center' }); t.click(); return true; })()`));
    await go("#floor");
    await pick("scratch");
    const unnamed = await until("the unnamed agent's Adopt… off", async () => js<any>(`(() => { const b = ${adoptBtn}; return b && document.querySelector('.panel h2').textContent === 'scratch' && { off: b.disabled, why: b.title }; })()`));
    if (!unnamed.off || !/without a name/.test(unnamed.why)) fail("the unnamed agent's Adopt…: " + JSON.stringify(unnamed));
    await pick("spike");
    await until("spike's panel", async () => js<boolean>(`document.querySelector('.panel h2').textContent === 'spike' && /unless you adopt it/.test(document.querySelector('.panel').textContent) && !!${adoptBtn} && !${adoptBtn}.disabled`));
    await click(".panel .acts .btn", "Adopt…");
    await until("the three roles", async () => (await count('.panel .menu[aria-label="Adopt as"] [role=menuitem]:not([disabled])')) === 3);
    await click(".panel .menu [role=menuitem]", "Planner");
    const offered = await until("the plans with no live planner", async () => { const t = await text('.panel .menu[aria-label="Adopt as planner of"]'); return /Ops chores/.test(t) && t; });
    if (/Checkout payments/.test(offered)) fail("a plan with a live planner offered: " + offered);
    await shoot("floor-adopt");
    await click(".panel .menu [role=menuitem]", "Ops chores");
    const ad = await sent("session.adopt", c => c.params.session === SPIKE && c.params.role === "planner" && c.params.plan === "ops-chores");
    if (ad.status !== "done" || ad.actor.kind !== "owner") fail("the adoption: " + JSON.stringify(ad));
    await until("spike is herd's planner", async () => js<boolean>(`/planner/.test(document.querySelector('.panel .sub').textContent) && !${adoptBtn}`));
    await sent("pane.reply", c => c.params.session === SPIKE && c.params.text === "Run `herd contract` and follow it.");
    pass("Adopt… makes spike herd's planner of ops-chores in place (session.adopt, a role then a plan with no live planner) and herd types the contract line; an agent herdr lists without a name has Adopt… off with the reason");
    await go("#home");
    const rowOf = "[...document.querySelectorAll('#inbox .ib')].find(r => /Adopt triage as planner of docs-refresh/.test(r.textContent))";
    const adoptCard = await until("triage's card on Home", async () => js<string>(`(() => { const r = ${rowOf}; return r && r.innerText; })()`));
    if (!/A shell on this machine asks/.test(adoptCard) || !/pane w7:p2/.test(adoptCard)) fail("the card: " + adoptCard);
    const press = (label: string) => until(`${label} on triage's card`, async () => js<boolean>(`(() => { const r = ${rowOf}; const b = r && [...r.querySelectorAll('.btn')].find(b => b.textContent === ${JSON.stringify(label)} && !b.disabled); if (!b) return false; b.click(); return true; })()`));
    await press("Approve");
    await shoot("home-adopt-confirm");
    await press("Yes, approve");
    await until("the card approved", async () => (await commands({})).find(c => c.kind === "session.adopt" && c.params.session === TRIAGE && c.status === "done"));
    const triage = (await pageRpc("sessions.list", {})).result.sessions.find((x: any) => x.id === TRIAGE);
    if (triage.role !== "planner" || triage.plan !== "docs-refresh") fail("triage after the approval: " + JSON.stringify(triage));
    await until("the card gone from Home", async () => js<boolean>(`!${rowOf}`));
    pass("a shell's adoption of triage waits on Home as an approval that names the agent, its pane and the plan; Approve takes a second step and triage is the planner of docs-refresh");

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
