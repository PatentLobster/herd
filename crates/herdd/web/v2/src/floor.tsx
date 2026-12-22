// The Floor, on herdd's data: every herdr pane, grouped by
// workspace › tab (or plan, state, none), sorted, filtered, as tiles, rows or herdr's own map;
// a saved-view chip row; the session panel beside it.

import { useMemo, useState } from "react";
import type { DragEvent, ReactElement } from "react";
import type { Node } from "./layout";
import { MapTab } from "./map";
import { Panel } from "./panel";
import { css, drag, findTile, Mini, moveTo, planColor, position, revealPanel, useNow } from "./shared";
import * as S from "./store";
import { Beat } from "./timeline";
import type { FloorPrefs, Group, Sort, FloorLayoutKind } from "./types";
import { ageText, floorModel, RANK, ST_TITLE, type FloorModel, type St, type TabView, type Tile } from "./words";

// ------------------------------------------------------------------ chips, filter, sort, group

interface Chip { key: string; label: string; test: (x: Tile) => boolean; view?: Partial<{ group: Group; sort: Sort; layout: FloorLayoutKind; q: string }> }

function chipsOf(m: FloorModel, prefs: FloorPrefs): Chip[] {
  const out: Chip[] = [
    { key: "all", label: "Everything", test: () => true, view: { group: "tab" } },
    { key: "need", label: "Needs me", test: x => x.st === "you" || x.st === "bad", view: { group: "none" } },
  ];
  for (const [id, title] of m.plans) if (m.tiles.some(x => x.plan === id)) out.push({ key: "plan:" + id, label: title, test: x => x.plan === id, view: { group: "state" } });
  out.push({ key: "mine", label: "Mine, not herd's", test: x => x.kind === "foreign", view: { group: "tab" } });
  out.push({ key: "close", label: "Safe to close", test: x => x.st === "close", view: { group: "plan" } });
  for (const v of prefs.views) {
    const base = out.find(c => c.key === v.chip);
    out.push({ key: "view:" + v.name, label: v.name, test: base ? base.test : () => true, view: { group: v.group, sort: v.sort, layout: v.layout, q: v.q } });
  }
  return out;
}

function matches(m: FloorModel, x: Tile, q: string): boolean {
  if (!q) return true;
  const s = x.session;
  const hay = [x.name, x.lead, x.say, x.tab && x.tab.label, x.tab && x.tab.wsLabel, x.plan && m.plans.get(x.plan), x.plan, s && s.item, s && s.role, s && s.harness, x.agent, x.pr && `${x.pr.repo}#${x.pr.number}`, x.pr && x.pr.title]
    .filter(Boolean).join(" ").toLowerCase();
  return q.toLowerCase().split(/\s+/).filter(Boolean).every(w => hay.includes(w));
}

function sorter(m: FloorModel, sort: Sort, prefs: FloorPrefs, now: number) {
  const tabIx = new Map(m.tabs.map((t, i) => [t.id, i]));
  const tabPos = (x: Tile) => (x.tab ? tabIx.get(x.tab.id) ?? 1e6 : 1e6);
  const quiet = (x: Tile) => (x.since == null ? 0 : now - x.since);
  const pane = (a: Tile, b: Tile) => tabPos(a) - tabPos(b) || a.order - b.order || a.name.localeCompare(b.name);
  const pin = (x: Tile) => (prefs.pins.includes(x.key) ? 1 : 0);
  const mine = new Map(prefs.order.map((k, i) => [k, i]));
  const by: Record<Sort, (a: Tile, b: Tile) => number> = {
    need: (a, b) => pin(b) - pin(a) || RANK[a.st] - RANK[b.st] || quiet(b) - quiet(a) || pane(a, b),
    quiet: (a, b) => quiet(b) - quiet(a) || pane(a, b),
    name: (a, b) => a.name.localeCompare(b.name) || pane(a, b),
    pane,
    mine: (a, b) => (mine.get(a.key) ?? 1e6) - (mine.get(b.key) ?? 1e6) || pane(a, b),
  };
  return by[sort];
}

