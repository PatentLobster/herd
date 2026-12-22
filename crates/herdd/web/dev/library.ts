// The Library in dev mode: library.list and library.get over a store folder on disk (by default
// dev/sample-store), and the content host that serves its pages under the host name localhost,
// the way herdd does with the artifacts library.
// The headers are the artifacts crate's; the drift test
// compares them with a recorded real answer (recorded/content.*.json).
//
// The owner's comments live in memory here (herdd keeps them in the store's state folder): one
// waits until no comment has come for quietMs, then counts as sent, as herdd's burst does.
//
// It is looser than herdd in one way only: it adds no reload script to a page.

import { readFileSync, readdirSync, existsSync, lstatSync } from "node:fs";
import { join, resolve } from "node:path";

export const SAMPLE_STORE = resolve(import.meta.dir, "sample-store");
/** Page previews for the sample store's pages, as herdd's thumbnail worker writes them
 *  (`STATE/thumbs/<category>__<slug>.png`, a half-scale 1280 by 800 screenshot). */
export const SAMPLE_THUMBS = resolve(import.meta.dir, "sample-thumbs");

/** The read rule for a category, a slug and every part below them. */
const NAME = /^[A-Za-z0-9_][A-Za-z0-9_.-]{0,254}$/;
const isPart = (p: string) => p.length > 0 && p.length <= 255 && p !== "." && p !== ".." && !p.startsWith(".") && !/[\/\\\x00-\x1f\x7f]/.test(p);

type Json = any;
export interface Artifact { path: string; category: string; slug: string; meta: Json; hasPage: boolean; dir: string }

/** Every artifact of the store, newest first (updated, else created), as Store::list does. */
export function readStore(root: string): Artifact[] {
  const out: Artifact[] = [];
  if (!existsSync(root)) return out;
  for (const cat of readdirSync(root).filter(n => NAME.test(n))) {
    const cdir = join(root, cat);
    if (!lstatSync(cdir).isDirectory()) continue;
    for (const slug of readdirSync(cdir).filter(n => NAME.test(n))) {
      const dir = join(cdir, slug);
      if (!lstatSync(dir).isDirectory() || !existsSync(join(dir, "meta.json"))) continue;
      let meta: Json;
      try { meta = JSON.parse(readFileSync(join(dir, "meta.json"), "utf8")); } catch { continue; }
      const idx = join(dir, "index.html");
      out.push({ path: `${cat}/${slug}`, category: cat, slug, meta, dir, hasPage: existsSync(idx) && lstatSync(idx).isFile() });
    }
  }
  const t = (a: Artifact) => String(a.meta.updated || a.meta.created || "");
  return out.sort((a, b) => t(b).localeCompare(t(a)) || a.path.localeCompare(b.path));
}

const text = (v: Json, k: string) => (v && typeof v[k] === "string" && v[k] ? v[k] : null);
/** A session id herdd hands out: ASCII letters, digits, `-`, `_` and `.` only, else null. */
const safeId = (id: string | null) => (id && /^[A-Za-z0-9._-]+$/.test(id) ? id : null);

const readResume = (a: Artifact) => (existsSync(join(a.dir, "RESUME.md")) ? readFileSync(join(a.dir, "RESUME.md"), "utf8").slice(0, 65536) : null);

/** The first session that published it, with its resume command, as herdd's library.list. */
function firstSession(a: Artifact): Json {
  const main = a.meta.session || null;
  const s = Array.isArray(a.meta.sessions) ? a.meta.sessions[0] : null;
  if (!s && !text(main, "id")) return null;
  const id = text(s || main, "id");
  const harness = (s && text(s, "harness")) ?? text(a.meta, "harness");
  let cwd = text(s || main, "cwd") ?? (text(main, "id") === id ? text(main, "cwd") : null);
  if (!cwd && harness === "claude" && safeId(id)) { const md = readResume(a); cwd = md ? cwdFromResume(md, id ?? "") : null; }
  return { id: safeId(id), harness, herd: s ? text(s, "herd") : null, resume: resumeCommand(harness, id ?? "", cwd) };
}

