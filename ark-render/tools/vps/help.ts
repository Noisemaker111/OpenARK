// `openark vps` / `vps.ts help [verb]`: every verb with what it does, its flags and one example.
// Agents ran vps blind and fell back to raw ssh; this table is the one place a verb is described.
// vps/help.test.ts fails when a `case "<verb>":` in vps.ts has no row here (or a row has no case).

import { SH_USAGE_TAIL } from "./build.ts";

export interface VpsVerb {
  verb: string;
  group: "look" | "build" | "ship" | "servers" | "stream" | "shell";
  args: string;
  what: string;
  example: string;
}

export const VPS_VERBS: VpsVerb[] = [
  // look
  { verb: "info", group: "look", args: "[--json] [--offline]", what: "host, mux, pdbscan, maps and versions in one snapshot", example: "openark vps info --json" },
  { verb: "context", group: "look", args: "<words...>", what: "short brief of the server code matching the words", example: "openark vps context livemods reload" },
  { verb: "gate", group: "look", args: "[status|log|unblock|reset-breaker]", what: "staging gate state and its log (ark gate)", example: "openark vps gate status" },
  { verb: "wait", group: "look", args: "<map-or-testmap> <ready|stopped|players>", what: "block until a map reaches that state (event wait, no polling)", example: "openark vps wait TheIsland ready" },
  { verb: "events", group: "look", args: "<map-or-testmap> [--since 1h] [--until <time>] [--kind tame,kill,hit,death,...] [--player <name>] [--dino <id1:id2|text>] [--limit N] [--json]", what: "what happened on a map, UTC: analytics (tame/kill/death/join...), arrow hits, wild dino removals in one list", example: "openark vps events TheIsland --since 1h --kind tame" },
  { verb: "dino", group: "look", args: "<map-or-testmap> <id1:id2|name|class> [--since 7d] [--saves current|all|none] [--json]", what: "one dino's story: its tame/kill/hit/removal rows plus whether each world save still has it (arksave)", example: "openark vps dino TheIsland 268099852:436659655" },
  // build
  { verb: "build", group: "build", args: "[<crate|ark-payload|dll|all>] [--fast|--release|--shrink] [--payload-only] [--no-download] [--workspace <dir>] [--install-to <path|dir/>] [--testmap <name>] [--test]", what: "cargo build on the host from this checkout (delta-synced); any ark-render crate by package or folder name (panel = ark-panel) and the repo-root crates (ark-package, ark-save, arkpdb); prints rebuilt crates or 'up to date'; arkfix|livemods --testmap <n> = testmap swap", example: "openark vps build ark-package" },
  { verb: "check", group: "build", args: "[<crate|dll>...] [--workspace <dir>] [--release] [--no-tests]", what: "cargo check (+ test build) on the host", example: "openark vps check livemods" },
  { verb: "test", group: "build", args: "[<crate|dll>...] [--workspace <dir>] [--release] [--win] [-- [--lib|--test <t>|--features <f>] <name filter> [--nocapture]]", what: "cargo test on the host, summary only; after --, cargo's target/feature flags go to cargo and the rest (a name filter) to the test binary; a filtered run lists the tests it ran", example: "openark vps test livemods -- --lib witness" },
  { verb: "sync", group: "build", args: "[<crate|dll|all>...] [--workspace <dir>]", what: "delta-sync crate sources to this worktree's host workspace, no cargo", example: "openark vps sync arkfix" },
  { verb: "put", group: "build", args: "<local-file> <remote-path|remote-dir/> [--mode 755] [--force]", what: "upload one file to the host: atomic rename, sha256 checked on the host; refuses /srv/ark/bin and live map folders without --force", example: "openark vps put target/probe.py /srv/ark/testmaps/s99/" },
  { verb: "pull", group: "build", args: "[--dll] [--workspace <dir>] <remote-path> <local-path>", what: "binary-safe download from the host", example: "openark vps pull /srv/ark/server/ShooterGame/Saved/Logs/ShooterGame.log target/island.log" },
  { verb: "prune", group: "build", args: "[--hours <N>] [--all] [--dry-run]", what: "delete stale /srv/ark/dev-build-wt-* workspaces", example: "openark vps prune --hours 48 --dry-run" },
  { verb: "web", group: "build", args: "<check|build|dev|install>", what: "panel web frontend runner (worktree-safe node_modules)", example: "openark vps web check" },
  // ship
  { verb: "live", group: "ship", args: "[--maps <m1,m2>|all] [--libs <host dir>] [--stage-map <Map>] [--dry-run] | handover <map|testmap> [--wait-players <secs>] [--test] [--build-only]", what: "this checkout's arkfix + livemods: build, gate, then hot swap or seamless handover; players stay on", example: "openark vps live --maps TheIsland --dry-run" },
  { verb: "ship", group: "ship", args: "[--dry-run [--offline]] [--skip-client] [--with-client] [--client-mode <swarm|warm|none>] [--keep-warm] [--maps <list>|all] [--stage-map <Map>] [--note \"...\"] | rollback [--to <sha>] [--from <sha>] [--dry-run]", what: "atomic ark release: build, sign, stage, canary, cluster cutover (rollback undoes it)", example: "openark vps ship --dry-run --offline" },
  { verb: "release", group: "ship", args: "<prepare|start|execute|status|watch|rollback> [args...]", what: "the host's ark release steps one at a time (ship runs them all)", example: "openark vps release status" },
  { verb: "promote", group: "ship", args: "<livemods|arkfix|mod|spawns> <artifact> | all [args...]", what: "promote a staged artifact to the live maps (ark promote)", example: "openark vps promote all" },
  { verb: "rollback", group: "ship", args: "<web|map>", what: "roll the panel web or a map back to the previous artifact", example: "openark vps rollback web" },
  { verb: "deploy", group: "ship", args: "[--dry-run]", what: "push committed HEAD to the host repo (clean tree + Users-see check first)", example: "openark vps deploy --dry-run" },
  { verb: "staging", group: "ship", args: "<up|status|refresh> [--map <Map>] [--json]", what: "the staging server the gate tests on", example: "openark vps staging status --json" },
  { verb: "stage", group: "ship", args: "<kind> <artifact> [<kind> <artifact>...] | all --map <Map> [--testmap <name>] [--no-client] [--pc-client] [--client-extra \"<switches>\"]", what: "stage artifacts on a testmap and run the client check", example: "openark vps stage all --map TheIsland" },
  // servers
  { verb: "testmap", group: "servers", args: "<up|status|swap|logs|restart|remask|fleet|renew|give|snapshot|reclaim|down|list> <name> [args...]  (openark vps testmap --help)", what: "leased isolated test servers (own save, ports, 2h TTL): up [--from-save <Map>] [--sim] [--livemods-from-checkout] [--no-livemods]; status (join line, password, tick Hz, libs vs live); swap <n> arkfix|livemods (build, install, print the hot swap); remask <n> <hex>; renew; give; snapshot --out; reclaim", example: "openark vps testmap swap bench1 livemods" },
  { verb: "logs", group: "look", args: "<map|testmap|panel> [-n 200] [--since '10 min ago'] [--grep <re>] [--standby] [--game-log] [--until <re> [--timeout 300]]", what: "journal of a live map (system unit ark-map@<Map>), a testmap (user unit ark-test-<name>) or the panel, by name; --until waits for a line (event, no polling)", example: "openark vps logs TheIsland --grep 'handover ready' -n 50" },
  { verb: "run", group: "servers", args: "<map-or-testmap> <command...>", what: "run an admin command on a map and print its output (ark run)", example: "openark vps run TheIsland listplayers" },
  { verb: "warm", group: "servers", args: "<up|status|down> --map <Map> [--pc] [--testmap <name>] [--arkfix <so>] [--livemods <so>] [--extra \"<switches>\"]", what: "warm testmap plus a serving client, kept up between proofs", example: "openark vps warm status --map TheIsland" },
  { verb: "prove", group: "servers", args: "<livemods|arkfix|mod> [artifact-or-dir] --map <Map> [--testmap <name>] [--fast|--release] [--soak <secs>]", what: "end-to-end proof of one server artifact on a testmap", example: "openark vps prove livemods --map TheIsland --soak 60" },
  { verb: "bench-testmap", group: "servers", args: "--map <name> [--testmap <alias>] [--cpu] [--ram] [--perf] [--dwell <sec>] [--json] [--dry-run]", what: "RSS/PSS/swap/CPU/tick-rate bench on a testmap", example: "openark vps bench-testmap --map TheIsland --ram --dry-run" },
  { verb: "profile", group: "servers", args: "[--map TheIsland] [--sides stock,default|<hex>] [--empty 30] [--route 120] [--seed 1] [--keep] | show <run.json> | again <run.out> | live [--secs 20] [--hours 12]", what: "game-thread CPU by subsystem on the parity route, per arkfix mask (in-process sampler); live: running maps' user/kernel CPU, swap slot target, reclaim passes (read-only)", example: "openark vps profile live" },
  { verb: "coverage", group: "servers", args: "[--map TheIsland] [--empty 30] [--route 120] [--seed 1] [--keep] | show <run.json> | pdb <funcs.tsv>", what: "which exe functions boot and the parity route execute, by native-server module", example: "openark vps coverage --map TheIsland" },
  { verb: "testmap-udp", group: "servers", args: "<alias> [--inspect | <off|mmsg|uring-gso> <VPS-libarkfix.so>]", what: "switch or inspect a testmap's fast UDP mode", example: "openark vps testmap-udp bench1 --inspect" },
  { verb: "client", group: "servers", args: "list | stop [--slot N] | <script> [--map <Map>] [--testmap <name>] [--keep] [--no-build] [--extra \"<switches>\"] [--payload <signed-dir>] [--tiny-mods <ids>] [--live-add <ids>]", what: "run the off-PC Wine client against a map (script = tools/bench/<name>.txt; --payload runs a locally signed payload, publish-client-dll.ts --sign-local; --tiny-mods: the slot lacks those mods and downloads them itself, as Tiny; --live-add: adds mods to the testmap once the script waits on livemods_mounted)", example: "openark vps client quick --map TheIsland" },
  { verb: "panel", group: "servers", args: "[--dry-run]", what: "this checkout's ark + arkswarm into /srv/ark/bin; restarts only ark-panel, rolls back on a failed health check", example: "openark vps panel --dry-run" },
  { verb: "cpu-priority", group: "servers", args: "<status|apply|bench> [--json]", what: "live maps win the CPU over builds, test copies and other projects (cgroup weights)", example: "openark vps cpu-priority status --json" },
  { verb: "client-sync", group: "servers", args: "", what: "sync the Wine client's game files on the host", example: "openark vps client-sync" },
  // stream
  { verb: "stream-origin", group: "stream", args: "<plan|status|smoke|advertise> [--port 8792] [--json] [--dry-run]", what: "Tiny stream HTTP origin; advertise --url <https> | --off is dry-run unless --apply", example: "openark vps stream-origin status --json" },
  { verb: "stream-service", group: "stream", args: "<plan|install|status|uninstall|prove> [--port 18792] [--json] [--dry-run]", what: "loopback-only staging origin (synthetic fixture); install/uninstall need --apply", example: "openark vps stream-service status" },
  // shell (instead of raw ssh: same host, mux, cargo env and CRLF handling)
  { verb: "sh", group: "shell", args: "[\"<command>\" | --cmd \"<script>\"] [--dll] [--workspace <dir>] [-- <args...>]", what: "bash on the host with ARK_DIR + cargo env set; the command is positional or --cmd (piped stdin then becomes its input), else the script comes from stdin; Git Bash /srv and /tmp rewrites are undone. Host: watch-run and ark wait for waits (no inotifywait), python3", example: "openark vps sh \"uname -a\"" },
  { verb: "cmd", group: "shell", args: "<program> [args...] | \"<shell line>\"", what: "one program with args, no shell; a single argument with spaces, pipes or ; runs through bash", example: "openark vps cmd uptime" },
  { verb: "exec", group: "shell", args: "<script-file|-> [args...]", what: "run a local bash script file on the host (alias run-script); the path is relative to where you ran openark", example: "openark vps exec tools/bench/bench.sh" },
  { verb: "mux", group: "shell", args: "<start|status|stop>", what: "the persistent ssh connection every verb reuses", example: "openark vps mux status" },
];