interface GroupOf { key: string; title: string; tiles: Tile[]; tab: TabView | null; ws: string | null; wsLabel: string | null }

function groupsOf(m: FloorModel, list: Tile[], group: Group, includeEmptyTabs: boolean): GroupOf[] {
  if (group === "none") return list.length ? [{ key: "all", title: "All sessions", tiles: list, tab: null, ws: null, wsLabel: null }] : [];
  if (group === "tab") {
    const out: GroupOf[] = [];
    for (const t of m.tabs) {
      const tiles = list.filter(x => x.tab && x.tab.id === t.id);
      if (tiles.length || includeEmptyTabs) out.push({ key: t.id, title: t.label, tiles, tab: t, ws: t.ws, wsLabel: t.wsLabel });
    }
    const loose = list.filter(x => !x.tab);
    if (loose.length) out.push({ key: "~loose", title: "Not on herdr's layout", tiles: loose, tab: null, ws: "~", wsLabel: "Not on the floor" });
    return out;
  }
  const keyOf = (x: Tile) => (group === "plan" ? x.plan || "~" : x.st);
  const keys: string[] = group === "plan" ? [...m.plans.keys(), "~"] : (Object.keys(RANK) as St[]).sort((a, b) => RANK[a as St] - RANK[b as St]);
  return keys.map(k => {
    const tiles = list.filter(x => keyOf(x) === k);
    const title = group === "plan" ? (k === "~" ? "No plan" : m.plans.get(k) || k) : ST_TITLE[k as St];
    return { key: k, title, tiles, tab: null, ws: null, wsLabel: null };
  }).filter(g => g.tiles.length);
}

// ------------------------------------------------------------------ tiles and rows

function Say({ x }: { x: Tile }) {
  return <span className="say"><b>{x.lead}</b>{x.say ? " · " + x.say : ""}</span>;
}
function Gates({ g }: { g: Tile["gates"] }) {
  if (!g) return <span />;
  const t = ["CI", "review", "base", "threads"].map((n, i) => n + ": " + ({ "": "ok", n: "failing", w: "waiting", o: "not yet" } as Record<string, string>)[g[i]!]).join(", ");
  return <span className="gates" title={t} aria-label={t}>{g.map((c, i) => <i key={i} className={c || undefined} />)}</span>;
}

interface TileProps { x: Tile; m: FloorModel; sel: boolean; pinned: boolean; group: Group; pending: Map<string, Node | null>; now: number }

function dragProps(x: Tile) {
  return {
    draggable: true,
    onDragStart: (e: DragEvent) => { drag.tile = x; e.dataTransfer.effectAllowed = "move"; e.dataTransfer.setData("text/plain", x.name); (e.currentTarget as HTMLElement).classList.add("drag"); },
    onDragEnd: (e: DragEvent) => { drag.tile = null; (e.currentTarget as HTMLElement).classList.remove("drag"); },
  };
}
function open(m: FloorModel, x: Tile) {
  if (m.herdr !== "connected") { S.toast("Waits for herdr to come back."); return; }
  if (x.session && x.session.state === "live") void S.act("focus:" + x.key, "pane.focus", { session: x.session.id }, { done: `${x.name} is in front in herdr.` });
  else if (x.pane) void S.act("focus:" + x.key, "pane.focus", { pane: x.pane }, { done: `Pane ${x.pane} is in front in herdr.` });
}

