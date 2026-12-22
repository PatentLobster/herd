// Plans: each plan a line, its done work folded into one
// segment and the frontier station by station, coloured by state, with a dot where a live
// session works on it. A station opens the item panel (facts, reports as plain text, commands,
// events, its PR and its session). All items is the old Work screen's table: items by plan, need
// or repository, a search and the state bars.

import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { hhmm } from "./away";
import { holdsOf } from "./attention";
import { cmdHref, HoldList } from "./bits";
import { Contract, EditItem, ForceLit, MergeCheck, NewItem, NewPlan, refreshFacts, Verdict } from "./edit";
import { css, planColor, useNow } from "./shared";
import * as S from "./store";
import type { Board, Hold, Item, ItemLane, PrFull, PrsFull, Session } from "./types";
import { ageText, classify, gatesOf, sessionName, type FloorModel } from "./words";
import {
  DONE_WHEN, NEED_GROUPS, STATE_ORDER, STATION_WORD, byKey, canClose, canStart, clock, closedWords, day, href, isDone, itemMatches, linesOf, load, loadItem,
  needOf, needsYou, onFloor, planCode, plural, prOfItem, prReason, runText, sentence, setUI, shownItems, stationOf, tally,
  useHashParams, useLoad, useSlashFocus, useWork, workState, type Line, type StationSt,
} from "./work";

/** What the screen reads, once: the Floor's data and the items. */
interface Ctx {
  board: Board | undefined;
  byId: Map<string, Session>;
  prs: PrsFull | undefined;
  needs: Set<string>;
  pm: FloorModel;
  now: number;
  sel: string | null;
}

const planTitle = (c: Ctx, id: string) => (c.board && c.board.plans.find(p => p.id === id)?.title) || id;
const sname = (c: Ctx, sid: string | null | undefined) => { if (!sid) return "a session"; const s = c.byId.get(sid); return s ? sessionName(s) : "session " + sid.slice(-6).toLowerCase(); };

function Gates({ pr }: { pr: PrFull }) {
  const g = gatesOf(pr as never);
  const t = ["CI", "review", "base", "threads"].map((n, i) => n + ": " + ({ "": "ok", n: "failing", w: "waiting", o: "not yet" } as Record<string, string>)[g[i]!]).join(", ");
  return <span className="gates" title={t} aria-label={t}>{g.map((c, i) => <i key={i} className={c || undefined} />)}</span>;
}

/** A link that opens a live session's panel on the Floor. */
export function FloorLink({ sid, children, className }: { sid: string; children: ReactNode; className?: string }) {
  return <a className={className} href="#floor" title="Open its panel on the Floor" onClick={e => { e.preventDefault(); onFloor(sid); }}>{children}</a>;
}

// ------------------------------------------------------------------ one plan's line

function stationTitle(i: Item, st: StationSt, c: Ctx): string {
  return [`${i.key} · ${i.title}`, STATION_WORD[st], i.session ? "worked on by " + sname(c, i.session) : null].filter(Boolean).join(" · ");
}

function Station({ i, c }: { i: Item; c: Ctx }) {
  const st = stationOf(i, c.needs, prOfItem(c.prs, i.id), i.session ? c.byId.get(i.session) : undefined);
  const live = !!i.session && !!c.byId.get(i.session);
  return (
    <li className={st + (live ? " rider" : "")}>
      <a href={href("plans", { item: i.id })} aria-current={c.sel === i.id ? "true" : undefined} title={stationTitle(i, st, c)}><i />{i.key}</a>
    </li>
  );
}

function PlannerLine({ l, c }: { l: Line; c: Ctx }) {
  const p = l.plan;
  const s = p.planner ? c.byId.get(p.planner) : undefined;
  const startable = (p.startable || []).length;
  const rest = [startable ? `${startable} startable` : "nothing startable", l.items.length ? null : "no items filed yet"].filter(Boolean).join(" · ");
  if (!s) return <span className="pl">{p.planner ? "planner closed" : "no planner"}{" · " + rest}</span>;
  const k = classify(s, c.board, null, c.now);
  return (
    <span className="pl">
      planner <FloorLink sid={s.id} className={"wk-who s-" + k.st}><span className="dot" />{sessionName(s)}</FloorLink>
      {` · ${k.lead.toLowerCase()}${k.say ? ", " + k.say : ""} · ${rest}`}
    </span>
  );
}

