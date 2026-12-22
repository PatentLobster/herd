#!/usr/bin/env python3
"""Composer check prototype for Cursor's `cursor-agent` 2026.09.02-c22c1a3 under herdr 0.9.5.

Runs on herdr's `pane read --source visible --format ansi` with herdr's agent status read just
before. Empty only when every EMPTY pattern matches, no BUSY pattern matches and the status is
`idle` or `done`. The Rust port is `cursor()` in crates/herd-composer/src/builtin.rs; the two
must give the same answer on every capture (crates/herd-composer/tests/cursor.rs).

Usage: composer_check.py SCREENS.jsonl   (prints one verdict per capture)
"""
import json
import re
import sys

SGR = re.compile(r"\x1b\[[0-9;]*m")
# One background colour code, as Codex's pattern allows it.
BG = r"(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?"

# The composer box with an empty composer: the top rule (lower half blocks), the composer line
# with the dim arrow, Cursor's reverse-video cursor on the first letter of one of the two dim
# placeholders seen, then only padding to the end of the line; the bottom rule (upper half
# blocks); then two or three footer lines that each start with two spaces (the model line and
# the folder line, which wraps in a narrow pane), then the end of the screen.
EMPTY = {
    "cursor_ansi": re.compile(
        r"(?m)^ (?:\x1b\[[0-9;]*m)*▄{10,}(?:\x1b\[[0-9;]*m)*[ \t]*\n"
        r" \x1b\[0m" + BG + r" \x1b\[0m\x1b\[2m" + BG + r"→ \x1b\[0m\x1b\[7m" + BG
        + r"(?:P\x1b\[0m\x1b\[2m" + BG + r"lan, search, build anything|A\x1b\[0m\x1b\[2m" + BG
        + r"dd a follow-up)\x1b\[0m(?:" + BG + r"[ \t]*\x1b\[0m)?[ \t]*\n"
        r" (?:\x1b\[[0-9;]*m)*▀{10,}(?:\x1b\[[0-9;]*m)*[ \t]*\n"
        r"  \S[^\n]*(?:\n  \S[^\n]*){1,2}\s*\Z"
    ),
}

# Must not match, on the SGR-stripped read. The first three were captured; the approval
# words are herdr's own detection rules for Cursor (not captured: the owner's configuration
# runs every command without asking).
BUSY = {
    "cursor_stop_hint": re.compile(r"ctrl\+c to stop"),
    "cursor_spinner": re.compile(r"(?m)^[ \t]*[⠀-⣿]+[ \t]+[A-Za-z]+ing\b"),
    "cursor_tasks": re.compile(r"(?m)^[ \t]*[1-9][0-9]*[ \t]+(?:background[ \t]+)?tasks?[ \t]*$"),
    "cursor_approval": re.compile(
        r"(?i)run \(once\) \(y\)|skip \(esc or n\)|\(y\) \(enter\)|keep \(n\)|waiting for approval|write to this file\?"
    ),
}

RESTING = ("idle", "done")


def check(ansi, status):
    """The per-check results and the verdict for one ANSI read and its herdr status."""
    text = ansi.replace("\r\n", "\n")
    plain = SGR.sub("", text)
    checks = {name: bool(p.search(text)) for name, p in EMPTY.items()}
    checks.update({name: bool(p.search(plain)) for name, p in BUSY.items()})
    empty = (
        bool(SGR.search(text))
        and status in RESTING
        and all(checks[n] for n in EMPTY)
        and not any(checks[n] for n in BUSY)
    )
    return checks, empty


def main():
    for line in open(sys.argv[1]):
        c = json.loads(line)
        checks, empty = check(c["visible_ansi"], c.get("herdr_status"))
        print(c["origin"], c["state"], c.get("herdr_status"), "EMPTY" if empty else "not empty", checks)


if __name__ == "__main__":
    main()
