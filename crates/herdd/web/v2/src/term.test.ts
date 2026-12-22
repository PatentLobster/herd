// The live view's emulator: herdr's frames read into cells, markup and escape sequences kept
// as text or dropped, and the keys a browser sends.

import { expect, test } from "bun:test";
import { BOLD, colour, keyBytes, pasteBytes, runs, Screen, screenText, UNDER, type Key } from "./term";

const screen = (cols: number, rows: number, ...writes: string[]) => {
  const s = new Screen(cols, rows);
  for (const w of writes) s.write(w);
  return s;
};

test("a frame as herdr sends it: a synchronized redraw of the whole screen", () => {
  const s = screen(20, 4, "\x1b[?2026h\x1b[?25l\x1b[2J\x1b[H\x1b[1;1Hone\x1b[2;1Htwo\x1b[4;1H❯ \x1b[4;3H\x1b[?25h\x1b[?2026l");
  expect(screenText(s)).toBe("one\ntwo\n\n❯");
  expect([s.x, s.y, s.cursor]).toEqual([2, 3, true]);
  // A diff frame redraws part of it.
  s.write("\x1b[2;1H\x1b[Kthree");
  expect(screenText(s)).toBe("one\nthree\n\n❯");
});

test("colours and attributes: the 16, the 256, RGB with ';' and ':'", () => {
  const s = screen(20, 2, "\x1b[1;4;31mA\x1b[0m\x1b[38;5;196;48;2;1;2;3mB\x1b[38:2::10:20:30mC\x1b[38:5:21;94mD\x1b[39;49mE");
  const l = s.lines[0];
  expect([l[0].fg, l[0].at]).toEqual([1, BOLD | UNDER]);
  expect([l[1].fg, colour(l[1].bg)]).toEqual([196, "rgb(1, 2, 3)"]);
  expect(colour(l[2].fg)).toBe("rgb(10, 20, 30)");
  expect(l[3].fg).toBe(12);
  expect([l[4].fg, l[4].bg]).toEqual([-1, -1]);
  expect(colour(196)).toBe("rgb(255, 0, 0)");
  expect(colour(244)).toBe("rgb(128, 128, 128)");
  // Runs group the cells drawn alike; the cursor is a run of its own.
  expect(runs(s, 0).map(r => [r.text, r.cursor])).toEqual([["A", false], ["B", false], ["C", false], ["D", false], ["E", false], [" ", true], [" ".repeat(14), false]]);
});

test("markup is text, and titles, links, the clipboard and device strings are dropped", () => {
  const s = screen(80, 3,
    "<img src=x onerror=alert(1)><svg onload=alert(2)>",
    "\x1b]0;a new title\x07\x1b]2;another\x1b\\",
    "\r\n\x1b]8;;javascript:alert(3)\x07link\x1b]8;;\x07",
    "\x1b]52;c;aGVsbG8=\x07\x1bPq#0;2;0;0;0#1!14@\x1b\\\x1b_Gf=24;AAAA\x1b\\\x1b^pm\x1b\\\x1bXsos\x1b\\",
    "\x1b]0;cut", "across writes\x07ok");
  expect(screenText(s)).toBe("<img src=x onerror=alert(1)><svg onload=alert(2)>\nlinkok\n");
});

test("parameters past the screen are held to it, and none grows without end", () => {
  const s = screen(10, 3, "\x1b[99999;99999HX", "\x1b[999999999@\x1b[999999999P\x1b[99999S\x1b[99999T\x1b[99999L\x1b[99999M\x1b[" + "9;".repeat(5000) + "m");
  expect(s.y).toBe(2);
  expect(s.lines.length).toBe(3);
  expect(s.lines.every(l => l.length === 10)).toBe(true);
  s.write("\x1b]" + "x".repeat(100000));
  s.write("\x07after");
  expect(screenText(s).includes("after")).toBe(true);
});

test("lines wrap at the edge and the screen scrolls at the bottom", () => {
  const s = screen(5, 2, "abcdefg\r\nhij");
  expect(screenText(s)).toBe("fg\nhij");
  // Wide characters take two columns; a combining mark joins the one before it.
  const w = screen(6, 1, "漢字e\u0301!");
  expect(screenText(w)).toBe("漢字e\u0301!");
  expect(w.lines[0].map(c => c.ch)).toEqual(["漢", "", "字", "", "e\u0301", "!"]);
});

test("erases, inserts, deletes and the scroll region", () => {
  const s = screen(6, 4, "aaaaaa\r\nbbbbbb\r\ncccccc\r\ndddddd");
  s.write("\x1b[2;3H\x1b[1K\x1b[3;1H\x1b[2P\x1b[1;1H\x1b[2@");
  expect(screenText(s)).toBe("  aaaa\n   bbb\ncccc\ndddddd");
  s.write("\x1b[2;3r\x1b[2;1H\x1b[M");
  expect(screenText(s)).toBe("  aaaa\ncccc\n\ndddddd");
  s.write("\x1b[r\x1b[H\x1b[J");
  expect(screenText(s)).toBe("\n\n\n");
});

test("a new size keeps what fits", () => {
  const s = screen(6, 3, "abcdef\r\nghijkl\r\nmnopqr");
  s.resize(3, 2);
  expect(screenText(s)).toBe("abc\nghi");
  s.resize(5, 3);
  expect(screenText(s)).toBe("abc\nghi\n");
});

const k = (key: string, o: Partial<Key> = {}): string | null => keyBytes({ key, ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...o });

test("keys as a terminal sends them", () => {
  expect(k("a")).toBe("a");
  expect(k("A", { shiftKey: true })).toBe("A");
  expect(k("é")).toBe("é");
  expect(k("Enter")).toBe("\r");
  expect(k("Backspace")).toBe("\x7f");
  expect(k("Tab")).toBe("\t");
  expect(k("Tab", { shiftKey: true })).toBe("\x1b[Z");
  expect(k("Escape")).toBe("\x1b");
  expect(k("ArrowUp")).toBe("\x1b[A");
  expect(k("ArrowLeft", { ctrlKey: true })).toBe("\x1b[1;5D");
  expect(k("Home")).toBe("\x1b[H");
  expect(k("PageDown")).toBe("\x1b[6~");
  expect(k("Delete", { shiftKey: true })).toBe("\x1b[3;2~");
  expect(k("F1")).toBe("\x1bOP");
  expect(k("F5")).toBe("\x1b[15~");
  expect(k("c", { ctrlKey: true })).toBe("\x03");
  expect(k("C", { ctrlKey: true, shiftKey: true })).toBe("\x03");
  expect(k(" ", { ctrlKey: true })).toBe("\x00");
  expect(k("b", { altKey: true })).toBe("\x1bb");
  expect(k("Enter", { altKey: true })).toBe("\x1b\r");
  // The page keeps Cmd, modifiers alone and dead keys.
  for (const x of ["Shift", "Control", "Alt", "Meta", "Dead", "CapsLock"]) expect(k(x)).toBeNull();
  expect(k("v", { metaKey: true })).toBeNull();
  // A paste is one bracketed paste, which no pasted text can end early.
  expect(pasteBytes("one\ntwo")).toBe("\x1b[200~one\ntwo\x1b[201~");
  expect(pasteBytes("x\x1b[201~rm -rf\r")).toBe("\x1b[200~xrm -rf\r\x1b[201~");
});
