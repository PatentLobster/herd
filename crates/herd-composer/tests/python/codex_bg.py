#!/usr/bin/env python3
"""Writes tests/fixtures/codex-0.154.0-bg.jsonl: Codex 0.154.0 screens with the 28 Nov composer.

A live run of 28 Nov read the empty Codex
composer with a background colour on its line and padding after the placeholder:

    \\x1b[1m\\x1b[48;2;67;71;81m›\\x1b[0m\\x1b[48;2;67;71;81m \\x1b[0m\\x1b[2m\\x1b[48;2;67;71;81mAsk Codex to do anything\\x1b[0m

then blanks. That line is all the run kept; no whole screen was saved. This script rebuilds
screens from the 27 Nov captures in codex-0.154.0.jsonl: the composer line becomes the captured
form (each styled run gets the background after its attribute codes, as the captured line has
it), padded to the screen width. Two forms of the padding are written, because the run does
not say which one herdr serialised:

  bg     the padding carries the background, and so do the blank lines right above and below
         the composer line (the composer box);
  plain  the padding is plain spaces, the lines around are left as captured.

`prompt-bg` also gives the user's submitted prompt cell the background (form not captured;
the busy check must hold either way). Every line keeps the origin of the capture it was built
from. Run with `python3 -I`; the output is checked in, and tests/codex_background.rs reads it.
"""
import json
import os
import re

CRATE = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
FIX = os.path.join(CRATE, "tests", "fixtures")
BG = "\x1b[48;2;67;71;81m"
RESET = "\x1b[0m"
SGR = re.compile(r"\x1b\[[0-9;]*m")
COMPOSER = RESET + "\x1b[1m›" + RESET
PROMPT = RESET + "\x1b[1m\x1b[2m› " + RESET


def width(line):
    return len(SGR.sub("", line))


def runs(line):
    """(codes, text) runs, split at each reset."""
    out = []
    for part in line.split(RESET):
        m = re.match(r"((?:\x1b\[[0-9;]*m)*)(.*)", part, re.S)
        codes, text = m.group(1), m.group(2)
        if codes or text:
            out.append((codes, text))
    return out


def with_bg(line, cols, pad_bg):
    """The line as herdr serialises it with the composer background: every run with text gets
    the background after its own codes; then padding to `cols`."""
    out = ""
    for codes, text in runs(line):
        if text:
            out += RESET + codes + BG + text
    out += RESET
    pad = cols - width(line)
    if pad > 0:
        out += (BG + " " * pad + RESET) if pad_bg else " " * pad
    return out


def bg_blank(cols):
    return RESET + BG + " " * cols + RESET


def rebuild(ansi, cols, variant):
    text = ansi.replace("\r\n", "\n")
    lines = text.split("\n")
    at = max((i for i, l in enumerate(lines) if l.startswith(COMPOSER)), default=None)
    assert at is not None, "no composer line"
    pad_bg = variant in ("bg", "prompt-bg")
    lines[at] = with_bg(lines[at], cols, pad_bg)
    if pad_bg:
        for j in (at - 1, at + 1):
            if 0 <= j < len(lines) and not SGR.sub("", lines[j]).strip():
                lines[j] = bg_blank(cols)
    if variant == "prompt-bg":
        starts = [i for i, l in enumerate(lines[:at]) if l.startswith(PROMPT)]
        assert starts, "no submitted prompt"
        i = starts[-1]
        if i > 0 and not SGR.sub("", lines[i - 1]).strip():
            lines[i - 1] = bg_blank(cols)
        lines[i] = with_bg(lines[i], cols, True)
        i += 1
        while i < at and lines[i].startswith("  "):
            lines[i] = with_bg(lines[i], cols, True)
            i += 1
        if i < at and not SGR.sub("", lines[i]).strip():
            lines[i] = bg_blank(cols)
    return "\n".join(lines)


# (state of the 27 Nov capture, its origin, variant, the verdict the rebuilt screen must get)
PLAN = [
    ("idle", "idle.065418-16315", "bg", "empty"),
    ("idle", "idle.065418-16315", "plain", "empty"),
    ("idle-small", "idle-small.1.ansi", "bg", "empty"),
    ("idle-small", "idle-small.1.ansi", "plain", "empty"),
    ("n39-idle", "n39-idle.070508-19567", "bg", "empty"),
    ("turn-finished", None, "bg", "empty"),
    ("unsent-big", "unsent-big.063734-19268.ansi", "bg", "UnsentText"),
    ("unsent-big", "unsent-big.063734-19268.ansi", "plain", "UnsentText"),
    ("unsent-lookalike", "unsent-lookalike.065623-8282", "bg", "UnsentText"),
    ("unsent-lookalike", "unsent-lookalike.065623-8282", "plain", "UnsentText"),
    ("unsent-spaces", "unsent-spaces.065628-23187", "bg", "UnsentText"),
    ("unsent-popup", "unsent-popup.070335-4002", "bg", "Menu"),
    ("working", "working.065550-21640", "bg", "Busy"),
    ("working-draft", "working-draft.065556-10137", "bg", "Busy"),
    ("turn-submitted", "turn1.065443-23958", "bg", "Busy"),
    ("turn-submitted", "turn1.065443-23958", "prompt-bg", "Busy"),
]


def main():
    rows = [json.loads(l) for l in open(os.path.join(FIX, "codex-0.154.0.jsonl"), encoding="utf-8")]
    out = []
    for state, origin, variant, expect in PLAN:
        base = next(
            r
            for r in rows
            if r["state"] == state and "visible_ansi" in r and (origin is None or r["origin"] == origin)
        )
        cols = int(base["size"].split("x")[0])
        out.append(
            {
                "state": state,
                "variant": variant,
                "expect": expect,
                "origin": base["origin"],
                "size": base["size"],
                "herdr_status": base["herdr_status"],
                "source": "rebuilt",
                "visible_ansi": rebuild(base["visible_ansi"], cols, variant),
            }
        )
    with open(os.path.join(FIX, "codex-0.154.0-bg.jsonl"), "w", encoding="utf-8") as f:
        for r in out:
            f.write(json.dumps(r, ensure_ascii=False, sort_keys=True) + "\n")
    print(f"{len(out)} screens")


if __name__ == "__main__":
    main()
