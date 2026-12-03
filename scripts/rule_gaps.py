"""deny/warn literals in guard.rs that the test module does not mention.

usage: python scripts/rule_gaps.py

Splits src/guard.rs at `mod tests`. Collects string literals passed to
`.deny(`, `.warn(`, and `.deny(format!` / `.warn(format!` in the production
half. A literal is missing when that text does not occur in the test half.
Prints sentence counts, then match-arm tokens absent from the test
half. Exit 0. Deletes nothing. A missing token is no source mention,
not proof the behavior is untested.
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "src" / "guard.rs"
LIT = re.compile(
    r'''\.(?:deny|warn)\(\s*(?:format!\(\s*)?"((?:\\.|[^"\\])*)"'''
)
ARM = re.compile(r'(?m)^[ \t]+\|?[ \t]*"([A-Za-z][A-Za-z0-9+_.-]*)"')


def main():
    text = SRC.read_text(encoding="utf-8")
    mark = text.find("\nmod tests {")
    if mark < 0:
        print("mod tests not found")
        return 2
    prod, tests = text[:mark], text[mark:]
    literals = []
    seen = set()
    for m in LIT.finditer(prod):
        s = m.group(1)
        if not s or s in seen:
            continue
        seen.add(s)
        literals.append(s)
    def slices(s):
        flat = s.replace("{", " ").replace("}", " ")
        if len(flat) < 12:
            return [flat] if flat else []
        return [flat[i : i + 12] for i in range(len(flat) - 11)]

    full = sum(1 for s in literals if s in tests)
    missed = [s for s in literals if not any(w in tests for w in slices(s))]
    print(f"prod_literals {len(literals)}", flush=True)
    print(f"full_text_in_tests {full}", flush=True)
    print(f"slice12_missing {len(missed)}", flush=True)
    low = tests.lower()
    arms = []
    seen_arm = set()
    for m in ARM.finditer(prod):
        line = prod[m.start():prod.find("\n", m.start())]
        if ":" in line:
            continue
        name = m.group(1).lower()
        if name in seen_arm:
            continue
        seen_arm.add(name)
        arms.append(name)
    bare = [name for name in arms if name not in low]
    print(f"match_arms {len(arms)}", flush=True)
    print(f"arm_missing {len(bare)}", flush=True)
    for name in bare:
        print(name, flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