/** The newest open herd session (starting or live) that made it, as herdd's live_session. */
function liveSession(a: Artifact, sessions: HerdSession[]): Json {
  const open = sessions.filter(s => s.state === "starting" || s.state === "live")
    .sort((x, y) => String(y.created_at || "").localeCompare(String(x.created_at || "")));
  const s = open.find(x => madeBy(a, [x.id, ...(x.harness_session ? [x.harness_session] : [])]));
  return s ? { id: s.id, name: s.name, role: s.role, state: s.state } : null;
}

export type ThumbMode = "sample" | "making" | "failed";
const flat = (path: string) => path.replace("/", "__");

/** The mock's page previews, as herdd's: a page with a picture in `dir` is ready, any other page
 *  failed. In "making" mode a page is "making" for makeMs after it is first listed, so the
 *  board's polling shows; "failed" is a machine with no browser. */
export function createThumbs(dir: string = SAMPLE_THUMBS, mode: ThumbMode = "sample", makeMs = 2500) {
  const asked = new Map<string, number>();
  const t = {
    mode,
    look(a: Artifact): { thumb: string | null; thumb_state: string } {
      if (!a.hasPage) return { thumb: null, thumb_state: "none" };
      if (t.mode === "failed") return { thumb: null, thumb_state: "failed" };
      if (t.mode === "making") {
        if (!asked.has(a.path)) asked.set(a.path, Date.now());
        if (Date.now() - asked.get(a.path)! < makeMs) return { thumb: null, thumb_state: "making" };
      }
      const file = join(dir, flat(a.path) + ".png");
      if (!existsSync(file)) return { thumb: null, thumb_state: "failed" };
      return { thumb: `/api/thumb/${a.path}?v=${Math.floor(lstatSync(file).mtimeMs)}`, thumb_state: "ready" };
    },
    /** The picture of `<category>/<slug>`, or null: a bad name, no picture, not a regular file. */
    file(path: string): string | null {
      const parts = path.split("/");
      if (parts.length !== 2 || !parts.every(x => NAME.test(x))) return null;
      const file = join(dir, flat(path) + ".png");
      return existsSync(file) && lstatSync(file).isFile() ? file : null;
    },
    setMode(m: ThumbMode) { t.mode = m; asked.clear(); },
  };
  return t;
}
export type Thumbs = ReturnType<typeof createThumbs>;

/** Who made the latest version, from meta.json's `versions`, as herdd's `author`. */
function author(a: Artifact): Json {
  const v = Array.isArray(a.meta.versions) ? a.meta.versions[a.meta.versions.length - 1] : null;
  if (!v || typeof v !== "object") return null;
  return { at: text(v, "at"), op: text(v, "op"), harness: text(v, "harness"), session: safeId(text(v, "session")), herd: safeId(text(v, "herd")) };
}

function entry(a: Artifact, origin: string, thumbs: Thumbs, sessions: HerdSession[], comments: Comments): Json {
  return {
    path: a.path, category: a.category, slug: a.slug,
    title: text(a.meta, "title") ?? "", description: text(a.meta, "description") ?? "",
    updated: text(a.meta, "updated") ?? text(a.meta, "created") ?? "", created: text(a.meta, "created") ?? "",
    has_page: a.hasPage, url: a.hasPage ? `${origin}/a/${a.path}/` : null,
    ...thumbs.look(a),
    session: firstSession(a), live_session: liveSession(a, sessions),
    version: Number.isInteger(a.meta.version) ? a.meta.version : 0, author: author(a), comment_count: comments.thread(a.path).length,
  };
}

// ------------------------------------------------------------------ comments

/** herdd's words for why a comment was not sent. */
export const WHY: Record<string, string> = {
  ended: "The session that made this artifact has ended, so herd sent it nothing.",
  no_session: "No session herd started made this artifact, so herd sent it nothing.",
  gone: "The artifact was removed before herd sent the comment.",
};

/** The owner's comments, by artifact. A comment left while the session that made the artifact
 *  is open waits; once none has come for quietMs the whole burst counts as sent to it. */
