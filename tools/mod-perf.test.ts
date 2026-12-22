import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { runModPerf, stripCommentsAndStrings, stripTestCode } from "./mod-perf.ts";

// Verbatim structural excerpts from pre-fix git commits (`b5f89b1d` pings/wheel/hud/livemods and
// Ask 96's `86c23c91~1` mod_disable) so this test runs cleanly even on shallow CI/door checkouts.
const PRE_FIX_PINGS_CLIENT = `
pub fn draw_on_hud() {
    sync_live_creatures();
    let _ = hotbar_tranq_weapons();
    draw_render_pings_to_list();
    apply_custom_depth_outline();
}
fn sync_live_creatures() {
    let _ = get_all(dino_class);
}
fn hotbar_tranq_weapons() {
    for slot in 0..10 {
        let _ = read_fname(slot);
    }
}
fn draw_render_pings_to_list() {
    for p in 0..4 {
        draw_ping_arrow(p);
        draw_styled_text(p);
    }
}
fn apply_custom_depth_outline() {
    set_render_custom_depth(true);
}
pub fn tick_local() {
    resolve_middle_action();
    send("ping");
}
pub fn on_message() {}
pub fn wheel_blocked() {}
pub fn reload_key_vk() {}
`;

const PRE_FIX_HUD = `
fn draw_hud_hook() {
    crate::pings::draw_on_hud(&ctx);
    crate::wheel::draw_on_hud(&ctx);
}
`;

const PRE_FIX_WHEEL = `
pub fn draw_on_hud() {
    let _ = crate::pings::wheel_blocked(pc);
    let _ = crate::pings::ammo_wheel_blocked(pc);
    let _ = crate::pings::reload_key_vk(pc);
    let _ = resolve_middle_action();
    let _ = HoldEvent::Tap;
}
`;

const PRE_FIX_PINGS_SERVER = `
const CREATURE_UPDATE_INTERVAL_MS: u64 = 200;
pub fn tick() {
    let _ = CREATURE_UPDATE_INTERVAL_MS;
}
`;

const PRE_FIX_MOD_DISABLE = `
const STEADY_SUPPRESS_STRIDE: u32 = 60;
pub fn tick_pending_disables() {
    if suppression_sweep_due(1, 0, 0) {
        sweep_and_detach(fns);
    }
}
fn sweep_and_detach(fns: usize) {
    let arr = guobject_array;
    let num_chunks = 16;
    for ci in 0..(num_chunks as usize) {
        let chunk_len = 65_536;
        for ei in 0..chunk_len {
            let _ = (arr, ci, ei, fns);
        }
    }
}
`;

describe("mod-perf sanitizer", () => {
  test("strips comments and strings while preserving line count", () => {
    const src = [
      "// GetAllActorsOfClass in a comment",
      'let msg = "GUObjectArray std::fs::write";',
      "/* multi",
      "   line */",
      "pub fn ok() {}",
    ].join("\n");
    const clean = stripCommentsAndStrings(src);
    expect(clean.split("\n").length).toBe(src.split("\n").length);
    expect(clean).not.toContain("GetAllActorsOfClass");
    expect(clean).not.toContain("GUObjectArray");
    expect(clean).toContain("pub fn ok() {}");
  });

  test("strips cfg(test) modules so fixtures never trigger prod rules", () => {
    const src = [
      "pub fn draw_on_hud() {}",
      "#[cfg(test)]",
      "mod tests {",
      '    fn fake() { std::fs::write("a", "b"); }',
      "}",
    ].join("\n");
    const prod = stripTestCode(stripCommentsAndStrings(src));
    expect(prod).toContain("draw_on_hud");
    expect(prod).not.toContain("std::fs::write");
  });
});

