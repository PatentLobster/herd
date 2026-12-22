// Command detail (#cmd/<id>): what a command does, its level and status, who asked and why,
// when it expires, its result and how herd decides its kind now (policy.show {kind}), with
// Approve, Do it now and Dismiss where the owner may. An ack's detail is the profile changes
// review. Also the short list of a session's commands for the Floor's panel.

import * as A from "./attn";
import { ago, ahead, clock, day, describe, ENDED, holdsOf, needsConfirm, ownBlock, resultSummary, RUNNABLE, statusWord, target, who, type NameOf } from "./attention";
import { cmdHref, HoldList, Level, openOnFloor, Quote, Status, useNames } from "./bits";
import { CmdButtons } from "./home";
import { shadowLayerWords } from "./lanes";
import { AckReview } from "./review";
import { laneWords } from "./settings";
import { useNow } from "./shared";
import * as S from "./store";
import type { CmdFull, CmdListAnswer, KindPolicy, LevelTrace } from "./types";
import { ageText } from "./words";

/** The layers of a decide() trace, each with its level and what it says. The lane layer of
 * an item that was forced Lit lists the holds that were on it. */
function Layers({ list }: { list: LevelTrace[] }) {
  const nameOf = useNames();
  const now = useNow(30000);
  return (
    <ol className="trace">
      {list.map((t, i) => (
        <li key={i}>
          <b>{t.layer}</b>
          {t.level && t.layer !== "shadow" ? <Level level={t.level} /> : t.layer === "pause" ? <span className="lvl l-none">{t.paused ? "paused" : "not paused"}</span> : <span className="lvl l-none">no change</span>}
          <span className="sub">{t.layer === "lane" ? laneWords(t) : t.layer === "shadow" ? shadowLayerWords(t) : t.why || (t.file ? t.file + (t.acknowledged ? ", acknowledged" : ", waiting for your approval") : t.grant ? "grant " + t.grant : "")}</span>
          {t.layer === "lane" && holdsOf(t.holds).length ? <HoldList holds={holdsOf(t.holds)} nameOf={nameOf} now={now} /> : null}
        </li>
      ))}
    </ol>
  );
}

/** The trace herd stored with a command's level (cmd.get), or null when it stored none. */
export function storedTrace(c: Pick<CmdFull, "trace">): LevelTrace[] | null {
  return Array.isArray(c.trace) && c.trace.length ? c.trace : null;
}

/** Why a command has its level: the trace stored with it, which is the decision about this
 * command (its item, its lane, the grants live then). A command stored without one gets how
 * its kind is decided now, which names no item and so no lane. */
function Trace({ c }: { c: CmdFull }) {
  const stored = storedTrace(c);
  const kind = c.kind;
  const e = A.useData<KindPolicy>(stored ? null : "trace:" + kind);
  if (stored) {
    return (
      <>
        <p className="sub">How herd decided this command, layer by layer:</p>
        <Layers list={stored} />
        <p className="sub">Result: <Level level={c.level} kind={kind} /></p>
      </>
    );
  }
  if (e.error) return <p className="empty">{e.error.message}</p>;
  if (!e.data) return <p className="empty">Loading the trace.</p>;
  const list: LevelTrace[] = Array.isArray(e.data.trace) ? e.data.trace : [];
  if (!list.length) return <p className="empty">{kind} has no level: it runs as herd decides for its class ({e.data.class || "act"}).</p>;
  return (
    <>
      <p className="sub">How {kind} would be decided now, layer by layer:</p>
      <Layers list={list} />
      <p className="sub">Result: <Level level={e.data.level ?? null} kind={kind} /></p>
    </>
  );
}

