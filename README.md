# OpenARK

## Play ARK: Survival Evolved on Windows

Visit [openark.noisemakerjon.com](https://openark.noisemakerjon.com/) and choose **Download for Windows** to get [OpenARK.exe](https://openark.noisemakerjon.com/OpenARK.exe). Early build v15 has passed isolated installation and removal checks. Windows may show an unknown publisher warning. Gameplay verification is pending.

1. Exit ARK and Steam. Open **OpenARK.exe** and check the Steam folder under **Setup**.
2. Choose **Install OpenARK**. If upgrading the older managed patch, use **Setup → Reapply patch**. Back up and move any unrelated manual loader out of Win64 first.
3. Open Steam and choose **Launch ARK**. BattlEye must be off. Protected servers won't accept this setup. **Servers** supports direct joins and **Mods** opens Steam Workshop for subscriptions.
4. To undo the patch, close ARK and Steam and choose **Setup → Remove patch**. Launcher and signed patch updates from GitHub are opt-in.

**Tiny Install** is optional. Choose a separate directory and enter a trusted streaming host or select **Tiny** on a server that advertises one. Choose **Check**, then **Install Tiny**. The regular Steam installation stays untouched. Without local files, **Get core from Steam** uses a verified DepotDownloader download and Steam QR sign-in. This path still needs a real owner test. A server must remain reachable during play. No public origin is bundled.

New Tiny installs in this checkout start with a measured 324 MB starter. Streamed data grows on demand to 3.22 GB by default. Choose 134 MB, 537 MB, 3.22 GB or 8.59 GB before installing. To increase space later, close ARK and select **Grow to** in Tiny Install. This keeps downloaded data in place. The released v15 launcher still defaults to 134 MB and lacks that button. Previously saved choices survive updates. A changed catalog, an invalid index or running out of cache space can require downloads again.

Run `bun run bench` for a read-only Steam scan and all 13 maps in `target/tiny-bench/simulation.html` and JSON. Use `--sample` without Steam, `--list` for tab-separated metric names and values, or `--cache-mb 8192 --out target/large-cache` for a separate run. Each cold scenario models menu, spawn, nearby play, flight and one pass through the attributed files. The replay estimates assume a restart with the same assets and show how read order affects reuse. The [download simulator](https://openark.noisemakerjon.com/simulation) uses a bundled inventory. Starter network bytes, shared assets beyond startup, mods, saves and logs are outside the model.

Run `bun run bench --route PATH` with a local map file such as `A1_Near.umap` (at least 8 MiB, Rust required) for a scripted local return trip. It reads a sample into temporary storage, fills a small cache, restarts the streaming client and checks every returned byte. See `target/tiny-bench/return-trip.html` and its JSON for actual asset transfers in this test. Gameplay and internet speeds are outside this test.

For recorded runs use `bun run bench --diag PATH` with the client's `ark-render-diag.jsonl` for compressed payload and catalog deltas through menu, spawn and exit. For a separate per-second graph use `--trace PATH` with one JSON object per line such as `{"map":"TheIsland","stage":"flight","second":0,"downloadBytes":500000,"diskBytes":458356240}`. Include idle seconds, consecutive from zero, with incremental download bytes and current folder size. The client milestone log alone cannot supply these samples.

One small Win32 app (`OpenARK.exe`, `installer/`) for **ARK: Survival Evolved (ASE, UE 4.5)** only:

- **Client performance, menu/browser/join fixes:** signed `d3d11.dll` proxy loader + hot-swappable `ark_payload.dll` (`ark-render/crates/ark-render`), installed reversibly into `ShooterGame/Binaries/Win64/`.
- **Custom in-game UI:** HUD, map/minimap, pings, and join overlay shipped in the same payload (`hud/`, `map/`, `pings.rs`, `join_overlay.rs`).
- **Low-RAM bare-metal dedicated servers:** `147.135.6.166`, 6 ASE maps, driven by `ark-render/tools/vps.ts` plus the server crates below.
- **ASE Tiny Streaming (`<0.65 GiB`, separate folder, never modifies a Steam install):** `ark-stream` (Zstd content-addressed chunk server + local cache + UE4 virtual file adapter) with `ark-texwire` (Texture2D extraction/BCn transcode/wire codec).

## Architecture

| Path | Responsibility |
|---|---|
| `ark-render/crates/ark-render` | ASE client payload (`ark_payload.dll`): perf/menu/browser/join fixes, HUD/map/pings, streaming client config (`stream_config.rs`) |
| `ark-render/crates/ark-loader`, `ark-loader-abi` | `d3d11.dll` proxy loader and signed hot-reload ABI (`LoaderHostV1`) |
| `ark-render/crates/ark-stream` | Tiny Streaming server/cache/VFS for ASE |
| `ark-render/crates/ark-texwire` | Texture2D extraction, BCn transcoding, wire codec for streaming |
| `ark-render/crates/{arkfix,arkhook,offpc,ark-net-fast,livemods,modharness}` | Server-side fixes, hooks, off-PC tooling, fast UDP, live Workshop mods + mod test harness |
| `ark-render/crates/{arkrcon,arkswarm,panel}` | RCON, swarm/bench helpers, private server panel |
| `ark-render/crates/{dxbc,vkrhi,vkcheck,difftest}` | ASE shader/validation helpers |
| `ark-render/tools/` | ASE ops: `vps.ts` (cluster ship/ops), `bench/`, `mod/`, `livemod/`, asset/SDK/map tooling, offline check (`tools/check.ts`) |
| `games/evolved/` | ASE ground truth: `arkpdb` (`ShooterGame.pdb` queries, compact symbols, Linux map index) + `ark-server-abi` (Linux `ShooterGameServer` offsets/ABI) |
| `helpers/ark-contracts` | Shared typed contracts across crates |
| `helpers/ark-metrics` | Typed metric catalog, flags, and logging sink |
| `helpers/game-toolkit` | Typed game-memory rails (`GamePtr`, hooks, `fix!`) — raw pointer work belongs here or in `games/` |
| `installer/` | Standalone Win32 companion app (`OpenARK.exe`, `ark-patcher`): reversible patcher + Tiny Streaming install |
| `tools/` | Root CLI (`openark.ts`, `check.ts`, hygiene/ops): commands, `hygiene-check`, release, worktree pruning |

## Commands

```sh
bun tools/openark.ts commands       # List all CLI commands
bun tools/openark.ts hygiene-check  # Verify 3-file root docs & <=1,000-line modules
bun run check                       # Fast offline root gate (tools tests + tsc + repo-check)
cd ark-render && bun tools/check.ts # ASE offline check suite
```

See [STATE.md](STATE.md) for current status and open items, and [AGENTS.md](AGENTS.md) for contributor/agent rules.
