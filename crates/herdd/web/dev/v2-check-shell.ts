// Drives board v2's frame, Settings, the command bar and the Floor's six-hour strips on the dev
// server in headless Chrome over the DevTools protocol, under herdd's real headers, and saves
// screenshots. No herd, no herdr, no Rust. The harness is v2-check.ts's.
//
//   bun crates/herdd/web/dev/v2-check-shell.ts [shots-dir]     (default target/dev-shots-v2-shell)
//
// HERD_DEV_PORT sets the first port tried (default 4863; the next free one is used).
//
// Steps: the strips on tiles, rows and the panel match the mock's sessions.timeline; the
// frame's counts and its live dot with herdr, the forge and the profile; Settings: pause with
// a reason (the paused banner says it) and resume behind its confirm, a level row's decide()
// trace with the levels unchanged by clicks, an away window started and ended, the
// switchboard with its lanes banner and All lit now, a level changed from its select (dry
// run, Save, the ack's Approve) and a bad copy checked in Profile files, a repository
// hidden and shown again, the Floor's
// grouping and a saved view deleted; ⌘K jumps to a session and runs Open pane; the herdr-lost
// banner; the review backpressure banner and its queue; the budget banner and Activity's Costs
// tab. It fails on a CSP violation, a page error or a page that scrolls sideways, at 1440
// and 390 px, dark and light.