/** Facts about the game host every worker re-learned by probing (rows A1, A34, A50, A96, A97, A105, D1). */
export const VPS_HOST_FACTS: string[] = [
  "The ark user has no sudo (password asked), perf is blocked (perf_event_paranoid=4) and tcpdump has no capabilities: profile with `openark vps profile` (in-process sampler), record packets in-process.",
  "Game traffic is Valve GameNetworkingSockets over AF_INET6: encrypted at the UDP layer; plaintext only in FSocketSteamOpenSource::SendTo/RecvFrom (ark-server-abi sockets.rs).",
  "A testmap stop ending in SIGABRT (core dump) is the stock ASE shutdown path, not a crash.",
  "The ASE dedicated server log (ShooterGame.log) is ~15 lines and says nothing useful; read the arkfix/livemods lines in the journal and the map's jsonl files (`openark vps events`).",
  "Per map: /srv/ark/maps/<Map>/{analytics/<day>.jsonl,hitreg.jsonl,witness.jsonl,server-diag.jsonl,telemetry/}; saves in /srv/ark/server/ShooterGame/Saved/SavedArks/<Map>*.ark; testmaps in /srv/ark/testmaps/<name>/. Host clock is UTC.",
  "Linux symbols, fields and hook bytes: `openark pdb server-linux sym|disasm|fields|prologue` (`openark pdb server` is the Windows build).",
];

