// The layout maths of the Floor's Map: herdr's split tree of one tab, built from what
// layout.get reports (pane rectangles and splits), its rectangles, the position words a tile
// shows ("Pane 1 of 2 · top · 132×20"), and the changes a drag makes to the tree.
//
// A split cuts its rectangle once: `row` puts its two sides side by side (herdr's `right`),
// `col` stacks them (herdr's `down`). `ratio` is the first side's share, as herdr keeps it.

import type { LayoutPane, LayoutSplit, LayoutTab, Rect } from "./types";

export type Dir = "row" | "col";
export type Node =
  | { kind: "leaf"; pane: string }
  | { kind: "split"; dir: Dir; ratio: number; a: Node; b: Node };

/** A path from the root: 0 into the first side, 1 into the second. */
export type Path = (0 | 1)[];

const leaf = (pane: string): Node => ({ kind: "leaf", pane });
const contains = (o: Rect, i: Rect, tol = 1) =>
  i.x >= o.x - tol && i.y >= o.y - tol && i.x + i.w <= o.x + o.w + tol && i.y + i.h <= o.y + o.h + tol;
const near = (a: Rect, b: Rect, tol = 1) =>
  Math.abs(a.x - b.x) <= tol && Math.abs(a.y - b.y) <= tol && Math.abs(a.w - b.w) <= tol && Math.abs(a.h - b.h) <= tol;
function bbox(ps: Rect[]): Rect {
  const x = Math.min(...ps.map(p => p.x)), y = Math.min(...ps.map(p => p.y));
  return { x, y, w: Math.max(...ps.map(p => p.x + p.w)) - x, h: Math.max(...ps.map(p => p.y + p.h)) - y };
}
const validRatio = (r: number) => Number.isFinite(r) && r > 0 && r < 1;

/** The cut positions where no pane crosses the line, along x (row) or y (col). */
function cuts(ps: LayoutPane[], dir: Dir): number[] {
  const lo = (p: Rect) => (dir === "row" ? p.x : p.y);
  const hi = (p: Rect) => (dir === "row" ? p.x + p.w : p.y + p.h);
  const start = Math.min(...ps.map(lo));
  const out = new Set<number>();
  for (const p of ps) {
    const c = lo(p);
    if (c > start && ps.every(q => hi(q) <= c || lo(q) >= c)) out.add(c);
  }
  return [...out].sort((a, b) => a - b);
}

function divide(ps: LayoutPane[], dir: Dir, at: number) {
  const lo = (p: Rect) => (dir === "row" ? p.x : p.y);
  return [ps.filter(p => lo(p) < at), ps.filter(p => lo(p) >= at)] as const;
}

function build(ps: LayoutPane[], splits: LayoutSplit[]): Node {
  if (ps.length === 1) return leaf(ps[0]!.pane);
  const box = bbox(ps);
  // herdr's split for exactly these panes: its rectangle is theirs.
  const s = splits.find(x => near(x, box) && (x.direction === "right" || x.direction === "down"));
  if (s) {
    const dir: Dir = s.direction === "right" ? "row" : "col";
    const at = cuts(ps, dir);
    if (at.length) {
      const want = (dir === "row" ? s.x + s.w * s.ratio : s.y + s.h * s.ratio);
      const c = at.reduce((best, x) => (Math.abs(x - want) < Math.abs(best - want) ? x : best), at[0]!);
      const [a, b] = divide(ps, dir, c);
      const geo = dir === "row" ? (c - box.x) / box.w : (c - box.y) / box.h;
      return { kind: "split", dir, ratio: validRatio(s.ratio) ? s.ratio : geo, a: build(a, splits), b: build(b, splits) };
    }
  }
  // No split reported for these panes: the first line no pane crosses, side by side first.
  for (const dir of ["row", "col"] as Dir[]) {
    const at = cuts(ps, dir);
    if (!at.length) continue;
    const c = at[0]!;
    const [a, b] = divide(ps, dir, c);
    const ratio = dir === "row" ? (c - box.x) / box.w : (c - box.y) / box.h;
    return { kind: "split", dir, ratio, a: build(a, splits), b: build(b, splits) };
  }
  // Overlapping rectangles (not a split layout): side by side, in herdr's order.
  const [first, ...rest] = ps;
  return { kind: "split", dir: "row", ratio: 1 / ps.length, a: leaf(first!.pane), b: build(rest, []) };
}

/** herdr's split tree of a tab, from its pane rectangles and splits; null for a tab with no
 * panes. A tab whose panes have no geometry is laid out side by side in herdr's order. */
export function treeOf(tab: Pick<LayoutTab, "panes" | "splits">): Node | null {
  const ps = tab.panes.filter(p => p.pane);
  if (!ps.length) return null;
  if (ps.some(p => !(p.w > 0) || !(p.h > 0))) {
    let n: Node = leaf(ps[ps.length - 1]!.pane);
    for (let i = ps.length - 2; i >= 0; i--) n = { kind: "split", dir: "row", ratio: 1 / (ps.length - i), a: leaf(ps[i]!.pane), b: n };
    return n;
  }
  return build(ps, tab.splits || []);
}

export interface PaneRect extends Rect { pane: string; i: number }

/** The leaves' rectangles inside `area`, in tree order (first side first), cut as herdr cuts:
 * the first side gets round(size × ratio) cells. */
