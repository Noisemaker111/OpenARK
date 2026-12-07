import { describe, expect, test } from "bun:test";
import { hostPortOf, prepareWarmScript, sameHostPort } from "./warm-exec.ts";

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
    expect(hostPortOf("77.216.152.253:7829?Password=abc")).toBe("77.216.152.253:7829");
    expect(sameHostPort("77.216.152.253:7829?Password=abc", "77.216.152.253:7829")).toBe(true);

    const same = prepareWarmScript("spawn\nquit\n", {
      connect: "77.216.152.253:7829?Password=abc",
      currentTarget: "77.216.152.253:7829",
    });
    expect(same.switchedTarget).toBe(false);
    expect(same.body).not.toContain("join ");

    const diff = prepareWarmScript("spawn\nquit\n", {
      connect: "77.216.152.253:7823?Password=abc",
      currentTarget: "77.216.152.253:7829",
    });
    expect(diff.switchedTarget).toBe(true);
    expect(diff.body.startsWith("join 77.216.152.253:7823?Password=abc\n")).toBe(true);
  });

  test("throws when script requires {admin-password} without --admin-password", () => {
    expect(() => prepareWarmScript("cmd EnableCheats {admin-password}\n")).toThrow("admin-password");
  });
});