function TileCard({ x, m, sel, pinned, group, pending, now }: TileProps) {
  const pos = position(m, x, pending);
  const where = [group !== "tab" && x.tab ? `${x.tab.wsLabel} › ${x.tab.label}` : null, pos].filter(Boolean).join(" · ");
  const pc = planColor(m, x.plan);
  return (
    <button className={"tile s-" + x.st} style={css({ "--pc": pc })} data-key={x.key} aria-selected={sel}
      onClick={() => { S.select(x.key); revealPanel(); }} onDoubleClick={() => open(m, x)} title="Double-click to open its pane in herdr" {...dragProps(x)}>
      <span className="nm"><span className="dot" /><b>{x.name}</b>{pinned ? <span className="pin" aria-label="pinned">★</span> : null}</span>
      <Say x={x} />
      <span className="hbrow"><Beat sid={x.session ? x.session.id : null} /><span className="age">{x.since != null ? ageText(now - x.since) : ""}</span></span>
      <span className="ft"><span className="kind">{x.session ? [x.session.role || "not herd's", x.session.harness].join(" · ") : x.agent || ""}</span><Gates g={x.gates} /></span>
      {where ? <span className="where">{where}</span> : null}
    </button>
  );
}

function RowItem({ x, m, sel, pinned, now }: TileProps) {
  return (
    <button className={"row s-" + x.st} data-key={x.key} aria-selected={sel} onClick={() => { S.select(x.key); revealPanel(); }} onDoubleClick={() => open(m, x)} {...dragProps(x)}>
      <span className="nm"><span className="dot" /><b>{x.name}</b>{pinned ? <span className="pin" aria-label="pinned">★</span> : null}</span>
      <Say x={x} />
      <Beat sid={x.session ? x.session.id : null} />
      <Gates g={x.gates} />
      <span className="age">{x.since != null ? ageText(now - x.since) : ""}</span>
    </button>
  );
}

// ------------------------------------------------------------------ one group

interface SectionProps { g: GroupOf; m: FloorModel; prefs: FloorPrefs; sel: string | null; folded: boolean; shown: Set<string>; pending: Map<string, Node | null>; now: number }

function Section({ g, m, prefs, sel, folded, shown, pending, now }: SectionProps) {
  const [over, setOver] = useState(false);
  const layout = prefs.layout || "tiles";
  const group = prefs.group || "tab";
  const t = g.tab;
  const n = t ? t.panes.size : g.tiles.length;
  const head = (
    <header style={css({ "--pc": group === "plan" ? planColor(m, g.key === "~" ? null : g.key) : undefined })}>
      {t && layout !== "map" ? <Mini t={t} m={m} sel={sel} pending={pending} /> : null}
      <span className="t">{g.title}</span>
      <small>{`${n} ${n === 1 ? "pane" : "panes"}${t && n > 1 ? ` · ${t.area.w}×${t.area.h}` : ""}${t && t.zoomed ? " · zoomed" : ""}`}</small>
      <button className="tw" aria-expanded={!folded} onClick={() => S.toggleFold(g.key)}>{folded ? "unfold" : "fold"}</button>
    </header>
  );
  const onDragOver = (e: DragEvent) => { if (!drag.tile) return; e.preventDefault(); setOver(true); };
  const onDrop = (e: DragEvent) => {
    e.preventDefault();
    setOver(false);
    const x = drag.tile;
    drag.tile = null;
    if (!x) return;
    const onTile = (e.target as HTMLElement).closest("[data-key]") as HTMLElement | null;
    if (group === "tab" && t && x.tab && x.tab.id !== t.id) { moveTo(m, x, t, null, "col", pending); return; }
    if (layout === "map") return;
    if (onTile && onTile.dataset.key !== x.key) {
      S.reorder(x.key, onTile.dataset.key!, [...document.querySelectorAll<HTMLElement>(".floor [data-key]")].map(el => el.dataset.key!));
      S.toast("Sort switched to My order. herd keeps the order for this machine.");
      return;
    }
    const keyOf = (y: Tile) => (group === "plan" ? y.plan || "~" : group === "state" ? y.st : "all");
    if (group !== "tab" && keyOf(x) !== g.key) S.toast(group === "plan" ? "A session's plan comes from its work item. Group by workspace and tab to move panes." : "A session's state is its own. Group by workspace and tab to move panes.");
  };
  let body = null;
  if (!folded) {
    if (layout === "map" && t) body = <MapTab t={t} m={m} sel={sel} shown={shown} pending={pending} />;
    else if (layout === "map") body = <p className="note">These sessions have no pane on herdr's layout.</p>;
    else if (!g.tiles.length) body = <p className="note">Plain shells only.</p>;
    else {
      const Item = layout === "rows" ? RowItem : TileCard;
      body = <div className={layout === "rows" ? "rows" : "tiles"}>{g.tiles.map(x => <Item key={x.key} x={x} m={m} sel={sel === x.key} pinned={prefs.pins.includes(x.key)} group={group} pending={pending} now={now} />)}</div>;
    }
  }
  return (
    <section className={"fg" + (over ? " over" : "")} aria-label={g.title} data-group={g.key} onDragOver={onDragOver} onDragLeave={() => setOver(false)} onDrop={onDrop}>
      {head}
      {body}
    </section>
  );
}