function ItemLine({ i, c }: { i: Item; c: Ctx }) {
  const st = stationOf(i, c.needs, prOfItem(c.prs, i.id), i.session ? c.byId.get(i.session) : undefined);
  const s = i.session ? c.byId.get(i.session) : undefined;
  const pr = i.pr ? (i.repo ? `${i.repo.split("/").pop()}#${i.pr}` : "#" + i.pr) : i.branch || "";
  return (
    <a className={"it " + (st === "merged" ? "merged" : st)} href={href("plans", { item: i.id })} aria-current={c.sel === i.id ? "true" : undefined}>
      <span className="k">{i.key}</span>
      <span className="t">{i.title}</span>
      <span className="m">{pr}</span>
      <span className="m">{s ? `${sessionName(s)} · ${STATION_WORD[st]}` : STATION_WORD[st]}</span>
    </a>
  );
}

function Track({ l, c }: { l: Line; c: Ctx }) {
  const unfolded = useWork(s => s.ui.unfolded.has(l.plan.id));
  const busy = S.useStore(st => st.busy);
  const [adding, setAdding] = useState(false);
  const planner = l.plan.planner ? c.byId.get(l.plan.planner) : undefined;
  const title = l.plan.title || l.plan.id;
  const done = l.items.filter(i => i.state === "done").length;
  const fold = () => { const u = new Set(workState().ui.unfolded); if (u.has(l.plan.id)) u.delete(l.plan.id); else u.add(l.plan.id); setUI({ unfolded: u }); };
  return (
    <section className="card track" style={css({ "--pc": planColor(c.pm, l.plan.id) || "var(--line2)" })} aria-label={title} data-plan={l.plan.id}>
      <header>
        <span className="code">{planCode(title)}</span>
        <h3>{title}</h3>
        <span className="count">{done}<small>/{l.items.length} done</small></span>
        <PlannerLine l={l} c={c} />
      </header>
      {l.items.length ? (
        <ol className="rail" aria-label={`${title}: ${plural(l.items.length, "item")}`}>
          {l.run.length && !unfolded ? (
            <li className="run" style={css({ "--w": Math.min(l.run.length * 14, 240) + "px" })}>
              <button onClick={fold} title="Show each done item as a station"><i />{runText(l.run)}</button>
            </li>
          ) : null}
          {unfolded ? l.run.map(i => <Station key={i.id} i={i} c={c} />) : null}
          {l.frontier.map(i => <Station key={i.id} i={i} c={c} />)}
          {unfolded && l.run.length ? <li className="more"><button onClick={fold}>fold the done items</button></li> : null}
        </ol>
      ) : null}
      {l.items.length ? (
        <details className="items" open={l.items.some(i => i.id === c.sel)}>
          <summary>{`Items · ${l.items.length}`}</summary>
          {[...l.frontier, ...l.run.slice().reverse()].map(i => <ItemLine key={i.id} i={i} c={c} />)}
        </details>
      ) : null}
      {adding ? <NewItem plan={l.plan.id} onDone={() => setAdding(false)} /> : null}
      <div className="wk-acts">
        <a className="btn" href={href("start", { plan: l.plan.id })}>Start a session</a>
        {planner ? null : <a className="btn" href={href("start", { plan: l.plan.id, role: "planner" })} title="The Start form, filled for this plan's planner">Start a planner</a>}
        <button className="btn" aria-expanded={adding} onClick={() => setAdding(!adding)}>Add an item</button>
        <button className="btn ghost" disabled={busy.has("refresh:plan:" + l.plan.id)} title="Reads the plan's PRs from the forge now, as herd refresh does" onClick={() => void refreshFacts({ plan: l.plan.id }, "the PRs of plan " + l.plan.id)}>Refresh from the forge</button>
        {l.items.length ? <button className="btn ghost" onClick={() => setUI({ plansView: "items", group: "plan", q: "" })}>All items</button> : null}
      </div>
    </section>
  );
}