/** Verbs dispatched in vps.ts that are not user verbs. */
export const VPS_HIDDEN_VERBS = new Set(["_mux-daemon", "run-script"]);

const GROUP_TITLE: Record<VpsVerb["group"], string> = {
  look: "Look",
  build: "Build and test on the host",
  ship: "Ship and roll back",
  servers: "Maps and test servers",
  stream: "Tiny stream origin",
  shell: "Shell on the host (use these, never raw ssh to the game host)",
};

/** Full help, or one verb's help when `verb` names one. */
export function vpsHelp(verb?: string): string {
  const one = verb ? VPS_VERBS.find((v) => v.verb === verb) : undefined;
  if (one) return `openark vps ${one.verb} ${one.args}\n  ${one.what}\n  e.g. ${one.example}${one.verb === "sh" ? `\n  ${SH_USAGE_TAIL}` : ""}`;
  const lines = ["openark vps <verb> [args]   (same as: cd ark-render && bun tools/vps.ts <verb>)", "openark vps help <verb>     one verb's flags and example", ""];
  for (const group of Object.keys(GROUP_TITLE) as VpsVerb["group"][]) {
    lines.push(`${GROUP_TITLE[group]}:`);
    for (const v of VPS_VERBS.filter((x) => x.group === group)) {
      lines.push(`  ${v.verb.padEnd(15)} ${v.what}`);
      lines.push(`  ${"".padEnd(15)} e.g. ${v.example}`);
    }
    lines.push("");
  }
  lines.push("Host facts (measured, so nobody probes them again):");
  for (const f of VPS_HOST_FACTS) lines.push(`  - ${f}`);
  lines.push("");
  lines.push("Flags per verb: openark vps help <verb>. Server owner actions over HTTPS (no ssh): openark server help.");
  return lines.join("\n");
}
