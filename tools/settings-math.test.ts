import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  FALL_ZERO_DAMAGE_MULT,
  babyClockProfile,
  dayCycleProfile,
  detectSideEffects,
  fallDamageAtHeight,
  fallProfile,
  isNodeBlockedByBase,
  regrowProfile,
  wildCapProfile,
} from "../ark-render/crates/panel/web/src/lib/settingsMath.ts";

const root = resolve(import.meta.dir, "..");
const vectors = JSON.parse(
  readFileSync(resolve(root, "ark-render/crates/panel/static/settings-formula-vectors.json"), "utf8"),
);
const catalog = JSON.parse(
  readFileSync(resolve(root, "ark-render/crates/panel/static/settings.json"), "utf8"),
) as Array<Record<string, unknown>>;

describe("settings catalog truth & integrity", () => {
  test("every verified entry cites server source, summary, direction, units, and visual_group", () => {
    const verified = catalog.filter((s) => s.verified === true);
    const unverified = catalog.filter((s) => s.verified !== true);
    expect(verified.length).toBeGreaterThanOrEqual(70);
    expect(unverified.length).toBeGreaterThan(0);

    for (const s of verified) {
      expect(typeof s.summary).toBe("string");
      expect((s.summary as string).length).toBeGreaterThan(10);
      expect(typeof s.source).toBe("string");
      expect((s.source as string).length).toBeGreaterThan(5);
      expect(typeof s.direction).toBe("string");
      expect(typeof s.units).toBe("string");
      if (s.kind !== "bool") {
        expect(s.visual_group).not.toBe("none");
      }
    }
    for (const s of unverified) {
      expect(s.visual_group).toBe("none");
    }
  });

  test("StructurePreventResourceRadiusMultiplier is truthfully marked restart-only", () => {
    const sp = catalog.find((s) => s.name === "StructurePreventResourceRadiusMultiplier")!;
    expect(sp.verified).toBe(true);
    expect(sp.apply_mode).toBe("restart");
    const rnr = catalog.find((s) => s.name === "ResourceNoReplenishRadiusStructures")!;
    expect(rnr.verified).toBe(true);
    expect(rnr.apply_mode).toBe("live");
  });
});

