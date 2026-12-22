// Drives board v2's Floor (/v2#floor) on the dev server in headless Chrome over the DevTools
// protocol, under herdd's real headers (the dev server reads them from web.rs), and saves
// screenshots. No herd, no herdr, no Rust.
//
//   bun crates/herdd/web/dev/v2-check.ts [shots-dir]     (default target/dev-shots-v2)
//
// HERD_DEV_PORT sets the first port tried (default 4860; the next free one is used).
//
// Steps: /, /auth and /v2 under the same headers and nothing at /v1; a used code at /auth
// leaves the address bar and shows the wall; sign in at /auth (board v2 spends the code and
// lands on /#home); /v2 in the same tab, the Floor live with tiles,
// mini maps, position lines and the fonts; the panel with the last words; Rows and Map with
// the 2 × 2 and one-beside-two tabs; a swap and a move by drag and drop and a resize by
// dragging a divider, each one herdr command whose result the Map then shows; a reply; a
// take over with the live view of the pane (a hostile frame stays text, real keys reach the
// pane) and a hand back with a note; the
// preferences and a saved view kept across a reload (herdd's settings, no browser storage);
// the sign-in wall. It fails on a CSP violation, a page error or a
// page that scrolls sideways, at 1440 and 390 px, dark and light.

import { mkdirSync, writeFileSync, existsSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { startDevServer } from "./server.ts";
import { findChrome, chromeArgs, chromeHelp } from "./chrome.ts";

const ROOT = resolve(import.meta.dir, "../../../..");
const SHOTS = resolve(process.argv[2] || join(ROOT, "target/dev-shots-v2"));
const CHROME = findChrome();
const log = (...a: unknown[]) => console.log("[v2]", ...a);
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

/** Drags the element `from` onto `to` at (fx, fy) of its box with the page's own drag events. */
async function dragDrop(from: string, to: string, fx: number, fy: number) {
  const ok = await js<boolean>(`(() => {
    const a = document.querySelector(${JSON.stringify(from)}), b = document.querySelector(${JSON.stringify(to)});
    if (!a || !b) return false;
    const dt = new DataTransfer();
    const r = b.getBoundingClientRect();
    const at = { clientX: r.left + r.width * ${fx}, clientY: r.top + r.height * ${fy} };
    a.dispatchEvent(new DragEvent('dragstart', { bubbles: true, cancelable: true, dataTransfer: dt }));
    b.dispatchEvent(new DragEvent('dragenter', { bubbles: true, cancelable: true, dataTransfer: dt, ...at }));
    b.dispatchEvent(new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: dt, ...at }));
    b.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt, ...at }));
    a.dispatchEvent(new DragEvent('dragend', { bubbles: true, cancelable: true, dataTransfer: dt }));
    return true;
  })()`);
  if (!ok) fail(`no element to drag from ${from} or onto ${to}`);
}

/** A real mouse drag (pressed, moved, released) from the centre of `sel` to (x, y) of `box`. */
async function mouseDrag(sel: string, box: string, fx: number, fy: number) {
  const p = await js<any>(`(() => { const a = document.querySelector(${JSON.stringify(sel)}), b = document.querySelector(${JSON.stringify(box)}); if (!a || !b) return null; a.scrollIntoView({block:'center'}); const r = a.getBoundingClientRect(), q = b.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2, tx: q.left + q.width * ${fx}, ty: q.top + q.height * ${fy} }; })()`);
  if (!p) fail(`no divider ${sel} in ${box}`);
  await send("Input.dispatchMouseEvent", { type: "mouseMoved", x: p.x, y: p.y });
  await send("Input.dispatchMouseEvent", { type: "mousePressed", x: p.x, y: p.y, button: "left", clickCount: 1 });
  for (let i = 1; i <= 6; i++) await send("Input.dispatchMouseEvent", { type: "mouseMoved", x: p.x + ((p.tx - p.x) * i) / 6, y: p.y + ((p.ty - p.y) * i) / 6, button: "left", buttons: 1 });
  await send("Input.dispatchMouseEvent", { type: "mouseReleased", x: p.tx, y: p.ty, button: "left", clickCount: 1 });
}

async function main() {
  if (!CHROME) fail("no Chrome found: set CHROME to a Chrome or Chromium binary");
  mkdirSync(SHOTS, { recursive: true });
  let port = Number(process.env.HERD_DEV_PORT || 4860);
  if (port === 4848 || port === 4849) fail("ports 4848 and 4849 belong to an installed herd");
  for (;;) { try { const p = Bun.serve({ port, hostname: "127.0.0.1", fetch: () => new Response("") }); p.stop(true); break; } catch { port++; } }
  const d = startDevServer({ port, scenario: "default", tickMs: 0, actMs: 300, quiet: true });
  const B = d.base;
  log("dev server at", B);
  const prof = join(ROOT, "target/dev-check-v2-chrome");
  rmSync(prof, { recursive: true, force: true });
  const chromeLog = join(ROOT, "target/dev-check-v2-chrome.log");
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
    const paneAt = async (pane: string) => {
      const l = (await pageRpc("layout.get", {})).result;
      for (const w of l.workspaces) for (const t of w.tabs) { const p = t.panes.find((x: any) => x.pane === pane); if (p) return { tab: t.id, x: p.x, y: p.y, w: p.w, h: p.h, splits: t.splits.length }; }
      return null;
    };

    // 1. Headers: board v2's page at /, /auth and /v2, its bundle, stylesheet and fonts carry
    // herdd's CSP; the three pages the same headers. The old board's /v1 is gone.
    const pageHeads: string[] = [];
    for (const p of ["/", "/auth", "/v2", "/v2.js", "/v2.css", "/v2-geist.woff2"]) {
      const r = await fetch(B + p);
      const csp = r.headers.get("content-security-policy") || "";
      if (r.status !== 200 || !csp.includes("script-src 'self'") || !csp.includes("require-trusted-types-for 'script'") || !csp.includes("font-src 'self'")) fail(`${p}: ${r.status} ${csp}`);
      const body = await r.text();
      if (["/", "/auth", "/v2"].includes(p) && !body.includes('src="/v2.js"')) fail(`${p} is not board v2's page`);
      if (p.length <= 5) pageHeads.push(JSON.stringify([...r.headers].filter(([k]) => !["etag", "date", "content-length"].includes(k)).sort()));
    }
    if (new Set(pageHeads).size !== 1) fail("the pages' headers differ: " + pageHeads.join("\n"));
    for (const p of ["/v1", "/app.js"]) if ((await fetch(B + p)).status !== 404) fail(`${p} is still served`);
    pass("board v2 at /, /auth and /v2 under the same headers, nothing at /v1; /v2.js, /v2.css and the fonts with herdd's CSP");

    // 2. A code herdd refuses: it leaves the address bar at once and the wall says why.
    await send("Page.navigate", { url: B + "/auth#code=dead" });
    await until("the wall for a used link", async () => /already used or has expired/.test(await text("main")));
    const deadAt = await js<string>("location.pathname + location.hash");
    if (deadAt !== "/#home" || (await js<boolean>("!!sessionStorage.getItem('herd.web')"))) fail("after a refused code: " + deadAt);
    await shoot("sign-in-refused");
    pass("a refused code at /auth leaves the address bar (now /#home) and the wall says the link was already used or has expired");

    // 3. Sign in: board v2 spends the code at /auth and lands on Home at /#home, live.
    await send("Page.navigate", { url: d.signIn });
    await until("Home at /#home, signed in and live", async () => js<boolean>("location.pathname === '/' && location.hash === '#home' && !!sessionStorage.getItem('herd.web') && !!document.querySelector('nav.nav a[aria-current=page][href=\"#home\"]') && !!document.querySelector('.pulse') && !document.querySelector('.pulse.off')"));
    if (/code=/.test(await js<string>("location.href"))) fail("the code is still in the address bar");
    await shoot("signed-in-home");
    pass("sign-in at /auth: board v2 takes the code out of the address bar, spends it and lands on Home at /#home, live");

    // 4. The live dot's menu has no Old board link any more.
    await click("button.live");
    if (await js<boolean>("!!document.querySelector('.statusmenu a.oldboard') || !!document.querySelector('a[href^=\"/v1\"]')")) fail("a link to the old board is left");
    await click("button.live");
    pass("no link to the old board is left in the live dot's menu or anywhere on the page");

    // 5. /v2 (stage 1's address) in the same tab: the Floor, live.
    await send("Page.navigate", { url: B + "/v2#floor" });
    await until("the v2 Floor, live, with tiles", async () => js<boolean>("document.querySelectorAll('.floor .tile').length > 5 && !!document.querySelector('.pulse') && !document.querySelector('.pulse.off')"));
    pass("/v2 in the same tab still shows the Floor live");

    // 6. Grouped by workspace › tab: mini maps with shells, position lines, the Examples tabs.
    const floor = await js<any>(`(() => {
      const ws = [...document.querySelectorAll('section.ws > h3')].map(h => h.firstChild.textContent);
      const tile = [...document.querySelectorAll('.tile')].find(t => t.querySelector('.nm b').textContent === 'example-a');
      const two = [...document.querySelectorAll('.fg')].find(f => f.querySelector('header .t').textContent === '2 × 2');
      return { ws, where: tile && tile.querySelector('.where').textContent, mini: two && two.querySelectorAll('header .mm i').length, shells: two && two.querySelectorAll('header .mm i.sh').length };
    })()`);
    if (!floor.ws.includes("Examples") || !floor.ws.includes("Work")) fail("workspaces: " + JSON.stringify(floor));
    if (floor.where !== "Pane 1 of 4 · top left · 100×25") fail("example-a's position line: " + floor.where);
    if (floor.mini !== 4 || floor.shells !== 1) fail("the 2 × 2 tab's mini map: " + JSON.stringify(floor));
    pass(`workspace sections hold tab groups; the 2 × 2 tab's mini map draws 4 panes (1 plain shell); example-a says "${floor.where}"`);
    await shoot("floor-tiles");

    // 7. The panel: title, position, state sentence, last words, artifacts.
    await click(".tile", "example-a");
    await until("example-a's panel with its last words", async () => /Running the integration tests/.test(await text(".panel .talk")));
    const panel = await js<any>("({ h: document.querySelector('.panel h2').textContent, geo: document.querySelector('.panel .geo').textContent, st: document.querySelector('.panel .state').textContent })");
    if (panel.h !== "example-a" || !/Pane 1 of 4 · top left · 100×25/.test(panel.geo) || !/^Working/.test(panel.st)) fail("panel: " + JSON.stringify(panel));
    // The state sentence is in the serif: all three fonts are in use now, from herdd.
    const fonts = await js<string[]>("document.fonts.ready.then(() => [...document.fonts].filter(f => f.status === 'loaded').map(f => f.family.replace(/\"/g, '')))");
    for (const f of ["Geist", "Geist Mono", "Instrument Serif"]) if (!fonts.includes(f)) fail(`font ${f} did not load: ${fonts.join(", ")}`);
    await click(".tile", "scratch");
    await until("a foreign agent's panel says why herd does not read it", async () => /herd did not start this agent, so it never reads its pane/.test(await text(".panel .talk")));
    const off = await js<any>("({ reply: document.querySelector('.panel .acts .btn.pri').disabled, why: document.querySelector('.panel .acts .btn.pri').title, open: document.querySelector('.panel .acts button:nth-child(2)').disabled })");
    if (!off.reply || !/only types into panes it started/.test(off.why) || off.open) fail("foreign panel buttons: " + JSON.stringify(off));
    pass(`fonts loaded from herdd: ${fonts.join(", ")}`);
    pass("the panel shows the title, position line, state sentence and last words (pane.peek); for an agent herd did not start it says why there are none, Reply is off with the reason, Open pane is on");
    // On a phone the panel sits below every tile: a tap brings it into view.
    await send("Emulation.setDeviceMetricsOverride", { width: 390, height: 860, deviceScaleFactor: 2, mobile: true });
    await js("(() => { window.scrollTo(0, 0); return true; })()");
    await js("(() => { [...document.querySelectorAll('.tile')].find(e => e.textContent.includes('example-a')).click(); return true; })()");
    await until("the panel in view on a phone after a tap", async () => js<boolean>("(() => { const r = document.querySelector('.panel').getBoundingClientRect(); return document.querySelector('.panel h2').textContent === 'example-a' && r.top < window.innerHeight && r.bottom > 0; })()"));
    // The nav scrolls sideways on a phone: the screen shown stays in sight, Settings too.
    const navShows = (h: string) => js<boolean>(`(() => { const a = document.querySelector('nav.nav a[aria-current=page]'); if (!a || a.getAttribute('href') !== ${JSON.stringify(h)}) return false; const r = a.getBoundingClientRect(), n = a.parentElement.getBoundingClientRect(); return r.left >= n.left - 1 && r.right <= n.right + 1; })()`);
    await js("(() => { location.hash = 'settings'; return true; })()");
    await until("Settings in sight in the phone's nav", () => navShows("#settings"));
    await js("(() => { location.hash = 'floor'; return true; })()");
    await until("the Floor in sight in the phone's nav again", () => navShows("#floor"));
    await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });
    pass("on a phone a tapped tile's panel scrolls into view, and the nav keeps the screen shown in sight");

    // 8. A reply typed and sent from the panel; the draft survives leaving the screen.
    await click(".tile", "example-b");
    await js(`(() => { const ta = document.querySelector('.panel textarea'); const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set; set.call(ta, 'Rebase on main, then push.'); ta.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await js("(() => { location.hash = 'prs'; return true; })()");
    await until("the PRs screen", async () => js<boolean>("!!document.querySelector('.wk-prs')"));
    await js("(() => { location.hash = 'floor'; return true; })()");
    await until("the draft kept", async () => js<boolean>("document.querySelector('.panel textarea') && document.querySelector('.panel textarea').value === 'Rebase on main, then push.'"));
    await click(".panel .acts .btn.pri", "Send reply");
    const reply = await until("the reply command", async () => {
      const c = (await pageRpc("cmd.list", { session: "s_01JFA0Q8Z6T0V9W4K3M7N5PEX2", kinds: ["pane.reply"], limit: 5 })).result.commands[0];
      return c && c.params.text === "Rebase on main, then push." ? c : null;
    });
    pass(`the reply draft survived leaving the Floor for the PRs screen; Send reply filed pane.reply (${reply.status})`);

    // 8b. Take over: the owner holds example-b and its live view opens over the page, herdr's
    // picture of the pane drawn as text; markup and escape sequences in a frame change nothing
    // on the page; Type here sends real key presses to the pane; Hand back, with a note, ends
    // the keyboard and the hold.
    const EXB = "s_01JFA0Q8Z6T0V9W4K3M7N5PEX2";
    const label = () => js<string>("(document.querySelector('.panel .talk b') || {}).textContent || ''");
    const says = () => text(".livesheet .says");
    const termText = () => js<string>("(document.querySelector('.livesheet .term') || {}).innerText || ''");
    await click(".panel .acts .btn", "Take over");
    await until("example-b held, its live view open", async () => /^Held by you/.test(await text(".panel .guard.held")) && (await label()) === "Watching live" && /You hold it/.test(await says()));
    const heldPanel = await js<any>("({ pri: document.querySelector('.panel .acts .btn.pri').textContent, note: document.querySelector('.panel textarea').placeholder, nudge: document.querySelector('.panel .acts button[aria-expanded]').disabled, take: [...document.querySelectorAll('.panel .acts .btn')].some(b => b.textContent === 'Take over') })");
    if (heldPanel.pri !== "Hand back" || !/^A note for example-b/.test(heldPanel.note) || !heldPanel.nudge || heldPanel.take) fail("held panel: " + JSON.stringify(heldPanel));
    await until("herdr's picture in the view", async () => /❯/.test(await termText()));
    const grid = await js<any>("(() => { const t = document.querySelector('.livesheet .term'); return { rows: t.querySelectorAll(':scope > .tl').length, cols: getComputedStyle(t).getPropertyValue('--cols').trim() }; })()");
    if (grid.rows !== 25 || grid.cols !== "100") fail("the view's grid: " + JSON.stringify(grid));
    // A hostile frame: markup, a title, a link, a clipboard write, a device string, huge
    // parameters. The page gets text and nothing else.
    const title = await js<string>("document.title");
    const hostile = "\x1b[3;1H<img src=x onerror=\"window.__pwned=1\"><script>window.__pwned=2</script>\x1b]0;pwned\x07\x1b]8;;javascript:window.__pwned=3\x07click\x1b]8;;\x07\x1b]52;c;cHduZWQ=\x07\x1bP+q544e\x1b\\\x1b[4;1H<b>bold?</b>\x1b[99999;99999H\x1b[999999999@";
    const sent = await (await fetch(`${B}/dev/term/${EXB}`, { method: "POST", body: hostile })).text();
    if (!/^1 views/.test(sent)) fail("the hostile frame reached no view: " + sent);
    await until("the hostile frame drawn as text", async () => (await termText()).includes('<img src=x onerror="window.__pwned=1"><script>window.__pwned=2</script>click'));
    const drawn = await js<any>(`(() => { const t = document.querySelector('.livesheet .term'); return {
      pwned: window.__pwned === undefined ? null : window.__pwned, title: document.title,
      foreign: [...t.querySelectorAll('*')].filter(e => !(e.tagName === 'DIV' && e.className === 'tl') && e.tagName !== 'SPAN').map(e => e.tagName),
      inner: [...t.querySelectorAll('span')].filter(e => e.children.length).length,
      anywhere: document.querySelectorAll('img[src=x], a[href^=javascript], script:not([src])').length,
      bold: t.innerText.includes('<b>bold?</b>') }; })()`);
    if (drawn.pwned !== null || drawn.title !== title || drawn.foreign.length || drawn.inner || drawn.anywhere || !drawn.bold) fail("a frame changed the page: " + JSON.stringify(drawn));
    await shoot("floor-live");
    // Type here: real key presses go to the pane, Enter sends the line.
    await click(".livesheet .btn", "Type here");
    await until("the keyboard", async () => js<boolean>("document.querySelector('.livesheet').classList.contains('typing') && document.activeElement === document.querySelector('.livesheet .term')"));
    for (const ch of "ls") await send("Input.dispatchKeyEvent", { type: "keyDown", key: ch, code: "Key" + ch.toUpperCase(), text: ch });
    await send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
    await until("the typed line on the pane", async () => /❯ ls/.test(await termText()));
    // `/` and Cmd-K belong to the pane while the view has the keyboard, not to the page.
    await send("Input.dispatchKeyEvent", { type: "keyDown", key: "k", code: "KeyK", modifiers: 2 });
    if (await js<boolean>("!!document.querySelector('dialog[open]')")) fail("Ctrl-K in the terminal opened the command bar");
    await click(".livesheet .btn", "Let go");
    await until("read-only again", async () => js<boolean>("!document.querySelector('.livesheet').classList.contains('typing')") && /You hold it/.test(await says()));
    // Close and open again; then Hand back from the view with the panel's note.
    await click(".livesheet .btn", "Close");
    await until("the last words again", async () => (await label()) === "Its last words" && js<boolean>("!document.querySelector('.livesheet')"));
    await click(".panel .talk .watch", "Watch live");
    await until("live again", async () => (await label()) === "Watching live" && /❯ ls/.test(await termText()));
    await click(".livesheet .btn", "Type here");
    await until("the keyboard again", async () => js<boolean>("document.querySelector('.livesheet').classList.contains('typing')"));
    await js(`(() => { const ta = document.querySelector('.panel textarea'); const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set; set.call(ta, 'I fixed the config. Run the tests again.'); ta.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await click(".livesheet .btn", "Hand back");
    const back = await until("the hand back and its note", async () => {
      const b = (await pageRpc("cmd.list", { session: EXB, kinds: ["session.hand_back"], limit: 5 })).result.commands[0];
      const n = (await pageRpc("cmd.list", { session: EXB, kinds: ["pane.reply"], limit: 5 })).result.commands[0];
      return b && b.status === "done" && n && n.params.text === "I fixed the config. Run the tests again." ? { b, n } : null;
    });
    await until("example-b free again", async () => js<boolean>("!document.querySelector('.panel .guard') && [...document.querySelectorAll('.panel .acts .btn')].some(b => b.textContent === 'Take over') && !document.querySelector('.livesheet') && !document.querySelector('.panel .talk .watching')"));
    pass(`Take over holds example-b and opens its live view: herdr's 100×25 picture as text; a frame of markup, a title, a javascript: link, a clipboard write, a device string and huge parameters changed nothing on the page; Type here sent real keys (ls, Enter) to the pane and kept Ctrl-K from the page; Let go, Close and Watch live work; Hand back from the view filed session.hand_back (${back.b.status}) with the note as pane.reply (${back.n.status}) and closed the view`);

    // 9. Rows, then Map with herdr's split trees.
    await click(".seg button", "Rows");
    await until("rows", async () => js<boolean>("document.querySelectorAll('.floor .row').length > 5"));
    await shoot("floor-rows");
    await click(".seg button", "Map");
    await until("the Map", async () => js<boolean>("document.querySelectorAll('.map').length > 5"));
    const map = await js<any>(`(() => {
      const box = t => [...document.querySelectorAll('.fg')].find(f => f.querySelector('header .t').textContent === t);
      const two = box('2 × 2'), obt = box('one beside two');
      return { two: two && [two.querySelectorAll('.pc').length, two.querySelectorAll('.dv').length], obt: obt && [obt.querySelectorAll('.pc').length, obt.querySelectorAll('.dv').length], rootDir: obt && obt.querySelector('.map > .sp2').className };
    })()`);
    if (JSON.stringify(map.two) !== "[4,3]" || JSON.stringify(map.obt) !== "[3,2]" || !/sx/.test(map.rootDir)) fail("map: " + JSON.stringify(map));
    pass("Map draws the 2 × 2 tab as 4 panes with 3 dividers and one-beside-two as 3 panes with 2, from herdr's splits");
    // A pane whose session has a PR links to it: example-c is safe to close and its PR merged.
    const prl = await until("example-c's PR link on the Map", async () => js<any>(`(() => {
      const p = document.querySelector('.pc[data-pane="w9:p5"]'); const a = p && p.querySelector('a.prl');
      return a && { href: a.getAttribute('href'), target: a.target, rel: a.rel, text: a.textContent, say: p.querySelector('.say').textContent, inButton: !!a.closest('button') };
    })()`));
    if (prl.href !== "https://github.com/acme/shop-api/pull/412" || prl.target !== "_blank" || !/noopener/.test(prl.rel) || !/^Safe to close/.test(prl.say) || prl.inButton) fail("the Map's PR link: " + JSON.stringify(prl));
    pass(`a safe-to-close pane on the Map links to its merged PR (${prl.text.trim()} → ${prl.href}, new tab)`);
    await js("document.querySelector('.pc[data-pane=\"w9:p5\"] a.prl').click()");
    const clicked = await js<any>("({ hash: location.hash, sel: document.querySelector('.panel h2') && document.querySelector('.panel h2').textContent })");
    if (clicked.hash !== "#floor") fail("clicking the PR link changed the board: " + JSON.stringify(clicked));
    await js("document.querySelector('.pc[data-pane=\"w9:p5\"] .say').click()");
    const line = await until("the panel's PR line", async () => js<any>(`(() => { const a = document.querySelector('.panel .prline a'), st = document.querySelector('.panel .prline .prst'); return a && st && { href: a.getAttribute('href'), state: st.textContent }; })()`));
    if (line.href !== "https://github.com/acme/shop-api/pull/412" || line.state !== "merged") fail("the panel's PR line: " + JSON.stringify(line));
    pass("the side panel shows the session's PR as a link, marked merged");
    await shoot("floor-map");

    // 10. Swap two panes of a tab (middle zone), move one into another tab (right edge), resize.
    const ex = "w9";
    const tabs = await js<string[]>("[...document.querySelectorAll('.fg')].filter(f => /^(2 × 2|one beside two)$/.test(f.querySelector('header .t').textContent)).map(f => f.dataset.group)");
    if (tabs.length !== 2) fail("the example tabs: " + tabs.join(", "));
    const [t22, t12] = tabs as [string, string];
    await dragDrop(`.pc[data-pane="${ex}:p1"]`, `.pc[data-pane="${ex}:p3"]`, 0.4, 0.4);
    await until("example-a swapped to the top right", async () => { const p = await paneAt(`${ex}:p1`); return p && p.x === 100 && p.y === 0; });
    await until("the Map shows the swap", async () => js<boolean>(`(() => { const a = document.querySelector('.pc[data-pane="${ex}:p1"]'), b = document.querySelector('.pc[data-pane="${ex}:p3"]'); return a && b && a.getBoundingClientRect().left > b.getBoundingClientRect().left; })()`));
    pass("dropping example-a on the middle of another pane of its tab runs pane.swap; herdr's layout and the Map show it swapped");
    await dragDrop(`.pc[data-pane="${ex}:p7"]`, `.pc[data-pane="${ex}:p4"]`, 0.9, 0.3);
    await until("pane 7 moved beside example-b", async () => { const p = await paneAt(`${ex}:p7`); return p && p.tab === t22 && p.x > 100; });
    const moved = await paneAt(`${ex}:p7`);
    pass(`dropping a pane on the right edge of a pane in another tab runs pane.move --split right: it is in the 2 × 2 tab now at ${moved!.x},${moved!.y} ${moved!.w}×${moved!.h}`);
    const before = await paneAt(`${ex}:p5`);
    await mouseDrag(`.fg[data-group="${t12}"] .map > .sp2 > .dv`, `.fg[data-group="${t12}"] .map > .sp2`, 0.72, 0.5);
    await until("the split resized", async () => { const p = await paneAt(`${ex}:p5`); return p && p.w !== before!.w; });
    const after = await paneAt(`${ex}:p5`);
    pass(`dragging one-beside-two's divider runs pane.resize: example-c ${before!.w} → ${after!.w} cells wide`);
    await shoot("floor-map-changed");

    // 11. My order (a tile dropped on another), a pin, preferences and a saved view are herdd's,
    // so they survive a reload.
    await click(".seg button", "Tiles");
    await until("tiles again", async () => js<boolean>("document.querySelectorAll('.floor .tile').length > 5"));
    await dragDrop('.tile[data-key="s:s_01JFA0Q8Z6T0V9W4K3M7N5PEX2"]', '.tile[data-key="s:s_01JFA0Q8Z6T0V9W4K3M7N5PEX1"]', 0.5, 0.5);
    await until("My order kept by herdd", async () => {
      const f = (await pageRpc("settings.get", {})).result.floor;
      const o: string[] = f.order;
      return f.sort === "mine" && o.indexOf("s:s_01JFA0Q8Z6T0V9W4K3M7N5PEX2") >= 0 && o.indexOf("s:s_01JFA0Q8Z6T0V9W4K3M7N5PEX2") < o.indexOf("s:s_01JFA0Q8Z6T0V9W4K3M7N5PEX1");
    });
    await click(".tile", "example-c");
    await click(".panel .acts .btn", "Pin");
    await until("the pin kept by herdd and shown", async () => (await pageRpc("settings.get", {})).result.floor.pins.includes("s:s_01JFA0Q8Z6T0V9W4K3M7N5PEX3") && js<boolean>("!!document.querySelector('.tile[data-key=\"s:s_01JFA0Q8Z6T0V9W4K3M7N5PEX3\"] .pin')"));
    pass("a tile dropped on another switches the sort to My order and herdd keeps the order; Pin marks the tile and herdd keeps it");
    await js("(() => { const s = [...document.querySelectorAll('.ctl select')][1]; const set = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set; set.call(s, 'name'); s.dispatchEvent(new Event('change', { bubbles: true })); return true; })()");
    await click(".chip", "Needs me");
    await click(".chip.add", "Save this view");
    await js(`(() => { const i = document.querySelector('.saveview input'); const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set; set.call(i, 'Waiting'); i.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await click(".saveview .btn", "Save");
    await until("herdd keeps the view", async () => { const f = (await pageRpc("settings.get", {})).result.floor; return f.views.some((v: any) => v.name === "Waiting" && v.chip === "need") && f.sort === "name"; });
    await send("Page.reload");
    await until("the saved view after a reload", async () => js<boolean>("[...document.querySelectorAll('.chip')].some(c => c.textContent.startsWith('Waiting')) && [...document.querySelectorAll('.ctl select')][1].value === 'name'"));
    const storage = await js<any>("({ local: (() => { try { return localStorage.length; } catch { return -1; } })(), keys: Object.keys(sessionStorage) })");
    if (storage.local > 0 || storage.keys.some((k: string) => k !== "herd.web")) fail("browser storage: " + JSON.stringify(storage));
    pass("sort, layout and a saved view are kept by herdd (settings.get floor) and are back after a reload; nothing in browser storage but the sign-in");
    await shoot("floor-saved-view");

    // 12. The sign-in wall: a tab with no token and no other board tab.
    await js("(() => { sessionStorage.clear(); location.reload(); return true; })()");
    await until("the sign-in wall", async () => /Sign in first/.test(await text("main")) && /herd web open/.test(await text("main")));
    await shoot("sign-in");
    pass("a tab with no sign-in shows the wall that says to run herd web open");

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
