// Board v2's connections to herdd (v2/src/api.ts), with fetch stubbed: no DOM, no herdd. A
// browser opens at most six HTTP/1.1 connections to herd's host and port, shared by every tab;
// on 29 Nov six board tabs held all six with their event streams, and every read of a seventh
// waited for ever ("Loading the command."). And a herdd restart keeps the owner's sign-in:
// the page reconnects on its own and shows the sign-in wall only when herdd refuses
// the session. Not embedded or served.
//
//   bun test crates/herdd/web/e2e/connections.test.ts
//
// api.ts waits 30 s for an answer (RPC_MS) and 10 s before a hidden tab lets its stream go
// (HIDDEN_MS). Here every timer it sets runs 500 times faster, and the delays it asked for are
// kept, so the test checks the real ones without waiting for them. api.ts is imported fresh
// (`?connections`): bun test shares one module cache between test files, and api.ts listens
// for `visibilitychange` only when a document is there at import.

import { test, expect, beforeAll, afterAll } from "bun:test";
import type * as Api from "../v2/src/api";

type Call = { url: string; headers: Record<string, string>; signal?: AbortSignal; push?: (s: string) => void; end?: () => void };
const calls: Call[] = [];
const realSetTimeout = globalThis.setTimeout;
const sleep = (ms: number) => new Promise(r => realSetTimeout(r, ms));
const aborted = () => Object.assign(new Error("aborted"), { name: "AbortError" });

// What the stubbed herdd does: `down`, every request fails as with herdd stopped; `signedOut`,
// it answers 401 (the session ended); `answers`, /api/rpc answers instead of hanging.
const herdd = { down: false, signedOut: false, answers: false };
const json = (status: number, v: unknown) => new Response(JSON.stringify(v), { status, headers: { "Content-Type": "application/json" } });

// The page's document: hidden or shown, and the listeners api.ts adds at import.
const shown = new Set<() => void>();
const doc = { visibilityState: "visible", addEventListener: (type: string, fn: () => void) => { if (type === "visibilitychange") shown.add(fn); } };
function visibility(hidden: boolean) { doc.visibilityState = hidden ? "hidden" : "visible"; for (const fn of shown) fn(); }

// Every delay api.ts asks setTimeout for, and the same timers 500 times faster.
const asked: number[] = [];
const FAST = 500;

