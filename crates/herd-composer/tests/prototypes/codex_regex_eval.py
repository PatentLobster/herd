#!/usr/bin/env python3
"""Verifier's evaluation of the runner's composer patterns over the verifier's own captures."""
import glob, os, re, collections, sys
C = sys.argv[1]
PLAIN = r"(?m)^› Ask Codex to do anything\n[ \t]*\n  \S[^\n]*\s*\Z"
ANSI = r"\x1b\[1m›\x1b\[0m \x1b\[0m\x1b\[2mAsk Codex to do anything\x1b\[0m[^\n]*\r?\n[^\n]*\r?\n[^\n]*\S[^\n]*\s*\Z"
BUSY = r"(?m)^[•◦] [^\n]*\((?:\d+[hm] )*\d+s • esc to interrupt\)"
def rd(p): return open(p, encoding="utf-8", errors="replace").read()
rows = collections.OrderedDict()
for f in sorted(glob.glob(C + "/screens/*.visible.txt")):
    label = os.path.basename(f).split(".")[0]
    st = rd(f.replace(".visible.txt", ".status")).strip()
    key = (label, st)
    t = rd(f).replace("\r", ""); d = rd(f.replace(".visible.txt", ".detection.txt")).replace("\r", ""); a = rd(f.replace(".visible.txt", ".ansi"))
    r = rows.setdefault(key, collections.Counter())
    r["n"] += 1; r["pv"] += bool(re.search(PLAIN, t)); r["pd"] += bool(re.search(PLAIN, d)); r["ansi"] += bool(re.search(ANSI, a)); r["busy"] += bool(re.search(BUSY, t)); r["busyd"] += bool(re.search(BUSY, d))
print(f"{'label':20} {'status':8} n  plain(vis) plain(det) ansi(vis+ansi) busy(vis) busy(det)")
for (k, st), r in rows.items():
    print(f"{k:20} {st:8} {r['n']:2} {r['pv']:8} {r['pd']:9} {r['ansi']:10} {r['busy']:10} {r['busyd']:8}")
for name in sys.argv[2:]:
    t = rd(os.path.join(C, name)).replace("\r", ""); print(f"{name:34} plain={bool(re.search(PLAIN, t))} busy={bool(re.search(BUSY, t))}")
