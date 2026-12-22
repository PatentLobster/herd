#!/usr/bin/env python3
"""composer_empty check for Claude Code 2.1.325, from the live spike.

Input is what herdr returns for `pane read <pane> --source visible --format ansi`
(socket: pane.read, source "visible", format "ansi"). The plain `detection` source is
not enough: an empty composer can show dim placeholder text (a start-up hint, a prompt
suggestion, "Press up to edit queued messages") that plain text cannot tell from typed text.

Usage:
  composer_check.py eval  fixtures.jsonl          # confusion table per state and size
  composer_check.py build <capture-dir> out.jsonl secrets.json
                                                  # sanitise raw captures into a fixture file;
                                                  # secrets.json = [[literal, same-length replacement], ...]
  composer_check.py check < screen.ansi           # exit 0 = empty and idle, 1 = not

What the screen looks like (observed, 2.1.325, default theme):
  idle, empty            "❯\\xa0"                                  (no colour before ❯)
  idle, placeholder      "❯\\xa0" ESC[0m ESC[2m <hint> ESC[0m       (hint is dim, SGR 2)
  idle, typed text       "❯\\xa0<text>"                             (text has no dim)
  working (any composer) ESC[38;2;153;153;153m "❯\\xa0" ...          (❯ itself is grey)
  transcript user line   ESC[..m "❯ " (plain space, grey background) -- never NBSP
The composer sits between two rule lines and only footer lines follow it.
A permission prompt, the trust dialog and the plan approval dialog replace the composer
box, so nothing matches. A slash-command menu keeps the box but the composer holds "/...".
"""
import json
import re
import sys

SGR = r"(?:\x1b\[[0-9;]*m)*"
RESET = r"(?:\x1b\[0m)*"
RULE = r"─{8,}"

# P_ANSI: the smallest pattern that held on every capture.
#   top rule (may carry the session name), then a composer line that is exactly "❯ NBSP"
#   with default colour, optionally followed by one all-dim placeholder run, then the
#   bottom rule, then at most 8 footer lines up to the end of the screen.
P_ANSI = re.compile(
    r"(?:\A|\n)" + SGR + RULE + r"[^\n]*\n"
    r"" + RESET + r"❯\xa0(?:\x1b\[0m\x1b\[2m[^\x1b\n]*\x1b\[0m)?[ \t]*\n"
    r"" + SGR + RULE + SGR + r"[ \t]*"
    r"(?:\n(?!" + SGR + RULE + r")[^\n]*){0,8}\s*\Z"
)

# P_TEXT: for plain text (the `detection` source or `visible` without ANSI). Strict:
#   a placeholder or suggestion counts as "not empty" (false negatives by design), and
#   working cannot be told from idle, so the caller must also check herdr's status.
P_TEXT = re.compile(
    r"(?:\A|\n)" + RULE + r"[^\n]*\n"
    r"❯[\xa0 ]?[ \t]*\n"
    r"" + RULE + r"[ \t]*"
    r"(?:\n(?!" + RULE + r")[^\n]*){0,8}\s*\Z"
)

# Second, independent sign of a running turn (plain text): the spinner line or the footer hint.
BUSY = re.compile(r"(?m)^[✢✳✶✻✽·*] \S[^\n]*…(?: |\s*$)|esc to interr")

STRIP = re.compile(r"\x1b\[[0-9;]*m")


def norm(s: str) -> str:
    return s.replace("\r\n", "\n")


def plain(s: str) -> str:
    return STRIP.sub("", norm(s))


def empty_and_idle_ansi(ansi: str) -> bool:
    """True when the composer is empty (or shows only a dim placeholder) and no turn runs."""
    return bool(P_ANSI.search(norm(ansi)))


def empty_text(text: str) -> bool:
    return bool(P_TEXT.search(norm(text)))


def busy(ansi_or_text: str) -> bool:
    return bool(BUSY.search(plain(ansi_or_text)))


# ---- fixture building: raw captures -> sanitised JSONL ---------------------------------

# between two characters of a literal: SGR codes, or a soft wrap (newline, then indentation and SGR codes)
WRAP = r"(?:[ \t]|\x1b\[[0-9;]*m)*\r?\n(?:[ \t]|\x1b\[[0-9;]*m)*"
SEP = r"(?:\x1b\[[0-9;]*m|" + WRAP + r")*"


def _tolerant(lit: str) -> re.Pattern:
    """A literal that may be broken by soft wraps, indentation or SGR codes between characters."""
    return re.compile(SEP.join(re.escape(c) for c in lit))


def _same_length_sub(pat: re.Pattern, repl: str, s: str) -> str:
    """Replace the literal's characters one for one, keeping wraps and SGR codes in place."""
    def fn(m):
        text, out, j, k = m.group(0), [], 0, 0
        while k < len(text):
            sm = re.match(WRAP + r"|\x1b\[[0-9;]*m", text[k:])
            if sm:
                out.append(sm.group(0)); k += len(sm.group(0))
            else:
                out.append(repl[j] if j < len(repl) else "x"); j += 1; k += 1
        return "".join(out)
    return pat.sub(fn, s)


