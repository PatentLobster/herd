// The live view's terminal: a small emulator for herdr's frames, and the keys a browser sends.
//
// herdr has emulated the pane already; its frames redraw that screen with the usual escape
// sequences (cursor moves, colours, erases, a synchronized update around each frame). Screen
// reads them into a grid of cells, and the view draws each cell as text: a frame never becomes
// markup, a link, a title or a clipboard write. Sequences the view has no use for are read to
// their end and dropped. There is no scrollback: herdr's frames have none.

/** A cell: its text ("" behind a wide character), colours and attributes. A colour is -1 for
 * the default, 0 to 255 for the palette, or RGB + 0x1000000. */
export interface Cell { ch: string; fg: number; bg: number; at: number }

export const BOLD = 1, DIM = 2, ITALIC = 4, UNDER = 8, INVERSE = 16, HIDDEN = 32, STRIKE = 64;
const RGB = 0x1000000;
/** The most a sequence's parameter counts, and the longest OSC or DCS string kept. */
const MAX_PARAM = 9999, MAX_STRING = 4096;

const blank = (bg = -1): Cell => ({ ch: " ", fg: -1, bg, at: 0 });

/** How many columns a code point takes: 0 for a combining mark, 2 for a wide one. */
export function width(cp: number): number {
  if (cp < 0x300) return 1;
  if ((cp >= 0x300 && cp <= 0x36f) || (cp >= 0x200b && cp <= 0x200f) || (cp >= 0x20d0 && cp <= 0x20ff) || (cp >= 0xfe00 && cp <= 0xfe0f) || (cp >= 0xe0100 && cp <= 0xe01ef)) return 0;
  if ((cp >= 0x1100 && cp <= 0x115f) || (cp >= 0x2e80 && cp <= 0x303e) || (cp >= 0x3041 && cp <= 0x33ff) || (cp >= 0x3400 && cp <= 0x4dbf) || (cp >= 0x4e00 && cp <= 0x9fff)
    || (cp >= 0xa000 && cp <= 0xa4cf) || (cp >= 0xac00 && cp <= 0xd7a3) || (cp >= 0xf900 && cp <= 0xfaff) || (cp >= 0xfe30 && cp <= 0xfe4f) || (cp >= 0xff00 && cp <= 0xff60)
    || (cp >= 0xffe0 && cp <= 0xffe6) || (cp >= 0x1f300 && cp <= 0x1f64f) || (cp >= 0x1f900 && cp <= 0x1f9ff) || (cp >= 0x20000 && cp <= 0x3fffd)) return 2;
  return 1;
}

type Mode = "text" | "esc" | "esc1" | "csi" | "osc" | "str" | "strEsc";

export class Screen {
  cols: number;
  rows: number;
  lines: Cell[][];
  x = 0;
  y = 0;
  cursor = true;
  private pen: Cell = blank();
  private wrapNext = false;
  private top = 0;
  private bottom: number;
  private saved = { x: 0, y: 0, pen: blank() };
  private mode: Mode = "text";
  private seq = "";

  constructor(cols: number, rows: number) {
    this.cols = Math.max(1, cols);
    this.rows = Math.max(1, rows);
    this.bottom = this.rows - 1;
    this.lines = Array.from({ length: this.rows }, () => this.row());
  }

  private line(y: number): Cell[] { return this.lines[y]!; }

  private row(bg = -1): Cell[] { return Array.from({ length: this.cols }, () => blank(bg)); }

  /** A new size: what fits stays, top left. */
  resize(cols: number, rows: number) {
    cols = Math.max(1, Math.min(cols, 1000));
    rows = Math.max(1, Math.min(rows, 500));
    if (cols === this.cols && rows === this.rows) return;
    this.lines = Array.from({ length: rows }, (_, y) => Array.from({ length: cols }, (_, x) => (this.lines[y] && this.lines[y][x]) || blank()));
    this.cols = cols;
    this.rows = rows;
    this.top = 0;
    this.bottom = rows - 1;
    this.x = Math.min(this.x, cols - 1);
    this.y = Math.min(this.y, rows - 1);
    this.wrapNext = false;
  }