import { mkdirSync, writeFileSync, existsSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { startDevServer } from "./server.ts";
import { findChrome, chromeArgs, chromeHelp } from "./chrome.ts";

const ROOT = resolve(import.meta.dir, "../../../..");
const SHOTS = resolve(process.argv[2] || join(ROOT, "target/dev-shots-v2-shell"));
const CHROME = findChrome();
const log = (...a: unknown[]) => console.log("[v2-shell]", ...a);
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
async function click(sel: string, label = "") {
  const expr = `(() => { const el = [...document.querySelectorAll(${JSON.stringify(sel)})].find(e => e.textContent.includes(${JSON.stringify(label)}) && !e.disabled); if (!el) return false; el.scrollIntoView({block:'center'}); el.click(); return true; })()`;
  await until(`something to click: ${sel} "${label}"`, () => js<boolean>(expr), 5000);
}
/** A key the way a person presses it (CDP), with modifiers: 2 Ctrl, 4 Meta. */
async function key(k: string, code: string, vk: number, modifiers = 0) {
  await send("Input.dispatchKeyEvent", { type: "keyDown", key: k, code, windowsVirtualKeyCode: vk, modifiers });
  await send("Input.dispatchKeyEvent", { type: "keyUp", key: k, code, windowsVirtualKeyCode: vk, modifiers });
}
const typeText = (t: string) => send("Input.insertText", { text: t });

let shotNo = 0;
const shots: string[] = [];
/** Screenshots at 1440 and 390, dark and light; `keepScroll` leaves the page where it is. */
async function shoot(name: string, keepScroll = false) {
  if (!keepScroll) await js("(() => { window.scrollTo(0, 0); return true; })()");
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
      const shot = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: !keepScroll, ...(keepScroll ? {} : { clip: { x: 0, y: 0, width: w, height: ht, scale: 1 } }) });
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
  rmSync(SHOTS, { recursive: true, force: true });
  mkdirSync(SHOTS, { recursive: true });
  let port = Number(process.env.HERD_DEV_PORT || 4863);
  if (port === 4848 || port === 4849) fail("ports 4848 and 4849 belong to an installed herd");
  for (;;) { try { const p = Bun.serve({ port, hostname: "127.0.0.1", fetch: () => new Response("") }); p.stop(true); break; } catch { port++; } }
  const d = startDevServer({ port, scenario: "default", tickMs: 0, actMs: 300, quiet: true });
  const B = d.base;
  log("dev server at", B);
  const prof = join(ROOT, "target/dev-check-v2-shell-chrome");
  rmSync(prof, { recursive: true, force: true });
  const chromeLog = join(ROOT, "target/dev-check-v2-shell-chrome.log");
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
    const dev = (path: string) => fetch(B + path, { method: "POST" }).then(r => r.text());

    // 1. Sign in at /auth (board v2 lands on /#home), open /v2 in the same tab: the Floor with its strips.
    await send("Page.navigate", { url: d.signIn });
    await until("board v2 at /#home, signed in", async () => js<boolean>("!!sessionStorage.getItem('herd.web') && location.pathname === '/' && location.hash === '#home'"));
    await send("Page.navigate", { url: B + "/v2#floor" });
    await until("the v2 Floor with tiles", async () => js<boolean>("document.querySelectorAll('.floor .tile').length > 5"));
    pass("signed in at /auth (board v2 lands on /#home); /v2 in the same tab shows the Floor");

    // 2. The six-hour strips: on tiles, as herdd's sessions.timeline says.
    const tl = (await pageRpc("sessions.timeline", {})).result;
    if (!tl || tl.buckets !== 72 || tl.bucket_s !== 300) fail("sessions.timeline: " + JSON.stringify(tl).slice(0, 200));
    const runsOf = (xs: number[]) => xs.filter((x, i) => i === 0 || x !== xs[i - 1] + 1).length;
    const row = tl.sessions.find((r: any) => r.owner.length && r.agent.length && r.nudge.length) || tl.sessions.find((r: any) => r.owner.length && r.agent.length);
    if (!row) fail("the mock's timeline has no session with replies and turns");
    await until("strips with marks on the tiles", async () => js<boolean>("document.querySelectorAll('.tile .hb span').length > 10"));
    const onTile = await js<any>(`(() => { const t = document.querySelector('.tile[data-key="s:${row.session}"]'); if (!t) return null; const h = t.querySelector('.hb'); return { u: h.querySelectorAll('.u').length, a: h.querySelectorAll('.a').length, n: h.querySelectorAll('.n').length, label: h.getAttribute('aria-label'), age: t.querySelector('.hbrow .age') && t.querySelector('.hbrow .age').textContent }; })()`);
    if (!onTile) fail("no tile for " + row.session);
    if (onTile.u !== row.owner.length || onTile.n !== row.nudge.length || onTile.a !== runsOf(row.agent)) fail(`tile strip ${JSON.stringify(onTile)} vs ${JSON.stringify(row)}`);
    if (!/^Last 6 hours: /.test(onTile.label || "")) fail("strip label: " + onTile.label);
    // Newest at the right: the last agent bar ends at the right edge when the bucket is the last.
    const pos = await js<any>(`(() => { const h = document.querySelector('.tile[data-key="s:${row.session}"] .hb'); const r = h.getBoundingClientRect(); return [...h.querySelectorAll('.u')].map(u => (u.getBoundingClientRect().left - r.left) / r.width); })()`);
    const want = row.owner.map((i: number) => (i + 0.5) / 72);
    if (pos.some((p: number, i: number) => Math.abs(p - want[i]) > 0.03)) fail(`owner marks at ${pos} want ${want}`);
    pass(`each tile carries its six-hour strip: ${row.owner.length} replies above the line, ${runsOf(row.agent)} work bursts below it, ${row.nudge.length} nudges, placed by bucket with the newest at the right; the quiet age "${onTile.age}" beside it`);
    await shoot("floor-strips");

    // 3. Rows and the panel.
    await click(".seg button", "Rows");
    await until("rows with strips", async () => js<boolean>("document.querySelectorAll('.floor .row .hb span').length > 10"));
    const onRow = await js<any>(`(() => { const h = document.querySelector('.row[data-key="s:${row.session}"] .hb'); return h && { u: h.querySelectorAll('.u').length, n: h.querySelectorAll('.n').length, a: h.querySelectorAll('.a').length }; })()`);
    if (!onRow || onRow.u !== row.owner.length || onRow.n !== row.nudge.length || onRow.a !== runsOf(row.agent)) fail("row strip: " + JSON.stringify(onRow));
    await click(`.row[data-key="s:${row.session}"]`);
    await until("the panel's larger strip", async () => js<boolean>(`(() => { const h = document.querySelector('.panel .hb.big'); return !!h && h.querySelectorAll('.u').length === ${row.owner.length} && h.querySelectorAll('.n').length === ${row.nudge.length}; })()`));
    const big = await js<any>("({ ticks: document.querySelector('.panel .hticks').innerText.replace(/\\s+/g, ' '), say: document.querySelector('.panel .hsay').textContent, h: document.querySelector('.panel .hb.big').getBoundingClientRect().height })");
    if (!/6h 4h 2h now/.test(big.ticks) || big.h < 30) fail("panel strip: " + JSON.stringify(big));
    pass(`rows carry the same strip; the panel's is larger (${Math.round(big.h)} px) with its hours and words: "${big.say}"`);
    await shoot("floor-rows-panel");
    // A reply sent from the board adds a mark once it is typed.
    const before = (await pageRpc("sessions.timeline", { sessions: ["s_01JFA0Q8Z6T0V9W4K3M7N5PEX2"] })).result.sessions[0].owner.length;
    await click(".seg button", "Tiles");
    await click(".tile", "example-b");
    await js(`(() => { const ta = document.querySelector('.panel textarea'); const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set; set.call(ta, 'Push it, please.'); ta.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await click(".panel .acts .btn.pri", "Send reply");
    await until("the reply's mark on example-b's strip", async () => js<boolean>(`document.querySelectorAll('.tile[data-key="s:s_01JFA0Q8Z6T0V9W4K3M7N5PEX2"] .hb .u').length > ${before}`), 15000);
    pass("a reply typed from the board shows up as the owner's mark on the strip, live (debounced refresh on cmd.finished)");

    // 4. The frame: counts, Do anything, the live dot with herdr, the forge and the profile.
    const board = (await pageRpc("board.get", {})).result;
    const home = board.sections.needs_you.length + board.sections.finished.length;
    const nav = await js<any>("(() => { const a = [...document.querySelectorAll('.nav a')]; const sup = l => { const x = a.find(e => e.firstChild.textContent === l); return x && x.querySelector('sup') ? x.querySelector('sup').textContent : null; }; return { home: sup('Home'), floor: sup('Floor'), plans: sup('Plans'), prs: sup('PRs') }; })()");
    if (nav.home !== String(home) || !nav.floor || nav.plans !== String(board.plans.length) || !nav.prs) fail("nav counts: " + JSON.stringify(nav) + " home " + home);
    await click(".status .live");
    await until("the status menu", async () => /herdr\s*connected/i.test(await text(".statusmenu")) && /Forge\s*ok/i.test(await text(".statusmenu")) && /Profile\s*work/i.test(await text(".statusmenu")));
    pass(`the nav counts Home ${nav.home} (needs you + replied), Floor ${nav.floor}, Plans ${nav.plans}, PRs ${nav.prs}; the live dot opens herdr connected, the forge ok, profile work and the Running switch`);
    await shoot("frame-status", true);
    await key("Escape", "Escape", 27);

    // 5. Settings › Autopilot: pause with a reason, the banner says it, resume behind a confirm.
    await js("(() => { location.hash = 'settings'; return true; })()");
    await until("Settings › Autopilot", async () => js<boolean>("!!document.querySelector('.set nav') && document.querySelectorAll('.lv').length > 10"));
    await click(".pausecard .btn", "Pause herd");
    await until("the reason box", async () => js<boolean>("!!document.querySelector('.pausecard input')"));
    await js(`(() => { const i = document.querySelector('.pausecard input'); const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set; set.call(i, 'check pause'); i.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await click(".pausecard .btn", "Pause now");
    await until("herd paused, with the reason on the banner and in Settings", async () => (await pageRpc("board.get", {})).result.paused && /herd is paused\.[\s\S]*Reason: check pause/.test(await text(".banner.b-paused")) && /Reason: check pause/.test(await text(".pausecard")));
    pass("Pause herd with a reason files policy.pause; the paused banner and Settings say the reason (policy.show pause_reason)");
    await shoot("settings-paused");
    await click(".banner.b-paused .btn", "Resume");
    await until("the resume confirm", async () => /Resume herd\? It approves nothing/.test(await text(".banner.b-paused")));
    await click(".banner.b-paused .btn.pri", "Resume");
    await until("herd running again, no banner", async () => !(await pageRpc("board.get", {})).result.paused && js<boolean>("!document.querySelector('.banner.b-paused')"));
    pass("the banner's Resume asks first (it approves nothing), then files policy.resume; the banner goes");

    // 6. A level row's decide() trace; the levels do not change from the board.
    const levels = (await pageRpc("policy.show", {})).result.levels;
    const pipButtons = await js<number>("document.querySelectorAll('.lv .pips button, .lv .pips [onclick]').length");
    if (pipButtons) fail("the level pips are buttons");
    await js("(() => { for (const p of document.querySelectorAll('.lv .pips i')) p.click(); return true; })()");
    await click(".lv .k", "session.close");
    await until("session.close's trace", async () => /compiled[\s\S]*profile[\s\S]*pause[\s\S]*Result: click/.test(await text(".lv.open .trace")));
    const after = (await pageRpc("policy.show", {})).result.levels;
    if (JSON.stringify(after) !== JSON.stringify(levels)) fail("levels changed from the board");
    const scale = await text(".levels .scale");
    if (!/off\s+watch\s+hint\s+click\s+auto/.test(scale)) fail("scale: " + scale);
    const capRow = await js<string>("[...document.querySelectorAll('.lv')].map(r => r.querySelector('.d').textContent).find(t => /cap:/.test(t)) || ''");
    pass(`the five-step scale (${scale.replace(/\s+/g, " ")}) shows each kind's level now; clicking the pips changes nothing; session.close opens its decide() trace${capRow ? `; a cap shows on its row ("${capRow}")` : ""}`);
    await shoot("settings-autopilot");

    // 6b. The away window (grant.create, grant.revoke). The sample data has one open: End now
    // on the card revokes it; then start one from the form, the frame's banner shows it, and
    // the banner's End now ends it.
    await until("the sample's away window on the card", async () => js<boolean>("!!document.getElementById('away-end')") && /Away until/.test(await text(".b-away")));
    await click("#away-end", "End now");
    await until("the away form", async () => js<boolean>("!!document.getElementById('away-start') && !document.querySelector('.b-away')"));
    await js("(() => { const i = document.getElementById('away-until'); const d = new Date(Date.now() + 2 * 3600000); const v = String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0'); const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set; set.call(i, v); i.dispatchEvent(new Event('input', { bubbles: true })); return true; })()");
    await click("#away-start", "Start away window");
    await until("the away banner", async () => /Away until/.test(await text(".b-away")));
    await until("the grant in Autopilot", async () => js<boolean>("!!document.querySelector('#away-card .grant') && !!document.getElementById('away-end')"));
    const awayGrants = (await pageRpc("policy.show", {})).result.grants.filter((g: any) => g.origin === "away");
    if (awayGrants.length !== 1 || awayGrants[0].level !== "auto") fail("the away window's grant: " + JSON.stringify(awayGrants));
    await shoot("settings-away");
    await click("#away-end-banner", "End now");
    await until("the away banner gone", async () => !(await js<boolean>("!!document.querySelector('.b-away')")));
    await until("the away form back", async () => js<boolean>("!!document.getElementById('away-start')"));
    if ((await pageRpc("policy.show", {})).result.grants.some((g: any) => g.origin === "away")) fail("the away grant is still live after End now");
    pass("an away window starts from Autopilot (grant.create, level auto), the frame's banner says until when, and End now revokes it (grant.revoke)");

    // 6c. The switchboard (lane.switch, lane.skip): each row lists its lane's items and what
    // each position raises; docs dark from its row, and the banner says so; the Night preset,
    // then Today turns every lane Lit; Night again, and the banner's All lit now turns them
    // all Lit. Skip next skips the docs schedule's next opening, and Lit, skip next skips the
    // one after before it turns docs Lit. The mock's infra lane has no dark table, so its Dark
    // is greyed out, and says sandbox = false, so its row says so.
    await until("the Lanes card", async () => js<boolean>("!!document.querySelector('#lanes-card [data-lane=\"docs\"]')"));
    await until("the docs lane's items and what it raises", async () => /docs-refresh\//.test(await text('#lanes-card [data-lane="docs"] .laneitems')) && /Dark raises .+ to auto/.test(await text('#lanes-card [data-lane="docs"] .raises')));
    await click("#skip-docs", "Skip next");
    await until("the skipped opening", async () => /is skipped/.test(await text('#lanes-card [data-lane="docs"] .schedule')));
    if (!(await js<boolean>("document.querySelector('#lanes-card [data-lane=\"infra\"] button[role=radio]:last-child').disabled"))) fail("infra's Dark is not greyed out");
    if (!/sandbox off/.test(await text('#lanes-card [data-lane="infra"] .nosandbox')) || (await js<boolean>("!!document.querySelector('#lanes-card [data-lane=\"docs\"] .nosandbox')"))) fail("sandbox off is not on infra's row alone");
    await click('#lanes-card [data-lane="docs"] button', "Dark");
    await until("docs dark", async () => js<boolean>("document.querySelector('#lanes-card [data-lane=\"docs\"]').dataset.light === 'dark'"));
    const docs = (await pageRpc("policy.show", {})).result.lanes.find((l: any) => l.name === "docs");
    if (docs.light !== "dark" || !docs.until) fail("docs after Dark: " + JSON.stringify(docs));
    await until("the lanes banner", async () => /Lane docs is dark until/.test(await text(".banner.b-lanes")));
    await shoot("settings-lanes");
    // Lit, skip next: the skip first, then Lit, so the opening can't come between the two.
    const mark = (await pageRpc("events.read", { since: "head", limit: 1 })).result.next;
    await click("#litskip-docs", "Lit, skip next");
    await until("docs lit again", async () => js<boolean>("document.querySelector('#lanes-card [data-lane=\"docs\"]').dataset.light === 'lit'"));
    const sent = (await pageRpc("events.read", { since: mark, kinds: ["cmd.decided"], limit: 1000 })).result.events.map((e: any) => e.payload.kind).filter((k: string) => k.startsWith("lane."));
    if (sent.join(", ") !== "lane.skip, lane.switch") fail("Lit, skip next sent " + sent.join(", ") + ": the skip goes first");
    await click("#preset-night", "Night");
    await until("the Night preset", async () => js<boolean>("document.querySelector('#lanes-card [data-lane=\"infra\"]').dataset.light === 'dim'"));
    const night = (await pageRpc("policy.show", {})).result.lanes.map((l: any) => l.name + " " + l.light).join(", ");
    if (night !== "docs dark, infra dim") fail("after Night: " + night);
    await click("#preset-today", "Today");
    await until("every lane lit", async () => js<boolean>("[...document.querySelectorAll('#lanes-card .lanerow')].every(r => r.dataset.light === 'lit')"));
    if ((await pageRpc("policy.show", {})).result.grants.some((g: any) => g.origin === "lane")) fail("a lane switch is still live after Today");
    await until("no lanes banner", async () => js<boolean>("!document.querySelector('.banner.b-lanes')"));
    await click("#preset-night", "Night");
    await until("the banner for two lanes", async () => /2 lanes aren't Lit/.test(await text(".banner.b-lanes")));
    await click("#all-lit-now", "All lit now");
    await until("every lane lit from the banner", async () => js<boolean>("!document.querySelector('.banner.b-lanes') && [...document.querySelectorAll('#lanes-card .lanerow')].every(r => r.dataset.light === 'lit')"));
    if ((await pageRpc("policy.show", {})).result.grants.some((g: any) => g.origin === "lane")) fail("a lane switch is still live after All lit now");
    pass("the switchboard lists each lane's items and what each position raises, sets a lane dark (lane.switch), applies the Night preset, and Today turns every lane Lit; Skip next skips the schedule's next opening (lane.skip), and Lit, skip next skips it before it turns the lane Lit; while a lane isn't Lit a banner says so, and All lit now turns them all Lit; a light with no table is greyed out, and a lane that starts without its sandbox says sandbox off");

    // 6d. Editing the profile from Settings: a level's select asks herd first (profile.set with
    // check) and shows the change waits for approval; Save writes it, and the ack waits right
    // there with Approve; Approve installs it. The lane tables, [merge] and the switches read
    // the same file. Profile files: a copy herd would not load is shown with its line, and
    // nothing is written.
    await until("the level selects", async () => js<boolean>("document.querySelectorAll('.lv .lvset select').length > 10"));
    await until("the lane tables", async () => js<boolean>("!!document.querySelector('#lane-tables [data-lane=\"docs\"] .ltable') && !!document.querySelector('#merge-card [data-merge=\"queue\"]')"));
    const pick = (label: string, value: string) => js<boolean>(`(() => { const s = document.querySelector('select[aria-label=${JSON.stringify(JSON.stringify(label)).slice(1, -1)}]'); if (!s) return false; Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set.call(s, ${JSON.stringify(value)}); s.dispatchEvent(new Event('change', { bubbles: true })); return true; })()`);
    await until("the nudge.continue select", () => pick("Level of nudge.continue in policy.toml", "auto"));
    await until("herd's dry run of the raise", async () => /Waits for your approval/.test(await text("#profile-draft")) && /waits for approval/.test(await text("#profile-draft .pchanges")));
    if ((await pageRpc("policy.show", {})).result.levels["nudge.continue"] === "auto") fail("a dry run changed the level");
    await shoot("settings-profile-draft");
    await click("#profile-save", "Save");
    await until("the change waits with Approve", async () => /waits for your approval/.test(await text("#profile-waits")));
    if ((await pageRpc("policy.show", {})).result.levels["nudge.continue"] === "auto") fail("a saved loosening applied before the approve");
    await shoot("settings-profile-waits");
    await click("#profile-waits .btn", "Approve");
    await click("#profile-waits .btn", "Yes, approve");
    await until("nudge.continue at auto once approved", async () => (await pageRpc("policy.show", {})).result.levels["nudge.continue"] === "auto");
    pass("a level's select shows herd's dry run (waits for approval) before anything is written; Save writes policy.toml and the ack waits right there; Approve installs it");
    await click(".set nav button", "Profile files");
    await until("the editor with policy.toml", async () => js<boolean>("!!document.querySelector('.peditor textarea') && /\\[levels\\]/.test(document.querySelector('.peditor textarea').value)"));
    const polHash = (await pageRpc("profile.read", { file: "policy.toml" })).result.hash;
    await js(`(() => { const t = document.querySelector('.peditor textarea'); Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(t, t.value + '\\n[levels]\\n"nudge.ci" = \\n'); t.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await click("#profile-check", "Check");
    await until("the problem with its line", async () => /Line \d+/.test(await text(".pfiles .callout.bad")));
    if ((await pageRpc("profile.read", { file: "policy.toml" })).result.hash !== polHash) fail("a check wrote policy.toml");
    await shoot("settings-profile-files");
    await click(".pbar .btn", "Revert");
    pass("Profile files: the editor holds policy.toml; Check shows a copy herd would not load with its line, and nothing is written");

    // 7. Settings › Repositories: hide one, the frame says so, show it again.
    await click(".set nav button", "Repositories");
    await until("the repositories", async () => js<boolean>("document.querySelectorAll('.repo .tog').length > 1"));
    await click('.repo .tog[aria-label="Hide acme/shop-api"]');
    await until("acme/shop-api hidden by herdd", async () => (await pageRpc("settings.get", {})).result.hidden.includes("acme/shop-api") && js<boolean>("!!document.querySelector('.repo .tog[aria-label=\"Show acme/shop-api\"]') && [...document.querySelectorAll('.nav a')].some(a => a.firstChild.textContent === 'Settings' && a.querySelector('sup') && a.querySelector('sup').textContent === '1')"));
    await shoot("settings-repos");
    await click('.repo .tog[aria-label="Show acme/shop-api"]');
    await until("every repository shown again", async () => (await pageRpc("settings.get", {})).result.hidden.length === 0);
    await click(".rgh .btn", "Hide all");
    await until("an owner's repositories hidden", async () => (await pageRpc("settings.get", {})).result.hidden.length > 1);
    await click(".rgh .btn", "Show all");
    await until("shown again", async () => (await pageRpc("settings.get", {})).result.hidden.length === 0);
    pass("a repository's switch hides it on this computer (settings.set hidden) and the frame's Settings link counts it; Show all and Hide all per owner");

    // 8. Settings › Floor and panes: grouping kept by herdd; a saved view deleted.
    await pageRpc("settings.set", { floor: { group: null, sort: null, layout: null, order: [], pins: [], views: [{ name: "Waiting", q: "", chip: "need", group: "none", sort: "need", layout: "tiles" }] } });
    await send("Page.reload");
    await until("Settings after a reload", async () => js<boolean>("!!document.querySelector('.set nav')"));
    await click(".set nav button", "Floor and panes");
    await until("the saved view listed", async () => /Waiting/.test(await text(".setbody")));
    await js("(() => { const s = document.querySelector('select[aria-label=\"Grouping\"]'); const set = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set; set.call(s, 'plan'); s.dispatchEvent(new Event('change', { bubbles: true })); return true; })()");
    await until("the grouping kept by herdd", async () => (await pageRpc("settings.get", {})).result.floor.group === "plan");
    await shoot("settings-floor");
    await click(".repo.view .btn", "Delete");
    await until("the view deleted", async () => (await pageRpc("settings.get", {})).result.floor.views.length === 0);
    await js("(() => { const s = document.querySelector('select[aria-label=\"Grouping\"]'); const set = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set; set.call(s, 'tab'); s.dispatchEvent(new Event('change', { bubbles: true })); return true; })()");
    await until("the grouping back", async () => (await pageRpc("settings.get", {})).result.floor.group === "tab");
    pass("Floor and panes sets the Floor's grouping in herdd's settings and deletes a saved view");

    // 9. ⌘K: jump to a session (it opens in the Floor's panel), then Open pane on it.
    await key("k", "KeyK", 75, 2);
    await until("the command bar open", async () => js<boolean>("!!document.querySelector('dialog.cmd[open]') && document.activeElement === document.querySelector('dialog.cmd input')"));
    await shoot("cmdk-open", true);
    await typeText("example-c");
    await until("example-c first", async () => js<boolean>("(() => { const s = document.querySelector('dialog.cmd .i.sel .lb'); return !!s && s.firstChild.textContent === 'example-c'; })()"));
    await key("Enter", "Enter", 13);
    await until("the Floor with example-c in the panel", async () => js<boolean>("location.hash === '#floor' && !document.querySelector('dialog.cmd[open]') && document.querySelector('.panel h2') && document.querySelector('.panel h2').textContent === 'example-c'"));
    pass("Ctrl+K opens the command bar; typing a session's name and Enter jumps to the Floor with it in the panel");
    await key("k", "KeyK", 75, 2);
    await until("the command bar again", async () => js<boolean>("!!document.querySelector('dialog.cmd[open]') && document.activeElement === document.querySelector('dialog.cmd input')"));
    await typeText("open example-c pane");
    await until("Open example-c's pane first", async () => js<boolean>("(() => { const s = document.querySelector('dialog.cmd .i.sel .lb'); return !!s && /^Open example-c's pane/.test(s.textContent); })()"));
    await shoot("cmdk-action", true);
    await key("Enter", "Enter", 13);
    const focus = await until("pane.focus for example-c", async () => {
      const c = (await pageRpc("cmd.list", { session: "s_01JFA0Q8Z6T0V9W4K3M7N5PEX3", kinds: ["pane.focus"], limit: 5 })).result.commands[0];
      return c && c.status === "done" ? c : null;
    });
    pass(`the command bar runs Open pane on the session: pane.focus ${focus.status}`);
    // Reply from the bar: the text is typed in the bar itself.
    await key("k", "KeyK", 75, 2);
    await until("the bar for a reply", async () => js<boolean>("!!document.querySelector('dialog.cmd[open]') && document.activeElement === document.querySelector('dialog.cmd input')"));
    await typeText("reply example-c");
    await until("Reply to example-c… first", async () => js<boolean>("(() => { const s = document.querySelector('dialog.cmd .i.sel .lb'); return !!s && /^Reply to example-c/.test(s.textContent); })()"));
    await key("Enter", "Enter", 13);
    await until("the reply box, empty", async () => /Write to example-c/.test(await text("dialog.cmd .cmdstep")) && js<boolean>("document.querySelector('dialog.cmd input').value === ''"));
    await typeText("Rebase first, please.");
    await key("Enter", "Enter", 13);
    const bar = await until("pane.reply from the bar", async () => {
      const c = (await pageRpc("cmd.list", { session: "s_01JFA0Q8Z6T0V9W4K3M7N5PEX3", kinds: ["pane.reply"], limit: 5 })).result.commands[0];
      return c && c.params.text === "Rebase first, please." ? c : null;
    });
    await until("the bar closed", async () => js<boolean>("!document.querySelector('dialog.cmd[open]')"));
    pass(`Reply from the bar asks for the text in the bar and files pane.reply (${bar.status})`);
    // Pause from the bar asks why; Esc goes back, then closes.
    await key("k", "KeyK", 75, 2);
    await until("the bar", async () => js<boolean>("!!document.querySelector('dialog.cmd[open]') && document.activeElement === document.querySelector('dialog.cmd input')"));
    await typeText("pause herd");
    await until("Pause herd…", async () => js<boolean>("(() => { const s = document.querySelector('dialog.cmd .i.sel .lb'); return !!s && /^Pause herd/.test(s.textContent); })()"));
    await key("Enter", "Enter", 13);
    await until("the reason step", async () => /Why pause/.test(await text("dialog.cmd .cmdstep")));
    await key("Escape", "Escape", 27);
    await until("back to the list", async () => js<boolean>("!!document.querySelector('dialog.cmd[open] .cmdlist')"));
    await key("Escape", "Escape", 27);
    await until("closed", async () => js<boolean>("!document.querySelector('dialog.cmd[open]')"));
    if ((await pageRpc("board.get", {})).result.paused) fail("Esc paused herd");
    pass("Pause herd from the bar asks for a reason first; Esc steps back, then closes, and nothing was sent");
    // `/` is the page's own search.
    await js("(() => { document.activeElement && document.activeElement.blur(); return true; })()");
    await key("/", "Slash", 191);
    await until("`/` focuses the Floor's filter", async () => js<boolean>("document.activeElement === document.querySelector('main input.search')"));
    pass("`/` stays the page search (the Floor's filter box)");

    // 10. The herdr-lost banner.
    await dev("/dev/herdr/lost");
    await until("the herdr-lost banner", async () => /herdr lost\.[\s\S]*Nothing is typed/.test(await text(".banner.b-lost")) && js<boolean>("!!document.querySelector('.status .pulse.bad')"));
    await shoot("herdr-lost");
    await dev("/dev/herdr/connected");
    await until("herdr back, no banner", async () => js<boolean>("!document.querySelector('.banner.b-lost')"), 15000);
    pass("herdr lost shows its banner and a red live dot; it goes when herdr is back");

    // 11. Review backpressure: at its number a banner says starts in dim and dark lanes wait,
    // and lists what waits for the owner.
    await dev("/dev/backpressure/2");
    await until("the backpressure banner", async () => /2 wait for your review\.[\s\S]*dim and dark lanes/.test(await text(".banner.b-backpressure")));
    await js("(() => { document.querySelector('.banner.b-backpressure details').open = true; return true; })()");
    await until("the queue in the banner", async () => /checkout\/1c[\s\S]*acme\/shop-api#415[\s\S]*release-train\/5/.test(await text(".banner.b-backpressure")));
    await shoot("backpressure");
    await dev("/dev/backpressure/off");
    await until("no backpressure banner", async () => js<boolean>("!document.querySelector('.banner.b-backpressure')"));
    pass("at the [backpressure] number a banner lists what waits for review; it goes with the table");

    // 12. A lane over its budget: a banner says new work there waits until midnight, and its
    // Costs button opens Activity's Costs tab with the lanes, roles, models and what herd
    // could not count.
    await dev("/dev/budget/over");
    await until("the budget banner", async () => /Lane docs is over its budget\.[\s\S]*\$5\.20 of \$5\.00[\s\S]*waits for you until midnight/.test(await text(".banner.b-budget")));
    await click(".banner.b-budget a", "Costs");
    await until("the Costs tab", async () => js<boolean>("location.hash === '#activity' && !!document.querySelector('#cost-lanes')"));
    await until("the lanes and their budgets", async () => /docs[\s\S]*\$5\.20 of \$5\.00: new work waits until midnight[\s\S]*infra[\s\S]*no budget/.test(await text("#cost-lanes")));
    await until("a model with no price", async () => /example-local[\s\S]*no price/.test(await text("#cost-models")));
    await until("a session not counted", async () => /w-cursor[\s\S]*unsupported[\s\S]*herd reads no transcript of cursor/.test(await text("#cost-uncounted")));
    await until("herd's own calls beside the roles", async () => /judge \(herd's own\)[\s\S]*\$0\.12 and 1 call of unknown cost[\s\S]*supervisor \(herd's own\) · budget/.test(await text("#cost-roles")));
    await until("the total and where each item is held next", async () => /spent today, of a \$20\.00 total budget/.test(await text(".tally")) && /checkout\/1c[\s\S]*held: lift it on its panel[\s\S]*checkout\/2a[\s\S]*holds at \$10\.00/.test(await text("#cost-items")));
    await shoot("costs");
    await dev("/dev/budget/ok");
    await until("no budget banner", async () => js<boolean>("!document.querySelector('.banner.b-budget')"));
    pass("a lane over its budget shows a banner; Costs lists lanes, roles with herd's own calls, the total, items' budgets, models and what is not counted");

    const v = await js<string[]>("window.__v || []");
    if (v.length) fail("CSP violations: " + v.join("; "));
    if (pageErrors.length) fail("page errors: " + pageErrors.join("; "));
    pass("no CSP violation and no page error");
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