// ------------------------------------------------------------------ the screen

function Views({ chips, counts, chip }: { chips: Chip[]; counts: Map<string, number>; chip: string }) {
  const [naming, setNaming] = useState<string | null>(null);
  const save = () => { if (naming && naming.trim()) { S.saveView(naming); S.toast(`Saved the view ${naming.trim()} on this machine.`); } setNaming(null); };
  return (
    <div className="bar" role="toolbar" aria-label="Views">
      {chips.map(c => {
        const b = <button key={c.key} className="chip" aria-pressed={chip === c.key} onClick={() => S.setChip(c.key, c.view)}>{c.label}<b>{counts.get(c.key) ?? 0}</b></button>;
        if (!c.key.startsWith("view:")) return b;
        return <span key={c.key} className="chipx">{b}<button className="x" aria-label={`Remove the view ${c.label}`} title="Remove this view" onClick={() => S.dropView(c.key.slice(5))}>×</button></span>;
      })}
      {naming == null
        ? <button className="chip add" onClick={() => setNaming("")}>+ Save this view</button>
        : <span className="saveview">
          <input autoFocus value={naming} maxLength={60} placeholder="Name this view" aria-label="Name of the view"
            onChange={e => setNaming(e.target.value)} onKeyDown={e => { if (e.key === "Enter") save(); if (e.key === "Escape") setNaming(null); }} />
          <button className="btn" onClick={save} disabled={!naming.trim()}>Save</button>
          <button className="btn ghost" onClick={() => setNaming(null)}>Cancel</button>
        </span>}
    </div>
  );
}

