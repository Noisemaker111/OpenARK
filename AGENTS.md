# OpenARK

**Goal:** Stock ARK players join the Blood server and play normally (mods included) on Jon's live maps; the Blood client matches stock and runs much faster; players download one Blood desktop app with Mod Studio inside. Work counts when it moves one of those by cause across the whole list ([docs/scores.md](docs/scores.md)), not entry by entry.

## Engineering Invariants

- **Real target only:** Derive behavior, layouts, shaders, Kismet bytecode, and settings from ARK's own binaries, symbols (`openark pdb`), and cooked `.uasset`/`.umap`/`.ark` files (`openark asset dump`). Never invent values, add stubs, or hand-write entries a program can generate.
- **Scale by cause:** When fixing a gap, mend the shared reader, generator, VM, or cooked-data table that moves the whole family at once. Use `openark have <words>` to reuse existing tools before adding new ones.
- **ARK's own code is the answer key:** Never launch ARK to test, check, or release a change. Prove changes against ARK's own functions and scripts ([docs/stock-answers.md](docs/stock-answers.md), [docs/client-answers.md](docs/client-answers.md), [docs/script-answers.md](docs/script-answers.md)). Only the locked recorders may start real ARK; recorded replays are regression alarms only.
- **Fast local loop:** Run `blood test` and `blood check` inside the package directory being changed. Put large temporary files in `/var/tmp`. Prove mods in Mod Studio's local world with `bash tools/mod-check.sh` ([docs/mod-check.md](docs/mod-check.md)).
- **UI verification:** Verify UI against capture-once references with `visual-hillclimb`. Drive the desktop app headless with `OpenARK.exe --drive`.
- **Seamless live hot-reload:** Server mods/fixes (`livemods`, `arkfix`) and client payloads (`ark-payload`) cut over live while players stay in-game. Fix the hot-swap path rather than asking players to restart.

## Boundaries & Landing

- **Locked paths:** Never edit scorer, answer, or locked paths listed in `door.json` (the trunk verifier rejects and auto-reverts builder edits).
- **PR-free linear trunk:** Batch 5–10 substantial related features/fixes into one cohesive commit before running `land` to push directly to `main`; never `land` after every tiny edit. Never delete `.blood` caches (`rm -rf .blood`) before checks, and never poll `manage_task status` in loops. Never open PRs or poll CI; the trunk verifier checks every push and auto-reverts on failure.
- **Releases & live server:** Landing to `main` never deploys. Only run `openark ship` or `openark apply` on Jon's explicit word. Live server state is defined in `server.json`; passwords stay off-repo.
- **User installs & production:** Never modify Jon's Steam install or touch live production servers (`ark-map@TheIsland`) without Jon's call.
