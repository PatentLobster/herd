// The board without herd: serves crates/herdd/web/ straight from disk and answers its API from
// an in-memory mock of herdd (mock.ts). Edits show on reload; there is no build step.
//
//   bun crates/herdd/web/dev/server.ts [--port 4850] [--scenario default] [--host 127.0.0.1]
//                                       [--tick-ms 5000] [--act-ms 900] [--thumbs sample] [--quiet]
//
// It sends the headers herdd sends: the app's Content-Security-Policy and the W1 headers are
// read from crates/herdd/src/web.rs and http.rs at start, so they can never drift or loosen.
// It serves herdd's asset table as herdd does: the board at /, /auth and /v2. Sign-in works as
// with herdd (the board spends the code from /auth#code=... with POST /api/session), except
// that any hex code is accepted; the code "dead" is refused, to show the expired-link wall.
//
// Dev controls (POST, from a terminal): /dev/scenario/<name>, /dev/herdr/lost,
// /dev/herdr/connected, /dev/restart, /dev/signout, /dev/tick, /dev/term/<session> (a frame of
// the body's bytes for its live views), /dev/status/<session>/<status>,
// /dev/shell/<pause|resume>, /dev/shell/clear/<item>, /dev/thumbs/<sample|making|failed>,
// /dev/backpressure/<n|off>, /dev/budget/<over|ok>, /dev/notices, /dev/profile/<file> (an agent
// writes the body to a profile file).
// GET /dev lists them.