  /** Reads text (herdr's bytes, decoded as UTF-8). */
  write(s: string) {
    for (const c of s) {
      const cp = c.codePointAt(0)!;
      switch (this.mode) {
        case "text":
          if (cp === 0x1b) { this.mode = "esc"; this.seq = ""; }
          else if (cp < 0x20 || cp === 0x7f) this.control(cp);
          else if (cp >= 0x80 && cp < 0xa0) this.c1(cp);
          else this.print(c, cp);
          break;
        case "esc": this.escape(c); break;
        case "esc1": this.mode = "text"; break;
        case "csi":
          if (cp >= 0x40 && cp <= 0x7e) { this.mode = "text"; this.csi(this.seq, c); }
          else if (cp === 0x1b) { this.mode = "esc"; this.seq = ""; }
          else if (cp === 0x18 || cp === 0x1a) this.mode = "text";
          else if (this.seq.length < 256) this.seq += c;
          break;
        case "osc":
        case "str":
          // OSC (titles, links, the clipboard) and DCS, SOS, PM, APC: read to their end and dropped.
          if (cp === 0x07 && this.mode === "osc") this.mode = "text";
          else if (cp === 0x1b) this.mode = "strEsc";
          else if (cp === 0x9c || cp === 0x18 || cp === 0x1a) this.mode = "text";
          else if (this.seq.length < MAX_STRING) this.seq += c;
          break;
        case "strEsc":
          this.mode = "text";
          if (c !== "\\") this.escape(c);
          break;
      }
    }
  }

  private c1(cp: number) {
    if (cp === 0x9b) { this.mode = "csi"; this.seq = ""; }
    else if (cp === 0x9d) { this.mode = "osc"; this.seq = ""; }
    else if (cp === 0x90 || cp === 0x98 || cp === 0x9e || cp === 0x9f) { this.mode = "str"; this.seq = ""; }
  }

  private escape(c: string) {
    this.mode = "text";
    this.seq = "";
    switch (c) {
      case "[": this.mode = "csi"; break;
      case "]": this.mode = "osc"; break;
      case "P": case "X": case "^": case "_": this.mode = "str"; break;
      case "(": case ")": case "*": case "+": case "-": case ".": case "/": case "#": case "%": case " ": this.mode = "esc1"; break;
      case "7": this.save(); break;
      case "8": this.restore(); break;
      case "D": this.lineFeed(); break;
      case "E": this.x = 0; this.lineFeed(); break;
      case "M": this.reverseIndex(); break;
      case "c": this.reset(); break;
      default: break;
    }
  }

  private control(cp: number) {
    switch (cp) {
      case 0x08: if (this.x > 0) this.x--; this.wrapNext = false; break;
      case 0x09: this.x = Math.min(this.cols - 1, (Math.floor(this.x / 8) + 1) * 8); this.wrapNext = false; break;
      case 0x0a: case 0x0b: case 0x0c: this.lineFeed(); break;
      case 0x0d: this.x = 0; this.wrapNext = false; break;
      default: break;
    }
  }

  private print(c: string, cp: number) {
    const w = width(cp);
    if (w === 0) {
      // A combining mark joins the character before it.
      const px = this.wrapNext ? this.x : this.x - 1;
      const cell = px >= 0 ? this.line(this.y)[px] : null;
      if (cell && cell.ch.length < 16) cell.ch += c;
      return;
    }
    if (this.wrapNext || this.x + w > this.cols) {
      if (w > this.cols) return;
      this.x = 0;
      this.lineFeed();
    }
    const line = this.line(this.y);
    const p = this.pen;
    line[this.x] = { ch: c, fg: p.fg, bg: p.bg, at: p.at };
    if (w === 2) line[this.x + 1] = { ch: "", fg: p.fg, bg: p.bg, at: p.at };
    this.x += w;
    if (this.x >= this.cols) { this.x = this.cols - 1; this.wrapNext = true; }
  }

  private lineFeed() {
    this.wrapNext = false;
    if (this.y === this.bottom) this.scrollUp(1);
    else if (this.y < this.rows - 1) this.y++;
  }

  private reverseIndex() {
    this.wrapNext = false;
    if (this.y === this.top) this.scrollDown(1);
    else if (this.y > 0) this.y--;
  }

