# OpenARK

**Goal:** Stock ARK players join the Blood server and play normally (mods included) on Jon's live maps; the Blood client matches stock and runs much faster; players download one Blood desktop app with Mod Studio inside. Work counts when it moves one of those by cause across the whole list ([docs/scores.md](docs/scores.md)), not entry by entry.

## Translate ARK behavior first

Start from [the translation workflow](docs/translation.md) for every client and server action. Identify the original symbol, side and normal caller. Search the generated inventory first. Reuse the translated function with real runtime state. Never write a second gameplay formula, timer or decision in a handler, UI or adapter.

If the translation is missing or incomplete, isolate the first unsupported operation, fix the shared translator or binding and regenerate the affected family into an empty scratch directory. Keep the existing package intact until its full replacement and controls pass. Run original Blueprint bytecode through BPVM and read real cooked data. Handwritten work belongs in the machinery that executes and connects these rules. Never edit emitted bodies by hand.

Trace results and side effects through the real consumer. A generated symbol, an empty body, a logged call or a comparison-only dispatch cannot establish working behavior. Report the source function, runtime caller and first unresolved dependency with the action.

## Owning a player action

- **Keep one owner across boundaries.** The lead keeps a named owner for the path from player input through the client request, server decision, returned state and what the player sees. Include save and rejoin when the result persists. Use the real stock protocol and include modded cases. Existing owners keep exclusive edits to their parts. The action owner checks the handoffs and stays responsible for any gap. Apply the same approach to installing the desktop app and using Mod Studio.
- **Choose work from the lists.** Group unmatched entries by the first shared cause on that path. Trace which side actually runs an event before changing it. A matching script with no proven caller needs a reachability check. A missing comparison goes to the independent verifier. Keep the full affected set and previously matching controls.
- **Check inputs before committing a worker.** Use the [offline input check](docs/scores.md#before-assigning-a-feature). The lead owns shared dependencies across assignments. Record a missing input once with its affected features, source, owner and what would unblock it in the shared feature workspace. Resolve it once for everyone. Keep the original action open while other work proceeds.
- **Finish at the player outcome.** Independently compare the normal path on the same inputs. A passing helper, a landing and a published gain are separate facts. Give the verifier one immutable revision or a versioned candidate with its base, inputs and reproduction steps. Keep the feature open through verification and repairs. At review, check for orphaned actions and unresolved inputs before assigning more work.

## Engineering Invariants

- **Real target only:** Derive behavior, layouts, shaders, Kismet bytecode, and settings from ARK's own binaries, symbols (`openark pdb`), and cooked `.uasset`/`.umap`/`.ark` files (`openark asset dump`). Never invent values, add stubs, or hand-write entries a program can generate.
- **Scale by cause:** When fixing a gap, mend the shared reader, generator, VM, or cooked-data table that moves the whole family at once. Use `openark have <words>` to reuse existing tools before adding new ones.
- **ARK's own code is the answer key.** Use offline function comparisons against ARK's own [server](docs/stock-answers.md), [client](docs/client-answers.md) and [script](docs/script-answers.md) results. Until both complete lists prove 100%, never start or assign launches of ARK or OpenARK, including headless servers, Mod Studio worlds and recorders. Use isolated CPU tests without a window or GPU. Recordings only flag regressions. Defer game benchmarks until the rewrite is complete.
- **Fast local loop:** Run the affected Blood checks once through `land`; run focused offline cases it cannot select separately (`blood test .` in the affected package, and `blood build` where the package needs it). Where the suite would launch a game, window or GPU, select the affected offline tests with `-k` or explicit files. A bare `blood test` selects the entire workspace and makes other packages read fixtures from the wrong directory. Add `--skip-tag game-files` when cooked files are absent. Use `blood check .` only when tests cannot run or after a timeout. Put large temporary files in `/var/tmp`.
- **Local box-only verification:** OpenARK GitHub Actions is disabled — do not dispatch, watch or wait on Actions, GitHub checks, automatic revert, releases, remote GPU or remote scoring commands. `land` runs local leak and locked-path checks, docs checks, selected Blood checks and the push. Until the installed `land` reports running full trusted OpenARK hygiene automatically, run `bun tools/openark.ts hygiene-check` on the exact candidate. Owners also run affected offline TS, Python, native and omitted fixture/downstream controls locally, verify the actual pushed revision, wait for independent replay, and record untested boundaries explicitly.
- **UI verification:** Screens, HUD and sound are compared by numbers with ARK's own code ([docs/client-answers.md](docs/client-answers.md)), never by screenshots.
- **Seamless live hot-reload:** Server mods/fixes (`livemods`, `arkfix`) and client payloads (`ark-payload`) cut over live while players stay in-game. Fix the hot-swap path rather than asking players to restart.

## Boundaries & Landing

- **Locked paths:** Never edit scorer, answer, or locked paths listed in `door.json`.
- **PR-free linear trunk:** Batch related changes into cohesive, tested commits before running `land` to push directly to `main`; do not fragment finished work into tiny landings. Never delete `.blood` caches (`rm -rf .blood`) before checks, and never poll `manage_task status` in loops. Never open a pull request or wait on GitHub Actions; verify the candidate and pushed revision locally and through independent replay.
- **Releases & live server:** Landing to `main` never deploys. Only run `openark ship` or `openark apply` on Jon's explicit word. Live server state is defined in `server.json`; passwords stay off-repo.
- **User installs & production:** Never modify Jon's Steam install or touch live production servers (`ark-map@TheIsland`) without Jon's call.
