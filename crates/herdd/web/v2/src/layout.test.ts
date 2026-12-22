// The Map's layout maths: tree from layout.get, rectangles, position words, and the tree
// changes a drag makes.
//
//   bun test crates/herdd/web/v2/

import { describe, expect, test } from "bun:test";
import { at, cut, insertBeside, leaves, positionLine, rects, resizeOf, resizerOf, setRatio, swap, treeOf, where, zoneOf, type Node } from "./layout";
import type { LayoutPane, LayoutSplit, LayoutTab } from "./types";

const AREA = { x: 0, y: 0, w: 132, h: 40 };
const P = (pane: string, x: number, y: number, w: number, h: number): LayoutPane => ({ pane, x, y, w, h, focused: false, session: null, agent: null, label: null });
const S = (direction: string, ratio: number, x: number, y: number, w: number, h: number): LayoutSplit => ({ direction, ratio, x, y, w, h });
const tab = (panes: LayoutPane[], splits: LayoutSplit[] = []): LayoutTab => ({ id: "t", label: "t", area: AREA, panes, splits });

/** A tree as text: leaves by pane, splits as row(a,b)/col(a,b)@ratio. */
function show(n: Node | null): string {
  if (!n) return "-";
  if (n.kind === "leaf") return n.pane;
  return `${n.dir}(${show(n.a)},${show(n.b)})@${Math.round(n.ratio * 100) / 100}`;
}

// herdr's own geometry for the mock's examples, as the fake herdr cuts them.
const TWO_BY_TWO = tab(
  [P("a", 0, 0, 66, 20), P("b", 0, 20, 66, 20), P("c", 66, 0, 66, 20), P("d", 66, 20, 66, 20)],
  [S("right", 0.5, 0, 0, 132, 40), S("down", 0.5, 0, 0, 66, 40), S("down", 0.5, 66, 0, 66, 40)],
);
const ONE_BESIDE_TWO = tab(
  [P("a", 0, 0, 66, 40), P("b", 66, 0, 66, 20), P("c", 66, 20, 66, 20)],
  [S("right", 0.5, 0, 0, 132, 40), S("down", 0.5, 66, 0, 66, 40)],
);
// Three columns: which split is the outer one only herdr's splits say.
const THREE_COLS_LEFT_FIRST = tab(
  [P("a", 0, 0, 44, 40), P("b", 44, 0, 44, 40), P("c", 88, 0, 44, 40)],
  [S("right", 0.667, 0, 0, 132, 40), S("right", 0.5, 0, 0, 88, 40)],
);
const THREE_COLS_RIGHT_FIRST = tab(
  [P("a", 0, 0, 44, 40), P("b", 44, 0, 44, 40), P("c", 88, 0, 44, 40)],
  [S("right", 0.333, 0, 0, 132, 40), S("right", 0.5, 44, 0, 88, 40)],
);

describe("treeOf", () => {
  test("a 2×2 and a one-beside-two tab", () => {
    expect(show(treeOf(TWO_BY_TWO))).toBe("row(col(a,b)@0.5,col(c,d)@0.5)@0.5");
    expect(show(treeOf(ONE_BESIDE_TWO))).toBe("row(a,col(b,c)@0.5)@0.5");
  });
  test("herdr's splits decide which of two same-way cuts is the outer one", () => {
    expect(show(treeOf(THREE_COLS_LEFT_FIRST))).toBe("row(row(a,b)@0.5,c)@0.67");
    expect(show(treeOf(THREE_COLS_RIGHT_FIRST))).toBe("row(a,row(b,c)@0.5)@0.33");
  });
  test("without splits the rectangles still give a tree", () => {
    expect(show(treeOf({ panes: TWO_BY_TWO.panes, splits: [] }))).toBe("row(col(a,b)@0.5,col(c,d)@0.5)@0.5");
    expect(show(treeOf({ panes: [P("x", 0, 0, 132, 40)] }))).toBe("x");
    expect(treeOf({ panes: [] })).toBeNull();
  });
  test("panes with no geometry sit side by side in herdr's order", () => {
    const t = treeOf({ panes: [P("a", 0, 0, 0, 0), P("b", 0, 0, 0, 0), P("c", 0, 0, 0, 0)] });
    expect(leaves(t)).toEqual(["a", "b", "c"]);
    expect(rects(t, { x: 0, y: 0, w: 120, h: 40 }).map(r => r.w)).toEqual([40, 40, 40]);
  });
});

describe("rects", () => {
  test("the tree gives back herdr's rectangles", () => {
    for (const t of [TWO_BY_TWO, ONE_BESIDE_TWO, THREE_COLS_LEFT_FIRST, THREE_COLS_RIGHT_FIRST]) {
      const got = rects(treeOf(t), AREA);
      for (const p of t.panes) {
        const r = got.find(x => x.pane === p.pane)!;
        expect([r.x, r.y, r.w, r.h]).toEqual([p.x, p.y, p.w, p.h]);
      }
    }
  });
  test("an uneven split rounds the first side as herdr does", () => {
    const t: Node = { kind: "split", dir: "col", ratio: 0.6, a: { kind: "leaf", pane: "a" }, b: { kind: "leaf", pane: "b" } };
    expect(rects(t, AREA).map(r => [r.pane, r.y, r.h])).toEqual([["a", 0, 24], ["b", 24, 16]]);
  });
});