describe("mod-perf historical and synthetic proofs", () => {
  test("fails pre-fix pings/wheel (b5f89b1d) and Ask 96 mod_disable (86c23c91~1), passes fixed worktree", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-mod-perf-hist-"));
    try {
      const cOld = path.join(dir, "client");
      const sOld = path.join(dir, "server");
      mkdirSync(path.join(cOld, "hud"), { recursive: true });
      mkdirSync(path.join(cOld, "wheel"), { recursive: true });
      mkdirSync(sOld, { recursive: true });
      writeFileSync(path.join(cOld, "pings.rs"), PRE_FIX_PINGS_CLIENT);
      writeFileSync(path.join(cOld, "hud/mod.rs"), PRE_FIX_HUD);
      writeFileSync(path.join(cOld, "wheel/mod.rs"), PRE_FIX_WHEEL);
      writeFileSync(path.join(cOld, "mod_disable.rs"), PRE_FIX_MOD_DISABLE);
      writeFileSync(path.join(sOld, "pings.rs"), PRE_FIX_PINGS_SERVER);

      const oldRep = runModPerf({
        mode: "strict",
        clientDir: cOld,
        serverDir: sOld,
        onlyFeatures: ["pings", "wheel", "mod_disable"],
      });
      expect(oldRep.ok).toBe(false);
      expect(oldRep.failed).toContain("client:pings");
      expect(oldRep.failed).toContain("client:wheel");
      expect(oldRep.failed).toContain("client:mod_disable");
      expect(oldRep.failed).toContain("server:pings");

      const pingsRow = oldRep.features.find((f) => f.side === "client" && f.feature === "pings")!;
      const pingCodes = pingsRow.findings.map((f) => f.code);
      expect(pingCodes).toContain("input-waits-for-rtt");
      expect(pingCodes).toContain("poll-after-draw");
      expect(pingCodes).toContain("per-frame-actor-scan");
      expect(pingCodes).toContain("uncached-fname-loop");
      expect(pingCodes).toContain("unbatched-draw-loop");
      expect(pingCodes).toContain("uncapped-custom-depth");
      expect(pingCodes).toContain("high-wire-refresh-rate");

      const wheelRow = oldRep.features.find((f) => f.side === "client" && f.feature === "wheel")!;
      const wheelCodes = wheelRow.findings.map((f) => f.code);
      expect(wheelCodes).toContain("input-waits-for-release");
      expect(wheelCodes).toContain("poll-after-draw");
      expect(wheelCodes).toContain("uncached-cross-module-input-map");

      const mdRow = oldRep.features.find((f) => f.side === "client" && f.feature === "mod_disable")!;
      expect(mdRow.findings.some((f) => f.code === "full-guobject-scan")).toBe(true);
      expect(mdRow.gtSpikeMs).toBeGreaterThanOrEqual(75);

      const newRep = runModPerf({
        mode: "strict",
        onlyFeatures: ["pings", "wheel", "mod_disable"],
      });
      expect(newRep.ok).toBe(true);
      expect(newRep.failed).toEqual([]);
      const fixedPings = newRep.features.find((f) => f.side === "client" && f.feature === "pings")!;
      expect(fixedPings.inputMs).toBeLessThanOrEqual(20);
      expect(fixedPings.netBps).toBeLessThanOrEqual(512);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("catches unrelated slow client and server features it was not built around", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-mod-perf-synth-"));
    try {
      const cDir = path.join(dir, "client");
      const sDir = path.join(dir, "server");
      mkdirSync(cDir, { recursive: true });
      mkdirSync(sDir, { recursive: true });

      writeFileSync(
        path.join(cDir, "loot_radar.rs"),
        `
        pub fn draw_on_hud() {
            let _ = get_all(dino_class);
            let _ = std::fs::write("radar.txt", "x");
            for i in 0..10 {
                fill_rect(i as f32, 0.0, 4.0, 4.0);
                draw_styled_text(i as f32, 0.0, "crate");
            }
        }
        `,
      );
      writeFileSync(
        path.join(cDir, "handover_idx.rs"),
        `
        pub fn on_reconnect() {
            let arr = guobject_array;
            for ci in 0..num_chunks {
                let _ = (arr, ci);
            }
        }
        `,
      );
      writeFileSync(
        path.join(sDir, "boss_timer.rs"),
        `
        pub fn tick() {
            for_each_actor(world, |a| {
                players::send(a, "boss");
            });
        }
        `,
      );

      const rep = runModPerf({ mode: "strict", clientDir: cDir, serverDir: sDir });
      expect(rep.ok).toBe(false);
      expect(rep.failed).toContain("client:loot_radar");
      expect(rep.failed).toContain("server:boss_timer");
      expect(rep.failed).not.toContain("client:handover_idx");

      const radar = rep.features.find((f) => f.feature === "loot_radar")!;
      expect(radar.findings.map((f) => f.code)).toContain("per-frame-actor-scan");
      expect(radar.findings.map((f) => f.code)).toContain("sync-io-hot-path");
      expect(radar.findings.map((f) => f.code)).toContain("unbatched-draw-loop");

      const handover = rep.features.find((f) => f.feature === "handover_idx")!;
      expect(handover.ok).toBe(true);
      expect(handover.gtAvgMs).toBe(0);
      expect(handover.findings.some((f) => f.code === "event-guobject-scan")).toBe(true);

      const boss = rep.features.find((f) => f.feature === "boss_timer")!;
      expect(boss.findings.map((f) => f.code)).toContain("server-full-world-scan");
      expect(boss.findings.map((f) => f.code)).toContain("server-unthrottled-send");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("changed mode gates only features whose files were touched", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-mod-perf-chg-"));
    try {
      const cDir = path.join(dir, "client");
      const sDir = path.join(dir, "server");
      mkdirSync(cDir, { recursive: true });
      mkdirSync(sDir, { recursive: true });
      writeFileSync(path.join(cDir, "slow_old.rs"), "pub fn draw_on_hud() { let _ = get_all(dino_class); }\n");
      writeFileSync(path.join(cDir, "clean_new.rs"), "pub fn draw_on_hud() {}\n");

      const cleanRel = path.relative(dir, path.join(cDir, "clean_new.rs")).replace(/\\/g, "/");
      const slowRel = path.relative(dir, path.join(cDir, "slow_old.rs")).replace(/\\/g, "/");

      expect(runModPerf({ root: dir, clientDir: cDir, serverDir: sDir, mode: "changed", changedFiles: [cleanRel] }).ok).toBe(true);
      const bad = runModPerf({ root: dir, clientDir: cDir, serverDir: sDir, mode: "changed", changedFiles: [slowRel] });
      expect(bad.ok).toBe(false);
      expect(bad.failed).toEqual(["client:slow_old"]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