// ------------------------------------------------------------------ All items: the old Work table

function StateBar({ items }: { items: Item[] }) {
  const cn = tally(items);
  const tot = items.length || 1;
  const words = STATE_ORDER.filter(([k]) => cn[k]).map(([k]) => `${cn[k]} ${k}`);
  return (
    <span className="wk-bar">
      <span className="wk-sbar" role="img" aria-label={words.join(", ") || "no items"}>
        {STATE_ORDER.filter(([k]) => cn[k]).map(([k, v]) => <i key={k} title={`${cn[k]} ${k}`} style={css({ width: (cn[k]! / tot) * 100 + "%", background: `var(${v})` })} />)}
      </span>
      <small>{words.join(" · ") || "no items"}</small>
    </span>
  );
}

/** A lane as it stands at `now`. A switch that runs out on its own appends no event, so
 * nothing reloads the light herd last gave: past the switch's end the lane reads Lit here, as
 * the away banner reads its window's end. */
export function laneNow(lane: ItemLane, now: number): ItemLane {
  if (lane.light === "lit" || !lane.until || !(Date.parse(lane.until) <= now)) return lane;
  return { name: lane.name, light: "lit", why: `lane ${lane.name} is Lit: its switch ran out at ${hhmm(lane.until)}` };
}

/** Why an item has its light, as herd says it, with the switch's end as a time of day here. */
export function lightWhy(lane: ItemLane): string {
  return lane.name && lane.until && !holdsOf(lane.holds).length ? `lane ${lane.name} is ${lane.light} until ${hhmm(lane.until)}` : lane.why;
}

/** An item's lane and light in a row; the sentence that says why is its title. */
function LightMark({ lane }: { lane: ItemLane }) {
  return <span className={"wk-light li-" + lane.light} title={lightWhy(lane)}>{lane.name} · {holdsOf(lane.holds).length ? "forced lit" : lane.light}</span>;
}

/** The busy key of a clear: of one hold of an item, or of all it has. */
const litKey = (id: string, hold?: Hold) => "lit:" + id + (hold ? ":" + hold.id : "");

/** What a lit.clear that is done did, from its answer: `cleared` are the holds it lifted and
 * `holds` the ones still on the item. A hold made after the panel was read is not named by
 * the clear, so it stays: the switch applies again only when the answer leaves no hold. */
export function clearedWords(result: Record<string, unknown> | null | undefined): string {
  const lifted = holdsOf(result && result.cleared).length, left = holdsOf(result && result.holds).length;
  if (!left) return lifted ? "Cleared. The switch of its lane applies to it again." : "The item had no hold to clear.";
  const stays = `The item stays Lit: ${left === 1 ? "another hold is" : left + " other holds are"} on it.`;
  return lifted ? "Lifted. " + stays : "Nothing was lifted. " + stays;
}

/** Lifts holds of a forced Lit (lit.clear): done at once for the owner here. It names each
 * hold as the panel shows it, so a hold made or changed since is not lifted unread, and the
 * toast says what the answer says: a hold that stayed keeps the item Lit. */
async function clearLit(key: string, id: string, holds: Hold[]) {
  const c = await S.act(key, "lit.clear", { item: id, holds }, { done: c => clearedWords(c.result) });
  // A refusal means a hold changed under the panel: read the item again either way.
  loadItem(id);
  if (c) void load("items");
}

/** Closes an item (item.close): done at once for the owner here, and for good. The toast
 * names the items that depend on it, read from the answer. */
async function closeItem(key: string, id: string, reason: string): Promise<boolean> {
  const c = await S.act(key, "item.close", reason ? { item: id, reason } : { item: id }, { done: c => closedWords(c.result) });
  // A refusal means a session came up under the panel: read the item again either way.
  loadItem(id);
  if (c) void load("items");
  return !!c && c.status === "done";
}