export function createComments(quietMs = 8000) {
  const by = new Map<string, Json[]>();
  const last = new Map<string, number>();
  let n = 0;
  const settle = (path: string) => {
    const list = by.get(path) || [];
    const at = last.get(path) || 0;
    if (Date.now() - at < quietMs) return;
    const waiting = list.filter(c => c.state === "waiting");
    if (!waiting.length) return;
    const delivery = { at: new Date().toISOString(), sent: true, to: waiting[0].to, command: "c_01M8J0COMMENTS" + String(++n).padStart(10, "0"), why: null };
    for (const c of waiting) { c.state = "sent"; c.delivery = delivery; }
  };
  const view = (c: Json) => ({ id: c.id, at: c.at, author: c.author, text: c.text, delivery: c.delivery, state: c.state, note: c.note });
  return {
    quietMs,
    thread(path: string): Json[] { settle(path); return (by.get(path) || []).map(view); },
    /** Adds one; `to` is the open session that made the artifact, else `why` says why not. */
    add(path: string, text: string, to: string | null, why: string): Json {
      const c: Json = { id: "k" + (Date.now().toString(16) + (++n).toString(16)).slice(-12).padStart(12, "0"), at: new Date().toISOString(), author: "owner", text, to };
      if (to) { c.state = "waiting"; c.delivery = null; c.note = null; last.set(path, Date.now()); }
      else { c.state = "not_sent"; c.delivery = { at: c.at, sent: false, to: null, command: null, why }; c.note = WHY[why] || "herd did not send it: " + why; }
      by.set(path, [...(by.get(path) || []), c]);
      return view(c);
    },
  };
}
export type Comments = ReturnType<typeof createComments>;

/** A comment's text as herdd stores it: trimmed, 1 to 4096 bytes, no control characters but
 *  line breaks; else why not. */
export function cleanComment(t: unknown): { text: string } | { why: string } {
  const s = typeof t === "string" ? t.trim() : "";
  if (!s) return { why: "a comment needs some text" };
  const bytes = new TextEncoder().encode(s).length;
  if (bytes > 4096) return { why: `a comment is at most 4096 bytes, this one is ${bytes}` };
  if (/[\u0000-\u0009\u000b-\u001f\u007f-\u009f]/.test(s)) return { why: "a comment holds no control characters but line breaks" };
  return { text: s };
}

/** library.comment's work once the caller and the path are checked: the comment, or null when
 *  there is no such artifact. */
export function libraryComment(root: string, path: string, text: string, sessions: HerdSession[], comments: Comments): Json | null {
  const a = readStore(root).find(x => x.path === path);
  if (!a) return null;
  const live = liveSession(a, sessions);
  const known = sessions.some(s => madeBy(a, [s.id, ...(s.harness_session ? [s.harness_session] : [])]));
  return { comment: comments.add(path, text, live ? live.id : null, known ? "ended" : "no_session") };
}

const madeBy = (a: Artifact, ids: string[]) => {
  const hit = (v: unknown) => typeof v === "string" && ids.includes(v);
  return (Array.isArray(a.meta.sessions) && a.meta.sessions.some((s: Json) => hit(s?.id) || hit(s?.herd))) || hit(a.meta.session?.id);
};

export interface HerdSession { id: string; harness: string; harness_session: string | null; name: string | null; role: string | null; state: string; created_at?: string }

/** library.list in herdd's shape. */
export function libraryList(root: string, origin: string, linksBase: string, p: Json, sessions: HerdSession[], thumbs: Thumbs = createThumbs(), comments: Comments = createComments()): Json {
  const all = readStore(root);
  const ids: string[] = [];
  if (p.session) {
    ids.push(p.session);
    const row = sessions.find(s => s.id === p.session);
    if (row?.harness_session) ids.push(row.harness_session);
  }
  const q = String(p.q || "").trim().toLowerCase();
  const list = all
    .filter(a => !p.category || a.category === p.category)
    .filter(a => !ids.length || madeBy(a, ids))
    .filter(a => !q || [a.meta.title, a.path, a.meta.description].some(x => String(x || "").toLowerCase().includes(q)));
  return {
    available: true, why: null, content_origin: origin, links_base: linksBase,
    categories: [...new Set(all.map(a => a.category))].sort(),
    artifacts: list.map(a => entry(a, origin, thumbs, sessions, comments)), skipped: 0,
  };
}

