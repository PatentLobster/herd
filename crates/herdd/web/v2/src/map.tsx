// The Map layout: each tab drawn from herdr's split tree and ratios. Drag a divider to resize
// (herdr's pane.resize through a pane next to it), drag a pane onto another of the same tab to
// swap them, onto a pane of another tab to split it in beside that one, or onto another tab's
// box to move it there.

import { useRef, useState } from "react";
import type { DragEvent, PointerEvent, ReactNode } from "react";
import { resizeOf, resizerOf, setRatio, swap, type Node, type Path } from "./layout";
import * as S from "./store";
import { css, drag, findTile, moveTo, planColor, revealPanel, shownTab } from "./shared";
import { herdrBlock, prLink, type FloorModel, type TabView } from "./words";

type Pending = Map<string, Node | null>;
interface Ctx { t: TabView; m: FloorModel; sel: string | null; shown: Set<string>; pending: Pending; tree: Node | null; sizes: Map<string, { w: number; h: number; i: number }> }

export function MapTab({ t, m, sel, shown, pending }: { t: TabView; m: FloorModel; sel: string | null; shown: Set<string>; pending: Pending }) {
  const { tree, rects } = shownTab(t, pending);
  const sizes = new Map(rects.map(r => [r.pane, { w: r.w, h: r.h, i: r.i }]));
  const ctx: Ctx = { t, m, sel, shown, pending, tree, sizes };
  // Cells are about twice as tall as wide.
  return (
    <div className="map" style={{ aspectRatio: `${t.area.w} / ${Math.round(t.area.h * 1.65)}` }}>
      {tree ? <MapNode n={tree} path={[]} c={ctx} /> : null}
    </div>
  );
}

function MapNode({ n, path, c }: { n: Node; path: Path; c: Ctx }) {
  const box = useRef<HTMLDivElement>(null);
  const [live, setLive] = useState<number | null>(null);
  if (n.kind === "leaf") return <PaneCell pane={n.pane} c={c} />;
  const r = live ?? n.ratio;
  const resizer = resizerOf(c.tree, path);
  const off = herdrBlock(c.m.herdr) || (resizer ? null : "herdr resizes a split through a pane beside it, and both sides of this one are cut the same way again: resize the splits inside it.");
  const onDown = (e: PointerEvent<HTMLDivElement>) => {
    if (off) { S.toast(off); return; }
    e.preventDefault();
    const dv = e.currentTarget;
    dv.setPointerCapture(e.pointerId);
    const from = n.ratio;
    let to = from;
    const move = (ev: globalThis.PointerEvent) => {
      const q = box.current!.getBoundingClientRect();
      to = Math.min(0.9, Math.max(0.1, n.dir === "row" ? (ev.clientX - q.left) / q.width : (ev.clientY - q.top) / q.height));
      setLive(to);
    };
    const up = () => {
      dv.removeEventListener("pointermove", move);
      dv.removeEventListener("pointerup", up);
      dv.removeEventListener("pointercancel", up);
      setLive(null);
      const rz = resizeOf(c.tree, path, from, to);
      if (!rz) return;
      const sign = rz.direction === "right" || rz.direction === "down" ? 1 : -1;
      const next = Math.min(0.9, Math.max(0.1, from + sign * rz.amount));
      void S.layoutAct("resize:" + c.t.id + ":" + path.join(""), "pane.resize", rz, new Map([[c.t.id, setRatio(c.tree, path, next)]]), "Resized the split.");
    };
    dv.addEventListener("pointermove", move);
    dv.addEventListener("pointerup", up);
    dv.addEventListener("pointercancel", up);
  };
  const label = `${Math.round(r * 100)} / ${Math.round((1 - r) * 100)}`;
  return (
    <div ref={box} className={"sp2 " + (n.dir === "row" ? "sx" : "sy")}>
      <div className="side" style={{ flex: `${r} 1 0` }}><MapNode n={n.a} path={[...path, 0]} c={c} /></div>
      <div className={"dv" + (live != null ? " on" : "") + (off ? " no" : "")} role="separator" aria-orientation={n.dir === "row" ? "vertical" : "horizontal"}
        aria-valuenow={Math.round(r * 100)} aria-valuemin={10} aria-valuemax={90} title={off || "Drag to resize the split"} onPointerDown={onDown}>
        <b>{label}</b>
      </div>
      <div className="side" style={{ flex: `${1 - r} 1 0` }}><MapNode n={n.b} path={[...path, 1]} c={c} /></div>
    </div>
  );
}

