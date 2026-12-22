// What the Floor, its Map and the panel share: plan colours, the drag in progress, the tree a
// tab shows while a change is on its way, the mini layout map and the position line.

import { useEffect, useState } from "react";
import type { CSSProperties } from "react";
import { cut, insertBeside, positionLine, rects, type Node, type PaneRect } from "./layout";
import * as S from "./store";
import { herdrBlock, type FloorModel, type TabView, type Tile } from "./words";

export type Pending = Map<string, Node | null>;

const PLAN_COLORS = ["--plan-orange", "--plan-pink", "--plan-teal", "--plan-olive", "--merged", "--review", "--work"];
export function planColor(m: FloorModel, plan: string | null): string | undefined {
  if (!plan) return undefined;
  const i = [...m.plans.keys()].indexOf(plan);
  return `var(${PLAN_COLORS[(i < 0 ? 0 : i) % PLAN_COLORS.length]})`;
}
/** Brings the Floor's panel into view after a selection, when it is out of sight: on a phone
 * it sits below every tile, so a tap would open it where it can't be seen. A sticky panel
 * already on screen stays as it is. */
export function revealPanel(then?: () => void) {
  setTimeout(() => {
    const p = document.querySelector<HTMLElement>(".panel");
    if (p) { const r = p.getBoundingClientRect(); if (r.top > window.innerHeight * 0.6 || r.bottom < 0) p.scrollIntoView({ block: "start", behavior: "smooth" }); }
    if (then) then();
  }, 60);
}

export const css = (o: Record<string, string | number | undefined>) => o as CSSProperties;

/** Ticks every `ms`, so ages read right without a refetch. */
export function useNow(ms = 30000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => { const t = setInterval(() => setNow(Date.now()), ms); return () => clearInterval(t); }, [ms]);
  return now;
}

/** The tree and rectangles the Map shows for a tab: herdr's, or the change on its way. */
export function shownTab(t: TabView, pending: Map<string, Node | null>): { tree: TabView["tree"]; rects: PaneRect[] } {
  if (!pending.has(t.id)) return { tree: t.tree, rects: t.rects };
  const tree = pending.get(t.id) ?? null;
  return { tree, rects: rects(tree, t.area) };
}

export function Mini({ t, m, sel, pending }: { t: TabView; m: FloorModel; sel: string | null; pending: Map<string, Node | null> }) {
  const { rects: rs } = shownTab(t, pending);
  const A = t.area;
  return (
    <span className="mm" title="Pane layout of this tab" aria-hidden="true">
      {rs.map(r => {
        const x = t.panes.get(r.pane) || findTile(m, r.pane);
        const cls = !x || x.kind === "shell" ? "sh" : "s-" + x.st;
        const hi = x && sel === x.key ? " hi" : "";
        return <i key={r.pane} className={cls + hi} style={{ left: ((r.x - A.x) / A.w) * 100 + "%", top: ((r.y - A.y) / A.h) * 100 + "%", width: (r.w / A.w) * 100 + "%", height: (r.h / A.h) * 100 + "%" }} />;
      })}
    </span>
  );
}
export const findTile = (m: FloorModel, pane: string) => { for (const t of m.tabs) { const x = t.panes.get(pane); if (x) return x; } return undefined; };

/** "Pane 1 of 2 · top · 132×20" for a tile, or null when it has no pane on the layout. */
export function position(m: FloorModel, x: Tile, pending: Map<string, Node | null>): string | null {
  if (!x.tab || !x.pane) return null;
  const t = m.tabOf.get(x.tab.id);
  if (!t) return null;
  const rs = shownTab(t, pending).rects;
  const r = rs.find(q => q.pane === x.pane);
  return r ? positionLine(r, rs.length, t.area, t.zoomed && t.focused === x.pane) : null;
}

// ------------------------------------------------------------------ drag

/** The tile being dragged (HTML drag and drop keeps no data of ours). */
export const drag: { tile: Tile | null } = { tile: null };

/** Moves `x`'s pane into tab `to`, beside `target` (else its last pane), split `dir`. */
export function moveTo(m: FloorModel, x: Tile, to: TabView, target: string | null, dir: "row" | "col", pending: Map<string, Node | null>) {
  const from = x.tab && m.tabOf.get(x.tab.id);
  if (!from || !x.pane) return;
  const block = herdrBlock(m.herdr);
  if (block) { S.toast(block); return; }
  if (from.ws !== to.ws) { S.toast("herd moves a pane only within its workspace: herdr would give it a new id in another one."); return; }
  if (to.zoomed) { S.toast("herdr does not move a pane into a zoomed tab. Unzoom it in herdr first."); return; }
  const toTree = shownTab(to, pending).tree;
  const fromTree = shownTab(from, pending).tree;
  const leaves = rects(toTree, to.area);
  const tgt = target || (leaves.length ? leaves[leaves.length - 1]!.pane : null);
  const trees = new Map([[from.id, cut(fromTree, x.pane)], [to.id, tgt ? insertBeside(toTree, tgt, x.pane, dir) : { kind: "leaf" as const, pane: x.pane }]]);
  void S.layoutAct("move:" + x.pane, "pane.move", { pane: x.pane, tab: to.id, ...(tgt ? { target: tgt } : {}), split: dir === "row" ? "right" : "down" }, trees, `Moved ${x.name} to ${to.label}.`);
}

