// The frame around every screen: the live dot with
// herdr's, the forge's and herd's own state and the profile's name, the Running/Paused switch
// with a reason, and the banners the current board shows: away until, herd paused, herdr lost,
// herd changed version. Pause and resume are herd's own commands (policy.pause, policy.resume):
// the owner's resume approves nothing that waits.

import { useEffect, useRef, useState } from "react";
import * as api from "./api";
import { usd } from "./attention";
import { setTab } from "./attn";
import { hhmm, plainKinds } from "./away";
import { allLitParams, lanesNotLit, notLitWords, switchedWords } from "./lanes";
import { usePolicy } from "./policy";
import * as S from "./store";

// ------------------------------------------------------------------ pause and resume

export async function pause(reason: string) {
  const c = await S.act("pause", "policy.pause", reason ? { reason } : {}, { done: "Paused. Nothing acts; approvals wait." });
  return !!c && c.status === "done";
}
/** Starts an away window: grant.create, done at once for the owner on the web. */
export async function awayStart(params: { origin: "away"; kinds: string[]; level: "auto" | "click"; expires_at: string }) {
  const c = await S.act("away", "grant.create", params, { done: `Away window open until ${hhmm(params.expires_at)}. ${plainKinds(params.kinds)} run on their own.` });
  return !!c && c.status === "done";
}
/** Ends one grant, or every live away grant (grant.revoke). */
export async function revoke(grant: string | null) {
  const c = await S.act(grant ? "revoke:" + grant : "away:end", "grant.revoke", grant ? { grant } : { origin: "away" }, { quiet: true });
  if (!c) return false;
  const n = c.result && Array.isArray(c.result.revoked) ? c.result.revoked.length : 0;
  S.toast(c.status !== "done" ? `grant.revoke ${c.status}${c.reason ? ": " + c.reason : "."}` : grant ? (n ? "Grant revoked. Its kinds wait for you again." : "Nothing to revoke. That grant had ended already.") : n ? "Away window ended. Everything waits for you again." : "No away window was open.");
  return c.status === "done";
}
export async function resume() {
  const c = await S.act("resume", "policy.resume", {}, { done: "Resumed. Held commands still wait for you." });
  return !!c && c.status === "done";
}

/** Pause with a reason, or resume behind a confirm. `compact` is the banner's: one button
 * that opens the same step. */
export function PauseControl({ compact = false }: { compact?: boolean }) {
  const board = S.useStore(s => s.board.data);
  const busy = S.useStore(s => s.busy);
  const [step, setStep] = useState<"idle" | "pause" | "resume">("idle");
  const [reason, setReason] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => { if (step === "pause") input.current?.focus(); }, [step]);
  if (!board) return null;
  const paused = board.paused;
  if (step === "pause" && !paused) {
    const go = async () => { if (await pause(reason.trim())) { setStep("idle"); setReason(""); } };
    return (
      <span className="pausectl" role="group" aria-label="Pause herd">
        <input ref={input} value={reason} maxLength={200} placeholder="Reason (optional)" aria-label="Reason"
          onChange={e => setReason(e.target.value)} onKeyDown={e => { if (e.key === "Enter") void go(); if (e.key === "Escape") { e.stopPropagation(); setStep("idle"); } }} />
        <button className="btn you" disabled={busy.has("pause")} onClick={() => void go()}>Pause now</button>
        <button className="btn ghost" onClick={() => setStep("idle")}>Cancel</button>
      </span>
    );
  }
  if (step === "resume" && paused) {
    return (
      <span className="pausectl" role="group" aria-label="Resume herd">
        <span className="q">Resume herd? It approves nothing that waits.</span>
        <button className="btn pri" disabled={busy.has("resume")} onClick={() => void resume().then(ok => { if (ok) setStep("idle"); })}>Resume</button>
        <button className="btn ghost" onClick={() => setStep("idle")}>Stay paused</button>
      </span>
    );
  }
  if (compact) return <button className="btn" onClick={() => setStep(paused ? "resume" : "pause")}>{paused ? "Resume" : "Pause herd"}</button>;
  return (
    <span className="pausectl">
      <button className="switch" role="switch" aria-checked={paused} onClick={() => setStep(paused ? "resume" : "pause")}><i />{paused ? "Paused" : "Running"}</button>
    </span>
  );
}

// ------------------------------------------------------------------ the live dot and its menu

const herdrWords = (h: string, ackWaits: boolean) => (h === "off" && ackWaits ? "waits for profile approval" : h);

