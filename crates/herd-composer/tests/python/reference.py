#!/usr/bin/env python3
"""Runs the Python prototypes in tests/prototypes over every capture in tests/fixtures.

Prints one JSON line per (fixture file, line, read kind) with what each prototype check said and
the prototype's verdict. The Rust tests compare that with the port. Run with `python3 -I`.

The prototypes are read from the repository, never copied:
  Claude Code 2.1.325  claude_composer_check.py  (imported; P_ANSI, P_TEXT, BUSY)
  Codex 0.154.0        codex_regex_eval.py       (PLAIN, ANSI, BUSY taken from its source)
  Pi 1.6.1             pi_composer_check.py      (PATTERN taken from its source)
                       pi_ansi_pattern.txt       (the ANSI form)
Exit code 77 when a prototype file is missing: the caller treats that as "skipped".

Every read is first given CRLF -> LF, as the crate does. Every prototype saw LF-only text: Claude's
`norm`, Codex's files read with universal newlines, Pi's stdin and JSON captures.
"""
import ast
import importlib.util
import json
import os
import re
import sys

CRATE = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
PROTO = os.path.join(CRATE, "tests", "prototypes")
FIX = os.path.join(CRATE, "tests", "fixtures")


def need(path):
    if not os.path.exists(path):
        print(f"prototype missing: {path}", file=sys.stderr)
        sys.exit(77)
    return path


def constants(path, names):
    """String constants assigned at module level, read with ast (the module is not run)."""
    tree = ast.parse(open(path, encoding="utf-8").read())
    out = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            n = node.targets[0].id
            if n in names:
                try:
                    out[n] = ast.literal_eval(node.value)
                except ValueError:
                    # e.g. "...".replace(r"\z", r"\Z"): evaluate that one call on a literal
                    v = node.value
                    assert isinstance(v, ast.Call) and isinstance(v.func, ast.Attribute) and v.func.attr == "replace"
                    base = ast.literal_eval(v.func.value)
                    args = [ast.literal_eval(a) for a in v.args]
                    out[n] = base.replace(*args)
    missing = set(names) - set(out)
    assert not missing, (path, missing)
    return out


spec = importlib.util.spec_from_file_location("composer_check", need(os.path.join(PROTO, "claude_composer_check.py")))
cc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cc)

cx = constants(need(os.path.join(PROTO, "codex_regex_eval.py")), ["PLAIN", "ANSI", "BUSY"])
CX_PLAIN, CX_ANSI, CX_BUSY = (re.compile(cx[k]) for k in ("PLAIN", "ANSI", "BUSY"))
# Not a prototype: the crate's own addition, run here in Python `re` as a second engine.
CX_PROMPT_JUST_SENT = re.compile(
    r"(?m)^(?:\x1b\[0m)?\x1b\[1m\x1b\[2m(?:\x1b\[48;[0-9;]*m)?› \x1b\[0m[^\n]*\n(?:(?:\x1b\[[0-9;]*m)*  [^\n]*\n)*(?:(?:\x1b\[[0-9;]*m|[ \t])*\n)*(?:\x1b\[0m)?\x1b\[1m(?:\x1b\[48;[0-9;]*m)?›\x1b\[0m(?:\x1b\[48;[0-9;]*m)? \x1b\[0m\x1b\[2m(?:\x1b\[48;[0-9;]*m)?Ask Codex to do anything"
)

pi_det_src = constants(need(os.path.join(PROTO, "pi_composer_check.py")), ["PATTERN"])["PATTERN"]
PI_DET = re.compile(pi_det_src.replace(r"\z", r"\Z"))  # exactly what composer-check.py does
pi_ansi = open(need(os.path.join(PROTO, "pi_ansi_pattern.txt")), encoding="utf-8").read()
PI_ANSI = re.compile(pi_ansi.strip().replace(r"\z", r"\Z"))

STRIP = re.compile(r"\x1b\[[0-9;]*m")
RESTING = ("idle", "done")


def norm(s):
    return s.replace("\r\n", "\n")


def claude(rec):
    out = []
    if "visible_ansi" in rec:
        a = norm(rec["visible_ansi"])
        p = bool(cc.P_ANSI.search(cc.norm(a)))
        out.append(("visible_ansi", {"P_ANSI": p}, p))
        v = cc.plain(a)  # the prototype's plain view of the visible read
        t, b = cc.empty_text(v), cc.busy(v)
        out.append(("visible", {"P_TEXT": t, "BUSY": b}, t and not b))
    if "detection" in rec:
        d = norm(rec["detection"])
        t, b = cc.empty_text(d), cc.busy(d)
        out.append(("detection", {"P_TEXT": t, "BUSY": b}, t and not b))
    return out


def codex(rec):
    out = []
    resting = rec.get("herdr_status") in RESTING
    if "visible_ansi" in rec:
        a = norm(rec["visible_ansi"])
        n = STRIP.sub("", a)
        c = {"codex_ansi": bool(CX_ANSI.search(a)), "codex_plain": bool(CX_PLAIN.search(n)),
             "codex_busy": bool(CX_BUSY.search(n)), "codex_prompt_just_sent": bool(CX_PROMPT_JUST_SENT.search(a))}
        # the prototype rule: status resting, both empty patterns, no busy line
        out.append(("visible_ansi", c, resting and c["codex_ansi"] and c["codex_plain"] and not c["codex_busy"]))
    for kind in ("visible", "detection"):
        if kind in rec:
            v = norm(rec[kind]).replace("\r", "")  # the prototype's norm
            c = {"codex_plain": bool(CX_PLAIN.search(v)), "codex_busy": bool(CX_BUSY.search(v))}
            out.append((kind, c, resting and c["codex_plain"] and not c["codex_busy"]))
    return out


def pi(rec):
    out = []
    if "detection" in rec:
        p = bool(PI_DET.search(norm(rec["detection"])))
        out.append(("detection", {"pi_detection": p}, p))
    if "visible_ansi" in rec:
        p = bool(PI_ANSI.search(norm(rec["visible_ansi"])))
        out.append(("visible_ansi", {"pi_ansi": p}, p))
    return out


def main():
    for name, fn in (("claude-2.1.325.jsonl", claude), ("codex-0.154.0.jsonl", codex), ("pi-1.6.1.jsonl", pi)):
        with open(os.path.join(FIX, name), encoding="utf-8") as f:
            for i, line in enumerate(f):
                rec = json.loads(line)
                for kind, checks, verdict in fn(rec):
                    print(json.dumps({"file": name, "line": i, "read": kind, "checks": checks, "empty": verdict},
                                     sort_keys=True))


def claude_box_stdin():
    """`reference.py claude-box`: one JSON string per stdin line -> {"P_ANSI": b, "P_TEXT": b} per line."""
    for line in sys.stdin.buffer:
        t = json.loads(line.decode("utf-8"))
        print(json.dumps({"P_ANSI": bool(cc.P_ANSI.search(cc.norm(t))), "P_TEXT": bool(cc.P_TEXT.search(cc.norm(t)))}))


if __name__ == "__main__":
    if sys.argv[1:] == ["claude-box"]:
        claude_box_stdin()
    else:
        main()