import { readFileSync, existsSync, readdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { createHash, randomBytes } from "node:crypto";
import { createMock, SCENARIOS, type Mock } from "./mock.ts";
import { serveContent, SAMPLE_STORE, type Thumbs, type ThumbMode } from "./library.ts";

const WEB = resolve(import.meta.dir, "..");
const SRC = resolve(import.meta.dir, "../../src");

// ------------------------------------------------------------------ herdd's headers, from its source

/** The first string literal of the first `format!(` in `fn name`, with Rust's escapes undone. */
export function rustFormat(src: string, name: string): string {
  const at = src.indexOf(`fn ${name}(`);
  if (at < 0) throw new Error(`no fn ${name}`);
  const f = src.indexOf("format!(", at);
  let p = src.indexOf('"', f) + 1;
  let out = "";
  while (p > 0 && p < src.length && src[p] !== '"') {
    if (src[p] === "\\") {
      const nx = src[p + 1];
      if (nx === "\n") { p += 2; while (/\s/.test(src[p])) p++; continue; }
      out += nx === "n" ? "\n" : nx;
      p += 2;
      continue;
    }
    out += src[p++];
  }
  if (!out) throw new Error(`no format string in fn ${name}`);
  return out;
}

/** A file of crates/herdd/src, or a one-line error that says a full clone is needed. */
function readSource(name: string): string {
  const file = join(SRC, name);
  if (!existsSync(file)) {
    console.error(`[dev] ${file} is missing. The dev server reads herdd's headers from crates/herdd/src and the empty scenario reads profiles/example: run it from a full clone of the repository, not a copy of crates/herdd/web alone.`);
    process.exit(2);
  }
  return readFileSync(file, "utf8");
}

/** The app CSP, the API's W1 policy and the paths herdd's asset table serves. `content` is the
 * content host's origin, which the board may frame; without one, nothing. */
export function herddHeaders(content?: string) {
  const web = readSource("web.rs");
  const http = readSource("http.rs");
  const frame = content || "'none'";
  const appCsp = rustFormat(web, "app_csp").replace("{frame}", frame);
  const w1Csp = rustFormat(http, "w1_headers").replace("{frame}", frame);
  for (const needle of ['"Cross-Origin-Resource-Policy".into(), "same-origin".into()', '"X-Content-Type-Options".into(), "nosniff".into()', '"Referrer-Policy".into(), "no-referrer".into()']) {
    if (!web.includes(needle)) throw new Error(`crates/herdd/src/web.rs no longer has ${needle}: update dev/server.ts to match`);
  }
  const table = web.slice(web.indexOf("pub const ASSETS"), web.indexOf("];", web.indexOf("pub const ASSETS")));
  const paths = [...table.matchAll(/path:\s*"([^"]+)"/g)].map(m => m[1]);
  const files = [...table.matchAll(/include_bytes!\("\.\.\/web\/([^"]+)"\)/g)].map(m => m[1]);
  // A page preview (GET /api/thumb/...): W1 with a sandbox in front of its policy (library.rs).
  const lib = readSource("library.rs");
  const thumbCsp = rustFormat(lib, "thumb_headers").replace("{v}", w1Csp);
  for (const needle of ['"Content-Type".into(), "image/png".into()', '"Cache-Control".into(), "private, max-age=86400".into()', '"Referrer-Policy".into(), "no-referrer".into()']) {
    if (!lib.includes(needle)) throw new Error(`crates/herdd/src/library.rs no longer has ${needle}: update dev/server.ts to match`);
  }
  const w1 = { "Content-Security-Policy": w1Csp, "Cross-Origin-Resource-Policy": "same-origin", "X-Content-Type-Options": "nosniff" };
  return {
    app: { "Content-Security-Policy": appCsp, "Cross-Origin-Resource-Policy": "same-origin", "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer" },
    w1,
    thumb: { ...w1, "Content-Security-Policy": thumbCsp, "Content-Type": "image/png", "Cache-Control": "private, max-age=86400", "Referrer-Policy": "no-referrer" },
    paths, files,
  };
}

const PNG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/** herdd's answer to GET /api/thumb/<category>/<slug> once the cookie was checked: the PNG the
 *  thumbnail worker wrote, with the preview headers, else 404. */
export function thumbAnswer(H: ReturnType<typeof herddHeaders>, thumbs: Thumbs, path: string): Response {
  const file = thumbs.file(path);
  const bytes = file ? readFileSync(file) : null;
  if (!bytes || !PNG.every((b, i) => bytes[i] === b)) return new Response("no picture\n", { status: 404, headers: { ...H.w1, "Content-Type": "text/plain; charset=utf-8" } });
  return new Response(bytes, { status: 200, headers: H.thumb });
}

// ------------------------------------------------------------------ the server

export interface DevOptions { port?: number; host?: string; scenario?: string; tickMs?: number; actMs?: number; quiet?: boolean; store?: string | null; thumbs?: ThumbMode }

const MIME: Record<string, string> = { html: "text/html; charset=utf-8", css: "text/css; charset=utf-8", js: "text/javascript; charset=utf-8", woff2: "font/woff2" };

export function startDevServer(o: DevOptions = {}) {
  // Pages are served on the same port under the host name localhost, as herdd does.
  let port = o.port ?? 4850;
  const contentOrigin = () => `http://localhost:${port}`;
  const store = o.store === undefined ? SAMPLE_STORE : o.store;
  let H = herddHeaders(contentOrigin());
  const log = (...a: unknown[]) => { if (!o.quiet) console.log("[dev]", ...a); };
  let thumbMode: ThumbMode = o.thumbs || "sample";
  const mockOf = (scenario?: string) => createMock({ scenario, tickMs: o.tickMs ?? 5000, actMs: o.actMs, libraryRoot: store, contentOrigin, thumbs: thumbMode });
  let mock: Mock = mockOf(o.scenario);
  // cookie -> write token. Kept by /dev/restart, as herdd keeps sign-ins across a restart;
  // cleared by /dev/signout, as `herd web signout` ends every one.
  const sessions = new Map<string, string>();
  const streams = new Set<() => void>();
  const cookieName = () => `herd_${mock.machine}`;
  const warned = new Set<string>();

  const headers = (base: Record<string, string>, extra: Record<string, string> = {}) => ({ ...extra, ...base });
  const json = (status: number, v: unknown, extra: Record<string, string> = {}) =>
    new Response(JSON.stringify(v), { status, headers: headers(H.w1, { "Content-Type": "application/json", ...extra }) });
  const unauthorized = (status: number, message: string) => json(status, { id: "", error: { code: "unauthorized", message } });
  const text = (status: number, body: string, extra: Record<string, string> = {}) =>
    new Response(body, { status, headers: headers(H.w1, { "Content-Type": "text/plain; charset=utf-8", ...extra }) });

  function cookieOf(req: Request): string | null {
    const name = cookieName();
    for (const part of (req.headers.get("cookie") || "").split(";")) {
      const [k, v] = part.trim().split("=");
      if (k === name && v) return v;
    }
    return null;
  }
  // Same origin as the page asked: the Origin's host is the Host the request came to. herdd
  // also pins both to 127.0.0.1:<port>; the dev server does not, so a forwarded port works.
  const sameOrigin = (req: Request) => {
    const origin = req.headers.get("origin");
    try { return !!origin && new URL(origin).host === req.headers.get("host"); } catch { return false; }
  };

  function asset(req: Request, path: string): Response {
    // herdd's table first (its pages /, /auth and /v2, and the board's fonts in fonts/),
    // then the board's other files by name, with a warning when herdd does not serve them.
    const listed = H.paths.indexOf(path);
    const name = listed >= 0 ? H.files[listed]! : path.slice(1);
    if (listed < 0 && (!/^[a-z0-9_-]+\.(js|css|html)$/.test(name) || name === "index.html" || name === "v2.html")) return text(404, "not found\n");
    const file = join(WEB, name);
    if (!existsSync(file)) return text(404, "not found\n");
    if (!H.paths.includes(path) && !warned.has(path)) {
      warned.add(path);
      console.warn(`[dev] warning: herdd does not serve ${path}. Add it to ASSETS in crates/herdd/src/web.rs, or the board breaks under herd.`);
    }
    const bytes = readFileSync(file);
    const tag = '"' + createHash("sha256").update(bytes).digest("hex") + '"';
    const h = headers(H.app, { "Content-Type": MIME[name.split(".").pop()!], "Cache-Control": "no-cache", ETag: tag });
    const inm = req.headers.get("if-none-match");
    if (inm && inm.split(",").map(s => s.trim()).some(t => t === "*" || t === tag || t === "W/" + tag)) return new Response(null, { status: 304, headers: h });
    if (req.method === "HEAD") return new Response(null, { status: 200, headers: { ...h, "Content-Length": String(bytes.length) } });
    return new Response(bytes, { status: 200, headers: h });
  }

  async function session(req: Request): Promise<Response> {
    const site = req.headers.get("sec-fetch-site");
    if (site && site !== "same-origin") return unauthorized(403, "not a same-origin request");
    if (!sameOrigin(req)) return unauthorized(403, "wrong Origin");
    if (!(req.headers.get("content-type") || "").trim().startsWith("application/json")) return unauthorized(401, "Content-Type must be application/json");
    let code: unknown;
    try { code = (await req.json())?.code; } catch { code = null; }
    if (typeof code !== "string" || !/^[0-9a-f]+$/.test(code)) return unauthorized(401, "no code: run `herd web open`");
    if (code === "dead") return unauthorized(401, "the code is unknown, used or expired: run `herd web open`");
    const cookie = randomBytes(32).toString("hex");
    const token = randomBytes(32).toString("hex");
    sessions.set(cookie, token);
    log("signed in");
    return json(200, mock.session(token), {
      "Set-Cookie": `${cookieName()}=${cookie}; HttpOnly; SameSite=Strict; Path=/`,
      "Cache-Control": "no-store", "Referrer-Policy": "no-referrer",
    });
  }

  function checkApi(req: Request, write: boolean): Response | string {
    const c = cookieOf(req);
    const token = c ? sessions.get(c) : undefined;
    if (!token) return unauthorized(401, "no valid session cookie: run `herd web open`");
    if (write) {
      if (!sameOrigin(req)) return unauthorized(403, "wrong Origin");
      if (!(req.headers.get("content-type") || "").trim().startsWith("application/json")) return unauthorized(401, "Content-Type must be application/json");
      if (req.headers.get("x-herd-token") !== token) return unauthorized(401, "missing or wrong X-Herd-Token");
    }
    return c!;
  }

  async function rpc(req: Request): Promise<Response> {
    let body: any;
    try { body = await req.json(); } catch { return json(200, { id: "", error: { code: "bad_request", message: "the body is not a JSON request object" } }, { "Cache-Control": "no-store" }); }
    const out = mock.rpc(body);
    // The sample log starts at seq 1201, as a long-running herd's does, so the board's first
    // events.read from 200 before the head gets a pruned gap and reads again from the oldest.
    const pruned = out.error?.code === "gap" && out.error?.detail?.reason === "pruned" ? " (expected: the sample log is pruned; the board reads again from the oldest event)" : "";
    log("rpc", body?.method, out.error ? `-> ${out.error.code}${pruned}` : "ok");
    return json(200, out, { "Cache-Control": "no-store" });
  }

  function events(req: Request, url: URL, cookie: string): Response {
    const since = req.headers.get("last-event-id") || url.searchParams.get("since");
    const kinds = (url.searchParams.get("kinds") || "").split(",").filter(Boolean);
    const want = (e: any) => (!kinds.length || kinds.some(k => (k.endsWith(".*") ? e.kind.startsWith(k.slice(0, -1)) : e.kind === k)))
      && ["plan", "item", "session"].every(k => !url.searchParams.get(k) || e.subject[k] === url.searchParams.get(k));
    const enc = new TextEncoder();
    const frame = (e: any) => `id: ${e.cursor}\nevent: ${e.kind}\ndata: ${JSON.stringify(e)}\n\n`;
    let close = () => {};
    const body = new ReadableStream({
      start(ctl) {
        const send = (s: string) => { try { ctl.enqueue(enc.encode(s)); } catch { close(); } };
        // Bun holds the response headers back until the first chunk. Without this comment a
        // quiet log keeps the page "reconnecting" until the first event or keepalive (15 s).
        send(": open\n\n");
        const first = mock.after(since);
        if ("gap" in first) {
          send(`event: gap\ndata: ${JSON.stringify(first.gap)}\n\n`);
          ctl.close();
          return;
        }
        for (const e of first.events) if (want(e)) send(frame(e));
        const unsub = mock.subscribe(e => {
          // The owner's events stop as soon as the web session ends, as in herdd.
          if (!sessions.has(cookie)) return close();
          if (want(e)) send(frame(e));
        });
        const keep = setInterval(() => send(": keepalive\n\n"), 15000);
        close = () => { unsub(); clearInterval(keep); streams.delete(close); try { ctl.close(); } catch { /* closed */ } };
        streams.add(close);
      },
      cancel() { close(); },
    });
    return new Response(body, { status: 200, headers: headers(H.w1, { "Content-Type": "text/event-stream", "Cache-Control": "no-store" }) });
  }

  /** GET /api/term/<session>: a live view's stream, as herdd sends it. */
  function term(session: string, cookie: string): Response {
    const enc = new TextEncoder();
    let close = () => {};
    const body = new ReadableStream({
      start(ctl) {
        let open = true;
        let end = () => {};
        const send = (s: string) => { try { ctl.enqueue(enc.encode(s)); } catch { close(); } };
        close = () => { if (!open) return; open = false; end(); clearInterval(keep); streams.delete(close); try { ctl.close(); } catch { /* closed */ } };
        const keep = setInterval(() => { if (!sessions.has(cookie)) close(); else send(": keepalive\n\n"); }, 15000);
        streams.add(close);
        end = mock.termOpen(session, (kind, data) => {
          if (!open) return;
          send(`event: ${kind}\ndata: ${JSON.stringify(data)}\n\n`);
          if (kind === "closed") close();
        });
      },
      cancel() { close(); },
    });
    return new Response(body, { status: 200, headers: headers(H.w1, { "Content-Type": "text/event-stream", "Cache-Control": "no-store" }) });
  }

  const devCode = () => randomBytes(16).toString("hex");
  async function dev(req: Request, path: string): Promise<Response> {
    if (req.method === "GET" && path === "/dev") {
      return text(200, [
        "Dev controls of the board's dev server (POST each, for example with curl -X POST):",
        ...Object.keys(SCENARIOS).map(s => `  /dev/scenario/${s}   ${SCENARIOS[s]}`),
        "  /dev/herdr/lost      herdr goes away (the 'herdr lost' banner)",
        "  /dev/herdr/connected herdr comes back",
        "  /dev/restart         herdd 'restarts': open streams end, sign-ins are kept (the page reconnects)",
        "  /dev/signout         `herd web signout`: every sign-in ends, a new sign-in URL is printed",
        "  /dev/tick            one status change on the Floor now",
        "  /dev/term/<session>  the request's body, as one frame of herdr's, to the session's open live views",
        "  /dev/status/<session>/<idle|working|done|blocked>   set a session's status (id, name or pane)",
        "  /dev/shell/<pause|resume>   a shell on this machine pauses, or asks to resume (it waits for your approve)",
        "  /dev/shell/clear/<item>     a shell asks to clear an item's forced Lit (it waits, and lists the holds it would lift)",
        "  /dev/thumbs/<sample|making|failed>   the Library's page previews: the sample pictures, made for a moment first, or none (no browser)",
        "  /dev/backpressure/<n|off>   policy.toml's [backpressure] waiting = n, or no table (the review backpressure banner)",
        "  /dev/notices                a review-cap and a thin-issue notice, each with its button",
        "  /dev/budget/<over|ok>       lane docs past its [budget], or under it (the budget banner, Activity > Costs)",
        "  /dev/profile/<file>         an agent writes the request's body to a profile file (a loosening waits for your approve)",
        "",
      ].join("\n"));
    }
    if (req.method !== "POST") return text(405, "method not allowed\n", { Allow: "POST" });
    if (req.headers.get("origin") && !sameOrigin(req)) return text(403, "wrong Origin\n");
    const m = /^\/dev\/scenario\/([a-z-]+)$/.exec(path);
    if (m) {
      if (!SCENARIOS[m[1]]) return text(404, `no scenario ${m[1]}: ${Object.keys(SCENARIOS).join(", ")}\n`);
      mock.stop();
      mock = mockOf(m[1]);
      // Open streams end: the page reconnects, gets a gap (a new epoch) and reads everything again.
      for (const c of [...streams]) c();
      log("scenario", m[1]);
      return text(200, `scenario ${m[1]}\n`);
    }
    if (path === "/dev/herdr/lost" || path === "/dev/herdr/connected") {
      mock.setHerdr(path.endsWith("lost") ? "unreachable" : "connected");
      return text(200, path.slice(5) + "\n");
    }
    if (path === "/dev/restart") {
      for (const c of [...streams]) c();
      log("restarted: open streams ended; sign-ins are kept, so pages reconnect on their own");
      return text(200, "restarted\n");
    }
    if (path === "/dev/signout") {
      sessions.clear();
      for (const c of [...streams]) c();
      const u = `${base}/auth#code=${devCode()}`;
      log("signed out: every sign-in ended. Sign in again at", u);
      return text(200, u + "\n");
    }
    if (path === "/dev/tick") { mock.tick(); return text(200, "tick\n"); }
    const tm = /^\/dev\/term\/([^/]+)$/.exec(path);
    if (tm) { const n = mock.termBytes(decodeURIComponent(tm[1]!), new Uint8Array(await req.arrayBuffer())); return text(200, `${n} views\n`); }
    const bp = /^\/dev\/backpressure\/(off|[1-9][0-9]*)$/.exec(path);
    if (bp) { mock.setBackpressure(bp[1] === "off" ? null : Number(bp[1])); return text(200, `backpressure ${bp[1]}\n`); }
    if (path === "/dev/notices") { mock.parityNotices(); return text(200, "notices raised\n"); }
    const pf = /^\/dev\/profile\/([a-z0-9_./-]+)$/.exec(path);
    if (pf) {
      try { mock.agentWrites(decodeURIComponent(pf[1]!), await req.text()); } catch (e: any) { return text(400, (e?.message ?? String(e)) + "\n"); }
      return text(200, `wrote ${pf[1]}\n`);
    }
    const bu = /^\/dev\/budget\/(over|ok)$/.exec(path);
    if (bu) { mock.setBudget(bu[1] === "over"); return text(200, `budget ${bu[1]}\n`); }
    const th = /^\/dev\/thumbs\/(sample|making|failed)$/.exec(path);
    if (th) { thumbMode = th[1] as ThumbMode; mock.thumbs.setMode(thumbMode); return text(200, `thumbs ${th[1]}\n`); }
    // /dev/shell/clear/<item>: a shell asks to clear every hold of an item's forced Lit.
    const lc = /^\/dev\/shell\/clear\/(.+)$/.exec(path);
    const sh = lc || /^\/dev\/shell\/(pause|resume)$/.exec(path);
    if (sh) {
      const r = lc ? mock.shell("lit.clear", { item: decodeURIComponent(lc[1]!) }) : mock.shell("policy." + sh[1]);
      return r.error ? text(409, r.error.message + "\n") : text(200, `${r.result.command.kind} ${r.result.command.status}\n`);
    }
    const sm = /^\/dev\/status\/([^/]+)\/([a-z]+)$/.exec(path);
    if (sm) return mock.setSessionStatus(decodeURIComponent(sm[1]), sm[2]) ? text(200, `${sm[1]} ${sm[2]}\n`) : text(404, "no live session by that id, name or pane, or not one of idle, working, done, blocked\n");
    return text(404, "not found\n");
  }

  const server = Bun.serve({
    port: o.port ?? 4850,
    hostname: o.host || "127.0.0.1",
    idleTimeout: 0,
    async fetch(req) {
      const url = new URL(req.url);
      const path = url.pathname;
      const m = req.method;
      // The content host: the sample store's pages, nothing of the board.
      if ((req.headers.get("host") || "").toLowerCase() === `localhost:${server.port}`) {
        if (!store) return new Response("not found: no sample store\n", { status: 404, headers: { "Content-Security-Policy": "sandbox; default-src 'none'; frame-ancestors 'none'", "X-Content-Type-Options": "nosniff", "Cache-Control": "no-store" } });
        return serveContent(req, url, store, server.port);
      }
      if (path === "/api/session") return m === "POST" ? session(req) : json(405, { id: "", error: { code: "unauthorized", message: "the write token comes only from POST /api/session with a one-time code: run `herd web open`" } }, { Allow: "POST" });
      if (path === "/api/rpc" && m === "POST") { const c = checkApi(req, true); return typeof c === "string" ? rpc(req) : c; }
      if (path === "/api/events" && m === "GET") { const c = checkApi(req, false); return typeof c === "string" ? events(req, url, c) : c; }
      if (path.startsWith("/api/term/") && m === "GET") { const c = checkApi(req, false); return typeof c === "string" ? term(decodeURIComponent(path.slice("/api/term/".length)), c) : c; }
      if (path.startsWith("/api/thumb/") && m === "GET") { const c = checkApi(req, false); return typeof c === "string" ? thumbAnswer(H, mock.thumbs, path.slice("/api/thumb/".length)) : c; }
      if (path.startsWith("/api/")) return text(404, "not found\n");
      if (path === "/dev" || path.startsWith("/dev/")) return dev(req, path);
      if (m === "GET" || m === "HEAD") return asset(req, path);
      return new Response("method not allowed\n", { status: 405, headers: headers(H.app, { "Content-Type": "text/plain; charset=utf-8", Allow: "GET, HEAD" }) });
    },
  });
  if (server.port !== port) { port = server.port; H = herddHeaders(contentOrigin()); }
  const shown = o.host && o.host !== "127.0.0.1" && o.host !== "0.0.0.0" ? o.host : "127.0.0.1";
  const base = `http://${shown}:${server.port}`;
  const signIn = `${base}/auth#code=${devCode()}`;
  return { server, base, signIn, get mock() { return mock; }, stop() { for (const c of [...streams]) c(); mock.stop(); server.stop(true); } };
}

// ------------------------------------------------------------------ command line

if (import.meta.main) {
  const args = process.argv.slice(2);
  const val = (name: string) => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : undefined; };
  if (args.includes("--help") || args.includes("-h")) {
    console.log(`bun crates/herdd/web/dev/server.ts [--port 4850] [--scenario NAME] [--host 127.0.0.1] [--tick-ms 5000] [--act-ms 900] [--thumbs sample|making|failed] [--quiet]\n\nScenarios:\n${Object.entries(SCENARIOS).map(([k, v]) => `  ${k.padEnd(11)} ${v}`).join("\n")}`);
    process.exit(0);
  }
  const portArg = val("--port") ?? "4850";
  const port = Number(portArg);
  if (!/^\d+$/.test(portArg) || port < 1 || port > 65535) { console.error(`[dev] --port ${portArg}: give a port number from 1 to 65535`); process.exit(2); }
  if (port === 4849 || port === 4848) { console.error(`[dev] port ${port} belongs to an installed herd or artifacts server: pick another`); process.exit(2); }
  for (const name of ["--tick-ms", "--act-ms"]) {
    const v = val(name);
    if (v != null && !/^\d+$/.test(v)) { console.error(`[dev] ${name} ${v}: give a number of milliseconds`); process.exit(2); }
  }
  const thumbs = val("--thumbs") || "sample";
  if (!["sample", "making", "failed"].includes(thumbs)) { console.error(`[dev] --thumbs ${thumbs}: one of sample, making, failed`); process.exit(2); }
  const scenario = val("--scenario") || "default";
  if (!SCENARIOS[scenario]) { console.error(`[dev] no scenario ${scenario}: one of ${Object.keys(SCENARIOS).join(", ")}`); process.exit(2); }
  const d = startDevServer({ port, scenario, host: val("--host"), tickMs: val("--tick-ms") != null ? Number(val("--tick-ms")) : undefined, actMs: val("--act-ms") != null ? Number(val("--act-ms")) : undefined, quiet: args.includes("--quiet"), thumbs: thumbs as ThumbMode });
  const missing = readdirSync(WEB).filter(f => /\.(js|css|html)$/.test(f) && !herddHeaders().files.includes(f));
  console.log(`herd board, dev mode (no herd, no herdr), scenario "${scenario}"`);
  console.log(`Sign in: ${d.signIn} (the board spends the code and lands on ${d.base}/#home)`);
  console.log(`Dev controls: curl ${d.base}/dev`);
  console.log(`Pages of the sample store, as herd serves them: http://localhost:${d.server.port}/a/reviews/widget-review/`);
  if (missing.length) console.warn(`[dev] warning: herdd does not embed ${missing.join(", ")}: add ${missing.length > 1 ? "them" : "it"} to ASSETS in crates/herdd/src/web.rs`);
}