describe("golden formula vectors (exact match with Rust & server C++)", () => {
  test("fall damage across full range including extremes and terminal velocity cap", () => {
    for (const v of vectors.fall) {
      const p = fallProfile(v.mult, v.hp, v.resist);
      expect(p.zeroFallDamage).toBe(v.zero_fall_damage);
      if (v.safe_m === null) expect(Number.isFinite(p.safeHeightM)).toBe(false);
      else expect(p.safeHeightM).toBeCloseTo(v.safe_m, 1);

      if (v.half_m === null) expect(p.halfHpHeightM).toBeNull();
      else expect(p.halfHpHeightM!).toBeCloseTo(v.half_m, 1);

      if (v.fatal_m === null) expect(p.fatalHeightM).toBeNull();
      else expect(p.fatalHeightM!).toBeCloseTo(v.fatal_m, 1);

      if (v.dmg_20m !== null) {
        expect(fallDamageAtHeight(20, v.mult, v.resist)).toBeCloseTo(v.dmg_20m, 1);
      } else {
        expect(fallDamageAtHeight(20, v.mult, v.resist)).toBe(Infinity);
      }
    }
  });

  test("held-out direct simulation against APrimalCharacter::TakeFallingDamage", () => {
    // Direct transcription of decompiled APrimalCharacter::TakeFallingDamage @ 0x1404faf90
    const stockTakeFallingDamage = (heightCm: number, maxFallMult: number, playerResist: number) => {
      const vSafe = 1130.0 * maxFallMult * 1.0;
      const t = Math.sqrt((2 * heightCm) / 980.0);
      const velZ = -Math.min(980.0 * t, 4000.0);
      const capped = Math.max(velZ, t * -980.0);
      if (capped >= -vSafe) return 0;
      const raw = (-170.0 * (capped + vSafe)) / vSafe;
      return raw * playerResist;
    };
    // Held-out combinations not in golden vectors:
    const heldOut: Array<[number, number, number]> = [
      [8.5, 0.75, 1.0],
      [15.0, 1.15, 0.8],
      [35.0, 1.75, 1.25],
      [60.0, 2.6, 1.0],
      [120.0, 1.4, 1.0],
      [2.2, 0.35, 1.0],
      [95.0, 3.53, 1.0],
      [95.0, 3.55, 1.0],
    ];
    for (const [hM, mult, resist] of heldOut) {
      const stock = stockTakeFallingDamage(hM * 100, mult, resist);
      const ours = fallDamageAtHeight(hM, mult, resist);
      expect(ours).toBeCloseTo(stock, 4);
    }
    expect(FALL_ZERO_DAMAGE_MULT).toBeCloseTo(3.5398, 3);
  });

  test("regrow radius & timers match FAttachedInstancedHarvestingElement::CheckForRepopulation", () => {
    for (const v of vectors.regrow) {
      const p = regrowProfile(v.s_replenish, v.s_prevent, v.player, v.respawn);
      expect(p.nodes.tree.coreRadiusM).toBeCloseTo(v.tree_core_m, 2);
      expect(p.nodes.tree.playerRadiusM).toBeCloseTo(v.tree_player_m, 2);
      expect(p.nodes.tree.respawnMinMinutes).toBeCloseTo(v.tree_min_min, 1);
      expect(p.nodes.rock.respawnMaxMinutes).toBeCloseTo(v.rock_max_min, 1);
      expect(p.treesInsideBaseRisk).toBe(v.base_risk);
    }
    // Held-out axis-aligned cube check (49m along X AND 49m along Y is blocked at 50m even though diagonal is 69.3m!)
    const p1 = regrowProfile(1.0, 1.0, 1.0, 1.0);
    const diagNode = isNodeBlockedByBase({ x: 49, y: 49, kind: "tree" }, [{ x: 0, y: 0, isCore: true }], p1);
    expect(diagNode.blocked).toBe(true);
    const outsideNode = isNodeBlockedByBase({ x: 51, y: 0, kind: "tree" }, [{ x: 0, y: 0, isCore: true }], p1);
    expect(outsideNode.blocked).toBe(false);
    // Non-core campfire blocks only 5.4 m, not 50 m
    const nearCampfire = isNodeBlockedByBase({ x: 10, y: 0, kind: "tree" }, [{ x: 0, y: 0, isCore: false }], p1);
    expect(nearCampfire.blocked).toBe(false);
    const onCampfire = isNodeBlockedByBase({ x: 4, y: 0, kind: "tree" }, [{ x: 0, y: 0, isCore: false }], p1);
    expect(onCampfire.blocked).toBe(true);
  });

  test("day/night, baby clock SP binary multipliers, and wild level cap", () => {
    for (const v of vectors.day_cycle) {
      const p = dayCycleProfile(v.cycle, v.day, v.night);
      expect(p.dayMinutes).toBeCloseTo(v.day_min, 1);
      expect(p.nightMinutes).toBeCloseTo(v.night_min, 1);
    }
    // Verify exact binary SP boost (mature ×35, cuddle ×0.17)
    const rex = { name: "Rex", hatchMin: 300, matureMin: 5550 };
    const noSp = babyClockProfile(rex, 1, 1, 1, 1, 1, false);
    const withSp = babyClockProfile(rex, 1, 1, 1, 1, 1, true);
    expect(noSp.matureMinutes / withSp.matureMinutes).toBeCloseTo(35.0, 3);
    expect(withSp.cuddleIntervalMinutes / noSp.cuddleIntervalMinutes).toBeCloseTo(0.17, 3);

    const cap = wildCapProfile(5.0, 1.0);
    expect(cap.maxWildLevel).toBe(150);
    expect(cap.maxTekLevel).toBe(180);
  });

  test("deterministic side-effect detector catches traps without an LLM", () => {
    const wFallLow = detectSideEffects({ MaxFallSpeedMultiplier: "0.4" }, {});
    expect(wFallLow.some((w) => /INCREASES fall damage/i.test(w.title))).toBe(true);

    const wFallZero = detectSideEffects({ MaxFallSpeedMultiplier: "0" }, {});
    expect(wFallZero.some((w) => w.severity === "danger")).toBe(true);

    const wTreeInside = detectSideEffects({ ResourceNoReplenishRadiusStructures: "0.05" }, {});
    expect(wTreeInside.some((w) => /inside your base/i.test(w.title))).toBe(true);
    expect(wTreeInside.some((w) => /90 m/i.test(w.title))).toBe(true);

    const wFastLoad = detectSideEffects({ ResourcesRespawnPeriodMultiplier: "0.1" }, {});
    expect(wFastLoad.some((w) => /server load/i.test(w.title))).toBe(true);
  });
});