function What({ c, nameOf }: { c: CmdFull; nameOf: NameOf }) {
  const now = useNow(30000);
  const board = S.useStore(s => s.board.data);
  const sessions = S.useStore(s => s.sessions.data);
  const levelNow = A.useA(s => s.levelNow.get(c.id));
  const ownFail = A.useA(s => s.ownFail.get(c.id));
  const sessionOf = (id: string) => (sessions || []).find(s => s.id === id);
  const key = A.rowKeyOf(c.id);
  const p = c.params || {};
  const sid = typeof p.session === "string" ? p.session : typeof p.to === "string" ? p.to : null;
  const level = levelNow || c.level;
  const st = statusWord(c);
  let btns;
  if (c.status === "suggested" && level === "suggest") {
    const off = ownBlock(c, sessionOf);
    btns = <><div className="acts"><CmdButtons c={levelNow ? { ...c, level } : c} rowKey={key} board={board} sessionOf={sessionOf} /></div>
      <p className="sub">{off && RUNNABLE.includes(c.kind) ? "Suggest level has no Approve, and Do it now is off: " + off + " Dismiss it." : RUNNABLE.includes(c.kind) ? "Suggest level has no Approve. Do it now is your own request and dismisses this suggestion." : "Suggest level has no Approve, and running " + c.kind + " from the board is not built yet. Dismiss it, or act in the pane."}</p></>;
  } else if (c.status === "suggested") {
    btns = <><div className="acts"><CmdButtons c={c} rowKey={key} board={board} sessionOf={sessionOf} /></div>{needsConfirm(c) ? <p className="sub">A loosening filed by {who(c.actor, nameOf)}: Approve asks for a second step.</p> : null}</>;
  } else if (st === "held") {
    btns = <p className="sub">Approved at {c.level || "no level"}. Held: herd types it when {sid ? nameOf(sid) : "the pane"} rests with an empty composer. Nothing for you to do.</p>;
  } else {
    btns = <p className="sub">{ENDED.includes(c.status) ? "This command has ended." : `Runs at ${c.level || "no level"}. Nothing for you to do.`}</p>;
  }
  const note = [levelNow ? `The level of ${c.kind} dropped to ${levelNow} since this was filed, so it has no Approve now. Do it now files your own request; Dismiss drops it.` : null, ownFail].filter(Boolean).join(" ");
  return (
    <div className="card pad grid10">
      <h3 className="h">What it does</h3>
      <Quote mono={!!c.rendered}>{c.rendered || describe(c, nameOf)}</Quote>
      {c.kind === "lit.clear" && holdsOf(c.params && c.params.holds).length ? <HoldList holds={holdsOf(c.params.holds)} nameOf={nameOf} now={now} /> : null}
      <dl className="facts">
        <dt>target</dt><dd>{sid ? <button className="linkish" onClick={() => openOnFloor(sid)}>{nameOf(sid)}</button> : target(c, nameOf) || "none"}</dd>
        <dt>asked by</dt><dd>{who(c.actor, nameOf) || "unknown"}{c.channel ? " via " + c.channel : ""}</dd>
        {c.approved_by ? <><dt>approved by</dt><dd>{c.approved_by === "owner" ? "you, on the board" : "herd by itself, at level auto"}</dd></> : null}
        <dt>why</dt><dd>{c.reason || "not given"}</dd>
        <dt>created</dt><dd>{day(c.created_at, now) || "unknown"}{c.created_at ? ` (${ago(now - Date.parse(c.created_at))})` : ""}</dd>
        <dt>expires</dt><dd>{c.expires_at ? `${ahead(c.expires_at, now)} (${clock(c.expires_at)})` : "never"}</dd>
        <dt>result</dt><dd>{resultSummary(c)}</dd>
      </dl>
      {c.result != null && typeof c.result === "object" ? <details className="see"><summary>The whole result</summary><Quote mono>{JSON.stringify(c.result, null, 2)}</Quote></details> : null}
      {btns}
      {note ? <p className="warn" role="status">{note}</p> : null}
    </div>
  );
}

function Others({ id, nameOf }: { id: string; nameOf: NameOf }) {
  const e = A.useData<CmdFull[]>("pending");
  const list = (e.data || []).filter(x => x.id !== id);
  return (
    <div>
      <h2 className="h">Other commands waiting or running<a href="#activity" onClick={() => A.setTab("commands")}>all commands</a></h2>
      <div className="card">
        {list.length ? list.slice(0, 12).map(x => <CmdLine key={x.id} c={x} nameOf={nameOf} />) : <p className="empty pad">{e.loading && !e.data ? "Loading." : "No other command waits or runs now."}</p>}
      </div>
    </div>
  );
}

/** One command as a line: kind (a link to its detail), target, level, status, age. */
export function CmdLine({ c, nameOf, now = Date.now() }: { c: CmdFull; nameOf: NameOf; now?: number }) {
  const t = target(c, nameOf);
  return (
    <a className="cl" href={cmdHref(c.id)}>
      <span className="kt"><span className="k">{c.kind}</span>{t ? <span className="tg">{t}</span> : null}</span>
      <Level level={c.level} kind={c.kind} />
      <Status c={c} />
      <span className="age">{c.created_at ? ageText(now - Date.parse(c.created_at)) : ""}</span>
    </a>
  );
}

export function CommandScreen({ id }: { id: string }) {
  const e = A.useData<CmdFull>("cmd:" + id);
  const nameOf = useNames();
  const c = e.data;
  const nav = <p className="stamp crumbs"><a href="#home">Home</a> · <a href="#activity" onClick={() => A.setTab("commands")}>Activity › Commands</a></p>;
  if (!c) return <section className="view">{nav}<p className={e.error ? "line bad" : "empty"}>{e.error ? e.error.message : "Loading the command."}</p></section>;
  if (c.kind === "ack") return <section className="view">{nav}<AckReview c={c} /></section>;
  return (
    <section className="view cmdv">
      {nav}
      <div className="head">
        <h1 className="mono">{c.kind}</h1>
        <Level level={c.level} kind={c.kind} />
        <Status c={c} />
        <span className="sub mono">{c.id}</span>
      </div>
      <p className="brief small">{describe(c, nameOf)}.</p>
      <div className="cols">
        <What c={c} nameOf={nameOf} />
        <div className="stack">
          <div className="card pad grid10">
            <h3 className="h">Why this level</h3>
            {c.reason ? <p className="sub">{c.reason.replace(/\.$/, "")}.</p> : null}
            <Trace c={c} />
          </div>
          <Others id={c.id} nameOf={nameOf} />
        </div>
      </div>
    </section>
  );
}

/** A session's commands, newest first, each a link to its detail (the Floor's panel). */
export function SessionCommands({ sid }: { sid: string }) {
  const e = A.useData<CmdListAnswer>("scmds:" + sid);
  const nameOf = useNames();
  const list = (e.data && e.data.commands) || [];
  if (!list.length) return null;
  return (
    <div className="scmds">
      <div className="h">Commands · {list.length}{e.data && e.data.more ? "+" : ""}</div>
      {list.slice(0, 8).map(c => <CmdLine key={c.id} c={c} nameOf={nameOf} />)}
    </div>
  );
}
