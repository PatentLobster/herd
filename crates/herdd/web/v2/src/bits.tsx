// What Home, Activity, the profile changes review and command detail share: session names as
// the Floor says them, the level and status chips, links to a command, and opening a session
// on the Floor.

import { useMemo } from "react";
import type { ReactNode } from "react";
import { revealPanel } from "./shared";
import * as S from "./store";
import type { CmdActor, CmdFull, Hold } from "./types";
import { day, holdMade, statusWord, type NameOf } from "./attention";
import { floorModel, gatesOf, sessionName, type Gate } from "./words";
import type { Pr } from "./types";

/** The route of a command's detail (an ack's is its profile changes review). */
export const cmdHref = (id: string) => "#cmd/" + id;

/** What the board calls each session: the Floor's tile name (the pane's name for an agent herd
 * did not start), else its agent name, else the tail of its id. */
// Names seen while the page is open: a session that closed leaves sessions.list, and its
// commands and events still name it.
const known = new Map<string, string>();

export function useNames(): NameOf {
  const layout = S.useStore(s => s.layout.data);
  const sessions = S.useStore(s => s.sessions.data);
  const board = S.useStore(s => s.board.data);
  return useMemo(() => {
    const by = new Map<string, string>();
    for (const t of floorModel(layout, sessions, board, undefined, Date.now()).tiles) if (t.session) by.set(t.session.id, t.name);
    for (const s of sessions || []) if (!by.has(s.id)) by.set(s.id, sessionName(s));
    for (const sec of Object.values((board && board.sections) || {})) for (const r of sec || []) if (r.session && r.session.name && !by.has(r.session.id)) by.set(r.session.id, r.session.name);
    for (const [k, v] of by) known.set(k, v);
    return (sid: string | null | undefined) => (sid ? by.get(sid) || known.get(sid) || "session " + sid.replace(/^s_/, "").slice(-6).toLowerCase() : "a session");
  }, [layout, sessions, board]);
}

/** Selects a session on the Floor, so its panel opens there. */
export function openOnFloor(sid: string) { S.select("s:" + sid); S.go("floor"); revealPanel(); }

const LEVEL_TITLE: Record<string, string> = { off: "never made", observe: "recorded as would have, not shown", suggest: "shown, you act yourself", click: "shown with Approve", auto: "runs on its own" };
export function Level({ level, kind }: { level: string | null | undefined; kind?: string }) {
  if (level == null) {
    const ack = !kind || kind === "ack";
    return <span className={"lvl " + (ack ? "l-ack" : "l-none")} title={ack ? "a profile acknowledgement always waits for you" : "this kind runs without a level"}>{ack ? "ack" : "no level"}</span>;
  }
  return <span className={"lvl l-" + level} title={"level " + level + ": " + (LEVEL_TITLE[level] || level)}>{level}</span>;
}

const GLYPH: Record<string, string> = { suggested: "○", approved: "◐", held: "◷", running: "▸", done: "✓", failed: "✕", unknown: "?", expired: "⊘", dismissed: "×", refused: "⊗", observed: "◌" };
export function Status({ c }: { c: Pick<CmdFull, "status" | "reason"> | string }) {
  const w = typeof c === "string" ? c : statusWord(c);
  return <span className={"cst c-" + w} title={w === "held" ? "approved, held: herd types it when the pane rests" : undefined}><i aria-hidden="true">{GLYPH[w] || "·"}</i>{w}</span>;
}

/** The holds of a forced Lit, one per line in words: the reason, what made it, who and when.
 * `act` adds something to do with each hold at the end of its line. */
export function HoldList({ holds, nameOf, now, act }: { holds: Hold[]; nameOf: NameOf; now: number; act?: (h: Hold) => ReactNode }) {
  return (
    <ul className="holds">
      {holds.map(h => (
        <li key={h.id}>
          <span><b>{h.reason}</b><small>made by {holdMade(h, nameOf)}{day(h.at, now) ? " · " + day(h.at, now) : ""}</small></span>
          {act ? act(h) : null}
        </li>
      ))}
    </ul>
  );
}

/** The actor of an event or command as a small mark: herd, you, an agent, a shell or a rule. */
export function Actor({ a, nameOf }: { a: CmdActor | null | undefined; nameOf: NameOf }) {
  const k = a && a.kind;
  const [cls, t, title] = k === "owner" ? ["you", "you", "you"] : k === "session" ? ["ag", "a", nameOf(a!.id)] : k === "local" ? ["sh", "sh", "a shell on this machine"] : k === "rule" ? ["", "r", "rule " + a!.id] : k === "supervisor" ? ["herd", "s", "herd's supervisor"] : ["herd", "h", "herd"];
  return <span className={"av " + cls} title={title} aria-label={title}>{t}</span>;
}

/** A PR's four gate lights: CI, review, base, threads. */
export function GateLights({ pr }: { pr: Pr }) {
  const g = gatesOf(pr);
  const t = ["CI", "review", "base", "threads"].map((n, i) => n + ": " + ({ "": "ok", n: "failing", w: "waiting", o: "not yet" } as Record<Gate, string>)[g[i]!]).join(", ");
  return <span className="gates" title={t} aria-label={t}>{g.map((c, i) => <i key={i} className={c || undefined} />)}</span>;
}

/** A plain-text block of agent or herd text (never parsed). */
export const Quote = ({ children, mono }: { children: ReactNode; mono?: boolean }) => <div className={"quote" + (mono ? " mono" : "")}>{children}</div>;
