# Spike helper: test the candidate composer_empty pattern against a herdr `detection` read on stdin.
import re, sys
# Rust-regex syntax as it would stand in the manifest (\z = end of text; Python spells it \Z).
PATTERN = r"(?m)^─{10,}\n[ \t]*\n─{10,}\n(?:[^─\n][^\n]*\n?){1,4}\s*\z"
text = sys.stdin.read()
m = re.search(PATTERN.replace(r"\z", r"\Z"), text)
print("composer_empty:", bool(m), "| bytes:", len(text.encode()), "| ends with newline:", text.endswith("\n"))
