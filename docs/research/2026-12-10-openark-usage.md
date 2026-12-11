# OpenARK usage audit — December 10

## What agents actually ran (ranked audit, 2026-12-10)

`openark usage [--since today|6h|24h] [--all]` re-runs this analysis from the
OpenCode + T3 transcript stores. Full-day ARK-only snapshot at build time:
9,216 tool events, 599 failures (6.5%).

- Reads are the #1 tool (~36% of all events; `mod.rs` read 24×, `pass_router.rs` 14×) → `pack` / `symbols`.
- Shell commands fail 14–18%. The cargo-test family (~347 calls across local/remote/xwin forms) failed ~50% and burned ~3.4 hours of cumulative agent-wait → `verify` (baked-in compute syntax, remote by default).
- Search ran in 4 dialects (rg 257×, Select-String 105×, grep tool 50×, file_search 54×) → `search`.
- Environment probing (`ssh` chains, `compute status` 64×, `which` probes) → `env`. Note: there is no `build-box` SSH alias on Jon's PC — those probes always DNS-failed; the real alias is `ark`.
- Exact-duplicate waste: same Voltage page built 52×, `compute status --fast` 25×, `compute --help` 10×, one line-count probe 10×.
- Presentation overhead: Voltage builds 87×, html renders 74×, previews 20×, thread-wait polls 73× (2,918s cumulative).
- Already-covered by delegations, confirmed by volume: asatool ~416 calls (`tool`), pdbscan 41 (`pdb`), git read-only probes ~380 (`pack` covers status/log).

### Thinking audit (2026-12-10, same transcripts)

~3,100 reasoning blocks, ~2.5M chars (~626k tokens, both stores), reasoning
spans summing to ~21 agent-hours (parallel; includes turn wait). Manual
classification of the longest blocks plus topic tagging:

- ~55–65% genuinely new problem-solving (tangent-space math, VT tile
  stitching, COM/backbuffer design, binary offset derivation).
- ~15–20% re-derivation/rediscovery: the ARKV layout was designed in one
  track, re-derived as "mirror structs" in the next, then de-duplicated in
  the one after; known struct layouts/offsets re-verified instead of trusting
  generated bindings; artifact locations re-hunted per wave.
- ~10% settled/administrative re-litigation: STATE/docs alignment alone is
  6.7% of reasoning chars; file-size budgeting (44 blocks) continued after
  the 1,200-line rule was killed mid-flight at 10:13pm.
- Misdirection concentrates in whole doomed assignments: one full track
  (~141 calls, ~60k reasoning tokens, zero commits) thought carefully about
  upgrading a frozen-legacy crate; plus transport/quote flailing and
  compute-queue contemplation.

The audit observed repeated discovery and re-planning. `pack` reads current
code and artifacts. `handoff` carries source and proof pointers between sessions.
