# OpenARK

Jon's ARK mods, client renderer, panel, and Rust server rewrite (`README.md` maps crates).

- Find existing pieces first: `bun tools/openark.ts have <words>` (live CLIs, crates, overlaps, unlanded branches, sibling repos; `--audit` for duplicates).
- Check: `bun tools/openark.ts dev-check` (off-PC), `mod ui [scene]` (UI PNGs), `rust-loop check --crate ark-movement` (`ark-movement` is outside the root workspace).
- Land: `door` (on `main`). Check `openark server players`; `openark reload` ships live swaps while players play.
- Don't touch Jon's Steam install (no unsigned `Win64/ark_payload.dll`) or run `ark-server` on the live cluster.