function PaneCell({ pane, c }: { pane: string; c: Ctx }) {
  // A pane on its way in from another tab is that tab's tile until herdr's layout comes back.
  const x = c.t.panes.get(pane) || findTile(c.m, pane) || null;
  const [zone, setZone] = useState<string | null>(null);
  const size = c.sizes.get(pane);
  const zoomed = c.t.zoomed && c.t.focused === pane;
  const under = c.t.zoomed && !zoomed;

  /** What dropping the dragged tile here would do, or null when it cannot land here. */
  const zoneAt = (e: DragEvent<HTMLElement>): string | null => {
    const d = drag.tile;
    if (!d || !d.pane || d.pane === pane || !d.tab) return null;
    const from = c.m.tabOf.get(d.tab.id);
    if (!from || from.ws !== c.t.ws) return null;
    if (from.id === c.t.id) return "swap";
    if (c.t.zoomed) return null;
    const q = e.currentTarget.getBoundingClientRect();
    const fx = (e.clientX - q.left) / q.width, fy = (e.clientY - q.top) / q.height;
    return fx > fy ? "split right" : "split down";
  };
  const onDragOver = (e: DragEvent<HTMLElement>) => {
    const z = zoneAt(e);
    if (!z) return;
    e.preventDefault();
    e.stopPropagation();
    setZone(z);
  };
  const onDrop = (e: DragEvent<HTMLElement>) => {
    const z = zoneAt(e);
    setZone(null);
    if (!z) return;
    e.preventDefault();
    e.stopPropagation();
    const d = drag.tile!;
    drag.tile = null;
    const block = herdrBlock(c.m.herdr);
    if (block) { S.toast(block); return; }
    if (z === "swap") {
      void S.layoutAct("swap:" + d.pane, "pane.swap", { pane: d.pane!, target: pane }, new Map([[c.t.id, swap(c.tree, d.pane!, pane)]]), "Swapped the two panes.");
      return;
    }
    moveTo(c.m, d, c.t, pane, z === "split right" ? "row" : "col", c.pending);
  };
  const common = {
    "data-key": x ? x.key : "p:" + pane,
    "data-pane": pane,
    "data-zone": zone || undefined,
    draggable: !!x,
    onDragStart: (e: DragEvent<HTMLElement>) => { if (!x) return; drag.tile = x; e.dataTransfer.effectAllowed = "move"; e.dataTransfer.setData("text/plain", x.name); e.currentTarget.classList.add("drag"); },
    onDragEnd: (e: DragEvent<HTMLElement>) => { drag.tile = null; e.currentTarget.classList.remove("drag"); },
    onDragOver,
    onDragLeave: () => setZone(null),
    onDrop,
    onClick: () => { if (x) { S.select(x.key); revealPanel(); } },
    "aria-selected": x ? c.sel === x.key : undefined,
  };
  /** The size line: cells, pane number, zoom, and the pane's PR when it has one. */
  const sz = (extra?: ReactNode) => (
    <span className="sz">
      {size ? `${size.w}×${size.h}` : ""}<span>{size ? `pane ${size.i + 1}` : ""}</span>{zoomed ? <em>zoomed</em> : null}{extra}
    </span>
  );
  if (!x || x.kind === "shell") {
    return (
      <button className={"pc shell" + (under ? " under" : "")} {...common} title="A plain shell: no agent. Drag it to move it.">
        <span className="nm"><b>{x ? x.name : "shell"}</b></span>
        <span className="say">no agent</span>
        {sz()}
      </button>
    );
  }
  const off = !c.shown.has(x.key);
  const link = prLink(x.pr);
  return (
    <div role="button" tabIndex={0} className={"pc s-" + x.st + (off ? " off" : "") + (under ? " under" : "")} style={css({ "--pc": planColor(c.m, x.plan) })} {...common}
      onKeyDown={e => { if ((e.key === "Enter" || e.key === " ") && e.target === e.currentTarget) { e.preventDefault(); S.select(x.key); revealPanel(); } }}
      title="Click to select, drag onto another pane to swap or split, double-click to open it in herdr"
      onDoubleClick={() => {
        if (x.session && x.session.state === "live") void S.act("focus:" + x.key, "pane.focus", { session: x.session.id }, { done: `${x.name} is in front in herdr.` });
        else void S.act("focus:" + x.key, "pane.focus", { pane }, { done: `Pane ${pane} is in front in herdr.` });
      }}>
      <span className="nm"><span className="dot" /><b>{x.name}</b></span>
      <span className="say"><b>{x.lead}</b>{x.say ? " · " + x.say : ""}</span>
      {sz(link ? (
        <a className="prl" href={link.href} target="_blank" rel="noopener noreferrer" title={link.title} draggable={false}
          onClick={e => e.stopPropagation()} onDoubleClick={e => e.stopPropagation()}><span className="rp">{link.label.split("#")[0]}</span>#{link.label.split("#")[1]} ↗</a>
      ) : null)}
    </div>
  );
}