/** Close item, then an optional reason and Close the item. Greyed while a session works on
 * the item, as herdd refuses then: its session is closed first. */
function CloseItem({ i, at }: { i: Item; at: Session[] }) {
  const busy = S.useStore(st => st.busy);
  const [open, setOpen] = useState(false);
  const [reason, setReason] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => { setOpen(false); setReason(""); }, [i.id]);
  useEffect(() => { if (open) input.current?.focus(); }, [open]);
  const key = "item-close:" + i.id;
  if (!open) {
    const busyBy = at[0];
    const why = busyBy ? `${sessionName(busyBy)} works on it: close its session first` : "Closes the item for good: herd never starts it again";
    return <button className="btn" id="item-close" disabled={!!busyBy} title={why} onClick={() => setOpen(true)}>Close item</button>;
  }
  const go = async () => { if (await closeItem(key, i.id, reason.trim())) { setOpen(false); setReason(""); } };
  return (
    <span className="pausectl closeitem" role="group" aria-label="Close the item">
      <input ref={input} value={reason} maxLength={200} placeholder="Why (optional)" aria-label="Why"
        onChange={e => setReason(e.target.value)} onKeyDown={e => { if (e.key === "Enter") void go(); if (e.key === "Escape") { e.stopPropagation(); setOpen(false); } }} />
      <button className="btn danger" disabled={busy.has(key)} onClick={() => void go()}>Close the item</button>
      <button className="btn ghost" onClick={() => setOpen(false)}>Cancel</button>
    </span>
  );
}

function Row({ i, c }: { i: Item; c: Ctx }) {
  const s = i.session ? c.byId.get(i.session) : undefined;
  const st = stationOf(i, c.needs, prOfItem(c.prs, i.id), s);
  return (
    <div className={"wk-row it " + st} role="row" aria-current={c.sel === i.id ? "true" : undefined}>
      <a className="k" role="cell" href={href("plans", { item: i.id })}>{i.key}</a>
      <a className="t" role="cell" href={href("plans", { item: i.id })}>{i.lane && i.lane.name ? <LightMark lane={laneNow(i.lane, c.now)} /> : null}{i.title}</a>
      <span className="m" role="cell" title="Done when">{DONE_WHEN[i.done_rule] || i.done_rule}</span>
      <span className="wk-st" role="cell" title={STATION_WORD[st]}><span className="dot" />{i.state}</span>
      <span className="m" role="cell">{i.repo ? i.repo.split("/").pop() : ""}</span>
      <span className="m" role="cell">{i.pr ? "PR #" + i.pr : i.branch || "none"}</span>
      <span className="m" role="cell">{s ? <FloorLink sid={s.id}>{sessionName(s)}</FloorLink> : "none"}</span>
      <span className="m" role="cell">{Number.isNaN(Date.parse(i.updated_at)) ? "" : ageText(c.now - Date.parse(i.updated_at))}</span>
      <span role="cell">{canStart(i) ? <a className="btn" href={href("start", { plan: i.plan, item: i.id })}>Start a session</a> : null}</span>
    </div>
  );
}

