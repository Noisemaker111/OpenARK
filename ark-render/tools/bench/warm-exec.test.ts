import { describe, expect, test } from "bun:test";
import { estimateScriptSeconds, hostPortOf, prepareWarmScript, resultHasFpsNumbers, sameHostPort } from "./warm-exec.ts";

describe("warm-exec script preparation", () => {
  test("substitutes admin-password and strips quit by default", () => {
    const raw = "spawn\ncmd EnableCheats {admin-password}\nfight 30 1500 1.0 Raptor head\nquit\n";
    const r = prepareWarmScript(raw, { adminPassword: "pw123" });
    expect(r.strippedQuit).toBe(true);
    expect(r.switchedTarget).toBe(false);
    expect(r.body).toContain("cmd EnableCheats pw123");
    expect(r.body).not.toContain("quit");
  });

  test("keeps quit when allowQuit is true", () => {
    const r = prepareWarmScript("spawn\nquit\n", { allowQuit: true });
    expect(r.strippedQuit).toBe(false);
    expect(r.body).toContain("quit");
  });

  test("skips join when warm client is already on same host:port, prepends when switching", () => {
    expect(hostPortOf("203.0.113.13:7829?Password=abc")).toBe("203.0.113.13:7829");
    expect(sameHostPort("203.0.113.13:7829?Password=abc", "203.0.113.13:7829")).toBe(true);

    const same = prepareWarmScript("spawn\nquit\n", {
      connect: "203.0.113.13:7829?Password=abc",
      currentTarget: "203.0.113.13:7829",
    });
    expect(same.switchedTarget).toBe(false);
    expect(same.body).not.toContain("join ");

    const diff = prepareWarmScript("spawn\nquit\n", {
      connect: "203.0.113.13:7823?Password=abc",
      currentTarget: "203.0.113.13:7829",
    });
    expect(diff.switchedTarget).toBe(true);
    expect(diff.body.startsWith("join 203.0.113.13:7823?Password=abc\n")).toBe(true);
  });

  test("throws when script requires {admin-password} without --admin-password", () => {
    expect(() => prepareWarmScript("cmd EnableCheats {admin-password}\n")).toThrow("admin-password");
  });

  test("estimates scripted runtime upfront so multi-minute scripts are caught before running", () => {
    const slow = "wait 2\nfight 90 900 1.0 Raptor\nfight 150 1500 1.0 Raptor\nfight 150 2500 1.0 Parasaur\n";
    const estSlow = estimateScriptSeconds(slow);
    expect(estSlow.totalSecs).toBe(392);
    expect(estSlow.breakdown).toHaveLength(4);

    const fast = "wait 1\nfight 20 900 0.6 Raptor\nfight 25 2200 0.6 Parasaur\n";
    const estFast = estimateScriptSeconds(fast);
    expect(estFast.totalSecs).toBe(46);

    const attacks = "attack 10 100 0.35\nshoot-reload 10 400 0.08 0.05\nmeasure idle 5\n";
    const estMix = estimateScriptSeconds(attacks);
    expect(estMix.totalSecs).toBeCloseTo(10 + 6.8 + 5, 3);
  });

  test("Stage 70: fps/frame-time result rows are detected (capped runs withhold them)", () => {
    expect(resultHasFpsNumbers("result name=base-0 fps_median=29.9 ms_p95=33.1")).toBe(true);
    expect(resultHasFpsNumbers("result name=shoot_reload stuck=0 rounds=25")).toBe(false);
  });
});
