import { describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  catalogTexturePaths,
  defaultClockRange,
  dumpPngPath,
  evaluateAddClockMs,
  evaluateAddReceipt,
  evaluateAddSuite,
  evaluateClockCommit,
  formatDuration,
  insertPubMod,
  insertScene,
  MOD_ADD_BUDGET_MS,
  MOD_ADD_FREEZE_BUDGET_MS,
  MOD_BUDGET_MS,
  modNames,
  packModScriptPath,
  parseModArgs,
  parseModStarted,
  parsePreviewLines,
  parseReflogPushes,
  scaffoldMod,
  textureFiles,
} from "./mod.ts";

describe("openark mod", () => {
  test("reads every preview line, including the one libtest glues to its test name", () => {
    const out = [
      "running 1 test",
      "test preview::scenes::tests::render_scenes ... PREVIEW wheel-commands C:\\a b\\wheel-commands.png ms=210 textures=46/60 text=system-ttf",
      "PREVIEW widgets C:\\a b\\widgets.png ms=90 textures=46/60 text=none\r",
      "ok",
    ].join("\n");
    expect(parsePreviewLines(out)).toEqual([
      { scene: "wheel-commands", png: "C:\\a b\\wheel-commands.png", ms: 210, textures: "46/60", text: "system-ttf" },
      { scene: "widgets", png: "C:\\a b\\widgets.png", ms: 90, textures: "46/60", text: "none" },
    ]);
  });

  test("parses the scene filter apart from flag values", () => {
    expect(parseModArgs(["ui", "--out", "shots", "wheel", "--backdrop", "bg.png"])).toMatchObject({ sub: "ui", filter: "wheel", out: "shots", backdrop: "bg.png", crate: "ark-ui" });
    expect(parseModArgs(["check", "summon", "--crate", "livemods"])).toMatchObject({ sub: "check", filter: "summon", crate: "livemods", api: false });
    expect(parseModArgs(["check", "--api"])).toMatchObject({ sub: "check", filter: "", api: true });
    expect(parseModArgs(["perf", "--strict", "pings"])).toMatchObject({ sub: "perf", filter: "pings", strict: true, changed: false });
    expect(parseModArgs(["perf", "--changed", "--gpu-replay", "cap.xml"])).toMatchObject({ sub: "perf", changed: true, gpuReplay: "cap.xml" });
    expect(parseModArgs([]).sub).toBe("help");
    expect(() => parseModArgs(["check", "--crate", "payload"])).toThrow();
  });

  test("ui --dump takes a dump file, its PNG lands beside it unless --out names one", () => {
    expect(parseModArgs(["ui", "--dump", "runs/x/ui/wheel.json"])).toMatchObject({ sub: "ui", filter: "", dump: "runs/x/ui/wheel.json" });
    expect(parseModArgs(["ui", "--dump", "w.json", "--out", "w.png"])).toMatchObject({ dump: "w.json", out: "w.png", filter: "" });
    expect(() => parseModArgs(["ui", "--dump"])).toThrow();
    expect(dumpPngPath("C:\\r\\ui\\wheel.json")).toBe("C:\\r\\ui\\wheel.png");
    expect(dumpPngPath("/r/ui/phone.JSON")).toBe("/r/ui/phone.png");
    expect(dumpPngPath("/r/ui/phone.json", "/tmp/p.png")).toBe("/tmp/p.png");
  });

  test("maps catalog texture paths to their uasset and preview PNG names", () => {
    const src = `Self::A => "/Game/PrimalEarth/UI/Textures/BaseBorderNormal.BaseBorderNormal",\n Self::B => "/Game/PrimalEarth/UI/Textures/BaseBorderNormal.BaseBorderNormal", "not/a/path"`;
    expect(catalogTexturePaths(src)).toEqual(["/Game/PrimalEarth/UI/Textures/BaseBorderNormal.BaseBorderNormal"]);
    expect(textureFiles("/Game/PrimalEarth/UI/Inventory/Textures/FullBgAnim/Big_Background.Big_Background")).toEqual({
      rel: "PrimalEarth/UI/Inventory/Textures/FullBgAnim/Big_Background.uasset",
      png: "Big_Background.png",
    });
  });

  test("parses new and clock subcommands and validates flags", () => {
    expect(parseModArgs(["new", "loot-badge", "--kind", "ui", "--at", "2026-12-21T20:00:00Z"])).toMatchObject({
      sub: "new",
      filter: "loot-badge",
      kind: "ui",
      at: "2026-12-21T20:00:00Z",
    });
    expect(parseModArgs(["new", "ping_ping", "--kind", "server"])).toMatchObject({ sub: "new", filter: "ping_ping", kind: "server" });
    expect(() => parseModArgs(["new", "--kind", "ui"])).toThrow();
    expect(() => parseModArgs(["new", "foo"])).toThrow();
    expect(() => parseModArgs(["new", "foo", "--kind", "cooked"])).toThrow();
    expect(() => parseModArgs(["new", "foo", "--kind", "ui", "--at", "not-a-date"])).toThrow();
    expect(parseModArgs(["clock"])).toMatchObject({ sub: "clock", filter: "", landed: undefined });
    expect(parseModArgs(["clock", "abc123", "--landed", "now"])).toMatchObject({ sub: "clock", filter: "abc123", landed: "now" });
    expect(() => parseModArgs(["clock", "abc123", "--landed", "nope"])).toThrow();
  });

  test("derives safe Rust and scene names and rejects invalid or reserved ones", () => {
    expect(modNames("loot-badge")).toEqual({ raw: "loot-badge", snake: "loot_badge", scene: "loot-badge", title: "Loot Badge" });
    expect(modNames("fps_pill")).toEqual({ raw: "fps_pill", snake: "fps_pill", scene: "fps-pill", title: "Fps Pill" });
    for (const bad of ["", "a", "BadCase", "1mod", "a/b", "mod", "match", "bad--name", "-lead", "trail_"]) {
      expect(() => modNames(bad)).toThrow();
    }
  });

  test("inserts pub mod alphabetically without splitting cfg attributes, preserving CRLF", () => {
    const src = 'pub mod color;\r\n#[cfg(feature = "preview")]\r\npub mod preview;\r\npub mod widgets;\r\n';
    expect(insertPubMod(src, "alpha")).toBe('pub mod alpha;\r\npub mod color;\r\n#[cfg(feature = "preview")]\r\npub mod preview;\r\npub mod widgets;\r\n');
    expect(insertPubMod(src, "loot")).toBe('pub mod color;\r\npub mod loot;\r\n#[cfg(feature = "preview")]\r\npub mod preview;\r\npub mod widgets;\r\n');
    expect(insertPubMod(src, "zebra")).toBe('pub mod color;\r\n#[cfg(feature = "preview")]\r\npub mod preview;\r\npub mod widgets;\r\npub mod zebra;\r\n');
    expect(() => insertPubMod(src, "color")).toThrow();
  });

  test("inserts a preview scene and builder before #[cfg(test)]", () => {
    const src = [
      "pub const SCENES: &[Scene] = &[",
      '    Scene { name: "widgets", about: "w", w: 1280.0, h: 720.0, build: widgets },',
      "];",
      "",
      "fn widgets(_list: &mut DrawList) {}",
      "",
      "#[cfg(test)]",
      "mod tests {}",
      "",
    ].join("\n");
    const out = insertScene(src, modNames("loot-badge"));
    expect(out).toContain('Scene { name: "loot-badge", about: "Loot Badge preview", w: 1280.0, h: 720.0, build: loot_badge },');
    expect(out).toContain("fn loot_badge(list: &mut DrawList)");
    expect(out.indexOf("fn loot_badge")).toBeLessThan(out.indexOf("#[cfg(test)]"));
    expect(() => insertScene(out, modNames("loot-badge"))).toThrow();
  });

  test("scaffolds ui and server mods and stamps Mod-started", () => {
    const tmp = mkdtempSync(path.join(tmpdir(), "openark-mod-new-"));
    try {
      const uiDir = path.join(tmp, "ark-render/crates/ark-ui/src");
      const srvDir = path.join(tmp, "ark-render/crates/livemods/src");
      mkdirSync(path.join(uiDir, "preview"), { recursive: true });
      mkdirSync(srvDir, { recursive: true });
      writeFileSync(path.join(uiDir, "lib.rs"), "pub mod color;\npub mod widgets;\n");
      writeFileSync(path.join(uiDir, "preview/scenes.rs"), "pub const SCENES: &[Scene] = &[\n];\n\n#[cfg(test)]\nmod tests {}\n");
      writeFileSync(path.join(srvDir, "lib.rs"), "pub mod atlas;\npub mod stacking;\n");

      const ui = scaffoldMod(tmp, "fps-pill", "ui", "2026-12-21T20:00:00Z");
      expect(ui.trailer).toBe("Mod-started: 2026-12-21T20:00:00Z");
      expect(ui.scene).toBe("fps-pill");
      expect(readFileSync(path.join(uiDir, "fps_pill.rs"), "utf8")).toContain("pub fn draw(");
      expect(readFileSync(path.join(uiDir, "lib.rs"), "utf8")).toContain("pub mod fps_pill;");
      expect(readFileSync(path.join(uiDir, "preview/scenes.rs"), "utf8")).toContain('name: "fps-pill"');
      expect(JSON.parse(readFileSync(path.join(tmp, "target/mod-started.json"), "utf8")).trailer).toBe("Mod-started: 2026-12-21T20:00:00Z");

      const srv = scaffoldMod(tmp, "camp-buff", "server", "2026-12-21T20:01:00Z");
      expect(srv.scene).toBeNull();
      expect(readFileSync(path.join(srvDir, "camp_buff/mod.rs"), "utf8")).toContain("pub fn should_apply");
      expect(readFileSync(path.join(srvDir, "camp_buff/live.rs"), "utf8")).toContain("pub fn tick");
      expect(readFileSync(path.join(srvDir, "lib.rs"), "utf8")).toContain("pub mod camp_buff;");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("parses Mod-started trailers and origin/main push reflog entries", () => {
    expect(parseModStarted("title\n\nMod-started: 2026-12-21T19:00:00Z\n")).toBe("2026-12-21T19:00:00Z");
    expect(parseModStarted("no trailer here")).toBeNull();
    const reflog = [
      "5c65b1a7 refs/remotes/origin/main@{2026-12-21T18:15:33-05:00}: update by push",
      "ff4bf647 refs/remotes/origin/main@{2026-12-21T17:10:00-05:00}: fetch: fast-forward",
      "085dfa2e refs/remotes/origin/main@{2026-12-21T17:06:31-05:00}: update by push",
    ].join("\n");
    const pushes = parseReflogPushes(reflog);
    expect(pushes.map((p) => p.sha)).toEqual(["085dfa2e", "5c65b1a7"]);
    expect(defaultClockRange(pushes, () => true)).toEqual({ range: "085dfa2e..5c65b1a7", landedAt: "2026-12-21T18:15:33-05:00" });
    expect(defaultClockRange(pushes, () => false)).toEqual({ range: "5c65b1a7", landedAt: "2026-12-21T18:15:33-05:00" });
    expect(defaultClockRange([], () => true)).toBeNull();
  });

  test("mod clock enforces the 2-minute budget and skips commits without a trailer", () => {
    expect(MOD_BUDGET_MS).toBe(2 * 60_000);
    const base = Date.parse("2026-12-21T20:00:00Z");
    const iso = (offsetMs: number) => new Date(base + offsetMs).toISOString();
    expect(evaluateClockCommit({ sha: "11111111", subject: "docs", body: "plain" }, iso(0))).toBeNull();
    const fast = evaluateClockCommit({ sha: "22222222", subject: "fast mod", body: `Mod-started: ${iso(0)}` }, iso(96_000));
    expect(fast).toMatchObject({ ok: true, elapsedMs: 96_000 });
    const exact = evaluateClockCommit({ sha: "33333333", subject: "exact", body: `Mod-started: ${iso(0)}` }, iso(MOD_BUDGET_MS));
    expect(exact?.ok).toBe(true);
    const over = evaluateClockCommit({ sha: "44444444", subject: "slow", body: `Mod-started: ${iso(0)}` }, iso(MOD_BUDGET_MS + 1000));
    expect(over?.ok).toBe(false);
    expect(over?.reason).toContain("over 2m budget by 0:01");
    const three = evaluateClockCommit({ sha: "55555555", subject: "three", body: `Mod-started: ${iso(0)}` }, iso(3 * 60_000));
    expect(three?.ok).toBe(false);
    expect(formatDuration(three!.elapsedMs)).toBe("3:00");
    const bad = evaluateClockCommit({ sha: "66666666", subject: "bad", body: "Mod-started: bogus" }, iso(0));
    expect(bad?.ok).toBe(false);
    const future = evaluateClockCommit({ sha: "77777777", subject: "future", body: `Mod-started: ${iso(5 * 60_000)}` }, iso(0));
    expect(future?.ok).toBe(false);
    const unlanded = evaluateClockCommit({ sha: "88888888", subject: "wip", body: `Mod-started: ${iso(0)}` }, null);
    expect(unlanded).toMatchObject({ ok: true, landed: "unlanded" });
  });

  test("mod add-clock enforces the 5-second total and 100 ms freeze budgets for durations and live-mods receipts", () => {
    expect(MOD_ADD_BUDGET_MS).toBe(5_000);
    expect(MOD_ADD_FREEZE_BUDGET_MS).toBe(100);
    expect(parseModArgs(["add-clock", "--ms", "420", "--freeze-ms", "47", "--label", "562231559"])).toMatchObject({ sub: "add-clock", ms: 420, freezeMs: 47, label: "562231559" });
    expect(parseModArgs(["add-clock", "--started", "2026-12-21T20:00:00Z", "--done", "now"])).toMatchObject({ sub: "add-clock", done: "now" });
    expect(parseModArgs(["add-clock", "--receipt", "live-mods.json"])).toMatchObject({ sub: "add-clock", receipt: "live-mods.json" });
    expect(() => parseModArgs(["add-clock"])).toThrow();
    expect(() => parseModArgs(["add-clock", "--ms", "nope"])).toThrow();
    expect(() => parseModArgs(["add-clock", "--freeze-ms", "nope"])).toThrow();

    expect(evaluateAddClockMs(420, "562231559").ok).toBe(true);
    expect(evaluateAddClockMs(420, "562231559", "ms", 47).ok).toBe(true);
    expect(evaluateAddClockMs(5_000, "exact", "ms", 100).ok).toBe(true);
    const slow = evaluateAddClockMs(6_200, "big-mod");
    expect(slow.ok).toBe(false);
    expect(slow.reason).toContain("over 5.00 s budget by 1.20 s");
    const frozen = evaluateAddClockMs(2_323, "splus", "ms", 2_256);
    expect(frozen.ok).toBe(false);
    expect(frozen.reason).toContain("freeze 2256 ms over 100 ms budget");
    const oldSplus = evaluateAddClockMs(20_620, "splus-old", "ms", 15_450);
    expect(oldSplus.ok).toBe(false);
    expect(oldSplus.reason).toContain("over 5.00 s budget");
    expect(oldSplus.reason).toContain("freeze 15450 ms over 100 ms budget");

    // Passing receipt: fast total and imperceptible freeze.
    expect(evaluateAddReceipt({ phase: "done", mods: ["562231559"], wanted: ["562231559"], freeze_ms: 47.2, max_freeze_ms: 47.2, add_total_ms: 121.5 }).ok).toBe(true);
    // Legacy receipt without max_freeze_ms falls back to freeze_ms for the freeze check.
    expect(evaluateAddReceipt({ phase: "done", mods: ["562231559"], wanted: ["562231559"], freeze_ms: 812.5 }).ok).toBe(false);
    expect(evaluateAddReceipt({ phase: "done", mods: ["731604991"], wanted: ["731604991"], freeze_ms: 15_450 }).ok).toBe(false);
    expect(evaluateAddReceipt({ phase: "done", mods: ["562231559"], wanted: ["562231559"], freeze_ms: 5_400 }).ok).toBe(false);
    expect(evaluateAddReceipt({ phase: "players downloading", mods: [], wanted: ["562231559"], freeze_ms: null }).ok).toBe(false);
    expect(evaluateAddReceipt({ phase: "done", mods: [], wanted: ["562231559"], freeze_ms: 200 }).ok).toBe(false);
    const t0 = "2026-12-22T00:00:00.000Z";
    const mtime_s = Math.floor((Date.parse(t0) + 1_250) / 1000);
    const mtime_ns = ((Date.parse(t0) + 1_250) % 1000) * 1e6;
    expect(evaluateAddReceipt({ phase: "done", mods: ["562231559"], wanted: ["562231559"], max_freeze_ms: 47, mtime_s, mtime_ns }, { started: t0 })).toMatchObject({ ok: true, elapsedMs: 1_250, freezeMs: 47 });
    expect(evaluateAddReceipt({ phase: "done", mods: ["562231559"], wanted: ["562231559"], max_freeze_ms: 47, mtime_s: mtime_s + 5, mtime_ns }, { started: t0 }).ok).toBe(false);
    expect(evaluateAddReceipt({ phase: "done", mods: ["562231559"], wanted: ["562231559"], max_freeze_ms: 250, mtime_s, mtime_ns }, { started: t0 }).ok).toBe(false);

    // Suite gate: fails on the WORST mod (never average), and requires usability.
    expect(evaluateAddSuite([]).ok).toBe(false);
    const allGood = evaluateAddSuite([
      { id: "1", label: "a", role: "dev", axis: "size", elapsedMs: 1200, freezeMs: 40, usable: true },
      { id: "2", label: "b", role: "holdout", axis: "creatures", elapsedMs: 4900, freezeMs: 95, usable: true },
    ]);
    expect(allGood.ok).toBe(true);
    expect(allGood.worstElapsed?.elapsedMs).toBe(4900);
    expect(allGood.worstFreeze?.freezeMs).toBe(95);
    const avgGoodOneBad = evaluateAddSuite([
      { id: "1", label: "fast", elapsedMs: 200, freezeMs: 20, usable: true },
      { id: "2", label: "fast2", elapsedMs: 200, freezeMs: 20, usable: true },
      { id: "3", label: "slow", elapsedMs: 6500, freezeMs: 40, usable: true },
    ]);
    expect(avgGoodOneBad.ok).toBe(false);
    expect(avgGoodOneBad.reason).toContain("worst time slow (3) 6.50 s > 5.00 s");
    const oneFrozen = evaluateAddSuite([
      { id: "1", label: "fast", elapsedMs: 200, freezeMs: 20, usable: true },
      { id: "2", label: "frozen", elapsedMs: 2100, freezeMs: 1500, usable: true },
    ]);
    expect(oneFrozen.ok).toBe(false);
    expect(oneFrozen.reason).toContain("worst freeze frozen (2) 1500 ms > 100 ms");
    const oneUnusable = evaluateAddSuite([
      { id: "1", label: "broken", elapsedMs: 200, freezeMs: 20, usable: false, usableDetail: "no PGD" },
    ]);
    expect(oneUnusable.ok).toBe(false);
    expect(oneUnusable.reason).toContain("unusable: broken (1)");
  });

  test("routes mod pack subcommands to ark-render/tools/mod/mod.ts without altering flags", () => {
    expect(parseModArgs(["pack", "build", "my-mod", "--json"])).toMatchObject({ sub: "pack", filter: "build", packArgs: ["build", "my-mod", "--json"] });
    expect(parseModArgs(["pack", "inspect", "foo.uasset"])).toMatchObject({ sub: "pack", filter: "inspect", packArgs: ["inspect", "foo.uasset"] });
    expect(parseModArgs(["pack"])).toMatchObject({ sub: "pack", filter: "", packArgs: [] });
    expect(readFileSync(packModScriptPath(path.resolve(import.meta.dir, "..")), "utf8")).toContain("buildBlueprintUasset");
  });

  test("tools/mod.ts does not embed lib.rs or scenes.rs suffixes that pull unrelated tests in door", () => {
    const src = readFileSync(path.join(import.meta.dir, "mod.ts"), "utf8");
    expect(src).not.toContain("preview/scenes.rs");
    expect(src).not.toContain("livemods/src/lib.rs");
    expect(src).not.toContain("ark-ui/src/lib.rs");
  });

  test("door.json runs mod clock after landing on pc and never as a blocking gate", () => {
    const spec = JSON.parse(readFileSync(path.join(import.meta.dir, "..", "door.json"), "utf8")) as Record<string, { run: string; on?: string }[]>;
    expect(spec.after!.filter((e) => e.on === "pc").map((e) => e.run)).toContain("bun tools/mod.ts clock");
    const blocking = [...spec.lint!, ...spec.typecheck!, ...(spec.tests ?? [])].map((e) => e.run).join("\n");
    expect(blocking).not.toMatch(/mod\.ts clock|mod clock/);
  });
});
