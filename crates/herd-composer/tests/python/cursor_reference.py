#!/usr/bin/env python3
"""What the Cursor prototype says about every capture of the Cursor fixture.

Runs `tests/prototypes/cursor_composer_check.py` (loaded from its source, never copied) over every
line of `tests/fixtures/cursor-2026.09.02-c22c1a3.jsonl` and prints one JSON object per line:
the line number, every check's result and the verdict. `tests/cursor.rs` compares the Rust set
with the recorded output (`tests/fixtures/cursor-prototype-results.jsonl`) and reruns this
script, which must print the same. Exit 77 when the prototype is missing.
"""
import importlib.util
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
CRATE = os.path.normpath(os.path.join(HERE, "..", ".."))
PROTO = os.path.join(CRATE, "tests/prototypes/cursor_composer_check.py")
FIXTURE = os.path.join(CRATE, "tests/fixtures/cursor-2026.09.02-c22c1a3.jsonl")


def main():
    sys.dont_write_bytecode = True  # leave no __pycache__ beside the prototype
    if not os.path.exists(PROTO):
        print(f"missing {PROTO}", file=sys.stderr)
        sys.exit(77)
    spec = importlib.util.spec_from_file_location("cursor_composer_check", PROTO)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    with open(FIXTURE) as f:
        for line, text in enumerate(f):
            c = json.loads(text)
            checks, empty = mod.check(c["visible_ansi"], c.get("herdr_status"))
            out = {"line": line, "checks": checks, "empty": empty}
            print(json.dumps(out, sort_keys=True))


if __name__ == "__main__":
    main()