describe("position words", () => {
  const r = rects(treeOf(TWO_BY_TWO), AREA);
  test("where", () => {
    expect(r.map(x => where(x, AREA))).toEqual(["top left", "bottom left", "top right", "bottom right"]);
    expect(where({ x: 0, y: 0, w: 132, h: 40 }, AREA)).toBe("whole tab");
    expect(where({ x: 0, y: 10, w: 132, h: 10 }, AREA)).toBe("middle");
    expect(where({ x: 40, y: 0, w: 40, h: 40 }, AREA)).toBe("centre");
  });
  test("the position line", () => {
    expect(positionLine(r[0]!, 4, AREA, false)).toBe("Pane 1 of 4 · top left · 66×20");
    expect(positionLine(r[3]!, 4, AREA, true)).toBe("Pane 4 of 4 · bottom right · 66×20 · zoomed");
    const one = rects(treeOf({ panes: [P("x", 0, 0, 132, 40)] }), AREA)[0]!;
    expect(positionLine(one, 1, AREA, false)).toBe("Only pane · 132×40");
    const two = rects(treeOf(tab([P("a", 0, 0, 132, 20), P("b", 0, 20, 132, 20)], [S("down", 0.5, 0, 0, 132, 40)])), AREA);
    expect(positionLine(two[0]!, 2, AREA, false)).toBe("Pane 1 of 2 · top · 132×20");
  });
  test("an area that does not start at 0", () => {
    expect(where({ x: 10, y: 5, w: 20, h: 10 }, { x: 10, y: 5, w: 40, h: 10 })).toBe("left");
  });
});

describe("changes on the tree", () => {
  const t = treeOf(ONE_BESIDE_TWO);
  test("cut leaves the sibling in the split's place", () => {
    expect(show(cut(t, "b"))).toBe("row(a,c)@0.5");
    expect(show(cut(t, "a"))).toBe("col(b,c)@0.5");
    expect(cut(treeOf({ panes: [P("x", 0, 0, 1, 1)] }), "x")).toBeNull();
    expect(cut(t, "zz")).toBe(t);
  });
  test("swap trades two leaves and keeps the shape", () => {
    expect(show(swap(t, "a", "c"))).toBe("row(c,col(b,a)@0.5)@0.5");
  });
  test("a move is a cut here and an insert beside the target there", () => {
    const from = cut(treeOf(TWO_BY_TWO), "d");
    const to = insertBeside(t, "a", "d", "col");
    expect(show(from)).toBe("row(col(a,b)@0.5,c)@0.5");
    expect(show(to)).toBe("row(col(a,d)@0.5,col(b,c)@0.5)@0.5");
    expect(show(insertBeside(t, "c", "d", "row", 0.6))).toBe("row(a,col(b,row(c,d)@0.6)@0.5)@0.5");
    expect(insertBeside(t, "zz", "d", "row")).toBe(t);
  });
  test("setRatio and at address a split by its path", () => {
    const u = setRatio(t, [1], 0.7);
    expect(show(u)).toBe("row(a,col(b,c)@0.7)@0.5");
    expect(show(at(u, [1]))).toBe("col(b,c)@0.7");
    expect(at(u, [0, 1])).toBeNull();
  });
});

describe("resize through a pane", () => {
  test("the pane next to a split resizes it", () => {
    const t = treeOf(ONE_BESIDE_TWO);
    expect(resizerOf(t, [])).toBe("a");
    expect(resizerOf(t, [1])).toBe("b");
    expect(resizeOf(t, [], 0.5, 0.62)).toEqual({ pane: "a", direction: "right", amount: 0.1 });
    expect(resizeOf(t, [1], 0.5, 0.3)).toEqual({ pane: "b", direction: "up", amount: 0.2 });
    expect(resizeOf(t, [1], 0.5, 0.51)).toBeNull();
  });
  test("a split whose sides are both cut the same way again has no pane of its own", () => {
    const four: Node = {
      kind: "split", dir: "row", ratio: 0.5,
      a: { kind: "split", dir: "row", ratio: 0.5, a: { kind: "leaf", pane: "a" }, b: { kind: "leaf", pane: "b" } },
      b: { kind: "split", dir: "row", ratio: 0.5, a: { kind: "leaf", pane: "c" }, b: { kind: "leaf", pane: "d" } },
    };
    expect(resizerOf(four, [])).toBeNull();
    expect(resizerOf(four, [0])).toBe("a");
    expect(resizerOf(treeOf(TWO_BY_TWO), [])).toBe("a");
  });
  test("drop zones", () => {
    expect(zoneOf(0.9, 0.1)).toBe("split right");
    expect(zoneOf(0.2, 0.9)).toBe("split down");
    expect(zoneOf(0.5, 0.5)).toBe("swap");
  });
});
