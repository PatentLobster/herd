// Activity: Stories (one entry per outcome, built from the
// events under it, with their chain), Events (every event as a sentence, with who caused it,
// filters and Load older by cursor), Commands (cmd.list with status chips), under a tally
// of real counts, and Costs (board.get `costs`: the cost ledger rolled up, and the budgets). Events are read by cursor only: 200 before the head, and 200 more per Load
// older; a pruned gap reads from the oldest event kept and says so.

import { useEffect, useMemo, type ReactNode } from "react";
import * as A from "./attn";
import { actorKey, ago, ahead, budgetWords, clock, itemBudgetWords, ownWords, day, ENDED, resultSummary, sentence, statusWord, stories, target, tokens, usd, who, type Story, type WhoKey } from "./attention";
import { Actor, cmdHref, Level, openOnFloor, Status, useNames } from "./bits";
import { useInboxTotal } from "./home";
import { useNow } from "./shared";
import * as S from "./store";
import type { BoardCosts, CmdFull, CmdListAnswer, HerdEventFull } from "./types";

const WHO: [WhoKey, string][] = [["all", "Everyone"], ["herd", "herd on its own"], ["you", "You"], ["agents", "Agents"]];
const STATS = ["suggested", "approved", "running", "done", "failed", "refused", "unknown", "expired", "dismissed", "observed"];
const sameDay = (ts: string | null | undefined, now: number) => { const t = ts ? new Date(ts) : null; const n = new Date(now); return !!t && t.getFullYear() === n.getFullYear() && t.getMonth() === n.getMonth() && t.getDate() === n.getDate(); };
const whoOk = (w: WhoKey, a: HerdEventFull["actor"]) => w === "all" || actorKey(a) === w;

function useWindow() {
  const ev = A.useA(s => s.ev);
  const auth = S.useStore(s => s.auth);
  const cursor = S.useStore(s => s.board.data && s.board.data.cursor);
  useEffect(() => { if (auth === "in" && cursor && !ev.loaded && !ev.loading && !ev.error) void A.loadEvents(false); }, [auth, cursor, ev.loaded, ev.loading, ev.error]);
  return ev;
}

function Older() {
  const ev = A.useA(s => s.ev);
  return (
    <div className="older">
      <button className="btn" disabled={ev.loading || !ev.loaded || ev.startSeq === 0} onClick={() => void A.loadEvents(true)}>{ev.startSeq === 0 ? "No older events" : ev.loading ? "Reading" : "Load older"}</button>
      <span>{ev.pruned ? "Older events were pruned; this starts at the oldest kept." : "Walks back by cursor, 200 events at a time, never by time."}</span>
    </div>
  );
}

function Tally({ cmds, now }: { cmds: CmdFull[] | undefined; now: number }) {
  const inbox = useInboxTotal();
  const prs = S.useStore(s => s.prs.data);
  const today = (cmds || []).filter(c => sameDay(c.created_at, now));
  const own = today.filter(c => c.status === "done" && c.level === "auto" && !(c.actor && c.actor.kind === "owner")).length;
  const held = today.filter(c => c.status === "refused" || statusWord(c) === "held").length;
  const mergedList = prs ? (prs as { merged?: unknown }).merged : undefined;
  const merged = Array.isArray(mergedList) ? mergedList.length : null;
  const cell = (n: number | null, label: string, cls = "") => <div><b className={cls}>{n == null ? "–" : n}</b><span>{label}</span></div>;
  return (
    <div className="tally" aria-label="Today in numbers">
      {cell(cmds ? own : null, "done on its own today", "c-work")}
      {cell(inbox, "wait for you (in the Inbox)", "c-you")}
      {cell(cmds ? held : null, "held back or refused today")}
      {cell(merged, "PRs merged this week", "c-ready")}
    </div>
  );
}

function StoryItem({ st, now }: { st: Story; now: number }) {
  return (
    <article className={"story" + (st.ask ? " ask" : "")}>
      <time dateTime={st.ts} title={day(st.ts, now)}>{clock(st.ts)}</time>
      <div className="minw0">
        <h4>{st.title}</h4>
        {st.text ? <p>{st.text}</p> : null}
        <div className="chain">{st.chain.map((l, i) => <span key={i} className="lk">{i ? <i aria-hidden="true">→</i> : null}<span className={l.tone || undefined}>{l.text}</span></span>)}</div>
        {st.command ? <div className="fb"><a className="btn ghost" href={cmdHref(st.command)}>Details</a>{st.ask ? <a className="btn" href="#home">In the Inbox</a> : null}</div> : null}
      </div>
    </article>
  );
}