function AllItems({ items, all, c }: { items: Item[]; all: Item[]; c: Ctx }) {
  const ui = useWork(s => s.ui);
  const shown = items.filter(i => itemMatches(i, ui.q));
  let groups: { key: string; head: ReactNode; items: Item[]; pc?: string }[];
  if (ui.group === "repo") {
    const rp = [...new Set(shown.map(i => i.repo || "no repo"))].sort();
    groups = rp.map(r => ({ key: r, head: <b className="mono">{r}</b>, items: shown.filter(i => (i.repo || "no repo") === r).sort(byKey) }));
  } else if (ui.group === "need") {
    groups = NEED_GROUPS.map(k => ({ key: k, head: <b>{k}</b>, items: shown.filter(i => needOf(i, c.needs) === k).sort(byKey) })).filter(g => g.items.length);
  } else {
    groups = linesOf(c.board, all).map(l => {
      const p = l.plan, s = p.planner ? c.byId.get(p.planner) : undefined;
      const mine = items.filter(i => i.plan === p.id);
      return {
        key: p.id, pc: planColor(c.pm, p.id),
        head: (
          <span className="wk-gh">
            <b>{p.title || p.id}</b>
            <small>planner {s ? <FloorLink sid={s.id}>{sessionName(s)}</FloorLink> : "none"}</small>
            <StateBar items={mine} />
            <small>{(p.startable || []).length ? `${p.startable.length} startable` : "nothing startable"}</small>
            <a className="btn" href={href("start", { plan: p.id })}>Start a session</a>
          </span>
        ),
        items: shown.filter(i => i.plan === p.id).sort(byKey),
      };
    });
  }
  if (!all.length) return <div className="card"><p className="empty wk-pad">No items yet. A planner registers a plan and creates its items, or you add them on a plan's line.</p></div>;
  return (
    <div className="card wk-table" role="table" aria-label="Items">
      <div className="wk-row wk-th" role="row">{["Key", "Title", "Done when", "State", "Repo", "PR / branch", "Session", "Updated", ""].map((x, n) => <span key={n} role="columnheader">{x}</span>)}</div>
      {groups.map(g => (
        <Fragment key={g.key}>
          <div className="wk-grp" role="row" style={css({ "--pc": g.pc || "var(--line2)" })}><span role="cell">{g.head}</span></div>
          {g.items.length ? g.items.map(i => <Row key={i.id} i={i} c={c} />) : <div className="wk-none" role="row"><span role="cell">No items match.</span></div>}
        </Fragment>
      ))}
    </div>
  );
}

// ------------------------------------------------------------------ the item panel

function Facts({ rows }: { rows: [string, ReactNode][] }) {
  return <dl className="wk-facts">{rows.map(([k, v]) => <Fragment key={k}><dt>{k}</dt><dd>{v}</dd></Fragment>)}</dl>;
}

