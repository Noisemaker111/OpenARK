import { describe, expect, test } from "bun:test";
import { parseClientTimeline, parseServerSummary, parseStandbyLines, roundOk } from "./handover-timeline.ts";

// rig-2 on testmap rigauth, Dec 14 2026 13:39Z (lines trimmed).
const CLIENT = `[+ 669909ms] diag: HITCH #8 107ms (GT 94.0ms, RT 5.4ms, GPU 8.3ms)
[+ 683983ms] livemods: server handover; reconnecting to play.ark.noisemakerjon.com:7821
[+ 683983ms] arkjoin: received reconnect join -> play.ark.noisemakerjon.com:7821 (qport 27042, pw=10 chars)
[+ 685692ms] modsync: 203.0.113.166:27042 answered info=true owner=true rules=true after 6 sends (1.6 s)
[+ 685714ms] arkjoin: switching to 203.0.113.166:7821 (qport 27042)
[+ 688414ms] autojoin: signed Steam auth ticket (206 bytes) for server 90299632099356679
[+ 688470ms] modsync: ConvertIdToModInfo(1404697612) stock=false
[+ 688478ms] modsync: ConvertIdToModInfo(1967741708) stock=false
[+ 691678ms] diag: LOAD_PROFILE load_map:/Game/Maps/TheIslandSubMaps/TheIsland 2922ms samples=1223 suspended=50ms assets=129 | incl: x
[+ 691684ms] diag: HITCH #11 2932ms (GT 4.3ms, RT 0.3ms, GPU 210.8ms)
[+ 692923ms] livemods: told the server 'hello v1015 mods=1 dir=C:/x' via ServerGlobalCommand
[+ 702923ms] livemods: told the server 'hello v1015 mods=1 dir=C:/x' via ServerGlobalCommand`;

describe("handover timeline", () => {
  test("client stages count from the reconnect line and stop at the first hello", () => {
    expect(parseClientTimeline(CLIENT)).toEqual({
      a2s_ms: 1709,
      open_ms: 1731,
      ticket_ms: 4431,
      welcome_ms: 4487,
      load_map_ms: 2922,
      load_map_end_ms: 7695,
      load_map_start_ms: 4773,
      hello_ms: 8940,
      stall_after_load_ms: 1245,
    });
    expect(parseClientTimeline("[+ 1ms] nothing here")).toBeNull();
  });

  test("a kept world has no load_map; back in can come after hello", () => {
    // rig-2 on testmap kw91 with keep_world, Dec 14 2026 (lines trimmed).
    const kept = `[+ 305800ms] livemods: server handover; reconnecting to play.ark.noisemakerjon.com:7825
[+ 323960ms] modsync: ConvertIdToModInfo(1404697612) stock=false
[+ 324009ms] keep_world: handover reconnect to /Game/Maps/TheIslandSubMaps/TheIsland kept the world: 1 local player(s), 118/118 server actors destroyed, 1 placeholder controller(s) (1 at the old view), 4 ms
[+ 325230ms] livemods: told the server 'hello v1015 mods=1 dir=C:/x' via ServerGlobalCommand
[+ 327011ms] keep_world: back in 3002 ms after the reconnect (controller, pawn, HUD, GameState)`;
    expect(parseClientTimeline(kept)).toEqual({ welcome_ms: 18160, kept_world_ms: 18209, hello_ms: 19430, back_in_ms: 21211 });
  });

  test("a soak round passes only when the player is fully back, nothing lost, no new crash", () => {
    const server = { lost: "nothing lost" };
    const stock = { hello_ms: 8000 };
    const kept = { kept_world_ms: 18209, hello_ms: 19430, back_in_ms: 21211 };
    expect(roundOk({ server, client: stock, new_crashes: [] })).toBe(true);
    expect(roundOk({ server, client: kept, new_crashes: [] })).toBe(true);
    expect(roundOk({ server, client: { ...kept, back_in_ms: undefined }, new_crashes: [] })).toBe(false);
    expect(roundOk({ server: { lost: "rig: 2 items" }, client: stock, new_crashes: [] })).toBe(false);
    expect(roundOk({ server, client: stock, new_crashes: ["Dump1.dmp"] })).toBe(false);
    expect(roundOk({ server: null, client: stock, new_crashes: [] })).toBe(false);
  });

  test("server summary and standby lines become numbers", () => {
    const out = `[handover] testmap:rigauth: saved in 1429 ms (fork save, 62.1 ms game-thread pause)
[handover] testmap:rigauth (split, 1 player(s)): warm 71022 ms | pause 118 ms | save 1429 ms | delta 71 ms | swap 809 ms (delta load 809 ms) | rcon 2573 ms | steam id before the swap | out 4193 ms | back 1/1 in 3756 ms | nothing lost`;
    expect(parseServerSummary(out)).toEqual({
      mode: "split", warm_ms: 71022, pause_ms: 118, save_ms: 1429, delta_ms: 71, swap_ms: 809, rcon_ms: 2573, out_ms: 4193,
      players_back: 1, players: 1, back_ms: 3756, lost: "nothing lost", save_how: "fork save, 62.1 ms game-thread pause",
    });
    const journal = `arkfix: handover ready at first Tick (boot 71.0 s, owning_id=90299632099356679); waiting for go
arkfix: handover delta applied (/srv/x/delta.ark): load=805.1 ms, init=1.0 ms (slice=709, +0 spawned, warm_base=27708), sort=3.2 ms, ok=true, majflt=41210 minflt=9000
livemods: first pass 1612 ms (slowest, ms: build_rules 1500, wild_levels 60), majflt=812 minflt=40`;
    expect(parseStandbyLines(journal)).toEqual({
      delta_load_ms: 805.1, delta_majflt: 41210, first_pass_majflt: 812, livemods_first_pass_ms: 1612, livemods_slowest: "build_rules 1500, wild_levels 60", steam_id_before_swap: "yes",
    });
  });
});