def sanitise(ansi: str, state: str, secrets: list) -> str:
    s = ansi
    for lit, repl in secrets:
        assert len(lit) == len(repl), (lit, repl)
        s = _same_length_sub(_tolerant(lit), repl, s)
    # fragments cut short by the UI ("…") no longer match a whole literal: scrub by shape
    s = re.sub(r"\b[0-9a-f]{8}-[0-9a-f]{0,4}(?:-[0-9a-f]{0,4}){0,3}(?![0-9a-f])", lambda m: re.sub(r"[0-9a-f]", "0", m.group(0)), s)
    s = re.sub(r"https://claude\.ai/code/session_\w+", lambda m: "https://example.invalid/" + "x" * (len(m.group(0)) - 24), s)
    s = re.sub(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "00000000-0000-0000-0000-000000000000", s)
    if state.startswith("slash-menu"):
        # the menu lists the owner's installed commands: keep the shape, drop the words
        lines = s.split("\n")
        rules = [i for i, l in enumerate(lines) if re.search(RULE, STRIP.sub("", l))]
        if len(rules) >= 2:
            cut = rules[-1]
            for i in range(cut + 1, len(lines)):
                parts = re.split(r"(\x1b\[[0-9;]*m)", lines[i])
                lines[i] = "".join(p if p.startswith("\x1b[") else re.sub(r"[A-Za-z0-9]", "x", p) for p in parts)
            s = "\n".join(lines)
    return s


def build(capdir: str, out: str, secrets_file: str) -> None:
    import glob, os
    secrets = [tuple(x) for x in json.load(open(secrets_file))]
    n = 0
    with open(out, "w", encoding="utf-8") as f:
        for path in sorted(glob.glob(os.path.join(capdir, "*__*__*.ansi"))):
            state, size, idx = os.path.basename(path)[:-5].split("__")
            ansi = open(path, encoding="utf-8", errors="replace").read()
            f.write(json.dumps({"state": state, "size": size, "n": idx, "ansi": sanitise(ansi, state, secrets)}, ensure_ascii=False) + "\n")
            n += 1
    print(f"wrote {n} captures to {out}")


# ---- evaluation ------------------------------------------------------------------------

# states whose composer is empty (possibly showing a dim hint) while no turn runs
POSITIVE = {"idle-empty", "idle-placeholder", "idle-suggestion"}
# of those, the ones a plain-text pattern can accept
POSITIVE_TEXT = {"idle-empty"}


def evaluate(fixture: str) -> int:
    rows = [json.loads(l) for l in open(fixture, encoding="utf-8")]
    table, bad = {}, []
    for r in rows:
        key = (r["state"], r["size"])
        a = empty_and_idle_ansi(r["ansi"])
        t = empty_text(plain(r["ansi"]))
        b = busy(r["ansi"])
        c = table.setdefault(key, {"n": 0, "ansi": 0, "text": 0, "text_not_busy": 0, "busy": 0})
        c["n"] += 1; c["ansi"] += a; c["text"] += t; c["text_not_busy"] += (t and not b); c["busy"] += b
        want = r["state"] in POSITIVE
        if a != want:
            bad.append(("ansi", "false positive" if a else "false negative", r["state"], r["size"], r["n"]))
        want_t = r["state"] in POSITIVE_TEXT
        if (t and not b) != want_t:
            bad.append(("text+busy", "false positive" if (t and not b) else "false negative", r["state"], r["size"], r["n"]))
    print(f"{'state':18s} {'size':7s} {'n':>3s} {'P_ANSI':>7s} {'P_TEXT':>7s} {'P_TEXT&!BUSY':>13s} {'BUSY':>5s}  expected")
    for (state, size), c in sorted(table.items()):
        exp = "match" if state in POSITIVE else "no match"
        print(f"{state:18s} {size:7s} {c['n']:3d} {c['ansi']:7d} {c['text']:7d} {c['text_not_busy']:13d} {c['busy']:5d}  {exp}")
    print(f"\ncaptures: {len(rows)}; mismatches: {len(bad)}")
    for b in bad:
        print("  ", *b)
    return 1 if any(b[0] == "ansi" for b in bad) else 0


if __name__ == "__main__":
    if len(sys.argv) >= 3 and sys.argv[1] == "eval":
        sys.exit(evaluate(sys.argv[2]))
    if len(sys.argv) >= 5 and sys.argv[1] == "build":
        build(sys.argv[2], sys.argv[3], sys.argv[4])
        sys.exit(0)
    if len(sys.argv) >= 2 and sys.argv[1] == "check":
        sys.exit(0 if empty_and_idle_ansi(sys.stdin.read()) else 1)
    print(__doc__); sys.exit(64)