function ItemPanel({ id, items, c, open: opened }: { id: string; items: Item[]; c: Ctx; open?: string }) {
  useEffect(() => { loadItem(id); }, [id]);
  const d = useWork(s => s.detail.get(id));
  const ev = useWork(s => s.events.get(id));
  const busy = S.useStore(st => st.busy);
  // `#plans&item=…&tool=merge` (the PRs screen's Merge…) opens that tool with the panel.
  const [tool, setTool] = useState<string | null>(opened || null);
  useEffect(() => { setTool(opened || null); }, [id, opened]);
  const listed = items.find(i => i.id === id);
  const i = (d && d.data && d.data.item) || listed;
  const close = <a className="btn ghost" href="#plans" title="Hide this panel; the item stays as it is">Hide</a>;
  if (!i) {
    return (
      <aside className="card panel wk-item" aria-label="Item panel">
        <h2>{id}</h2>
        <p className="empty">{d && d.error ? d.error.message : "Loading the item."}</p>
        <div className="acts">{close}</div>
      </aside>
    );
  }
  const s = i.session ? c.byId.get(i.session) : undefined;
  const pr = prOfItem(c.prs, i.id);
  const st = stationOf(i, c.needs, pr, s);
  const detail = d && d.data;
  const inc = ((detail && detail.incidents) || []).filter(x => x.open);
  const prRef = i.pr ? (i.repo ? `${i.repo}#${i.pr}` : "#" + i.pr) : null;
  const facts: [string, ReactNode][] = [
    ["Plan", planTitle(c, i.plan)],
    ["Done when", (DONE_WHEN[i.done_rule] ? DONE_WHEN[i.done_rule] + " " : "") + `(${i.done_rule})`],
    ["Repo", i.repo || "none"], ["Ticket", i.ticket || "none"], ["Branch", i.branch || "none"], ["PR", prRef || "none"],
    ["Head", i.head_sha || "none"], ["Landed", i.land_sha || "not yet"], ["Verdict", i.verdict || "none"],
    ["Depends on", i.depends_on.length ? i.depends_on.map((x, n) => <Fragment key={x}>{n ? ", " : ""}<a href={href("plans", { item: x })}>{x}</a></Fragment>) : "nothing"],
    ["Startable", i.startable ? "yes" : "no"],
    ["Session", s ? <FloorLink sid={s.id}>{sessionName(s)}</FloorLink> : "none"],
    ["Incidents", inc.length ? inc.map(x => x.kind).join(", ") : "none open"],
  ];
  if (i.note_path) facts.push(["Note", i.note_path]);
  // With lanes in policy.toml: which lane, which light, and why.
  const lane = i.lane ? laneNow(i.lane, c.now) : undefined;
  const holds = holdsOf(lane && lane.holds);
  if (lane) facts.push(["Lane", lane.name || "none"], ["Light", <><b className={"wk-light li-" + lane.light}>{lane.light}</b> {lightWhy(lane)}</>]);
  const evs = ((ev && ev.data) || []).slice().reverse();
  const reports = (detail && detail.reports) || [];
  const cmds = (detail && detail.commands) || [];
  const others = ((detail && detail.sessions) || []).filter(x => x.id !== i.session);
  const why = pr ? prReason(pr) : null;
  // The sessions at work on it: its worker and any other one up or coming up.
  const at = [...(s ? [s] : []), ...others].filter(x => x.state === "live" || x.state === "starting");
  const open = i.state !== "done" && i.state !== "closed";
  const tools: [string, string, string][] = [
    ...(open ? [["edit", "Edit", "Its title, repository, ticket, branch, PR, what its worker starts with, its dependencies"] as [string, string, string]] : []),
    ["contract", "Contract", "The role contract its worker got, or would get now"],
    ...(i.state === "ready" && i.pr ? [["merge", "Merge…", "Check the merge first, then merge"] as [string, string, string]] : []),
    ...(open ? [["lit", "Force Lit…", "Your hold on it: every command about it waits for you"] as [string, string, string]] : []),
    ...(open && i.head_sha ? [["verdict", "Verdict…", "Your verdict on its head: merge or fix"] as [string, string, string]] : []),
  ];
  // A tool the item no longer offers (a link's merge after the item left ready) stays shut.
  const on = tools.some(t => t[0] === tool) ? tool : null;
  return (
    <aside className={"card panel wk-item st-" + st} aria-label="Item panel">
      <div>
        <div className="sub">{planTitle(c, i.plan)} · {i.id}</div>
        <h2>{i.title}</h2>
      </div>
      <div className="state">{i.state === "done" || i.state === "closed" ? i.state : STATION_WORD[st]}{i.state !== "done" && i.state !== "closed" && STATION_WORD[st] !== i.state ? ` (${i.state})` : ""}.</div>
      <div className="acts">
        {canStart(i) ? <a className="btn pri" href={href("start", { plan: i.plan, item: i.id })}>Start a session</a> : null}
        {s ? <button className="btn" onClick={() => onFloor(s.id)}>Open its session</button> : null}
        {holds.length ? <button className="btn" id="lit-clear" disabled={busy.has(litKey(i.id))} title="Lifts every hold listed below, so the switch of its lane applies to this item again" onClick={() => void clearLit(litKey(i.id), i.id, holds)}>{holds.length > 1 ? `Clear all ${holds.length} holds` : "Clear forced Lit"}</button> : null}
        {canClose(i) ? <CloseItem i={i} at={at} /> : null}
        {close}
      </div>
      <div className="acts wk-tools" role="group" aria-label="Item tools">
        {tools.map(([k, label, title]) => <button key={k} className="btn ghost" id={"tool-" + k} aria-expanded={on === k} title={title} onClick={() => setTool(on === k ? null : k)}>{label}</button>)}
        <button className="btn ghost" id="tool-refresh" disabled={busy.has("refresh:item:" + i.id)} title="Reads the item's PR from the forge now" onClick={() => void refreshFacts({ item: i.id }, prRef || "the item's PR")}>Refresh from the forge</button>
      </div>
      {on === "edit" ? <EditItem i={i} onDone={() => setTool(null)} /> : null}
      {on === "lit" ? <ForceLit i={i} onDone={() => setTool(null)} /> : null}
      {on === "verdict" ? <Verdict i={i} onDone={() => setTool(null)} /> : null}
      {on === "merge" ? <MergeCheck i={i} /> : null}
      {on === "contract" ? <Contract i={i} s={s} /> : null}
      {prRef ? (
        <div className="wk-pr">
          {pr ? <><Gates pr={pr} /> <span className={"s-" + why!.st}>{why!.text}</span> · </> : null}
          <a href={href("prs", { q: prRef })}>{prRef} on the PRs screen</a>
          <small>Checks, review and the threads that count, from the forge.</small>
        </div>
      ) : null}
      <Facts rows={facts} />
      {holds.length ? (
        <div className="wk-sec wk-holds">
          <div className="h">Forced Lit <small>{plural(holds.length, "hold")}</small></div>
          <p className="why">No switch of its lane reaches this item while a hold is on it.</p>
          <HoldList holds={holds} nameOf={sid => sname(c, sid)} now={c.now} act={h => (
            <button className="btn" disabled={busy.has(litKey(i.id, h)) || busy.has(litKey(i.id))} title={holds.length > 1 ? "Lifts this hold only. The others still keep the item Lit" : "Lifts this hold, so the switch of its lane applies to this item again"} onClick={() => void clearLit(litKey(i.id, h), i.id, [h])}>Clear</button>
          )} />
        </div>
      ) : null}
      {others.length ? <p className="why">Also worked on it: {others.map(x => `${sessionName(x)} (${x.role || "agent"}, ${x.state})`).join(", ")}.</p> : null}
      <div className="wk-sec">
        <div className="h">Reports <small>{reports.length || ""}</small></div>
        {reports.length ? reports.map((r, n) => <pre key={r.id || n} className="wk-report">{typeof r.body === "string" ? r.body : JSON.stringify(r.body, null, 2)}</pre>) : <p className="empty">No reports yet.</p>}
      </div>
      <div className="wk-sec">
        <div className="h">Commands <small>{cmds.length || ""}</small></div>
        {cmds.length ? cmds.map(x => (
          <a key={x.id} className="wk-cmd" href={cmdHref(x.id)} title={x.reason || undefined}>
            <code>{x.kind}</code><span>{[x.status, x.level ? "level " + x.level : null].filter(Boolean).join(" · ")}</span><small>{ageText(c.now - Date.parse(x.created_at))}</small>
          </a>
        )) : <p className="empty">{d && d.loading ? "Loading." : "No commands."}</p>}
      </div>
      <div className="wk-sec">
        <div className="h">Events <small>{evs.length || ""}</small></div>
        {evs.length ? <ol className="wk-tl">{evs.slice(0, 60).map(e => <li key={e.id}><time title={day(e.ts, c.now)}>{clock(e.ts)}</time><span>{sentence(e, sid => sname(c, sid))}</span></li>)}</ol>
          : <p className="empty">{ev && ev.loading ? "Loading." : ev && ev.error ? ev.error.message : "No recent events for this item."}</p>}
      </div>
    </aside>
  );
}