function Stories({ now }: { now: number }) {
  const ev = useWindow();
  const all = A.useData<CmdListAnswer>("all");
  const pending = A.useData<CmdFull[]>("pending");
  const nameOf = useNames();
  const plan = A.useA(s => s.plan);
  const whoK = A.useA(s => s.who);
  const list = useMemo(() => {
    const m = new Map<string, CmdFull>();
    for (const c of (all.data && all.data.commands) || []) m.set(c.id, c);
    for (const c of pending.data || []) m.set(c.id, c);
    return stories(ev.list, m, nameOf).filter(s => (!plan || s.plan === plan) && whoOk(whoK, s.actor));
  }, [ev.list, all.data, pending.data, nameOf, plan, whoK]);
  return (
    <>
      <Tally cmds={all.data && all.data.commands} now={now} />
      {ev.error ? <p className="line bad">{ev.error}</p> : null}
      <div className="card" id="stories">
        {list.map(s => <StoryItem key={s.key} st={s} now={now} />)}
        {!list.length ? <p className="empty pad">{ev.loading || !ev.loaded ? "Reading events." : "No stories in these events" + (plan || whoK !== "all" ? " with these filters." : ".")}</p> : null}
      </div>
      <Older />
    </>
  );
}

function Events({ now }: { now: number }) {
  const ev = useWindow();
  const nameOf = useNames();
  const { plan, who: whoK, session, ekind } = A.useA(s => s);
  const kinds = useMemo(() => [...new Set(ev.list.map(e => e.kind))].sort(), [ev.list]);
  const sess = useMemo(() => [...new Set(ev.list.map(e => e.subject && e.subject.session).filter((x): x is string => !!x))], [ev.list]);
  const shown = ev.list.filter(e => (!plan || e.subject.plan === plan) && (!session || e.subject.session === session) && (!ekind || e.kind === ekind) && whoOk(whoK, e.actor)).slice().reverse();
  const head = S.useStore(s => s.board.data && s.board.data.cursor);
  return (
    <>
      <div className="bar sub2">
        <label className="ctl">Session <select value={session} onChange={e => A.setFilter({ session: e.target.value })}><option value="">All sessions</option>{sess.map(s => <option key={s} value={s}>{nameOf(s)}</option>)}</select></label>
        <label className="ctl">Kind <select value={ekind} onChange={e => A.setFilter({ ekind: e.target.value })}><option value="">All kinds</option>{kinds.map(k => <option key={k} value={k}>{k}</option>)}</select></label>
        <span className="sp" />
        <span className="ctl">Newest first, read by cursor.{head ? " Head " + head + "." : ""}</span>
      </div>
      {ev.error ? <p className="line bad">{ev.error}</p> : null}
      <div className="card" id="events">
        {shown.map(e => {
          const sub = e.subject || {};
          const seq = String(e.cursor || "").split(":")[1] || "";
          return (
            <div className="ev" key={e.id} id={"ev-" + seq}>
              <time dateTime={e.ts} title={day(e.ts, now) + " · seq " + seq}>{clock(e.ts)}</time>
              <div className="minw0">
                <span className="sn"><Actor a={e.actor} nameOf={nameOf} />{sentence(e, nameOf)}</span>
                <span className="chips">
                  {e.cause ? (e.cause.startsWith("c_") ? <a className="tagc" href={cmdHref(e.cause)} title={"cause " + e.cause}>cause {e.cause.slice(-6).toLowerCase()}</a> : <span className="tagc" title={"cause " + e.cause}>cause {e.cause.split(/[._]/).pop()!.slice(-6)}</span>) : null}
                  {sub.session ? <button className="tagc" onClick={() => openOnFloor(sub.session!)}>{nameOf(sub.session)}</button> : null}
                  {sub.item ? <span className="tagc">{sub.item}</span> : null}
                  <code className="tagc k">{e.kind}</code>
                </span>
              </div>
              <code className="kk">{e.kind}</code>
            </div>
          );
        })}
        {!shown.length ? <p className="empty pad">{ev.loading || !ev.loaded ? "Reading events." : ev.list.length ? "No events match." : "No events yet."}</p> : null}
      </div>
      <Older />
    </>
  );
}

