---
title: "qx impact: seed non-test symbols, mod/impl refs are top-level, MCP probes keep stdin open"
author: Tlkh201313
date: 2026-12-10
branch: qx-development-and-improvements
cost: { minutes: 30, tokens: 686312 }
id: l-752c64dc
scope: repo
status: active
src: agent
touches:
  - Map.md
  - docs/work/proof.md
  - scripts/dead_census.py
  - scripts/rule_gaps.py
  - scripts/spawn_ab.py
  - src/main.rs
  - scripts/audit_lever.py
  - integrations/pi/qx.js
  - src/mcp.rs
  - Gatcha.md
---

## Decided
- impact and refs share one scanner (ref_files + scan_refs in src/fsops/outline.rs). scan_refs walks each line once via code_segments and looks code words up in a needle map; non-identifier needles (a::b) use seg_has_ident.
- File-mode impact seeds every non-test symbol, no seed cap. Test symbols seed only an all-test file, so a file's own unit tests stay in affected_tests.
- A ref whose deepest enclosing symbol is a mod or impl is (top-level) for impact and never expanded. refs still reports the mod/impl name.
- MCP impact: pattern plus path is always a symbol scoped to path; only a bare pattern or path may name a seed file.

## Tried and ruled out
- Silent caps (MAX_IMPACT_SEEDS 25, MAX_FRONTIER_WIDTH 40): returned "no callers" for symbol 26+. Only max_results may cut, and it reports truncated.
- Per-needle line rescans: file mode went quadratic (5000-fn file 3.3 s). Word lookup fixed it; the remaining per-needle byte prefilter is the next cost.

## Watch out
- MCP stdio probes must keep stdin open until replies arrive. EOF cancels in-flight fs calls ("fs call cancelled").
- Successful MCP fs replies carry text only, no structuredContent. Assert on text in live probes.