const shellQuote = (s: string) => "'" + s.replace(/'/g, "'\\''") + "'";

/** The resume command herdd builds: Claude with a known folder that holds no control character. */
export function resumeCommand(harness: string | null, id: string, cwd: string | null): string | null {
  if (harness !== "claude" || !cwd || !cwd.startsWith("/") || /[\u0000-\u001f\u007f-\u009f]/.test(cwd) || !safeId(id)) return null;
  return `cd ${shellQuote(cwd)} && claude --resume ${id}`;
}

/** The folder of session id in a RESUME.md line `cd <folder> && ... <id>`. */
export function cwdFromResume(md: string, id: string): string | null {
  for (let line of md.split("\n")) {
    line = line.trim().replace(/^`+|`+$/g, "").trim();
    if (!id || !line.includes(id) || !line.startsWith("cd ")) continue;
    const i = line.indexOf(" && ");
    if (i < 0) continue;
    let p = line.slice(3, i).trim();
    if ((p.startsWith("'") && p.endsWith("'")) || (p.startsWith('"') && p.endsWith('"'))) p = p.slice(1, -1);
    if (p.startsWith("/")) return p;
  }
  return null;
}

/** library.get in herdd's shape, or null when there is no such artifact. */
export function libraryGet(root: string, origin: string, path: string, sessions: HerdSession[], thumbs: Thumbs = createThumbs(), comments: Comments = createComments()): Json | null {
  const a = readStore(root).find(x => x.path === path);
  if (!a) return null;
  const out = entry(a, origin, thumbs, sessions, comments);
  const md = readResume(a);
  const main = a.meta.session || null;
  let raw: Json[] = Array.isArray(a.meta.sessions) ? a.meta.sessions : [];
  if (!raw.length && text(main, "id")) raw = [{ id: text(main, "id"), cwd: text(main, "cwd") }];
  out.links = Object.fromEntries(Object.entries(a.meta.links || {}).filter(([, v]) => typeof v === "string" && /^https?:\/\//.test(v)));
  out.sessions = raw.map(s => {
    const id = text(s, "id") ?? "";
    const harness = text(s, "harness") ?? text(a.meta, "harness");
    const herd = text(s, "herd");
    const cwd = text(s, "cwd") ?? (text(main, "id") === id ? text(main, "cwd") : null) ?? (md ? cwdFromResume(md, id) : null);
    const row = (herd && sessions.find(x => x.id === herd)) || (harness && id ? sessions.find(x => x.harness === harness && x.harness_session === id) : null);
    return {
      id: safeId(id), harness, herd, cwd, resume: resumeCommand(harness, id, cwd),
      herd_session: row ? { id: row.id, name: row.name, role: row.role, state: row.state } : null,
    };
  });
  out.comments = comments.thread(path);
  out.comment_to = out.live_session;
  const known = sessions.some(s => madeBy(a, [s.id, ...(s.harness_session ? [s.harness_session] : [])]));
  out.comment_note = out.live_session ? null : WHY[known ? "ended" : "no_session"];
  out.comment_quiet_s = comments.quietMs / 1000;
  return { artifact: out };
}

// ------------------------------------------------------------------ the content host

const SANDBOX = "sandbox allow-scripts allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads allow-forms";
// The artifacts config defaults of [pages]: the font and script hosts a page may load from.
export const PAGES = {
  scripts: ["https://cdnjs.cloudflare.com", "https://cdn.jsdelivr.net", "https://unpkg.com", "https://cdn.tailwindcss.com", "https://code.jquery.com"],
  styles: ["https://fonts.googleapis.com"],
  fonts: ["https://fonts.gstatic.com"],
  images: [] as string[], connect: [] as string[],
};
const list = (xs: string[]) => xs.map(x => " " + x).join("");

/** The headers of the artifacts crate's page class. */
export function pageHeaders(origin: string, appOrigin: string, path: string | null): Record<string, string> {
  const csp = path
    ? `${SANDBOX}; default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' ${origin}/a/${path}/${list(PAGES.scripts)}; style-src 'unsafe-inline' ${origin}/a/${path}/${list(PAGES.styles)}; font-src ${origin}/a/${path}/ data:${list(PAGES.fonts)}; img-src ${origin}/a/${path}/ ${origin}/_/wait/${path} data: blob:${list(PAGES.images)}; media-src ${origin}/a/${path}/ data: blob:; connect-src ${origin}/a/${path}/${list(PAGES.connect)}; frame-src ${origin}/a/${path}/; worker-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors ${origin} ${appOrigin}`
    : `${SANDBOX}; default-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`;
  return {
    "Content-Security-Policy": csp, "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer",
    "Permissions-Policy": "camera=(), microphone=(), geolocation=(), usb=(), serial=(), hid=(), bluetooth=(), payment=()",
    "Cache-Control": "no-store",
  };
}

/** The headers of the artifacts crate's own class: its refusals and redirects. */
export function ownHeaders(origin: string): Record<string, string> {
  return {
    "Content-Security-Policy": `sandbox allow-forms; default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action ${origin}`,
    "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer", "Cache-Control": "no-store", "Cross-Origin-Resource-Policy": "same-origin",
  };
}

const TYPES: Record<string, string> = {
  html: "text/html; charset=utf-8", htm: "text/html; charset=utf-8", css: "text/css; charset=utf-8", js: "text/javascript; charset=utf-8",
  json: "application/json", svg: "image/svg+xml", png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp",
  txt: "text/plain; charset=utf-8", md: "text/plain; charset=utf-8", woff2: "font/woff2", mp4: "video/mp4", pdf: "application/pdf",
};
const APP_PATHS = ["/board", "/prs", "/library", "/settings"];

/** One request for the content host, answered as the artifacts library answers it under herd. */
export function serveContent(req: Request, url: URL, root: string, port: number): Response {
  const origin = `http://localhost:${port}`;
  const app = `http://127.0.0.1:${port}`;
  const own = (status: number, body: string, extra: Record<string, string> = {}) =>
    new Response(body, { status, headers: { ...ownHeaders(origin), "Content-Type": "text/plain; charset=utf-8", ...extra } });
  if (req.method !== "GET" && req.method !== "HEAD") return own(405, "method not allowed\n", { Allow: "GET, HEAD" });
  if (req.headers.get("content-length") && req.headers.get("content-length") !== "0") return own(400, "a request body is not accepted\n");
  const path = url.pathname;
  if (path === "/" || APP_PATHS.includes(path)) return new Response(null, { status: 308, headers: { ...ownHeaders(origin), Location: app + path } });
  if (path === "/favicon.ico") return new Response(null, { status: 204, headers: ownHeaders(origin) });
  if (!path.startsWith("/a/")) return own(404, "not found\n");
  const notFound = (key: string | null) => new Response("not found\n", { status: 404, headers: { ...pageHeaders(origin, app, key), "Content-Type": "text/plain; charset=utf-8" } });
  const raw = path.slice(3).split("/");
  const slash = raw[raw.length - 1] === "";
  if (slash) raw.pop();
  let parts: string[];
  try { parts = raw.map(p => decodeURIComponent(p)); } catch { return notFound(null); }
  if (parts.length < 2 || !NAME.test(parts[0]) || !NAME.test(parts[1])) return notFound(null);
  const key = `${parts[0]}/${parts[1]}`;
  if (!parts.slice(2).every(isPart)) return notFound(key);
  let p = join(root, ...parts);
  for (let i = 1; i <= parts.length; i++) {
    const at = join(root, ...parts.slice(0, i));
    if (!existsSync(at) || lstatSync(at).isSymbolicLink()) return notFound(key);
  }
  const st = lstatSync(p);
  if (st.isDirectory()) {
    if (!slash) return new Response(null, { status: 301, headers: { ...pageHeaders(origin, app, key), Location: `/a/${parts.map(encodeURIComponent).join("/")}/` } });
    p = join(p, "index.html");
    if (!existsSync(p) || !lstatSync(p).isFile()) return notFound(key);
  } else if (slash || parts.length < 3) return notFound(key);
  const ext = (p.split(".").pop() || "").toLowerCase();
  const body = readFileSync(p);
  const headers = { ...pageHeaders(origin, app, key), "Content-Type": TYPES[ext] || "application/octet-stream", "Accept-Ranges": "bytes" };
  return new Response(req.method === "HEAD" ? null : body, { status: 200, headers });
}