const KEYS = ["fetch", "location", "history", "sessionStorage", "document", "setTimeout", "BroadcastChannel"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>(KEYS.map(k => [k, Object.getOwnPropertyDescriptor(globalThis, k)]));
const put = (k: string, v: unknown) => Object.defineProperty(globalThis, k, { value: v, writable: true, configurable: true });

let api: typeof Api;
const notes: string[] = [];
const auths: string[] = [];

beforeAll(async () => {
  // One stubbed herdd: /api/events is a stream that stays open until its request is aborted;
  // /api/rpc never answers, as a request the browser keeps waiting behind six busy connections.
  put("fetch", (url: string, opts: any = {}) => {
    const call: Call = { url, headers: opts.headers || {}, signal: opts.signal };
    calls.push(call);
    return new Promise((resolve, reject) => {
      const signal: AbortSignal | undefined = opts.signal;
      if (herdd.down) { reject(new TypeError("fetch failed")); return; }
      if (herdd.signedOut) { resolve(json(401, { id: "", error: { code: "unauthorized", message: "no valid session cookie" } })); return; }
      if (url.startsWith("/api/events")) {
        const body = new ReadableStream<Uint8Array>({
          start(c) {
            call.push = s => c.enqueue(new TextEncoder().encode(s));
            call.end = () => c.close();
            signal?.addEventListener("abort", () => c.error(aborted()));
          },
        });
        resolve(new Response(body, { status: 200, headers: { "Content-Type": "text/event-stream" } }));
        return;
      }
      if (herdd.answers) { const m = JSON.parse(opts.body); resolve(json(200, { id: m.id, result: { method: m.method } })); return; }
      signal?.addEventListener("abort", () => reject(aborted()));
    });
  });
  put("location", { pathname: "/", hash: "", search: "" });
  put("history", { replaceState() {} });
  const stored = JSON.stringify({ token: "t0", profile: "test", expires_at: null });
  put("sessionStorage", { getItem: () => stored, setItem() {}, removeItem() {} });
  put("document", doc);
  put("setTimeout", (fn: (...a: unknown[]) => void, ms = 0, ...a: unknown[]) => { asked.push(ms); return realSetTimeout(fn, Math.ceil(ms / FAST), ...a); });
  // No other tab to ask: the token comes from this tab's sessionStorage.
  put("BroadcastChannel", undefined);
  api = (await import("../v2/src/api.ts?connections")) as typeof Api;
  api.subscribe(n => notes.push(n.type));
  api.onAuth(a => auths.push(a));
  expect(await api.boot()).toBe("in");
});

afterAll(async () => {
  // Close the stream (a parked tab holds none) and give the other test files their globals back.
  visibility(true);
  await sleep(10000 / FAST + 20);
  for (const [k, d] of saved) { if (d) Object.defineProperty(globalThis, k, d); else delete (globalThis as any)[k]; }
});

const streams = () => calls.filter(c => c.url.startsWith("/api/events"));

test("a call herdd never answers ends as unavailable after 30 s and gives its connection back", async () => {
  const before = calls.length;
  let err: any = null;
  await api.call("board.get", {}).catch(e => { err = e; });
  expect(err).toBeInstanceOf(api.RpcError);
  expect(err.code).toBe("unavailable");
  expect(err.message).toBe("herdd did not answer within 30 s");
  expect(asked).toContain(30000);
  const call = calls.slice(before).find(c => c.url === "/api/rpc")!;
  // Aborting takes the request out of the browser's queue, so it holds no connection.
  expect(call.signal?.aborted).toBe(true);
});

test("a hidden tab lets its event stream go after 10 s and reopens it from the last event when shown", async () => {
  api.startStream("ep:1");
  await sleep(5);
  expect(streams().length).toBe(1);
  expect(streams()[0]!.url).toBe("/api/events?since=ep%3A1");
  expect(api.connected).toBe(true);
  streams()[0]!.push!('id: ep:7\nevent: board.changed\ndata: {"kind":"board.changed"}\n\n');
  await sleep(5);

  // Shown again before the grace ends: the stream stays.
  visibility(true);
  visibility(false);
  await sleep(40);
  expect(streams()[0]!.signal?.aborted).toBe(false);
  expect(api.connected).toBe(true);

  // Hidden past the grace: the stream is closed and nothing reopens it while hidden.
  visibility(true);
  expect(asked).toContain(10000);
  await sleep(40);
  expect(streams()[0]!.signal?.aborted).toBe(true);
  expect(api.connected).toBe(false);
  expect(notes.at(-1)).toBe("closed");
  await sleep(100); // past several reconnect delays of a dropped stream
  expect(streams().length).toBe(1);

  // Shown: one new stream, from the last event this tab read, and the screens read again.
  const seen = notes.length;
  visibility(false);
  await sleep(5);
  expect(streams().length).toBe(2);
  expect(streams()[1]!.url).toBe("/api/events?since=ep%3A7");
  expect(streams()[1]!.headers["Last-Event-ID"]).toBe("ep:7");
  expect(streams()[1]!.signal?.aborted).toBe(false);
  expect(notes.slice(seen)).toEqual(["gap", "open"]);
});

test("after herdd restarts the page reconnects on its own from the last event, with no sign-in wall", async () => {
  herdd.answers = true;
  const open = streams().length;
  const seen = notes.length;
  // herdd stops: the stream ends and every request fails for a while.
  herdd.down = true;
  streams()[open - 1]!.end!();
  await sleep(60);
  expect(api.connected).toBe(false);
  expect(notes.slice(seen)).toContain("closed");
  expect(api.authState()).toBe("in");
  let err: any = null;
  await api.call("hello", {}).catch(x => { err = x; });
  expect(err?.code).toBe("unavailable");
  expect(err?.message).toBe("herdd cannot be reached");
  expect(api.authState()).toBe("in");
  // herdd is back with the same session: the stream reopens from the last event on its own,
  // and a call with the same token is answered.
  herdd.down = false;
  for (let i = 0; i < 100 && !api.connected; i++) await sleep(10);
  expect(api.connected).toBe(true);
  expect(notes.at(-1)).toBe("open");
  expect(streams().at(-1)!.url).toBe("/api/events?since=ep%3A7");
  expect(streams().at(-1)!.headers["Last-Event-ID"]).toBe("ep:7");
  expect(await api.call("hello", {})).toEqual({ method: "hello" } as never);
  expect(api.authState()).toBe("in");
  expect(auths).not.toContain("ended");
  expect(auths).not.toContain("none");
});

test("only a session herdd refuses shows the sign-in wall, saying the sign-in ended", async () => {
  herdd.signedOut = true;
  let err: any = null;
  await api.call("hello", {}).catch(x => { err = x; });
  expect(err?.code).toBe("unauthorized");
  expect(api.authState()).toBe("ended");
  expect(auths.at(-1)).toBe("ended");
  expect(api.codeRefused()).toBe(false);
  herdd.signedOut = false;
});
