// The command bar (⌘K or Ctrl+K, and "Do anything" in the top bar): a native <dialog> that
// jumps by fuzzy match to any screen, any session (opened in the Floor's panel), plan item, PR
// or Library page, and runs what the owner can already do from the board on a session: open
// its pane, reply, nudge, close (with its confirm), and pause or resume herd. Every action is
// an existing command; anything herd would refuse is shown off with the reason. `/` stays the
// page's own search where a screen has one.

import { useEffect, useMemo, useRef, useState } from "react";
import type { KeyboardEvent as ReactKey } from "react";
import * as api from "./api";
import { pause, resume } from "./frame";
import { usePolicy } from "./policy";
import { revealPanel } from "./shared";
import { settingsEntries } from "./setup_caps";
import { fuzzy } from "./shell";
import * as S from "./store";
import type { Artifact, Item, Kind } from "./types";
import { closeBlock, floorModel, focusBlock, forgeBlock, nudgeBlock, RANK, replyBlock, type St, type Tile } from "./words";

// ------------------------------------------------------------------ open and close from anywhere

let setOpenFn: ((on: boolean) => void) | null = null;
let isOpen = false;
export function openCommandBar() { if (setOpenFn) setOpenFn(true); }

const typing = (t: EventTarget | null) => {
  const el = t as HTMLElement | null;
  return !!el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT" || el.isContentEditable);
};
if (typeof document !== "undefined") {
  document.addEventListener("keydown", e => {
    if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "k") {
      e.preventDefault();
      if (setOpenFn) setOpenFn(!isOpen);
      return;
    }
    // `/` is the page's own search, where the screen has one.
    if (e.key === "/" && !isOpen && !e.metaKey && !e.ctrlKey && !e.altKey && !typing(e.target)) {
      const box = document.querySelector<HTMLInputElement>("main input.search");
      if (box) { e.preventDefault(); box.focus(); box.select(); }
    }
  });
}
export const isMac = () => typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);

// ------------------------------------------------------------------ entries

interface Entry {
  key: string;
  group: string;
  label: string;
  sub?: string;
  hint?: string;
  st?: St;
  glyph?: string;
  /** Why it is off, or null. */
  off?: string | null;
  /** Matched against the query besides the label. */
  hay?: string;
  run: () => void;
  /** ⌘↵ or Ctrl+↵. */
  alt?: () => void;
}
type Step = { kind: "list" } | { kind: "confirm"; text: string; yes: string; run: () => Promise<unknown> } | { kind: "text"; prompt: string; yes: string; run: (text: string) => Promise<boolean> };

const SCREENS: [string, string, string][] = [
  ["home", "Home", "what needs you"],
  ["floor", "Floor", "every pane"],
  ["plans", "Plans", "plans and their items"],
  ["prs", "PRs", "your open pull requests"],
  ["library", "Library", "pages agents made"],
  ["activity", "Activity", "what happened"],
  ["settings", "Settings", "Autopilot, repositories, the Floor"],
  ["settings&s=auto", "Settings › Autopilot", "pause, levels, grants"],
  ["settings&s=repos", "Settings › Repositories", "which repositories this computer shows"],
  ["settings&s=floor", "Settings › Floor and panes", "grouping, sort, saved views, tidy herd's panes"],
  ["settings&s=rescues", "Settings › Rescues", "what the cleanup kept of removed worktrees"],
  // Get started, each part of Settings, and each capability to set up (setup_caps.ts).
  ...settingsEntries().filter(([h]) => !["settings&s=auto", "settings&s=repos", "settings&s=floor", "settings&s=rescues"].includes(h)),
];

const NUDGES: [Kind, string, boolean][] = [
  ["nudge.continue", "Continue", false],
  ["nudge.report", "Ask for the report", false],
  ["nudge.ci", "Fix CI", true],
  ["nudge.conflict", "Fix the conflict", true],
  ["nudge.comments", "Answer review comments", true],
];

/** Goes to a screen, with its parameters after `&` (`settings&s=repos`, `plans&item=<id>`). */
function goHash(h: string) {
  if (!h.includes("&")) { S.go(h); return; }
  if (location.hash !== "#" + h) location.hash = h;
}

/** Opens a session (or a pane) in the Floor's panel. */
export function showOnFloor(key: string, then?: () => void) {
  S.go("floor");
  S.select(key);
  revealPanel(then);
}

function focusPane(x: Tile) {
  const s = x.session;
  if (s && s.state === "live") void S.act("focus:" + x.key, "pane.focus", { session: s.id }, { done: `${x.name} is in front in herdr.` });
  else if (x.pane) void S.act("focus:" + x.key, "pane.focus", { pane: x.pane }, { done: `Pane ${x.pane} is in front in herdr.` });
}

