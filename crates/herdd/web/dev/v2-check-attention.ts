// Drives board v2's Home, Activity, the profile changes review and command detail on the dev
// server (scenario "inbox") in headless Chrome over the DevTools protocol, under herdd's real
// headers, and saves screenshots. No herd, no herdr, no Rust.
//
//   bun crates/herdd/web/dev/v2-check-attention.ts [shots-dir]   (default target/dev-shots-v2-attention)
//
// Steps: sign in at /auth, where board v2 spends the code and lands on Home (/#home); Home
// shows the four Inbox kinds (approvals, left for you, suggestions, replies), the sentence,
// the merge runway and the plans, and the nav's Home count is the Inbox's; j moves between
// rows; herd's notice that lane docs meets the bar has the button that sets the light it
// earned; an inline reply keeps its draft on the Floor's panel and back, then is sent; an
// approval from the Inbox; Mark seen; the profile changes review (diffs, opened marks, Edit
// with the owner's diff, the confirm of Approve with my changes, Approve all behind its
// confirm); a command's detail with its decide() trace, also from the Floor panel's commands,
// where the panel shows the judge's latest answer;
// Activity's Stories, Events and Commands, with Load older to the pruned gap. It fails on a
// CSP violation, a page error or a page that scrolls sideways, at 1440 and 390 px, dark and
// light.

