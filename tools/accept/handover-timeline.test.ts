import { describe, expect, test } from "bun:test";
import { clockCheck, diffCensus, parseCensus, parseClientTimeline, parseServerSummary, parseStandbyLines, roundOk, type ClockSample } from "./handover-timeline.ts";

// rig-2 on testmap rigauth, Dec 14 2026 13:39Z (lines trimmed).
const CLIENT = `[+ 669909ms] diag: HITCH #8 107ms (GT 94.0ms, RT 5.4ms, GPU 8.3ms)
[+ 683983ms] livemods: server handover; reconnecting to play.ark.noisemakerjon.com:7821
[+ 683983ms] arkjoin: received reconnect join -> play.ark.noisemakerjon.com:7821 (qport 27042, pw=10 chars)
[+ 685692ms] modsync: 147.135.6.166:27042 answered info=true owner=true rules=true after 6 sends (1.6 s)
[+ 685714ms] arkjoin: switching to 147.135.6.166:7821 (qport 27042)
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

  test("the world clock passes a handover at its rate and fails a jump", () => {
    // wd1, Dec 14 2026: 15.1 game s per s by day, handover between the pairs.
    const c = (day: number, day_time: number, network_time: number, wall_ms: number): ClockSample => ({ day, day_time, network_time, wall_ms });
    const before: [ClockSample, ClockSample] = [c(176, 34153.55, 808521.28, 0), c(176, 34308.28, 808531.52, 10_240)];
    const after: [ClockSample, ClockSample] = [c(176, 35414.8, 808604.3, 83_100), c(176, 35492.34, 808609.55, 88_230)];
    const ok = clockCheck(before, after);
    expect(ok.ok).toBe(true);
    expect(ok.jump_s).toBe(0);
    // Six game hours further on after the same wall time.
    const jumped = clockCheck(before, [c(176, 35414.8 + 21600, 808604.3, 83_100), c(176, 35492.34 + 21600, 808609.55, 88_230)]);
    expect(jumped.ok).toBe(false);
    expect(jumped.jump_s).toBeGreaterThan(20_000);
    // A new day counts on from the old one; a network clock that restarts fails too.
    expect(clockCheck([c(1, 86_000, 100, 0), c(1, 86_150, 110, 10_000)], [c(2, 800, 180, 80_000), c(2, 950, 190, 90_000)]).ok).toBe(true);
    expect(clockCheck(before, [c(176, 35414.8, 3.0, 83_100), c(176, 35492.34, 8.2, 88_230)]).ok).toBe(false);
    expect(roundOk({ server: { lost: "nothing lost" }, client: { hello_ms: 1 }, new_crashes: [], clock: jumped })).toBe(false);
    // The world stands still for the handover's save and swap (7 s here): allowed up to the pause.
    const paused: [ClockSample, ClockSample] = [c(176, 35414.8 - 105, 808604.3 - 7, 83_100), c(176, 35492.34 - 105, 808609.55 - 7, 88_230)];
    expect(clockCheck(before, paused).ok).toBe(false);
    expect(clockCheck(before, paused, 6.5).ok).toBe(true);
    expect(clockCheck(before, paused, 2).ok).toBe(false);
  });

  test("a census diff lists changed classes and which supply crates stayed", () => {
    const a = parseCensus("world-census v1 world_time=100.0 actors=6\nC\t3\tDodo_C\nC\t2\tSupplyCrate_Level03_C\nC\t1\tSupplyCrate_Level15_C\nS\tSupplyCrate_Level03_C\t0\t0\t0\nS\tSupplyCrate_Level03_C\t500\t0\t0\nS\tSupplyCrate_Level15_C\t9000\t0\t0\n");
    const b = parseCensus("world-census v1 world_time=110.0 actors=5\nC\t3\tDodo_C\nC\t2\tSupplyCrate_Level03_C\nS\tSupplyCrate_Level03_C\t40\t0\t0\nS\tSupplyCrate_Level03_C\t-7000\t0\t0\n");
    expect(a.world_time).toBe(100);
    const d = diffCensus(a, b);
    expect(d.classes).toEqual([["SupplyCrate_Level15_C", 1, 0]]);
    expect(d.crates_kept).toBe(1);
    expect(d.crates_lost.map((k) => k.at[0])).toEqual([500, 9000]);
    expect(d.crates_new.map((k) => k.at[0])).toEqual([-7000]);
  });

  test("named crates match by name: a crate the new server put elsewhere is moved, not lost and new", () => {
    const a = parseCensus("world-census v1 world_time=1.0 actors=2\nS\tSupplyCrate_Level15_C\t100\t0\t0\tSupplyCrate_Level15_C_3\t0\tVol_1\nS\tSupplyCrate_Level03_C\t0\t0\t0\tSupplyCrate_Level03_C_9\t1\tVol_2\nV\tVol_1\t1\t1\nV\tVol_2\t1\t2\n");
    const b = parseCensus("world-census v1 world_time=2.0 actors=2\nS\tSupplyCrate_Level15_C\t0\t0\t30811\tSupplyCrate_Level15_C_3\t0\t-\nS\tSupplyCrate_Level03_C\t10\t0\t0\tSupplyCrate_Level03_C_9\t1\tVol_2\nV\tVol_1\t0\t1\nV\tVol_2\t1\t2\n");
    expect(a.crates[1]).toEqual({ class: "SupplyCrate_Level03_C", at: [0, 0, 0], name: "SupplyCrate_Level03_C_9", unsaved: true, volume: "Vol_2" });
    const d = diffCensus(a, b);
    expect(d.crates_kept).toBe(1);
    expect(d.crates_moved.map((m) => m.after.at[2])).toEqual([30811]);
    expect([d.crates_lost.length, d.crates_new.length]).toEqual([0, 0]);
    expect(d.volume_fill).toEqual([2, 1]);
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
