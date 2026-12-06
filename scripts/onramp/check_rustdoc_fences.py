#!/usr/bin/env python3
"""Refuse rustdoc examples that CI never compiles.

`cargo test --doc` skips a ```ignore fence entirely, so its code can drift from
the API forever. Every example in crate source must be a plain fence (compiled
and run), `no_run` (compiled only, for calls that need a live org) or
`compile_fail`. Use hidden `# ` lines for setup the reader doesn't need to see.
A fence that truly cannot compile (for example on a crate-private item) should
be ```text.

Exit non-zero and list each offending fence.
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
FENCE = re.compile(r"^\s*//[/!]\s*```(?P<info>[\w,]*)\s*$")


def main() -> int:
    bad = []
    files = sorted((REPO / "crates").glob("*/src/**/*.rs"))
    for path in files:
        for lineno, line in enumerate(path.read_text().splitlines(), 1):
            m = FENCE.match(line)
            if m and "ignore" in m.group("info").split(","):
                bad.append(f"{path.relative_to(REPO)}:{lineno}: ```{m.group('info')}")
    for b in bad:
        print(f"FAIL  {b}")
    print(f"Scanned {len(files)} source file(s): {len(bad)} ignored rustdoc example(s).")
    if bad:
        print("Use ```no_run plus hidden `# ` setup lines so `cargo test --doc` compiles it.")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