import { mkdirSync, writeFileSync, existsSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { startDevServer } from "./server.ts";
import { findChrome, chromeArgs, chromeHelp } from "./chrome.ts";

const ROOT = resolve(import.meta.dir, "../../../..");
const SHOTS = resolve(process.argv[2] || join(ROOT, "target/dev-shots-v2-attention"));
const CHROME = findChrome();
const log = (...a: unknown[]) => console.log("[v2-attention]", ...a);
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
/** Types into a React text box (the native setter, then an input event). */
async function type(sel: string, value: string) {
  const ok = await js<boolean>(`(() => { const ta = document.querySelector(${JSON.stringify(sel)}); if (!ta) return false; const proto = ta.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; Object.getOwnPropertyDescriptor(proto, 'value').set.call(ta, ${JSON.stringify(value)}); ta.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
  if (!ok) fail("no text box " + sel);
}
const go = (hash: string) => js(`(() => { location.hash = ${JSON.stringify(hash)}; return true; })()`);
const row = (kind: string, title: string) => `[...document.querySelectorAll('.ib.k-${kind}')].find(r => r.querySelector('h4').textContent.includes(${JSON.stringify(title)}))`;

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
      if (await js<boolean>("document.documentElement.scrollWidth > window.innerWidth + 1")) {
        const wide = await js<string>("[...document.querySelectorAll('body *')].filter(e => e.getBoundingClientRect().right > window.innerWidth + 1).slice(0, 5).map(e => e.tagName + '.' + e.className).join(', ')");
        fail(`${name} at ${w} (${scheme}): the page scrolls sideways (${wide})`);
      }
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
  rmSync(SHOTS, { recursive: true, force: true });
  mkdirSync(SHOTS, { recursive: true });
  let port = Number(process.env.HERD_DEV_PORT || 4861);
  for (;;) { try { const p = Bun.serve({ port, hostname: "127.0.0.1", fetch: () => new Response("") }); p.stop(true); break; } catch { port++; } }
  if (port === 4848 || port === 4849) fail("ports 4848 and 4849 belong to an installed herd");
  const d = startDevServer({ port, scenario: "inbox", tickMs: 0, actMs: 300, quiet: true });
  const B = d.base;
  log("dev server at", B);
  const prof = join(ROOT, "target/dev-check-v2-attention-chrome");
  rmSync(prof, { recursive: true, force: true });
  const chromeLog = join(ROOT, "target/dev-check-v2-attention-chrome.log");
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
    const cmds = async () => (await pageRpc("cmd.list", { limit: 200 })).result.commands as any[];

    // 1. Sign in at /auth: board v2 spends the code and lands on Home at /#home, live.
    await send("Page.navigate", { url: d.signIn });
    await until("Home with the Inbox at /#home", async () => js<boolean>("location.pathname === '/' && location.hash === '#home' && !!sessionStorage.getItem('herd.web') && document.querySelectorAll('#inbox .ib').length > 5 && !!document.querySelector('.pulse') && !document.querySelector('.pulse.off')"));

    // 2. The four kinds, in order, their chips, the nav count, the sentence, runway and plans.
    const home = await until("the four kinds with their counts", async () => {
      const h = await js<any>(`(() => {
        const rows = [...document.querySelectorAll('#inbox .ib')];
        const kinds = rows.map(r => [...r.classList].find(c => c.startsWith('k-')).slice(2));
        const chips = Object.fromEntries([...document.querySelectorAll('#ibf .chip')].map(c => [c.firstChild.textContent, Number(c.querySelector('b').textContent)]));
        const nav = document.querySelector('.nav a[href="#home"] sup');
        return { kinds, chips, nav: nav ? Number(nav.textContent) : null, brief: document.querySelector('.brief').textContent, runway: document.querySelectorAll('#runway .mini').length, plans: document.querySelectorAll('#miniplans .mini').length, fyi: document.querySelector('#inbox .fyi summary').textContent };
      })()`);
      return h.kinds.includes("reply") && h.kinds.includes("approve") && h.kinds.includes("left") && h.kinds.includes("suggest") ? h : null;
    });
    const order = ["approve", "left", "suggest", "reply"];
    const seen = home.kinds.filter((k: string, i: number) => k !== home.kinds[i - 1]);
    if (JSON.stringify(seen) !== JSON.stringify(order)) fail("the kinds are not in order: " + seen.join(", "));
    if (home.nav !== home.kinds.length || home.chips.All !== home.kinds.length) fail("the nav count and the All chip are not the Inbox's rows: " + JSON.stringify(home));
    for (const [k, label] of [["approve", "Approvals"], ["left", "Left for you"], ["suggest", "Suggestions"], ["reply", "Replies"]]) if (home.chips[label] !== home.kinds.filter((x: string) => x === k).length) fail(`the ${label} chip: ` + JSON.stringify(home.chips));
    if (home.chips.Replies !== 2) fail("two agents replied in the inbox scenario: " + JSON.stringify(home.chips));
    if (!/blocked/.test(home.brief) || !/wait/.test(home.brief)) fail("the sentence: " + home.brief);
    if (home.runway < 3 || home.plans < 3) fail(`runway ${home.runway} rows, plans ${home.plans} rows`);
    // Two of the five are cards of herd's supervisor, which the sample has on call, and one is
    // herd's notice that lane docs meets the bar.
    if (!/5 notices/.test(home.fyi)) fail("For your information: " + home.fyi);
    // Home's stamp shows the supervisor's meter, and its act card shows the command with Copy:
    // herd never runs it.
    const sup = await js<any>(`(() => { const a = document.querySelector('#home-supervisor'); const li = document.querySelector('#inbox .fyi li[data-supervisor="act"]'); const code = li && li.querySelector('code'); return { line: a ? a.textContent : null, cmd: code ? code.textContent : null, copy: !!(li && [...li.querySelectorAll('.btn')].some(b => b.textContent === 'Copy')) }; })()`);
    if (!/supervisor on call: 2 wakes/.test(sup.line || "") || sup.cmd !== "herd spawn docs-refresh/4" || !sup.copy) fail("the supervisor on Home: " + JSON.stringify(sup));
    pass(`Home shows "${sup.line}", and the supervisor's act card shows ${sup.cmd} with Copy`);
    const fonts = await js<string[]>("document.fonts.ready.then(() => [...document.fonts].filter(f => f.status === 'loaded').map(f => f.family.replace(/\"/g, '')))");
    for (const f of ["Geist", "Geist Mono", "Instrument Serif"]) if (!fonts.includes(f)) fail(`font ${f} did not load: ${fonts.join(", ")}`);
    pass(`Home: ${home.kinds.length} Inbox rows in the order approvals, left for you, suggestions, replies (${JSON.stringify(home.chips)}); the nav's Home count is ${home.nav}; "${home.brief.trim()}"; runway ${home.runway} PRs, ${home.plans} plans, ${home.fyi}`);
    // A Replied row says what the agent last wrote (pane.peek).
    await until("example-b's last words on its Replied row", async () => js<boolean>(`(() => { const r = ${row("reply", "example-b")}; return !!r && /split the long test file/.test(r.innerText); })()`));
    // A filter chip shows one kind; j moves the focus.
    await click("#ibf .chip", "Replies");
    await until("only replies", async () => js<boolean>("[...document.querySelectorAll('#inbox .ib')].every(r => r.classList.contains('k-reply')) && document.querySelectorAll('#inbox .ib').length === 2"));
    await click("#ibf .chip", "All");
    await js("(() => { document.activeElement && document.activeElement.blur(); document.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true })); return true; })()");
    await until("j focuses the first row", async () => js<boolean>("document.querySelector('#inbox .ib.on') === document.querySelector('#inbox .ib')"));
    pass("a Replied row shows the agent's last line (pane.peek); the Replies chip shows only replies; j moves the focus to the first row");
    await shoot("home");

    // 2b. herd's notice that lane docs meets the bar has the owner's button for the light it
    // earned. Its click files lane.switch as the owner, and the button goes once docs is that
    // dark. All lit now in the banner then turns docs Lit again, so the later steps read the
    // sample's levels.
    await js("(() => { document.querySelector('#inbox .fyi').open = true; return true; })()");
    const promote = await until("the promote button on the lane's notice", async () => js<any>(`(() => { const b = document.querySelector('#inbox .fyi #promote-docs'); return b && !b.disabled ? { label: b.textContent, title: b.title, notice: b.closest('li').innerText } : null; })()`));
    if (!/^Set docs Dark until \d\d:00$/.test(promote.label) || !/herd lane docs dark --until \d\d:00/.test(promote.title) || !/Lane docs has earned a darker light/.test(promote.notice)) fail("the promote button: " + JSON.stringify(promote));
    // The button and the row's Mark seen each have their own place.
    const apart = await js<boolean>(`(() => { const li = document.querySelector('#promote-docs').closest('li'); const [a, b] = [li.querySelector('#promote-docs'), [...li.querySelectorAll('.btn')].find(x => x.textContent === 'Mark seen')].map(e => e.getBoundingClientRect()); return a.right <= b.left || b.right <= a.left || a.bottom <= b.top || b.bottom <= a.top; })()`);
    if (!apart) fail("the promote button covers the notice's Mark seen");
    await shoot("home-promote");
    await click("#promote-docs", "Set docs Dark");
    const sw = await until("the owner's lane.switch", async () => (await cmds()).find(c => c.kind === "lane.switch" && c.params.lights.docs === "dark" && c.status === "done"));
    if (sw.actor.kind !== "owner" || !sw.params.expires_at) fail("the promote's lane.switch: " + JSON.stringify(sw));
    await until("docs dark, and the button gone", async () => (await pageRpc("policy.show", {})).result.lanes.find((l: any) => l.name === "docs").light === "dark" && js<boolean>("!document.querySelector('#promote-docs')"));
    await click("#all-lit-now", "All lit now");
    await until("docs Lit again, and the button back", async () => js<boolean>("!document.querySelector('.banner.b-lanes') && !!document.querySelector('#promote-docs')"));
    pass(`herd's notice that lane docs meets the bar has "${promote.label}": it filed lane.switch as the owner with an end, docs went dark and the button went; All lit now brought it back`);

    // 3. An inline reply keeps its draft across screens (the Floor's panel shares it).
    await js(`(() => { const r = ${row("reply", "example-b")}; [...r.querySelectorAll('.acts .btn')].find(b => b.textContent === 'Reply').click(); return true; })()`);
    await until("the reply box", async () => js<boolean>(`!!(${row("reply", "example-b")}).querySelector('textarea')`));
    await js(`(() => { const ta = (${row("reply", "example-b")}).querySelector('textarea'); Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(ta, 'Split it in a new item, please.'); ta.dispatchEvent(new Event('input', { bubbles: true })); return true; })()`);
    await shoot("home-reply");
    await go("floor");
    await until("the Floor", async () => js<boolean>("document.querySelectorAll('.floor .tile').length > 5"));
    await click(".tile", "example-b");
    await until("the panel shows the draft typed on Home", async () => js<boolean>("document.querySelector('.panel textarea') && document.querySelector('.panel textarea').value === 'Split it in a new item, please.'"));
    await go("home");
    await until("Home shows the draft again", async () => js<boolean>(`(() => { const r = ${row("reply", "example-b")}; const ta = r && r.querySelector('textarea'); return !!ta && ta.value === 'Split it in a new item, please.'; })()`));
    await js(`(() => { const r = ${row("reply", "example-b")}; [...r.querySelectorAll('.btn')].find(b => b.textContent === 'Send reply').click(); return true; })()`);
    const reply = await until("the reply command", async () => (await cmds()).find(c => c.kind === "pane.reply" && c.params.text === "Split it in a new item, please."));
    await until("the draft cleared", async () => js<boolean>(`(() => { const r = ${row("reply", "example-b")}; return !r || !r.querySelector('textarea') || r.querySelector('textarea').value === ''; })()`));
    pass(`a reply typed inline on a Replied row shows in the Floor panel's box and back on Home; Send reply filed pane.reply (${reply.status}) and cleared the draft`);

    // 4. Approve from the Inbox: dependency-check's close.
    const close = (await cmds()).find(c => c.kind === "session.close" && c.status === "suggested");
    await js(`(() => { const r = ${row("approve", "Close")}; [...r.querySelectorAll('.btn')].find(b => b.textContent === 'Approve close').click(); return true; })()`);
    await until("the close approved", async () => { const c = (await pageRpc("cmd.get", { id: close.id })).result.command; return c.status !== "suggested" ? c : null; });
    await until("its row gone", async () => js<boolean>(`!(${row("approve", "Close")})`));
    pass(`Approve close on an Approval row ran cmd.approve (${close.id}) and the row left the Inbox`);

    // 5. Mark seen on the unknown outcome herd left (the owner's inbox cursor).
    const before = await js<number>("document.querySelectorAll('#inbox .ib').length");
    await js(`(() => { const r = ${row("left", "Unknown outcome")}; [...r.querySelectorAll('.btn')].find(b => b.textContent === 'Mark seen').click(); return true; })()`);
    await until("the unknown row gone", async () => js<boolean>(`!(${row("left", "Unknown outcome")})`));
    const b2 = (await pageRpc("board.get", {})).result;
    if (b2.sections.needs_you.some((r: any) => r.why === "unknown")) fail("board.get still has the unknown row");
    pass(`Mark seen on the unknown outcome moved the inbox cursor (events.ack): board.get dropped the row; ${before} rows before`);

    // 6. The profile changes review: from the Approval row's Review.
    const ack = (await cmds()).find(c => c.kind === "ack" && c.status === "suggested");
    await js(`(() => { const r = ${row("approve", "Profile changes")}; [...r.querySelectorAll('.btn')].find(b => b.textContent === 'Review').click(); return true; })()`);
    await until("the review with diffs", async () => js<boolean>("document.querySelectorAll('.ackv .file').length === 3 && document.querySelectorAll('.ackv .diff .d-add').length > 0"));
    if ((await js<string>("location.hash")) !== "#cmd/" + ack.id) fail("Review did not open #cmd/" + ack.id);
    await click(".ackv .file", "templates/nudges/ci.txt");
    await until("the second file's diff, both opened", async () => js<boolean>("document.querySelectorAll('.ackv .file .seen').length === 2 && /Read the failing check logs/.test(document.querySelector('.ackv .diff').innerText)"));
    const prog = await js<string>("document.querySelector('.ackv .ackprog').getAttribute('aria-valuenow')");
    if (prog !== "2") fail("the opened count: " + prog);
    pass("Review opens the profile changes review (#cmd/<ack>): 3 files with what each loosens, the diff of each, opened marks and the progress (2 of 3)");
    await shoot("review");
    // Edit policy.toml: the owner's diff as they type, and the confirm lists the edited file.
    await click(".ackv .file", "policy.toml");
    await click(".ackv .fhead .btn", "Edit");
    await until("the edit box", async () => js<boolean>("!!document.querySelector('.ackedit textarea')"));
    const orig = await js<string>("document.querySelector('.ackedit textarea').value");
    await type(".ackedit textarea", orig.replace('"nudge.ci"         = "auto"', '"nudge.ci"         = "click"'));
    await until("the owner's diff", async () => js<boolean>("[...document.querySelectorAll('.ackedit .diff .d-add')].some(l => /click/.test(l.textContent))"));
    // A copy herd would not load is refused with its line, and nothing is approved.
    await type(".ackedit textarea", orig.replace('"nudge.ci"         = "auto"', '"nudge.ci"         = "click'));
    await click(".ackbox .btn", "Approve with my changes");
    await until("the confirm listing policy.toml", async () => /Approve with your changes to 1 file\?[\s\S]*policy\.toml/.test(await text(".ackbox")));
    await shoot("review-edit-confirm");
    await click(".ackbox .btn", "Yes, approve with my changes");
    await until("the refusal next to the file", async () => js<boolean>("/needs a fix/.test(document.querySelector('.ackv .file[aria-current=\"true\"]').innerText) && /herd did not accept this version/.test(document.querySelector('.ackedit .callout').innerText) && /Line \\d+/.test(document.querySelector('.ackedit .callout').innerText)"));
    if ((await pageRpc("cmd.get", { id: ack.id })).result.command.status !== "suggested") fail("a refused edit approved the ack");
    await shoot("review-edit-refused");
    await click(".ackbox .btn", "Cancel edits");
    await until("edits cancelled", async () => js<boolean>("!document.querySelector('.ackedit') && !!document.querySelector('.ackbox .btn.you')"));
    // Approve all behind its confirm.
    await click(".ackbox .btn", "Approve all files");
    await until("the Approve all confirm", async () => /Approve all 3 files\?/.test(await text(".ackbox")));
    await shoot("review-confirm");
    await click(".ackbox .btn", "Yes, approve all");
    await until("the ack approved", async () => (await pageRpc("cmd.get", { id: ack.id })).result.command.status === "done");
    await until("the review says approved", async () => /Approved\. herd now runs on these files/.test(await text(".ackbox")));
    pass("Edit shows the owner's diff as they type; Approve with my changes confirms with the edited file listed; a copy that does not parse is refused with its line next to the file and the ack stays open; Cancel edits drops it; Approve all files asks first, then approves the ack (done)");

    // 7. A command's detail with decide()'s trace: from Activity's Commands and from the Floor panel.
    const failed = (await cmds()).find(c => c.status === "failed");
    await go("cmd/" + failed.id);
    await until("the command detail with its trace", async () => js<boolean>("!!document.querySelector('.cmdv .facts') && document.querySelectorAll('.cmdv .trace li').length >= 3"));
    const det = await text(".cmdv");
    if (!/session\.start/.test(det) || !/no room/.test(det) || !/failed/.test(det) || !/This command has ended/.test(det)) fail("command detail: " + det.slice(0, 400));
    if (!/How herd decided this command/.test(det)) fail("the command's own trace: " + det.slice(0, 600));
    pass("command detail shows what it does, level, status, who asked, why, expiry, result and the decide() trace stored with the command (cmd.get)");
    await shoot("command");
    await go("floor");
    await click(".tile", "checkout-r1");
    // The judge answered about checkout-r1 (sessions.list's `judged`): its panel says so.
    const judged = await until("the judge's line on checkout-r1's panel", async () => { const t = await text(".panel .judged"); return /^herd's judge said continue \d+ min ago: The retry tests are half written/.test(t) ? t : null; });
    pass(`the Floor panel shows the judge's latest answer: "${judged}"`);
    await until("the panel's commands", async () => js<boolean>("document.querySelectorAll('.panel .scmds .cl').length > 0"));
    await js("(() => { document.querySelector('.panel .scmds .cl').click(); return true; })()");
    await until("a command detail from the panel", async () => js<boolean>("location.hash.startsWith('#cmd/') && !!document.querySelector('.cmdv .facts')"));
    pass("the Floor panel lists the session's commands, and each opens its command detail");

    // 8. Activity: Stories (default) with the tally, Events with Load older to the pruned gap, Commands.
    await go("activity");
    await until("stories", async () => js<boolean>("document.querySelectorAll('#stories .story').length > 5 && document.querySelectorAll('.tally div').length === 4"));
    const st = await js<any>("({ n: document.querySelectorAll('#stories .story').length, ask: document.querySelectorAll('#stories .story.ask').length, chain: document.querySelectorAll('#stories .chain .lk').length, tally: [...document.querySelectorAll('.tally b')].map(b => b.textContent) })");
    if (!st.ask || st.chain < st.n) fail("stories: " + JSON.stringify(st));
    await shoot("activity-stories");
    await click(".seg button", "Events");
    await until("events", async () => js<boolean>("document.querySelectorAll('#events .ev').length >= 150"));
    const ev1 = await js<number>("document.querySelectorAll('#events .ev').length");
    await shoot("activity-events");
    // Load older on Stories: the window steps back past the oldest kept, so it reads from "0".
    await click(".seg button", "Stories");
    await click(".older .btn", "Load older");
    await until("older stories, read from the oldest kept", async () => js<boolean>(`document.querySelectorAll('#stories .story').length > ${st.n} && /pruned/.test(document.querySelector('.older').innerText) && /No older events/.test(document.querySelector('.older .btn').innerText)`));
    const st2 = await js<number>("document.querySelectorAll('#stories .story').length");
    await click(".seg button", "Events");
    await until("the events of the whole window", async () => js<boolean>(`document.querySelectorAll('#events .ev').length > ${ev1} && /pruned/.test(document.querySelector('.older').innerText) && document.querySelector('.older .btn').disabled`));
    const ev2 = await js<number>("document.querySelectorAll('#events .ev').length");
    await click(".seg button", "Commands");
    await until("commands", async () => js<boolean>("document.querySelectorAll('#commands a.cr').length >= 12"));
    await click(".chip", "failed");
    await until("the failed chip", async () => js<boolean>("document.querySelectorAll('#commands a.cr').length === 1"));
    await click(".chip", "failed");
    await shoot("activity-commands");
    pass(`Activity: ${st.n} stories (${st.ask} waiting on you) with their chains and the tally ${JSON.stringify(st.tally)}; Load older on Stories hit the pruned gap and read from the oldest kept (${st.n} → ${st2} stories); Events ${ev1} → ${ev2} with "No older events"; Commands with status chips (cmd.list has no cursor: it shows the newest 200)`);

    const v = await js<string[]>("window.__v || []");
    if (v.length) fail("CSP violations: " + v.join("; "));
    if (pageErrors.length) fail("page errors: " + pageErrors.join("; "));
    const storage = await js<any>("({ keys: Object.keys(sessionStorage) })");
    if (storage.keys.some((k: string) => k !== "herd.web")) fail("browser storage: " + JSON.stringify(storage));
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
