import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  SWAP_CAPABILITIES,
  WANTED_PATH,
  checkClientFeatureHealth,
  checkLineageGuard,
  computeDrift,
  extractGitShaFromNote,
  formatBrief,
  normalizeSettingValue,
  validateWantedPublicSafety,
  type LiveSnapshot,
  type WantedState,
} from "./live-truth.ts";

function baseWanted(): WantedState {
  return {
    schema_version: 1,
    maps: [
      { map: "TheIsland", title: "The Island", engine: "cpp", enabled: true },
      { map: "Ragnarok", title: "Ragnarok", engine: "cpp", enabled: true },
    ],
    mods: [
      { id: "731604991", name: "Structures Plus (S+)", source: "workshop", status: "active", replaced_by: null },
      { id: "761535755", name: "Ultra Stacks", source: "workshop", status: "active", replaced_by: null },
    ],
    features: {
      auto_engrams: { side: "server", mode: "level", include_tek: false, replaces_workshop_id: "1428596566" },
    },
    engram_hiding: { hide_vanilla_reusable_engrams: true, hide_vanilla_splus_engrams: true },
    settings: {
      "GameUserSettings.ini|ServerSettings|HarvestAmountMultiplier": "3.0",
      "GameUserSettings.ini|ServerSettings|serverPVE": "True",
    },
    compat: {
      arkmods_proto: 1,
      loader_abi: 1,
      min_client_payload_version: 1020,
      require_arkfix_hotswap: true,
      backward_compat_window: 1,
    },
    policy: {
      sweep_budget_s: 30,
      canary_watch_s: 4,
      post_sweep_watch_s: 300,
      allow_undeclared_workshop_mods: false,
      flag_replaced_workshop_mods: true,
      require_bin_sync: true,
    },
  };
}