// ------------------------------------------------------------------ the screen

export function Plans() {
  useLoad("items");
  useSlashFocus("wk-search");
  const p = useHashParams();
  const ui = useWork(s => s.ui);
  const itemsE = useWork(s => s.items);
  const boardE = S.useStore(s => s.board);
  const sessions = S.useStore(s => s.sessions.data);
  const prs = S.useStore(s => s.prs.data) as PrsFull | undefined;
  const hidden = S.useStore(s => s.settings.data && s.settings.data.hidden);
  const now = useNow();
  const board = boardE.data;
  const c: Ctx = useMemo(() => ({
    board, prs, now, sel: p.item || null,
    byId: new Map((sessions || []).map(s => [s.id, s])),
    needs: needsYou(board),
    pm: { plans: new Map((board ? board.plans : []).map(x => [x.id, x.title])) } as unknown as FloorModel,
  }), [board, sessions, prs, now, p.item]);
  const all = itemsE.data || [];
  const items = shownItems(all, hidden);
  const hiddenN = all.length - items.length;
  const lines = useMemo(() => linesOf(board, items), [board, items]);
  const sel = p.item || null;
  const [newPlan, setNewPlan] = useState(false);

  // A switch that has run out: read the items again, once for each end, since no event will.
  const ranOut = all.filter(i => i.lane && i.lane.until && Date.parse(i.lane.until) <= now).map(i => i.lane!.until).sort().pop() || "";
  useEffect(() => {
    if (!ranOut) return;
    void load("items");
    if (sel) loadItem(sel);
  }, [ranOut]);

  // On a phone the panel sits above the lines: bring it into view when an item opens.
  useEffect(() => {
    if (!sel || window.innerWidth > 1040) return;
    const el = document.querySelector(".wk-item");
    if (el) el.scrollIntoView({ block: "start" });
  }, [sel]);

  const done = items.filter(isDone).length;
  const startable = (board ? board.plans : []).reduce((n, x) => n + (x.startable || []).length, 0);
  const err = itemsE.error || boardE.error;
  const main = ui.plansView === "items"
    ? <AllItems items={items} all={items} c={c} />
    : <div className="tracks">{lines.map(l => <Track key={l.plan.id} l={l} c={c} />)}{!lines.length && itemsE.data ? <div className="card"><p className="empty wk-pad">No plans yet. New plan registers one; its planner files the items, or you add them.</p></div> : null}</div>;
  return (
    <section className="view wk-plans" aria-label="Plans">
      <div className="bar">
        <span className="seg" role="group" aria-label="View">
          <button aria-pressed={ui.plansView === "lines"} onClick={() => setUI({ plansView: "lines" })}>Lines</button>
          <button aria-pressed={ui.plansView === "items"} onClick={() => setUI({ plansView: "items" })}>All items</button>
        </span>
        {ui.plansView === "items" ? (
          <>
            <input className="search" id="wk-search" type="search" value={ui.q} placeholder="Search items  ( / )" aria-label="Search items" onChange={e => setUI({ q: e.target.value })}
              onKeyDown={e => { if (e.key === "Escape" && ui.q) { e.stopPropagation(); setUI({ q: "" }); } }} />
            <span className="seg" role="group" aria-label="Group by">
              {([["plan", "By plan"], ["need", "By need"], ["repo", "By repo"]] as const).map(([k, l]) => <button key={k} aria-pressed={ui.group === k} onClick={() => setUI({ group: k })}>{l}</button>)}
            </span>
          </>
        ) : null}
        <span className="sp" />
        <a className="ctl wk-link" href="#prs">Checks, review and threads: PRs</a>
        <button className="btn" id="plan-new-btn" aria-expanded={newPlan} onClick={() => setNewPlan(!newPlan)}>New plan</button>
        <a className="btn" href="#start">Start a session</a>
      </div>
      {newPlan ? <NewPlan onDone={() => setNewPlan(false)} /> : null}
      <p className="stamp">
        {itemsE.data ? `${plural(lines.length, "plan")} · ${plural(items.length, "item")}, ${done} done · ${startable ? startable + " startable" : "nothing startable"}` : itemsE.loading ? "Loading the plans." : ""}
        {hiddenN ? <> · <a href="#settings">{plural(hiddenN, "item")} in repositories hidden by Settings</a></> : null}
      </p>
      {err ? <p className="line bad">{err.message}</p> : null}
      <div className={sel ? "cols wk-cols" : undefined}>
        <div className="wk-main">{main}</div>
        {sel ? <ItemPanel id={sel} items={all} c={c} open={p.tool} /> : null}
      </div>
    </section>
  );
}