  private scrollUp(n: number) {
    n = Math.min(n, this.bottom - this.top + 1);
    this.lines.splice(this.top, n);
    for (let i = 0; i < n; i++) this.lines.splice(this.bottom - n + 1 + i, 0, this.row(this.pen.bg));
  }

  private scrollDown(n: number) {
    n = Math.min(n, this.bottom - this.top + 1);
    this.lines.splice(this.bottom - n + 1, n);
    for (let i = 0; i < n; i++) this.lines.splice(this.top, 0, this.row(this.pen.bg));
  }

  private save() { this.saved = { x: this.x, y: this.y, pen: { ...this.pen } }; }
  private restore() { this.x = Math.min(this.saved.x, this.cols - 1); this.y = Math.min(this.saved.y, this.rows - 1); this.pen = { ...this.saved.pen }; this.wrapNext = false; }

  private reset() {
    this.pen = blank();
    this.x = this.y = 0;
    this.top = 0;
    this.bottom = this.rows - 1;
    this.cursor = true;
    this.wrapNext = false;
    this.lines = Array.from({ length: this.rows }, () => this.row());
  }

  private erase(y: number, from: number, to: number) {
    const line = this.line(y);
    for (let x = Math.max(0, from); x < Math.min(to, this.cols); x++) line[x] = blank(this.pen.bg);
  }

  private csi(body: string, final: string) {
    const lead = /^[<=>?]/.test(body) ? body[0] : "";
    if (lead) body = body.slice(1);
    if (/[\x20-\x2f]/.test(body)) return; // an intermediate: nothing the view draws
    const ps = body.split(";").map(p => { const n = parseInt(p.split(":")[0] || "", 10); return Number.isFinite(n) ? Math.min(n, MAX_PARAM) : -1; });
    const n = (i: number, d = 1) => (ps[i] == null || ps[i] < 1 ? d : ps[i]);
    if (lead === "?") {
      if (final === "h" || final === "l") for (const p of ps) {
        if (p === 25) this.cursor = final === "h";
        // The other screen: a new, empty page either way.
        if (p === 1049 || p === 47 || p === 1047) { this.reset(); this.cursor = true; }
      }
      return;
    }
    if (lead) return;
    this.wrapNext = final === "m" ? this.wrapNext : false;
    switch (final) {
      case "A": this.y = Math.max(this.y >= this.top ? this.top : 0, this.y - n(0)); break;
      case "B": case "e": this.y = Math.min(this.y <= this.bottom ? this.bottom : this.rows - 1, this.y + n(0)); break;
      case "C": case "a": this.x = Math.min(this.cols - 1, this.x + n(0)); break;
      case "D": this.x = Math.max(0, this.x - n(0)); break;
      case "E": this.x = 0; this.y = Math.min(this.rows - 1, this.y + n(0)); break;
      case "F": this.x = 0; this.y = Math.max(0, this.y - n(0)); break;
      case "G": case "`": this.x = Math.min(this.cols - 1, n(0) - 1); break;
      case "d": this.y = Math.min(this.rows - 1, n(0) - 1); break;
      case "H": case "f": this.y = Math.min(this.rows - 1, n(0) - 1); this.x = Math.min(this.cols - 1, n(1) - 1); break;
      case "J": {
        const m = Math.max(0, ps[0] ?? 0);
        if (m === 0) { this.erase(this.y, this.x, this.cols); for (let y = this.y + 1; y < this.rows; y++) this.erase(y, 0, this.cols); }
        else if (m === 1) { this.erase(this.y, 0, this.x + 1); for (let y = 0; y < this.y; y++) this.erase(y, 0, this.cols); }
        else for (let y = 0; y < this.rows; y++) this.erase(y, 0, this.cols);
        break;
      }
      case "K": {
        const m = Math.max(0, ps[0] ?? 0);
        if (m === 0) this.erase(this.y, this.x, this.cols); else if (m === 1) this.erase(this.y, 0, this.x + 1); else this.erase(this.y, 0, this.cols);
        break;
      }
      case "X": this.erase(this.y, this.x, this.x + n(0)); break;
      case "@": { const line = this.line(this.y); const k = Math.min(n(0), this.cols - this.x); line.splice(this.cols - k, k); line.splice(this.x, 0, ...Array.from({ length: k }, () => blank(this.pen.bg))); break; }
      case "P": { const line = this.line(this.y); const k = Math.min(n(0), this.cols - this.x); line.splice(this.x, k); line.push(...Array.from({ length: k }, () => blank(this.pen.bg))); break; }
      case "L": case "M": {
        if (this.y < this.top || this.y > this.bottom) break;
        const top = this.top;
        this.top = this.y;
        if (final === "L") this.scrollDown(n(0)); else this.scrollUp(n(0));
        this.top = top;
        this.x = 0;
        break;
      }
      case "S": this.scrollUp(n(0)); break;
      case "T": this.scrollDown(n(0)); break;
      case "r": {
        const t = n(0) - 1, b = Math.min(this.rows, n(1, this.rows)) - 1;
        if (t < b) { this.top = t; this.bottom = b; this.x = 0; this.y = 0; }
        break;
      }
      case "s": this.save(); break;
      case "u": this.restore(); break;
      case "m": this.sgr(body); break;
      default: break;
    }
  }

