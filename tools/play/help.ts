// help.ts — the play suite's help: one listing of every verb with a real
// example (`openark help play`), plus per-verb usage for `--help`.

export const SUITE_HELP = `openark play suite — one front door to run ARK (Stage 71)

  launch client [--test] [--fps N|max] [--perf] [--tiny|--full] [--map <Map>]
      [--join <map|host:qport>] [--visible] [--res WxH] [--wait world|menu|none]
      [--fresh] [--timeout s] [--json]
      Agent game, in-world, no menus: --test = the accept rig on the hidden
      desktop joined to a VPS testmap (default --fps 30; --perf = --fps max at
      real resolution). Repeat launches reuse the running test game.
      e.g. openark launch client --test
           openark launch client --test --perf --timeout 1200

  launch server --test --map <Map> [--mods a,b] [--set k=v...] [--down] [--json]
      Isolated test server on the VPS (stage-<map>), ready and joinable;
      prints the join address. --down tears it down.
      e.g. openark launch server --test --map TheIsland --set TamingSpeedMultiplier=3

  play [<map>]                   Jon's own game: visible, uncapped, his install.
      Agents: do not use this unasked — use launch client --test.
      e.g. openark play            openark play Ragnarok

  ps [--json]                    Every ARK on this PC + every testmap: owner
      (jon|rig|bench), pid, install, map, phase, fps, cap, uptime, presence.
      e.g. openark ps

  stop [--test|--pid N|--testmap <name>] [--json]
      Stop the test game (default), one pid, or one testmap. Never Jon's
      game unless presence says may-close.
      e.g. openark stop --test

  doctor [--json]                Steam, Tiny, payload versions, mod cache, VPS,
      testmap, disk, rig copy, pipe — ok/fail per line with the exact fix.
      e.g. openark doctor

  game <verb...> [--jon] [--pid N]   Drive the test game (OpenARK.exe game
      passthrough). --jon targets Jon's game, read-only verbs only.
      e.g. openark game state      openark game screenshot shots/a.png
           openark game state --jon

Every verb: --json for machine output, a next step on every error, a non-zero
exit on failure, never an interactive prompt, never a stall at a menu.`;

export const LAUNCH_HELP = `openark launch — start ARK detached, then drive through the menus (Stage 71)

  launch client [--test] [--fps N|max] [--perf] [--tiny|--full] [--map <Map>]
      [--join <map|host:qport>] [--visible] [--res WxH] [--wait world|menu|none]
      [--fresh] [--timeout s] [--json]
      --test: the accept rig's own copy on the hidden desktop, joined to the
        stage-<map> testmap (brought up if down), spawned in-world with a
        screenshot. --fps defaults to 30; --perf is --fps max at real
        resolution. A repeat launch reuses the running test game.
      Without --test: Jon's installs; refuses while Jon's ARK is running.
      e.g. openark launch client --test
           openark launch client --test --map Ragnarok --fps 60
           openark launch client --join 147.135.6.166:27045 --wait world

  launch server --test --map <Map> [--mods a,b] [--set k=v...] [--down] [--json]
      e.g. openark launch server --test --map TheIsland
           openark launch server --map TheIsland --down`;

export const PLAY_HELP = `${SUITE_HELP}

play [<map>]: Jon's own launch only — visible, no fps cap, his install. The
warning is printed because an agent starting this fights Jon for Steam.`;

export const PS_HELP = `openark ps [--json]
Every ARK on this PC (owner jon|rig|bench, pid, install, map, phase, fps, cap,
uptime, presence) and every VPS testmap. e.g. openark ps`;

export const STOP_HELP = `openark stop [--test|--pid N|--testmap <name>] [--json]
Default stops the test (rig) game. A pid is refused when it is Jon's game and
presence does not say may-close. e.g. openark stop --test`;

export const DOCTOR_HELP = `openark doctor [--json]
Checks, one line each with the exact fix on failure: Steam, Tiny ready,
payload versions match, mod cache, VPS reachable, testmap up, disk free, rig
copy present, pipe answers. Exit 0 only when every line is ok.
e.g. openark doctor`;

export const GAME_HELP = `openark game <verb...> [--jon] [--pid N]
Passthrough to OpenARK.exe game against the test game by default; --jon
targets Jon's game with read-only verbs only (hello, state, ui, events,
status, crash, screenshot, browser, engrams, logs, wait, settings get).
e.g. openark game state
     openark game goto server:147.135.6.166:27045
     openark game state --jon`;

export const USAGES: Record<string, string> = {
  launch: "openark launch client [--test] [--fps N|max] [--perf] [--tiny|--full] [--map <Map>] [--join <map|host:qport>] [--visible] [--res WxH] [--wait world|menu|none] [--fresh] [--timeout s] [--json] | openark launch server --test --map <Map> [--mods a,b] [--set k=v...] [--down] [--json]",
  play: "openark play [<map>] [--json]",
  ps: "openark ps [--json]",
  stop: "openark stop [--test|--pid N|--testmap <name>] [--json]",
  doctor: "openark doctor [--json]",
  game: "openark game <verb...> [--jon] [--pid N]",
};
