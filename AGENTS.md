# OpenARK

Jon's pure-Blood ARK: Survival Evolved stack: 1:1 native client (`blood-ark-client/`), public desktop app (`openark-blood-ui/` → `OpenARK.exe`), dedicated server and Blueprint AOT (`blood-ark-server/`, `blood-ark-bpvm/`), Mod Studio (`openark-blood-studio/`), and live production web panel (`blood/panel/`). `games/evolved/` (Rust server) is paused; `README.md` maps the rest.

- Start with `openark have <words>` (native Blood CLI) so you reuse existing tools and packages before building new ones.
- Decompile stock first with `openark pdb <client|server> src <Class::Method>` (<1s Ghidra output from `ShooterGame.exe` / `ShooterGameServer.exe`) and port the exact UE4 Slate, wire, and gameplay logic directly.
- The Blood edit loop is one test run on the Linux build host: `blood-t3 <pkg> -- test`. Use `blood-t3 <pkg> -- verify` (check, lint, scrubbed release tests) only for memory, FFI, or unsafe changes and releases.
- Never type a number you could read: `openark asset dump <file|/Game/path|Name> [--filter x] [--inherit]` prints every cooked value, socket and bone; unlisted values are the parent's (`--inherit`) or C++ defaults (`openark pdb`).
- Keep 1:1 parity by decoding real read-only cooked `.uasset`, `.umap`, and `.ark` files and executing real UE4 Slate/UMG/DXBC shaders and Kismet bytecode.
- Verify UI against capture-once references with `visual-hillclimb`; drive the desktop app with `OpenARK.exe --drive`.
- Server and wire work: record once, then replay offline. `replay.ts query <corpus> <regex>` first (instant: what the recorded session did and sent). Play a feature with real stock `ShooterGame.exe` once on `bun tools/accept/replay.ts record <corpus> <feature> --bin <server>`, then fix and re-check with `replay.ts run <corpus> <feature> --bin <server>` (no game; ~16 s to load the island plus ~4 s per recorded minute; `--bless` the build before your change and later runs list every channel that now sends the client something else). The live game never goes inside an edit-test loop.
- Start the rig game (`bun tools/accept/rig.ts drive`) only to capture a recording you do not have yet, or once at the end to confirm what the client is shown (a replay proves what the server decides and sends, not what the client draws). Play as a player, never by setting server state.
- Land on `main` via `door`, checkpointing every 20-30 minutes. Before landing, a server change gets `blood check`, one wire test and the stock layout fingerprints (re-pin one when you add a call), run side by side (check has its own `--db`; two builds cannot share a store); the whole server suite runs after landing (`door status` shows it).
- Never modify Jon's Steam install or touch the 6 live `ark-map@*` production servers without Jon's call.
