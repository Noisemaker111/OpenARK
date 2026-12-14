# Working in OpenARK

Read README.md and STATE.md first. README "What OpenARK does" names the command and file for every capability (pdb, crash, logs, vps, rig, ready, land, train); `repo-map <words>` finds the rest, before any grep.

OpenARK is ASE-only (ARK: Survival Evolved, UE 4.5): the reversible `OpenARK.exe` installer, the signed `d3d11.dll` loader + `ark_payload.dll`, low-RAM bare-metal servers on `203.0.113.11`, and ASE Tiny Streaming (a small install in a separate folder that streams the rest, keeps all it loads on disk and never modifies a Steam install; Jon, Dec 13 2026).

## Rules from Jon

- Everything (code, mods, settings) changes on servers and clients with players on, nothing lost (Dec 13). Server: hot swap in place, else the seamless handover (new server from a fresh save, players move over, ~1 s target). "Wait for players to leave" or "restart needed" is a bug to fix, never a plan.
- Performance means the same game, faster (Dec 13): never skip, park, dehydrate, throttle or freeze game behavior (dino AI/movement/animation, ticks, stasis). Nothing a player could notice may change (Dec 14): gameplay, timing, spawns, AI, physics, loot, saves, mods, what the client sees; a difference is a bug, never a tradeoff. A speedup counts only with a passing `openark parity` run (Stage 55) recorded next to its CPU/RAM/storage numbers.
- Build while gaming (Dec 13): builds, tests and releases run with ARK open; never wait for it to close. Launch or close `ShooterGame.exe` only when `presence ark --exclude-path openark-accept` says `idle-open` with `may-close=true`.
- Jon says when to ship (Dec 14, "let me control that"); then the Lead runs `openark train`. Never ship otherwise, never by `vps live`/`app-release` by hand.

## Code

- Only `README.md`, `AGENTS.md`, `STATE.md` (no `docs/`, none nested); durable truth goes in typed code, comments and tests. Organize by domain, no monoliths, no line cap.
- Squash trial-and-error before main. Delete failed experiments (no opt-in flags), leaving `// DEAD-END: ...` with the numbers. Live code + STATE.md are the truth, not old `git log`. Calm, plain tone.
- Contracts in `helpers/`, game truth in `games/evolved/` (`arkpdb`, `ark-server-abi`); raw transmute/pointer/hex-offset work only there (hygiene fails a new `ptr + 0x..` in `ark-render/crates`, `installer`, `tools`: name the field in `ark-server-abi` or the PDB map).
- UE4 frees a by-value FString: pass `ue::OwnedFString`, never a static or Rust-owned buffer. Hook prologues must match the shipping exe.
- Cargo: `warnings = "deny"` (never toggle `RUSTFLAGS`), `cargo test --lib`, `--profile fast`; `--release` only for live DLLs/shipping. Append-hot lists (tick calls, `mod` lists, `GAME_FIELDS`) stay one entry per line.

## Where work runs

- Workers run on build-box (Linux, also the game host; repo `/srv/t3/Projects/OpenARK`, ShooterGame.exe + .pdb in `~/.openark/ase-dev/ARK`). Only work that drives an ARK client or rig, Steam, the GPU, or a Windows-only crate (`ark-loader`, `ark-render`, `installer`) runs on Jon's PC, and its brief says `Needs this PC: <what>` (else the delegate is refused).
- Briefs: `handoff new <slug>` with `Kind:` (never effort max or low), `OWNED FILES`/`DO NOT EDIT`; then `openark prune-worktrees --branch <b> --apply`.
- GPU, zero TDR: fail closed under 512 MiB free VRAM; no dummy/zeroed scratch buffers; live visual runs at `-FPS=60`; never retry a live crash twice without reading `crash-breadcrumb.txt` and fixing offline; remove test `d3d11.dll` on exit.
- Never stage a bare unsigned `Win64/ark_payload.dll` or touch Jon's playable Steam install without his Go. Test servers use isolated saves (`AltSaveDirectoryName=ArkBench`). Game host only via `openark vps`, never raw `ssh`.

## Gate, land, ship (Stage 104)

- One gate: `bun.exe tools/check.ts` (`set -o pipefail`). Without ShooterGame.pdb it skips prologue/symbol checks. One-OS crates say `test-os`. Tests get a private LOCALAPPDATA/APPDATA/TEMP: never read the player's real dirs.
- No PRs. Workers run `openark ready`; its SHA is the report's `Commit:` (a stale base is a bug). The Lead runs `openark land --queue <sha>`; main moves only through land (`.githooks/pre-push` refuses other pushes). Landing never touches players; `openark train status` shows what waits to ship.
- Keep game binaries, assets, dumps, saves and secrets out of Git.

## Traps

- Test client changes with `openark dev` (~30 s into Tiny), not a release. Server mods hot-reload (`livemods`, cluster-wide); server `.so` changes go through `openark vps`.
- The rig is agent ARK slots with their own Goldberg identity, never Jon's Steam.
- Tiny runs with ARK uninstalled: Steam UGC returns nothing, Workshop never downloads. Mods come from anonymous steamcmd, identity from the local `.mod`.
- `game join` takes `host:query_port`; the game port is separate.
- When the game misbehaves, read its logs first; wait on events (`watch-run wait`), never sleep or poll. Never write minidump parsers, set ARK_DIR by hand or copy `ark_payload.dll` to `.exe`.