  private sgr(body: string) {
    const p = this.pen;
    const parts = body === "" ? ["0"] : body.split(";");
    for (let i = 0; i < parts.length; i++) {
      const sub = (parts[i] || "").split(":").map(v => parseInt(v, 10));
      const c = sub[0] != null && Number.isFinite(sub[0]) ? sub[0] : 0;
      if (c === 38 || c === 48 || c === 58) {
        // A colour: 5;n or 2;r;g;b, after ';' or ':' (with a colour space id or not).
        let args: number[];
        if (sub.length > 1) args = sub.slice(1);
        else { args = parts.slice(i + 1, i + 5).map(v => parseInt(v, 10)); }
        let col: number | null = null, used = 0;
        if (args[0] === 5 && args.length >= 2) { col = Math.min(255, Math.max(0, args[1] || 0)); used = 2; }
        else if (args[0] === 2) {
          const rgb = sub.length > 4 ? args.slice(-3) : args.slice(1, 4);
          const [r = 0, g = 0, b = 0] = rgb;
          if (rgb.length === 3) { col = RGB + (((r & 255) << 16) | ((g & 255) << 8) | (b & 255)); used = 4; }
        }
        if (sub.length === 1) i += used;
        if (col != null && c === 38) p.fg = col;
        if (col != null && c === 48) p.bg = col;
        continue;
      }
      if (c === 0) { p.fg = -1; p.bg = -1; p.at = 0; }
      else if (c === 1) p.at |= BOLD;
      else if (c === 2) p.at |= DIM;
      else if (c === 3) p.at |= ITALIC;
      else if (c === 4) { if (sub[1] === 0) p.at &= ~UNDER; else p.at |= UNDER; }
      else if (c === 7) p.at |= INVERSE;
      else if (c === 8) p.at |= HIDDEN;
      else if (c === 9) p.at |= STRIKE;
      else if (c === 21) p.at |= UNDER;
      else if (c === 22) p.at &= ~(BOLD | DIM);
      else if (c === 23) p.at &= ~ITALIC;
      else if (c === 24) p.at &= ~UNDER;
      else if (c === 27) p.at &= ~INVERSE;
      else if (c === 28) p.at &= ~HIDDEN;
      else if (c === 29) p.at &= ~STRIKE;
      else if (c >= 30 && c <= 37) p.fg = c - 30;
      else if (c === 39) p.fg = -1;
      else if (c >= 40 && c <= 47) p.bg = c - 40;
      else if (c === 49) p.bg = -1;
      else if (c >= 90 && c <= 97) p.fg = c - 82;
      else if (c >= 100 && c <= 107) p.bg = c - 92;
    }
  }
}

/** A run of cells drawn alike: its text, and its colours and attributes. */
export interface Run { text: string; fg: number; bg: number; at: number; cursor: boolean }