export function rects(t: Node | null, area: Rect): PaneRect[] {
  const out: PaneRect[] = [];
  const walk = (n: Node, r: Rect) => {
    if (n.kind === "leaf") { out.push({ pane: n.pane, ...r, i: out.length }); return; }
    if (n.dir === "row") {
      const a = Math.round(r.w * n.ratio);
      walk(n.a, { x: r.x, y: r.y, w: a, h: r.h });
      walk(n.b, { x: r.x + a, y: r.y, w: r.w - a, h: r.h });
    } else {
      const a = Math.round(r.h * n.ratio);
      walk(n.a, { x: r.x, y: r.y, w: r.w, h: a });
      walk(n.b, { x: r.x, y: r.y + a, w: r.w, h: r.h - a });
    }
  };
  if (t) walk(t, area);
  return out;
}

export const leaves = (t: Node | null): string[] => rects(t, { x: 0, y: 0, w: 1000, h: 1000 }).map(r => r.pane);

/** Where a pane sits in its tab, as words: "top", "bottom left", "whole tab". */
export function where(r: Rect, area: Rect): string {
  const x = r.x - area.x, y = r.y - area.y;
  const v = r.h >= area.h ? "" : y <= 0 ? "top" : y + r.h >= area.h ? "bottom" : "middle";
  const h = r.w >= area.w ? "" : x <= 0 ? "left" : x + r.w >= area.w ? "right" : "centre";
  return [v, h].filter(Boolean).join(" ") || "whole tab";
}

/** The position line of a tile and the side panel: "Pane 1 of 2 · top · 132×20", or
 * "Only pane · 132×40"; " · zoomed" when herdr zooms this pane. */
export function positionLine(r: PaneRect, n: number, area: Rect, zoomed: boolean): string {
  const size = `${r.w}×${r.h}`;
  const z = zoomed ? " · zoomed" : "";
  return n > 1 ? `Pane ${r.i + 1} of ${n} · ${where(r, area)} · ${size}${z}` : `Only pane · ${size}${z}`;
}

// ------------------------------------------------------------------ changes on the tree

/** The tree without `pane`; its sibling takes the split's place. Null when it was the only pane. */
export function cut(t: Node | null, pane: string): Node | null {
  if (!t) return null;
  if (t.kind === "leaf") return t.pane === pane ? null : t;
  const a = cut(t.a, pane), b = cut(t.b, pane);
  if (!a) return b;
  if (!b) return a;
  return a === t.a && b === t.b ? t : { ...t, a, b };
}

/** The tree with panes `p` and `q` trading places. */
export function swap(t: Node | null, p: string, q: string): Node | null {
  if (!t) return null;
  if (t.kind === "leaf") return t.pane === p ? leaf(q) : t.pane === q ? leaf(p) : t;
  return { ...t, a: swap(t.a, p, q)!, b: swap(t.b, p, q)! };
}

/** The tree with `pane` split in beside `target`: to its right (`row`) or below it (`col`),
 * at `ratio` for the target. A tree without `target` is returned as it was. */
export function insertBeside(t: Node | null, target: string, pane: string, dir: Dir, ratio = 0.5): Node | null {
  if (!t) return null;
  if (t.kind === "leaf") return t.pane === target ? { kind: "split", dir, ratio, a: t, b: leaf(pane) } : t;
  const a = insertBeside(t.a, target, pane, dir, ratio), b = insertBeside(t.b, target, pane, dir, ratio);
  return a === t.a && b === t.b ? t : { ...t, a: a!, b: b! };
}

/** The split at `path`, or null. */
export function at(t: Node | null, path: Path): Node | null {
  let n = t;
  for (const step of path) { if (!n || n.kind !== "split") return null; n = step ? n.b : n.a; }
  return n;
}

/** The tree with the split at `path` set to `ratio`. */
export function setRatio(t: Node | null, path: Path, ratio: number): Node | null {
  if (!t || t.kind !== "split") return t;
  if (!path.length) return { ...t, ratio };
  const [step, ...rest] = path;
  return step ? { ...t, b: setRatio(t.b, rest, ratio)! } : { ...t, a: setRatio(t.a, rest, ratio)! };
}

/** The pane herdr's `pane.resize` moves the split at `path` through: herdr changes the
 * nearest split above the pane that cuts the same way, so a pane under this split with no
 * other split of that way between them. Null when no pane reaches it alone (both sides are
 * cut the same way again): that divider cannot be dragged. */
export function resizerOf(t: Node | null, path: Path): string | null {
  const s = at(t, path);
  if (!s || s.kind !== "split") return null;
  const find = (n: Node): string | null => {
    if (n.kind === "leaf") return n.pane;
    if (n.dir === s.dir) return null;
    return find(n.a) || find(n.b);
  };
  return find(s.a) || find(s.b);
}

/** herdr's `pane.resize` for a drag of the split at `path` from `from` to `to`: the pane,
 * the direction (right or down grows the first side) and the amount, in steps of 0.05. */
export function resizeOf(t: Node | null, path: Path, from: number, to: number) {
  const s = at(t, path);
  const pane = resizerOf(t, path);
  if (!s || s.kind !== "split" || !pane) return null;
  const amount = Math.round(Math.abs(to - from) * 20) / 20;
  if (amount < 0.05) return null;
  const grow = to > from;
  const direction = s.dir === "row" ? (grow ? "right" : "left") : (grow ? "down" : "up");
  return { pane, direction: direction as "left" | "right" | "up" | "down", amount: Math.min(0.5, amount) };
}

/** The drop zone of a point on a pane, as fractions of its box: the right third splits
 * beside it, the bottom third below it, the middle swaps. */
export function zoneOf(fx: number, fy: number): "swap" | "split right" | "split down" {
  return fx > 0.68 ? "split right" : fy > 0.64 ? "split down" : "swap";
}