function Commands({ now }: { now: number }) {
  const all = A.useData<CmdListAnswer>("all");
  const nameOf = useNames();
  const cstat = A.useA(s => s.cstat);
  const whoK = A.useA(s => s.who);
  const cmds = ((all.data && all.data.commands) || []).filter(c => whoOk(whoK, c.actor));
  const shown = cmds.filter(c => !cstat || statusWord(c) === cstat || c.status === cstat);
  return (
    <>
      <div className="bar sub2" role="toolbar" aria-label="Statuses">
        {STATS.map(x => { const n = cmds.filter(c => c.status === x).length; return <button key={x} className="chip" aria-pressed={cstat === x} onClick={() => A.setFilter({ cstat: cstat === x ? null : x })}><Status c={x} /><b>{n}</b></button>; })}
      </div>
      {all.error ? <p className="line bad">{all.error.message}</p> : null}
      <div className="card ctab" id="commands">
        <div className="cr hd" aria-hidden="true"><span>Kind</span><span>Target</span><span>Status</span><span>Level</span><span>Asked by</span><span>Created</span><span>Expires</span><span>Result</span></div>
        {shown.map(c => (
          <a className="cr" key={c.id} href={cmdHref(c.id)}>
            <span className="k">{c.kind}</span>
            <span className="tg">{target(c, nameOf) || "—"}</span>
            <span><Status c={c} /></span>
            <span><Level level={c.level} kind={c.kind} /></span>
            <span className="by">{who(c.actor, nameOf)}</span>
            <span className="dt" title={day(c.created_at, now)}>{c.created_at ? ago(now - Date.parse(c.created_at)) : ""}</span>
            <span className="dt">{["suggested", "approved"].includes(c.status) ? (c.expires_at ? ahead(c.expires_at, now) : "never") : ""}</span>
            <span className="rs">{resultSummary(c)}</span>
          </a>
        ))}
        {!shown.length ? <p className="empty pad">{all.loading && !all.data ? "Loading commands." : "No commands" + (cstat ? " with status " + cstat : "") + "."}</p> : null}
      </div>
      <p className="older"><span>{all.data && all.data.more ? "The newest 200 commands." : plural(cmds.length)} {cmds.some(c => ENDED.includes(c.status)) ? "Ended ones stay for the record." : ""}</span></p>
    </>
  );
}
const plural = (n: number) => (n === 1 ? "1 command." : n + " commands.");

/** One table of the Costs tab: a header row, then a row per entry, in as many columns. */
function CostTable({ id, title, head, rows, empty }: { id: string; title: string; head: string[]; rows: ReactNode[][]; empty: string }) {
  const cols = { gridTemplateColumns: `minmax(0, 1.6fr) repeat(${head.length - 1}, minmax(0, 1fr))` };
  return (
    <div className="card ctab cost" id={id}>
      <h3>{title}</h3>
      <div className="cost-r hd" style={cols} aria-hidden="true">{head.map(h => <span key={h}>{h}</span>)}</div>
      {rows.map((r, i) => <div className="cost-r" style={cols} key={i}>{r.map((c, j) => <span key={j}>{c}</span>)}</div>)}
      {!rows.length ? <p className="empty pad">{empty}</p> : null}
    </div>
  );
}