export function Floor() {
  const layout = S.useStore(s => s.layout);
  const sessions = S.useStore(s => s.sessions);
  const board = S.useStore(s => s.board);
  const prs = S.useStore(s => s.prs);
  const prefs = S.useStore(s => s.floor);
  const q = S.useStore(s => s.q);
  const chip = S.useStore(s => s.chip);
  const sel = S.useStore(s => s.sel);
  const folded = S.useStore(s => s.folded);
  const pending = S.useStore(s => s.pending);
  const now = useNow();
  const m = useMemo(() => floorModel(layout.data, sessions.data, board.data, prs.data, now), [layout.data, sessions.data, board.data, prs.data, now]);
  const chips = useMemo(() => chipsOf(m, prefs), [m, prefs]);
  const active = chips.find(c => c.key === chip) || chips[0]!;
  const group = prefs.group || "tab";
  const sort = prefs.sort || "need";
  const lay = prefs.layout || "tiles";
  const counts = useMemo(() => new Map(chips.map(c => [c.key, m.tiles.filter(c.test).length])), [chips, m]);
  const list = useMemo(() => m.tiles.filter(x => active.test(x) && matches(m, x, q)).sort(sorter(m, sort, prefs, now)), [m, active, q, sort, prefs, now]);
  const shown = useMemo(() => new Set(list.map(x => x.key)), [list]);
  const unfiltered = active.key === "all" && !q;
  const groups = useMemo(() => groupsOf(m, list, group, lay === "map" && unfiltered), [m, list, group, lay, unfiltered]);
  const selTile = useMemo(() => (sel ? m.tiles.find(x => x.key === sel) || findTile(m, sel.slice(2)) || null : null), [m, sel]);

  const loading = !layout.data && !sessions.data && (layout.loading || sessions.loading);
  const err = layout.error || sessions.error || board.error;
  let note = null;
  // herdr lost has the frame's banner; the Floor adds a line only for the other two states.
  if (m.herdr !== "connected" && m.herdr !== "unreachable" && layout.data) note = <p className="line bad">{m.herdr === "readonly" ? "Another herd instance acts on this herdr: herd only reads it, so panes cannot be moved here." : "This profile watches no herdr, so there are no panes to show."}</p>;

  // The sections, workspace by workspace when grouped by tab.
  const out: ReactElement[] = [];
  if (group === "tab") {
    let ws: { key: string; label: string; kids: ReactElement[]; tabs: number; panes: number } | null = null;
    const flush = () => {
      if (!ws) return;
      out.push(
        <section key={"ws:" + ws.key} className={lay === "map" ? "ws grid" : "ws"} aria-label={"Workspace " + ws.label}>
          <h3>{ws.label}<small>{`${ws.tabs} ${ws.tabs === 1 ? "tab" : "tabs"} · ${ws.panes} ${ws.panes === 1 ? "pane" : "panes"}`}</small></h3>
          {ws.kids}
        </section>,
      );
    };
    for (const g of groups) {
      if (!ws || ws.key !== g.ws) { flush(); ws = { key: g.ws || "~", label: g.wsLabel || "", kids: [], tabs: 0, panes: 0 }; }
      ws.tabs++;
      ws.panes += g.tab ? g.tab.panes.size : g.tiles.length;
      ws.kids.push(<Section key={g.key} g={g} m={m} prefs={prefs} sel={sel} folded={folded.has(g.key)} shown={shown} pending={pending} now={now} />);
    }
    flush();
  } else {
    for (const g of groups) out.push(<Section key={g.key} g={g} m={m} prefs={prefs} sel={sel} folded={folded.has(g.key)} shown={shown} pending={pending} now={now} />);
  }

  return (
    <section className="view" aria-label="Floor">
      <Views chips={chips} counts={counts} chip={active.key} />
      <div className="bar">
        <input className="search" value={q} onChange={e => S.setQuery(e.target.value)} placeholder="Filter sessions, PRs, tickets" aria-label="Filter sessions" />
        <span className="sp" />
        <label className="ctl">Group <select value={group} onChange={e => S.setGroup(e.target.value as Group)}>
          <option value="tab">Workspace › tab</option><option value="plan">Plan</option><option value="state">State</option><option value="none">None</option>
        </select></label>
        <label className="ctl">Sort <select value={sort} disabled={lay === "map"} onChange={e => S.setSort(e.target.value as Sort)}>
          <option value="need">Needs me first</option><option value="quiet">Quiet longest</option><option value="name">Name</option><option value="pane">Pane order</option><option value="mine">My order</option>
        </select></label>
        <span className="seg" role="group" aria-label="Layout">
          {(["tiles", "rows", "map"] as FloorLayoutKind[]).map(l => <button key={l} aria-pressed={lay === l} onClick={() => S.setLayout(l)}>{l[0]!.toUpperCase() + l.slice(1)}</button>)}
        </span>
      </div>
      {err ? <p className="line bad">{err.message}</p> : null}
      {note}
      <div className="cols">
        <div className="floor">
          {loading ? <p className="stamp">Loading the Floor.</p> : null}
          {out}
          {!loading && !list.length && !(lay === "map" && out.length) ? <p className="stamp">{m.tiles.length ? "No session matches." : "No agents on herdr's panes yet."}</p> : null}
        </div>
        <Panel x={selTile} m={m} pending={pending} />
      </div>
    </section>
  );
}