function cleanLive(): LiveSnapshot {
  const mkMap = (map: string, title: string) => ({
    map,
    title,
    running: true,
    pid: 1001,
    arkfix: { sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", gen: 3, ok: true, hot_swap: true, swap_ms: 80 },
    livemods: { sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", gen: 5, ok: true },
    mounted_mods: ["731604991", "761535755"],
    cmdline_mods: ["731604991", "761535755"],
    players: map === "TheIsland" ? [{ name: "PlayerA", map, payload_version: 1022 }] : [],
    auto_engrams: { mode: "level", include_tek: false, workshop_mod_active: false, catalog_entries: 1188 },
    tick_hz: 115.2,
    p99_ms: 11.4,
  });
  return {
    captured_at: "2026-12-22T04:00:00.000Z",
    source: "simulated",
    capture_ms: 12,
    maps: [mkMap("TheIsland", "The Island"), mkMap("Ragnarok", "Ragnarok")],
    panel: {
      running: true,
      running_exe_sha256: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
      bin_sha256: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
      releases_current_sha: "abc1234",
      releases_current_sha256: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
      bin_arkfix_sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      bin_livemods_sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
      ini_active_mods_raw: "ActiveMods=731604991,761535755",
    },
    settings: {
      // Deliberate formatting variants ("3" vs "3.0", "true" vs "True") must produce ZERO false alarms!
      "GameUserSettings.ini|ServerSettings|HarvestAmountMultiplier": "3",
      "GameUserSettings.ini|ServerSettings|serverPVE": "true",
    },
    engram_hiding: { hide_vanilla_reusable_engrams: true, hide_vanilla_splus_engrams: true },
    client_feed: { version: 1022, sha256: "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd", note: "sweep" },
    client_reports: [{ machine: "PC1", player: "PlayerA", payload_version: 1022 }],
    local_clients: [
      { label: "tiny", running: true, active_version: 1022, active_sha256: "dddddddddddd", highest_version: 1022, stream_version: "v0.1.22", pending_version: null, note: "sweep" },
    ],
  };
}

describe("cluster/wanted.json public-safety & schema", () => {
  test("repo cluster/wanted.json has zero secrets, IPs, domains, emails, or SteamIDs", () => {
    const raw = readFileSync(WANTED_PATH, "utf8");
    expect(validateWantedPublicSafety(raw)).toEqual([]);
    const parsed = JSON.parse(raw) as WantedState;
    expect(parsed.schema_version).toBe(1);
    expect(parsed.maps.length).toBe(6);
    expect(parsed.mods.length).toBeGreaterThanOrEqual(8);
    expect(parsed.policy.sweep_budget_s).toBe(30);
  });

  test("public-safety scanner catches planted leaks", () => {
    expect(validateWantedPublicSafety('{"host":"192.168.1.1"}').length).toBeGreaterThan(0);
    expect(validateWantedPublicSafety('{"email":"a@b.com"}').length).toBeGreaterThan(0);
    expect(validateWantedPublicSafety('{"id":"76561198090749127"}').length).toBeGreaterThan(0);
    expect(validateWantedPublicSafety('{"url":"gameservers.noisemakerjon.com"}').length).toBeGreaterThan(0);
    expect(validateWantedPublicSafety('{"owner_password":"x"}').length).toBeGreaterThan(0);
  });
});

describe("live-truth drift detector — zero false alarms & planted drifts", () => {
  test("clean live state with equivalent setting formatting produces zero drifts", () => {
    expect(normalizeSettingValue("3.0")).toBe(normalizeSettingValue("3"));
    expect(normalizeSettingValue("True")).toBe(normalizeSettingValue("true"));
    expect(computeDrift(baseWanted(), cleanLive())).toEqual([]);
  });

  test("planted #1: unnoticed Workshop mod (e.g. Auto Engrams 1428596566) is flagged as error immediately", () => {
    const live = cleanLive();
    live.maps[0]!.mounted_mods.push("1428596566");
    const d = computeDrift(baseWanted(), live);
    expect(d.some((x) => x.kind === "unwanted_workshop_mod" && x.severity === "error" && x.actual === "1428596566")).toBe(true);
  });

  test("planted #2: Workshop mod marked replacing while OpenARK replacement is on is flagged as error", () => {
    const w = baseWanted();
    w.mods.push({ id: "1428596566", name: "Auto Engrams!", source: "workshop", status: "replacing", replaced_by: "openark:auto_engrams" });
    const live = cleanLive();
    live.maps[0]!.mounted_mods.push("1428596566");
    const d = computeDrift(w, live);
    expect(d.some((x) => x.kind === "replaced_workshop_mod" && x.severity === "error")).toBe(true);
  });

  test("planted #3: missing declared mod on one map is flagged", () => {
    const live = cleanLive();
    live.maps[1]!.mounted_mods = ["731604991"];
    const d = computeDrift(baseWanted(), live);
    expect(d.some((x) => x.kind === "missing_mod" && x.scope === "Ragnarok" && x.wanted === "761535755")).toBe(true);
  });

  test("planted #4: setting value mismatch is flagged", () => {
    const live = cleanLive();
    live.settings["GameUserSettings.ini|ServerSettings|HarvestAmountMultiplier"] = "10.0";
    const d = computeDrift(baseWanted(), live);
    expect(d.some((x) => x.kind === "setting_drift" && x.severity === "error" && x.actual === "10.0")).toBe(true);
  });

  test("planted #5: auto_engrams feature mode drift is flagged", () => {
    const live = cleanLive();
    live.maps[0]!.auto_engrams!.mode = "off";
    const d = computeDrift(baseWanted(), live);
    expect(d.some((x) => x.kind === "feature_mode_drift" && x.scope === "TheIsland" && x.actual === "off")).toBe(true);
  });

  test("planted #6: map-to-map build skew is flagged as error", () => {
    const live = cleanLive();
    live.maps[1]!.livemods.sha256 = "9999999999999999999999999999999999999999999999999999999999999999";
    const d = computeDrift(baseWanted(), live);
    expect(d.some((x) => x.kind === "map_build_skew" && x.severity === "error")).toBe(true);
  });

  test("planted #7: /srv/ark/bin/*.so lagging behind running maps is flagged", () => {
    const live = cleanLive();
    live.panel.bin_livemods_sha256 = "1111111111111111111111111111111111111111111111111111111111111111";
    const d = computeDrift(baseWanted(), live);
    expect(d.some((x) => x.kind === "bin_build_drift" && x.scope === "/srv/ark/bin")).toBe(true);
  });

  test("planted #8: /srv/ark/releases/current.json disagreeing with running panel exe is flagged", () => {
    const live = cleanLive();
    live.panel.releases_current_sha256 = "2222222222222222222222222222222222222222222222222222222222222222";
    const d = computeDrift(baseWanted(), live);
    expect(d.some((x) => x.kind === "panel_metadata_drift" && x.scope === "panel")).toBe(true);
  });

  test("planted #9: connected client behind or ahead of server feed is flagged", () => {
    const liveBehind = cleanLive();
    liveBehind.maps[0]!.players[0]!.payload_version = 1020;
    expect(computeDrift(baseWanted(), liveBehind).some((x) => x.kind === "client_behind_feed")).toBe(true);

    const liveAhead = cleanLive();
    liveAhead.maps[0]!.players[0]!.payload_version = 1025;
    expect(computeDrift(baseWanted(), liveAhead).some((x) => x.kind === "client_ahead_of_feed")).toBe(true);
  });

  test("planted #10: closed client behind feed shows as pending next launch (not done)", () => {
    const live = cleanLive();
    live.local_clients[0]!.running = false;
    live.local_clients[0]!.active_version = 1020;
    const d = computeDrift(baseWanted(), live);
    expect(d.some((x) => x.kind === "client_pending_launch" && x.summary.includes("pending next launch"))).toBe(true);
  });

  // Held-out drift scenarios (set aside from design assumptions)
  test("holdout #1: corrupt GameUserSettings.ini ActiveMods=True is flagged", () => {
    const live = cleanLive();
    live.panel.ini_active_mods_raw = "ActiveMods=True";
    expect(computeDrift(baseWanted(), live).some((x) => x.kind === "ini_corruption")).toBe(true);
  });

  test("holdout #2: map offline & undeclared extra map & crash breaker are all flagged", () => {
    const live = cleanLive();
    live.maps[1]!.running = false;
    live.maps[0]!.crash_breaker = true;
    live.maps.push({ ...live.maps[0]!, map: "ScorchedEarth_P", title: "Scorched Earth", running: true, crash_breaker: false });
    const d = computeDrift(baseWanted(), live);
    expect(d.some((x) => x.kind === "map_offline" && x.scope === "Ragnarok")).toBe(true);
    expect(d.some((x) => x.kind === "undeclared_map" && x.scope === "ScorchedEarth_P")).toBe(true);
    expect(d.some((x) => x.kind === "rollback_or_breaker" && x.scope === "TheIsland")).toBe(true);
  });

  test("brief format is compact (<=14 lines) and names mods, features, builds, and drifts", () => {
    const brief = formatBrief(baseWanted(), cleanLive(), []);
    expect(brief.split("\n").length).toBeLessThanOrEqual(14);
    expect(brief).toContain("Structures Plus");
    expect(brief).toContain("auto_engrams=level");
    expect(brief).toContain("0 error(s), 0 warn(s)");
  });

  test("live-swap capability matrix ranks non-live gaps first", () => {
    expect(SWAP_CAPABILITIES[0]!.live_swap).toBe("no");
    expect(SWAP_CAPABILITIES.some((g) => g.kind.includes("d3d11.dll"))).toBe(true);
    expect(SWAP_CAPABILITIES.some((g) => g.kind.includes("OpenARK.exe"))).toBe(true);
  });

  test("regression (Dec 22 ask 99 incident): stale-base build cannot silently clobber newer live commits (asks 31 & 94)", () => {
    // History: base -> ask31 -> ask94 (live). Ask 99 branched from base without ask31/ask94.
    const ancestors = new Map<string, Set<string>>([
      ["ask31_bca487c7", new Set(["base_00000001"])],
      ["ask94_a633afe3", new Set(["base_00000001", "ask31_bca487c7"])],
      ["ask99_stale_01", new Set(["base_00000001"])],
      ["ask99_rebased", new Set(["base_00000001", "ask31_bca487c7", "ask94_a633afe3"])],
    ]);
    const isAnc = (a: string, d: string) => a === d || (ancestors.get(d)?.has(a) ?? false);

    // Stale ask 99 over live ask 94 MUST be refused!
    const refused = checkLineageGuard({
      target: "server:livemods",
      liveSha: "ask94_a633afe3",
      candidateSha: "ask99_stale_01",
      isAncestor: isAnc,
    });
    expect(refused.ok).toBe(false);
    expect(refused.reason).toContain("REFUSED");
    expect(refused.reason).toContain("does NOT contain live");

    // Rebased ask 99 containing ask 31 & ask 94 is allowed.
    const ok = checkLineageGuard({
      target: "server:livemods",
      liveSha: "ask94_a633afe3",
      candidateSha: "ask99_rebased",
      isAncestor: isAnc,
    });
    expect(ok.ok).toBe(true);

    // Explicit rollback bypasses the guard intentionally.
    const rollback = checkLineageGuard({
      target: "server:livemods",
      liveSha: "ask94_a633afe3",
      candidateSha: "ask31_bca487c7",
      isAncestor: isAnc,
      allowRollback: true,
    });
    expect(rollback.ok).toBe(true);
    expect(extractGitShaFromNote("ask94:a633afe34")).toBe("a633afe34");
    expect(extractGitShaFromNote("land a7dc7f33a6")).toBe("a7dc7f33a6");
  });

  test("regression (Dec 22 ask 99 dino pings lost): client feature health guard flags missing feature or dropped hook count", () => {
    const lostPings = checkClientFeatureHealth({
      requiredFeatures: ["pings", "wheel", "phone", "hud"],
      activeFeatures: ["wheel", "phone", "hud"],
      prevHookCount: 42,
      nextHookCount: 42,
    });
    expect(lostPings.ok).toBe(false);
    expect(lostPings.failures.some((f) => f.includes("pings"))).toBe(true);

    const droppedHooks = checkClientFeatureHealth({
      requiredFeatures: ["pings", "wheel"],
      activeFeatures: ["pings", "wheel"],
      prevHookCount: 42,
      nextHookCount: 40,
    });
    expect(droppedHooks.ok).toBe(false);
    expect(droppedHooks.failures.some((f) => f.includes("42 to 40"))).toBe(true);

    const healthy = checkClientFeatureHealth({
      requiredFeatures: ["pings", "wheel", "phone", "hud"],
      activeFeatures: ["pings", "wheel", "phone", "hud"],
      prevHookCount: 42,
      nextHookCount: 43,
    });
    expect(healthy.ok).toBe(true);
  });
});