// ------------------------------------------------------------------ the dialog

export function CommandBar() {
  const auth = S.useStore(s => s.auth);
  const layout = S.useStore(s => s.layout.data);
  const sessions = S.useStore(s => s.sessions.data);
  const board = S.useStore(s => s.board.data);
  const prs = S.useStore(s => s.prs.data);
  const sel = S.useStore(s => s.sel);
  const policy = usePolicy();
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState("");
  const [at, setAt] = useState(0);
  const [step, setStep] = useState<Step>({ kind: "list" });
  const [items, setItems] = useState<Item[] | null>(null);
  const [pages, setPages] = useState<Artifact[] | null>(null);
  const dlg = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);

  // Opening starts from an empty query in the same render, so nothing typed lands on the last one.
  useEffect(() => {
    setOpenFn = on => { if (on) { setQ(""); setAt(0); setStep({ kind: "list" }); } setOpen(on); };
    return () => { setOpenFn = null; };
  }, []);
  useEffect(() => {
    isOpen = open;
    const d = dlg.current;
    if (!d) return;
    if (open && !d.open) {
      d.showModal();
      input.current?.focus();
      // Plan items and Library pages, read when the bar opens.
      api.call("items.list", {}).then(r => setItems(r.items || []), () => setItems([]));
      api.call("library.list", {}).then(r => setPages(r.available ? r.artifacts : []), () => setPages([]));
    }
    if (!open && d.open) d.close();
  }, [open]);

  const close = () => setOpen(false);
  /** A second step (a reply's text, a pause's reason, a confirm) starts from an empty box. */
  const toStep = (s: Step) => { setQ(""); setStep(s); };
  const now = Date.now();
  const m = useMemo(() => floorModel(layout, sessions, board, prs, now), [layout, sessions, board, prs, open]);
  const levels = (policy.data && policy.data.levels) || {};

  const entries = useMemo((): Entry[] => {
    if (!open || step.kind !== "list") return [];
    // Each group's best matches; with a query, the group with the best match comes first.
    const groups: { best: number; order: number; list: Entry[] }[] = [];
    const score = (e: Entry) => fuzzy(q, e.label + " " + (e.sub || "") + " " + (e.hay || ""));
    const take = (group: Entry[], n: number) => {
      const scored = group.map(e => ({ e, s: score(e) })).filter(x => x.s != null);
      if (q.trim()) scored.sort((a, b) => b.s! - a.s!);
      const list = scored.slice(0, n).map(x => x.e);
      if (list.length) groups.push({ best: scored[0]!.s!, order: groups.length, list });
      return scored.map(x => x.e);
    };
    // Sessions: every tile with a session row or an agent, named as the Floor names it.
    // With no query, what needs the owner first (the Floor's "Needs me first").
    const tiles = q.trim() ? m.tiles : [...m.tiles].sort((a, b) => RANK[a.st] - RANK[b.st]);
    const sess = take(tiles.map((x): Entry => ({
      key: "s:" + x.key, group: "Sessions", label: x.name, st: x.st,
      sub: [x.lead + (x.say ? " · " + x.say : ""), x.tab ? `${x.tab.wsLabel} › ${x.tab.label}` : null].filter(Boolean).join(" · "),
      hay: [x.session && x.session.item, x.plan && m.plans.get(x.plan), x.session && x.session.role, x.agent, x.pr && `${x.pr.repo}#${x.pr.number} ${x.pr.title}`].filter(Boolean).join(" "),
      hint: "↵ open · " + (isMac() ? "⌘" : "Ctrl+") + "↵ pane",
      run: () => { close(); showOnFloor(x.key); },
      alt: () => { const off = focusBlock(x, m.herdr); if (off) { S.toast(off); return; } close(); focusPane(x); },
    })), q.trim() ? 8 : 5);
    // The session the actions are about: the best match, else the one open in the panel.
    const target: Tile | null = (q.trim() && sess.length ? tiles.find(x => "s:" + x.key === sess[0]!.key) : null) || (sel ? tiles.find(x => x.key === sel) || null : null) || null;
    // Actions.
    const acts: Entry[] = [];
    if (target) {
      const x = target, sid = x.session ? x.session.id : null, name = x.name;
      acts.push({ key: "a:open", group: "Actions", glyph: "→", label: `Open ${name}'s pane`, hint: "pane.focus", off: focusBlock(x, m.herdr), run: () => { close(); focusPane(x); } });
      acts.push({
        key: "a:reply", group: "Actions", glyph: "→", label: `Reply to ${name}…`, hint: "pane.reply", off: replyBlock(x),
        run: () => toStep({
          kind: "text", prompt: `Write to ${name}; ↵ sends it, typed once the pane rests`, yes: "Send reply",
          run: async text => {
            if (!sid || !text.trim()) return false;
            const c = await S.act("reply:" + sid, "pane.reply", { session: sid, text }, { done: `Reply typed into ${name}.`, running: "Reply sent. It is typed once the pane rests." });
            return !!c && c.status !== "refused" && c.status !== "failed";
          },
        }),
      });
      for (const [k, label, forge] of NUDGES) {
        acts.push({
          key: "a:" + k, group: "Actions", glyph: "→", label: `Nudge ${name}: ${label}`, hint: k + (levels[k] ? " · herd alone: " + levels[k] : ""), off: forge ? forgeBlock(x) : nudgeBlock(x),
          run: () => { close(); if (sid) void S.act(k + ":" + sid, k, { session: sid } as never, { done: `Nudged ${name}.`, running: "The nudge is typed once the pane rests." }); },
        });
      }
      acts.push({
        key: "a:close", group: "Actions", glyph: "→", label: `Close ${name}…`, hint: "session.close", off: closeBlock(x),
        run: () => toStep({
          kind: "confirm", text: `Close ${name}? herd types its exit and waits for the pane to end.`, yes: "Close it",
          run: () => sid ? S.act("close:" + sid, "session.close", { session: sid }, { done: `Closed ${name}.`, running: `Closing ${name}.` }) : Promise.resolve(null),
        }),
      });
    }
    if (board) {
      if (board.paused) acts.push({ key: "a:resume", group: "Actions", glyph: "→", label: "Resume herd…", hint: "policy.resume", run: () => toStep({ kind: "confirm", text: "Resume herd? It approves nothing that waits; held commands stay waiting.", yes: "Resume", run: resume }) });
      else acts.push({ key: "a:pause", group: "Actions", glyph: "→", label: "Pause herd…", sub: "nothing acts; approvals wait", hint: "policy.pause", run: () => toStep({ kind: "text", prompt: "Why pause? (optional) ↵ pauses", yes: "Pause now", run: async text => pause(text.trim()) }) });
    }
    take(acts, 12);
    // Plan items, PRs, Library pages, screens.
    const plans = m.plans;
    take((items || []).map((i): Entry => ({
      key: "i:" + i.id, group: "Plan items", glyph: "▪", label: i.title || i.key,
      sub: [plans.get(i.plan) || i.plan, i.key, i.state, i.repo && i.pr ? `${i.repo}#${i.pr}` : i.repo].filter(Boolean).join(" · "), hay: [i.id, i.ticket].filter(Boolean).join(" "),
      hint: i.session ? "↵ plan · " + (isMac() ? "⌘" : "Ctrl+") + "↵ its session" : "↵ plan",
      run: () => { close(); goHash("plans&item=" + i.id); },
      alt: i.session ? () => { close(); showOnFloor("s:" + i.session); } : undefined,
    })), q.trim() ? 6 : 0);
    take(((prs && prs.prs) || []).map((p): Entry => {
      const sid = p.session == null ? null : typeof p.session === "string" ? p.session : p.session.id;
      return {
        key: "p:" + p.repo + "#" + p.number, group: "Pull requests", glyph: "⑂", label: `${p.repo.split("/").pop()}#${p.number}`, sub: p.title,
        hay: p.repo, hint: "↵ open ↗" + (sid ? " · " + (isMac() ? "⌘" : "Ctrl+") + "↵ session" : ""),
        run: () => { close(); window.open(p.url, "_blank", "noopener,noreferrer"); },
        alt: sid ? () => { close(); showOnFloor("s:" + sid); } : () => { close(); S.go("prs"); },
      };
    }), q.trim() ? 5 : 0);
    take((pages || []).map((a): Entry => ({
      key: "l:" + a.path, group: "Library", glyph: "▤", label: a.title || a.path, sub: [a.category, a.description].filter(Boolean).join(" · "), hay: a.path,
      hint: a.url ? "↵ open ↗" : "↵ Library",
      run: () => { close(); if (a.url) window.open(a.url, "_blank", "noopener,noreferrer"); else S.go("library"); },
    })), q.trim() ? 5 : 0);
    take(SCREENS.map(([k, label, sub]): Entry => ({ key: "v:" + k, group: "Screens", glyph: "#", label, sub, run: () => { close(); goHash(k); } })), q.trim() ? 6 : 7);
    if (q.trim()) groups.sort((a, b) => b.best - a.best || a.order - b.order);
    return groups.flatMap(g => g.list);
  }, [open, step, q, m, items, pages, prs, board, sel, levels]);

  useEffect(() => { setAt(0); }, [q, step]);
  useEffect(() => {
    const el = list.current && list.current.querySelector<HTMLElement>(`[data-i="${at}"]`);
    if (el) el.scrollIntoView({ block: "nearest" });
  }, [at]);

  const runEntry = (e: Entry | undefined, alt = false) => {
    if (!e) return;
    if (e.off) { S.toast(e.off); return; }
    if (alt && e.alt) e.alt(); else e.run();
  };
  const back = () => { setStep({ kind: "list" }); setQ(""); setTimeout(() => input.current?.focus(), 0); };
  const onKey = (e: ReactKey<HTMLInputElement>) => {
    if (step.kind === "list") {
      if (e.key === "ArrowDown") { e.preventDefault(); setAt(Math.min(entries.length - 1, at + 1)); }
      else if (e.key === "ArrowUp") { e.preventDefault(); setAt(Math.max(0, at - 1)); }
      else if (e.key === "Enter") { e.preventDefault(); runEntry(entries[at], e.metaKey || e.ctrlKey); }
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      if (step.kind === "confirm") void step.run().then(() => close());
      else void step.run(q).then(ok => { if (ok) close(); });
    }
  };

  if (auth !== "in") return null;
  let groupSeen = "";
  return (
    <dialog ref={dlg} className="cmd" aria-label="Command bar"
      onCancel={e => { if (step.kind !== "list") { e.preventDefault(); back(); } else setOpen(false); }}
      onClose={() => { if (!dlg.current || !dlg.current.open) setOpen(false); }}
      onClick={e => { if (e.target === dlg.current) close(); }}>
      <div className="cmdbox">
        <input ref={input} value={q} onChange={e => setQ(e.target.value)} onKeyDown={onKey} autoComplete="off" spellCheck={false}
          placeholder={step.kind === "list" ? "Type a session, item, PR, page or action" : step.kind === "text" ? step.prompt : "↵ to confirm, Esc to go back"}
          aria-label={step.kind === "text" ? step.prompt : "Type a session, PR or action"} readOnly={step.kind === "confirm"}
          role={step.kind === "list" ? "combobox" : undefined} aria-expanded={step.kind === "list"} aria-controls="cmd-list" aria-activedescendant={step.kind === "list" && entries[at] ? "cmd-" + at : undefined} />
        {step.kind === "list" ? (
          <div className="cmdlist" id="cmd-list" role="listbox" aria-label="Results" ref={list}>
            {entries.map((e, i) => {
              const head = e.group !== groupSeen ? <div className="g" role="presentation">{e.group}</div> : null;
              groupSeen = e.group;
              return (
                <div key={e.key} role="presentation">
                  {head}
                  <div id={"cmd-" + i} data-i={i} role="option" aria-selected={i === at} aria-disabled={!!e.off || undefined} className={"i" + (i === at ? " sel" : "") + (e.off ? " off" : "") + (e.st ? " s-" + e.st : "")}
                    onMouseMove={() => { if (at !== i) setAt(i); }} onClick={ev => runEntry(e, ev.metaKey || ev.ctrlKey)} title={e.off || undefined}>
                    {e.st ? <span className="dot" /> : <span className="gl">{e.glyph || "→"}</span>}
                    <span className="lb">{e.label}{e.off ? <small>{e.off}</small> : e.sub ? <small>{e.sub}</small> : null}</span>
                    <em>{e.hint || ""}</em>
                  </div>
                </div>
              );
            })}
            {!entries.length ? <p className="none">Nothing matches “{q}”.</p> : null}
          </div>
        ) : (
          <div className="cmdstep">
            <p>{step.kind === "confirm" ? step.text : step.prompt}</p>
            <div className="acts">
              <button className={"btn " + (step.kind === "confirm" && /^Close/.test(step.yes) ? "danger" : "pri")}
                onClick={() => { if (step.kind === "confirm") void step.run().then(() => close()); else void step.run(q).then(ok => { if (ok) close(); }); }}
                disabled={step.kind === "text" && step.yes === "Send reply" && !q.trim()}>{step.yes}</button>
              <button className="btn ghost" onClick={back}>Back</button>
            </div>
          </div>
        )}
        <div className="f"><span><kbd>↑</kbd> <kbd>↓</kbd> move</span><span><kbd>↵</kbd> run</span><span><kbd>{isMac() ? "⌘" : "Ctrl"}</kbd> <kbd>↵</kbd> pane</span><span><kbd>Esc</kbd> {step.kind === "list" ? "close" : "back"}</span><span>Every action is a herd command; herd says no where it would refuse.</span></div>
      </div>
    </dialog>
  );
}