/** The live dot: live or reconnecting, herdr, the forge, the profile, herd paused or running,
 * the unseen notices. A click opens it as a menu with the Running/Paused switch. */
export function Status() {
  const live = S.useStore(s => s.live);
  const board = S.useStore(s => s.board.data);
  const policy = usePolicy();
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const off = (e: MouseEvent) => { if (box.current && !box.current.contains(e.target as Node)) setOpen(false); };
    const esc = (e: KeyboardEvent) => { if (e.key === "Escape") setOpen(false); };
    document.addEventListener("mousedown", off);
    document.addEventListener("keydown", esc);
    return () => { document.removeEventListener("mousedown", off); document.removeEventListener("keydown", esc); };
  }, [open]);
  const herdr = board ? board.herdr : null;
  const ackWaits = !!policy.data && policy.data.pending.length > 0;
  const dot = !live ? "off" : herdr && herdr !== "connected" ? "bad" : "";
  const title = [live ? "live" : "reconnecting", herdr ? "herdr " + herdrWords(herdr, ackWaits) : null, board ? "forge " + board.forge : null, board ? (board.paused ? "paused" : "running") : null, board ? board.profile : null].filter(Boolean).join(" · ");
  const forgeCls = !board ? "" : board.forge === "ok" ? "ok" : board.forge === "failed" ? "bad" : "";
  return (
    <div className="status" ref={box}>
      <button className="live" aria-expanded={open} aria-haspopup="true" title={title} aria-label={title} onClick={() => setOpen(!open)}>
        <span className={"pulse " + dot} />
        <span className="pf">{live ? (board ? board.profile : "") : "reconnecting"}</span>
        {board && board.paused ? <span className="tag">paused</span> : null}
      </button>
      {open ? (
        <div className="statusmenu" role="group" aria-label="herd's state">
          <dl>
            <dt>Page</dt><dd className={live ? "ok" : "bad"}>{live ? "live" : "reconnecting"}</dd>
            <dt>herdr</dt><dd className={herdr === "connected" ? "ok" : herdr === "readonly" ? "" : "bad"}>{herdr ? herdrWords(herdr, ackWaits) : "..."}</dd>
            <dt>Forge</dt><dd className={forgeCls}><a href="#prs" title={(board && board.forge_why) || "The forge watcher"} onClick={() => setOpen(false)}>{board ? board.forge : "..."}</a>{board && board.forge !== "ok" && board.forge_why ? <small>{board.forge_why}</small> : null}</dd>
            <dt>Profile</dt><dd>{board ? board.profile : "..."}</dd>
            <dt>Notices</dt><dd><a href="#home" onClick={() => setOpen(false)}>{board ? `${board.unseen} unseen` : "..."}</a></dd>
          </dl>
          <div className="pauserow"><span>herd</span><PauseControl /></div>
          {board && board.paused && policy.data && policy.data.pause_reason ? <p className="why">Reason: {policy.data.pause_reason}</p> : null}
        </div>
      ) : null}
    </div>
  );
}

// ------------------------------------------------------------------ banners

// herd changed version while the page was open: the stream reopened on another daemon.
let first: { daemon: string; rev: number } | null = null;
let upgraded = false;
const upFns = new Set<() => void>();
let helloWired = false;
function wireHello() {
  if (helloWired) return;
  helloWired = true;
  const check = async () => {
    try {
      const h = await api.call("hello", { client: "herd-web" });
      if (!first) first = { daemon: h.daemon, rev: h.rev };
      else if (h.daemon !== first.daemon || h.rev !== first.rev) { upgraded = true; for (const fn of upFns) fn(); }
    } catch { /* asked again when the stream opens */ }
  };
  api.subscribe(n => { if (n.type === "open") void check(); });
}
function useUpgraded(): boolean {
  const [, bump] = useState(0);
  useEffect(() => { wireHello(); const fn = () => bump(x => x + 1); upFns.add(fn); return () => { upFns.delete(fn); }; }, []);
  return upgraded;
}

/** herd paused (with its reason and Resume), herdr lost, herd changed version, an away
 * window, lanes that aren't Lit (with All lit now), backpressure and budgets. */
