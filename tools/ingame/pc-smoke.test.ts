import { describe, expect, test } from "bun:test";
import { ABORT_RAM_GIB, ABORT_VRAM_MIB, canStartPcSmoke, MAX_START_CPU_PCT, MIN_RAM_GIB, MIN_VRAM_MIB, shouldAbortPcSmoke, verifySmokeBoot } from "./pc-smoke.ts";

describe("PC smoke room guard (no idle waiting)", () => {
  test("starts alongside Jon whenever measured CPU, RAM, and VRAM room hold", () => {
    expect(canStartPcSmoke(null).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: MIN_RAM_GIB, freeVramMiB: MIN_VRAM_MIB, cpuPct: 45, raw: "" })).toEqual({ ok: true });
    // Even under higher CPU load, allowed up to MAX_START_CPU_PCT regardless of PC idle time.
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: MAX_START_CPU_PCT, raw: "" })).toEqual({ ok: true });
    expect(canStartPcSmoke({ freeRamGiB: MIN_RAM_GIB - 0.1, freeVramMiB: 5500, cpuPct: 20, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: MIN_VRAM_MIB - 1, cpuPct: 20, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: MAX_START_CPU_PCT + 1, raw: "" }).ok).toBe(false);
    // Dec 12 rule: refuse if Jon's own ARK is open, even when RAM/VRAM/CPU have room.
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: 20, jonArkPids: [1234], raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: 20, jonArkPids: [], raw: "" })).toEqual({ ok: true });
    // Unmeasurable VRAM or CPU must fail closed (refuse to start).
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: null, cpuPct: 20, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: Number.NaN, cpuPct: 20, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: null, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ freeRamGiB: 32, freeVramMiB: 5500, cpuPct: Number.NaN, raw: "" }).ok).toBe(false);
  });

  test("aborts when memory or VRAM drops below the safety floor or measurement fails (never on input/focus)", () => {
    expect(shouldAbortPcSmoke({ freeRamGiB: 16, freeVramMiB: 3000, cpuPct: 95, raw: "" })).toEqual({ abort: false });
    expect(shouldAbortPcSmoke(null).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: Number.NaN, freeVramMiB: 3000, cpuPct: 50, raw: "" }).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: 16, freeVramMiB: null, cpuPct: 50, raw: "" }).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: 16, freeVramMiB: Number.NaN, cpuPct: 50, raw: "" }).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: ABORT_RAM_GIB - 0.1, freeVramMiB: 3000, cpuPct: 50, raw: "" }).abort).toBe(true);
    expect(shouldAbortPcSmoke({ freeRamGiB: 16, freeVramMiB: ABORT_VRAM_MIB - 1, cpuPct: 50, raw: "" }).abort).toBe(true);
  });

  test("verifies the real boot ran the staged payload SHA with hooks and zero failures", () => {
    const okBoot = "[+1ms] mode: full (perf_hooks=true)\nloader: payload v1020 active (sha256 abcdef123456, 102 hooks)\nloadfix: a active";
    expect(verifySmokeBoot(okBoot, "abcdef123456").ok).toBe(true);
    expect(verifySmokeBoot(okBoot, "999999999999").ok).toBe(false);
    expect(verifySmokeBoot(`${okBoot}\nchat: hook failed (prologue differs)`, "abcdef123456").ok).toBe(false);
    expect(verifySmokeBoot("", "abcdef123456").ok).toBe(false);
  });
});
