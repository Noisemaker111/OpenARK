# OpenARK

Jon's ARK mods, mod studio, client renderer, panel, and Blood/Rust server & client rewrites (`README.md` maps crates).

- Find existing pieces first: `bun tools/openark.ts have <words>` (live CLIs, crates, overlaps, unlanded branches, sibling repos; `--audit` for duplicates).
- Check: `bun tools/openark.ts dev-check` (off-PC), `mod ui [scene]` (UI PNGs), `rust-loop check --crate ark-movement` (`ark-movement` is outside the root workspace).
- Land: `door` (on `main`). Check `openark server players`; `openark reload` ships live swaps while players play.
- Real game assets only: Mod Studio (`ark-studio`, `openark-blood-studio`), Blood ARK Client, and Blood ARK Server must load real read-only cooked ARK `.uasset`/`.ark` assets from the game install — never procedural placeholder meshes/Dodos, synthetic self-written `.uasset`s, or hollow dot-array "dino" benchmarks.
- Don't touch Jon's Steam install (no unsigned `Win64/ark_payload.dll`) or run `ark-server` on the live cluster.