function Costs() {
  const c = S.useStore(s => s.board.data && s.board.data.costs) as BoardCosts | undefined;
  const nameOf = useNames();
  if (!c) return <div className="card"><p className="empty pad">herd counts no cost yet. Name the transcript folders in <code>[transcripts]</code> and your prices in <code>[prices]</code> in profile.toml, then approve the change.</p></div>;
  const over = c.lanes.filter(l => l.state === "over").length;
  const cell = (v: ReactNode, label: string, cls = "") => <div><b className={cls}>{v}</b><span>{label}</span></div>;
  const sum = (x: { today_usd: number; total_usd: number }) => [usd(x.today_usd), usd(x.total_usd)];
  // herd's own calls (judge, supervisor) say so; the supervisor's row also names its budget.
  const supBudget = c.supervisor && c.supervisor.budget_usd != null ? " · budget " + usd(c.supervisor.budget_usd) + " a day" : "";
  const roles: ReactNode[][] = c.roles.map(r => r.own ? [r.role + " (herd's own)" + (r.role === "supervisor" ? supBudget : ""), <span className={r.unknown_calls ? "c-review" : ""}>{ownWords(r)}</span>, usd(r.total_usd)] : [r.role, ...sum(r)]);
  if (c.supervisor && !c.roles.some(r => r.role === "supervisor")) roles.push(["supervisor (herd's own)" + supBudget, usd(c.supervisor.today_usd), "—"]);
  const total = c.total;
  const totalCls = !total ? "c-work" : total.state === "over" ? "c-you" : total.state === "warn" ? "c-review" : total.state === "unread" ? "c-bad" : "c-work";
  const itemBudget = c.item_budget_usd != null;
  return (
    <>
      <div className="tally" aria-label="Costs in numbers">
        {cell(usd(c.today_usd), total ? "spent today, of a " + usd(total.budget_usd) + " total budget" : "spent today", totalCls)}
        {cell(usd(c.total_usd), "spent in all")}
        {cell(over, over === 1 ? "lane over its budget" : "lanes over their budgets", over ? "c-you" : "")}
        {cell(c.uncounted_total, "sessions not counted", c.uncounted_total ? "c-bad" : "")}
      </div>
      {!c.reading ? <p className="line bad">herd reads no transcript: <code>[transcripts]</code> in profile.toml names no folder, so it counts only its own calls.</p> : null}
      {total && total.state === "unread" ? <p className="line bad">herd has not counted today's spend yet: new work waits for you until it has.</p> : null}
      <CostTable id="cost-lanes" title="Lanes" head={["Lane", "Today", "Budget today", "In all"]} empty="No lane spent anything yet."
        rows={c.lanes.map(l => [l.lane, usd(l.today_usd), <span className={l.state === "over" ? "c-you" : l.state === "warn" ? "c-review" : l.state === "unread" ? "c-bad" : ""}>{budgetWords(l)}{l.unpriced.length ? " · unpriced: " + l.unpriced.join(", ") : ""}</span>, usd(l.total_usd)])} />
      <CostTable id="cost-roles" title="Roles" head={["Role", "Today", "In all"]} empty="Nothing counted yet." rows={roles} />
      <CostTable id="cost-plans" title="Plans" head={["Plan", "Today", "In all"]} empty="Nothing counted yet." rows={c.plans.map(p => [p.plan, ...sum(p)])} />
      <CostTable id="cost-items" title="Items" head={["Item", "Lane", "Today", "In all", ...(itemBudget ? ["Budget per item"] : [])]} empty="Nothing counted yet."
        rows={c.items.map(i => [<a href={"#plans&item=" + i.item}>{i.item}</a>, i.lane || "—", ...sum(i), ...(itemBudget ? [<span className={i.held ? "c-you" : ""}>{itemBudgetWords(i)}</span>] : [])])} />
      <CostTable id="cost-models" title="Models" head={["Model", "Input", "Output", "Cache read", "Cache write", "Cost"]} empty="No tokens read yet."
        rows={c.models.map(m => [m.model, tokens(m.input), tokens(m.output), tokens(m.cache_read), tokens(m.cache_write), m.usd == null ? <span className="c-bad">no price</span> : usd(m.usd)])} />
      <CostTable id="cost-uncounted" title="Not counted" head={["Session", "Item", "Status", "Why"]} empty="herd read every session that ran today."
        rows={c.uncounted.map(u => [<button className="tagc" onClick={() => openOnFloor(u.session)}>{u.name || nameOf(u.session)}</button>, u.item || "—", u.status, u.why])} />
      <p className="older"><span>Read from each session's own transcript and priced with your <code>[prices]</code>. herd's own calls are what their program reported. A model with no price, a call of unknown cost and a session herd could not read count for nothing here.</span></p>
    </>
  );
}

export function Activity() {
  const tab = A.useA(s => s.tab);
  const plan = A.useA(s => s.plan);
  const whoK = A.useA(s => s.who);
  const plans = S.useStore(s => (s.board.data ? s.board.data.plans : []));
  const now = useNow(30000);
  return (
    <section className="view act">
      <div className="bar">
        <span className="seg" role="tablist" aria-label="Activity">
          {(["stories", "events", "commands", "costs"] as const).map(t => <button key={t} role="tab" aria-selected={tab === t} aria-pressed={tab === t} onClick={() => A.setTab(t)}>{t[0]!.toUpperCase() + t.slice(1)}</button>)}
        </span>
        <span className="sp" />
        {tab !== "commands" && tab !== "costs" ? <label className="ctl">Plan <select value={plan} onChange={e => A.setFilter({ plan: e.target.value })}><option value="">All plans</option>{plans.map(p => <option key={p.id} value={p.id}>{p.title || p.id}</option>)}</select></label> : null}
        {tab !== "costs" ? <label className="ctl">Who <select value={whoK} onChange={e => A.setFilter({ who: e.target.value as WhoKey })}>{WHO.map(([k, l]) => <option key={k} value={k}>{l}</option>)}</select></label> : null}
      </div>
      {tab === "stories" ? <Stories now={now} /> : tab === "events" ? <Events now={now} /> : tab === "commands" ? <Commands now={now} /> : <Costs />}
    </section>
  );
}