export function Banners() {
  const board = S.useStore(s => s.board.data);
  const auth = S.useStore(s => s.auth);
  const policy = usePolicy();
  const up = useUpgraded();
  const busy = S.useStore(s => s.busy);
  if (auth !== "in" || !board) return null;
  const out = [];
  if (up) out.push(<div key="up" className="banner b-up"><span><b>herd changed version.</b> Reload this page to get the board that matches it.</span><button className="btn" onClick={() => location.reload()}>Reload</button></div>);
  if (board.herdr === "unreachable") out.push(<div key="lost" className="banner b-lost" role="status"><span><b>herdr lost.</b> Statuses are unknown. Nothing is typed into any pane until herdr is back.</span></div>);
  // An away window ends at its time with no event, so the banner checks the time itself.
  if (board.away_until && Date.parse(board.away_until) > Date.now()) {
    const kinds = [...new Set(((policy.data && policy.data.grants) || []).filter(g => g.origin === "away").flatMap(g => g.kinds || []))];
    out.push(
      <div key="away" className="banner b-away" role="status">
        <span><b>Away until {hhmm(board.away_until)}.</b> {kinds.length && kinds.length <= 3 ? plainKinds(kinds) + " run on their own." : kinds.length ? kinds.length + " kinds run on their own." : "Some kinds run on their own."} Everything else still waits for you.</span>
        <span className="acts"><a className="btn ghost" href="#settings&s=auto">Details</a><button className="btn" id="away-end-banner" disabled={busy.has("away:end")} onClick={() => void revoke(null)}>End now</button></span>
      </div>,
    );
  }
  // A lane that isn't Lit: herd does more on its own there. All lit now turns every lane Lit
  // at once, as Today does, and ends the later starts too.
  const lanes = (policy.data && policy.data.lanes) || [];
  const off = lanesNotLit(lanes, Date.now());
  if (off.length) {
    out.push(
      <div key="lanes" className="banner b-lanes" role="status">
        <span><b>{notLitWords(off)}</b> herd does more on its own there.</span>
        <span className="acts"><a className="btn ghost" href="#settings&s=auto">Lanes</a><button className="btn" id="all-lit-now" disabled={busy.has("lanes:all-lit")} onClick={() => void S.act("lanes:all-lit", "lane.switch", allLitParams(lanes), { done: c => switchedWords(c.result) })}>All lit now</button></span>
      </div>,
    );
  }
  // Backpressure holds starts only in dim and dark lanes, so without a lane it says nothing.
  const bp = board.backpressure;
  if (bp && bp.on && policy.data && (policy.data.lanes || []).length) {
    const why = { ready: "ready", verdict: "merge verdict", approved: "approved" };
    out.push(
      <div key="backpressure" className="banner b-backpressure" role="status">
        <span><b>{bp.queue.length} wait for your review.</b> New work in dim and dark lanes waits for you until fewer than {bp.waiting} do.</span>
        <details className="bp-queue">
          <summary>What waits</summary>
          <ul>{bp.queue.map(q => <li key={q.item}><a href={"#plans&item=" + q.item}>{q.item}</a>{q.pr ? <span className="muted"> {q.pr}</span> : null} <span className="muted">· {why[q.why] || q.why}</span></li>)}</ul>
        </details>
      </div>,
    );
  }
  // A lane past its budget holds new work in it until midnight; the Costs tab has the rest.
  const over = ((board.costs && board.costs.lanes) || []).filter(l => l.state === "over" && l.budget_usd != null);
  if (over.length) {
    out.push(
      <div key="budget" className="banner b-budget" role="status">
        <span><b>{over.length === 1 ? "Lane " + over[0]!.lane + " is over its budget" : over.length + " lanes are over their budgets"}.</b> {over.map(l => l.lane + " spent " + usd(l.today_usd) + " of " + usd(l.budget_usd!)).join(", ")} today. New work there waits for you until midnight; running sessions go on.</span>
        <span className="acts"><a className="btn ghost" href="#activity" onClick={() => setTab("costs")}>Costs</a></span>
      </div>,
    );
  }
  // The day's total past its budget holds new work anywhere until midnight.
  const total = board.costs && board.costs.total;
  if (total && total.state === "over") {
    out.push(
      <div key="budget-total" className="banner b-budget" role="status">
        <span><b>herd spent its whole total budget today.</b> It counted {usd(board.costs!.today_usd)} of {usd(total.budget_usd)}. New work anywhere waits for you until midnight; running sessions go on.</span>
        <span className="acts"><a className="btn ghost" href="#activity" onClick={() => setTab("costs")}>Costs</a></span>
      </div>,
    );
  }
  if (board.paused) {
    const reason = policy.data && policy.data.paused ? policy.data.pause_reason : undefined;
    out.push(<div key="paused" className="banner b-paused" role="status"><span><b>herd is paused.</b> Nothing acts. Approvals wait.{reason ? <span className="muted"> Reason: {reason}</span> : null}</span><PauseControl compact /></div>);
  }
  return out.length ? <div className="wrap banners">{out}</div> : null;
}