/** One line of the screen as runs, with the cursor its own run when it is on this line. */
export function runs(s: Screen, y: number): Run[] {
  const out: Run[] = [];
  const line = s.lines[y] || [];
  for (let x = 0; x < line.length; x++) {
    const c = line[x]!;
    if (c.ch === "") continue;
    const cursor = s.cursor && s.y === y && s.x === x;
    const last = out[out.length - 1];
    const text = c.at & HIDDEN ? " ".repeat(width(c.ch.codePointAt(0) || 32)) : c.ch;
    if (last && !cursor && !last.cursor && last.fg === c.fg && last.bg === c.bg && last.at === c.at) last.text += text;
    else out.push({ text, fg: c.fg, bg: c.bg, at: c.at, cursor });
  }
  return out;
}

/** The CSS colour of a palette index above 15 or an RGB colour. */
export function colour(c: number): string {
  if (c >= RGB) { const v = c - RGB; return `rgb(${(v >> 16) & 255}, ${(v >> 8) & 255}, ${v & 255})`; }
  if (c >= 232) { const g = 8 + (c - 232) * 10; return `rgb(${g}, ${g}, ${g})`; }
  const i = c - 16, step = (k: number) => (k ? 55 + k * 40 : 0);
  return `rgb(${step(Math.floor(i / 36))}, ${step(Math.floor(i / 6) % 6)}, ${step(i % 6)})`;
}

/** The text of the screen, one line per row, trailing blanks cut (for tests and copy). */
export function screenText(s: Screen): string {
  return s.lines.map(l => l.map(c => c.ch).join("").replace(/\s+$/, "")).join("\n");
}

// ------------------------------------------------------------------ keys

export interface Key { key: string; ctrlKey: boolean; altKey: boolean; shiftKey: boolean; metaKey: boolean }

const NAMED: Record<string, string> = {
  Enter: "\r", Backspace: "\x7f", Tab: "\t", Escape: "\x1b",
  ArrowUp: "A", ArrowDown: "B", ArrowRight: "C", ArrowLeft: "D", Home: "H", End: "F",
  PageUp: "5~", PageDown: "6~", Delete: "3~", Insert: "2~",
  F1: "P", F2: "Q", F3: "R", F4: "S", F5: "15~", F6: "17~", F7: "18~", F8: "19~", F9: "20~", F10: "21~", F11: "23~", F12: "24~",
};

/** What a terminal sends for a key press, as xterm does; null for a key the page keeps (with
 * Cmd, a modifier alone, a dead key). */
export function keyBytes(e: Key): string | null {
  if (e.metaKey) return null;
  const mod = 1 + (e.shiftKey ? 1 : 0) + (e.altKey ? 2 : 0) + (e.ctrlKey ? 4 : 0);
  const named = NAMED[e.key];
  if (named != null) {
    if (e.key === "Tab") return e.shiftKey ? "\x1b[Z" : "\t";
    if (e.key === "Enter" || e.key === "Backspace" || e.key === "Escape") return (e.altKey ? "\x1b" : "") + (e.key === "Backspace" && e.ctrlKey ? "\x08" : named);
    const tilde = named.endsWith("~");
    if (/^F[1-4]$/.test(e.key)) return mod > 1 ? `\x1b[1;${mod}${named}` : `\x1bO${named}`;
    if (tilde) return mod > 1 ? `\x1b[${named.slice(0, -1)};${mod}~` : `\x1b[${named}`;
    return mod > 1 ? `\x1b[1;${mod}${named}` : `\x1b[${named}`;
  }
  if ([...e.key].length !== 1) return null;
  let out = e.key;
  if (e.ctrlKey) {
    const k = e.key.toLowerCase();
    if (k >= "a" && k <= "z") out = String.fromCharCode(k.charCodeAt(0) - 96);
    else if (k === " " || k === "@" || k === "2") out = "\x00";
    else if (k === "[" || k === "3") out = "\x1b";
    else if (k === "\\" || k === "4") out = "\x1c";
    else if (k === "]" || k === "5") out = "\x1d";
    else if (k === "^" || k === "6") out = "\x1e";
    else if (k === "_" || k === "-" || k === "7") out = "\x1f";
    else if (k === "?" || k === "8") out = "\x7f";
  }
  return (e.altKey ? "\x1b" : "") + out;
}

/** A paste, as one bracketed paste: herdr gives it to the program as a paste, bracketed or not
 * as the program asked. */
export const pasteBytes = (text: string) => "\x1b[200~" + text.replace(/\x1b\[20[01]~/g, "") + "\x1b[201~";
