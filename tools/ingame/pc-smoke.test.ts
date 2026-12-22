import { describe, expect, test } from "bun:test";
import { canStartPcSmoke, MIN_IDLE_S, parsePresence, shouldAbortPcSmoke, verifySmokeBoot } from "./pc-smoke.ts";

describe("PC smoke idle guard (ask 75)", () => {
  test("parses presence.cmd output cleanly and fails closed on garbage", () => {
    const p = parsePresence("ark closed pids=- fg=nothing input-idle=0s not-fg-for=unknown may-close=no\nforeground closed");
    expect(p).toEqual({
      arkState: "closed",
      fg: "nothing",
      inputIdleS: 0,
      raw: "ark closed pids=- fg=nothing input-idle=0s not-fg-for=unknown may-close=no",
    });
    expect(parsePresence("steam idle-open")).toBeNull();
    expect(parsePresence("")).toBeNull();
    expect(parsePresence("ark closed pids=- fg=nothing input-idle=2m not-fg-for=unknown may-close=no")?.inputIdleS).toBe(120);
    expect(parsePresence("ark closed pids=- fg=nothing input-idle=1h5m not-fg-for=unknown may-close=no")?.inputIdleS).toBe(3900);
    expect(parsePresence('{"state":"closed","isForeground":false,"foreground":{"exe":null},"inputIdleS":305.4}')).toEqual({
      arkState: "closed",
      fg: "nothing",
      inputIdleS: 305.4,
      raw: "ark closed fg=nothing input-idle=305s",
    });
  });

  test("refuses to start while Jon is active, playing ARK, or presence is unavailable", () => {
    expect(canStartPcSmoke(null).ok).toBe(false);
    expect(canStartPcSmoke({ arkState: "closed", fg: "nothing", inputIdleS: 0, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ arkState: "closed", fg: "nothing", inputIdleS: MIN_IDLE_S - 1, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ arkState: "playing", fg: "ark", inputIdleS: 900, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ arkState: "in-world", fg: "nothing", inputIdleS: 900, raw: "" }).ok).toBe(false);
    expect(canStartPcSmoke({ arkState: "closed", fg: "nothing", inputIdleS: MIN_IDLE_S, raw: "" })).toEqual({ ok: true });
  });

  test("aborts mid-run when Jon moves input, focuses ARK, or presence fails", () => {
    expect(shouldAbortPcSmoke({ arkState: "closed", fg: "nothing", inputIdleS: 305, raw: "" }, 300)).toEqual({ abort: false });
    expect(shouldAbortPcSmoke({ arkState: "closed", fg: "nothing", inputIdleS: 2, raw: "" }, 305).abort).toBe(true);
    expect(shouldAbortPcSmoke({ arkState: "closed", fg: "ark", inputIdleS: 310, raw: "" }, 305).abort).toBe(true);
    expect(shouldAbortPcSmoke(null, 305).abort).toBe(true);
  });

  test("verifies the real boot ran the staged payload SHA with hooks and zero failures", () => {
    const okBoot = "[+1ms] mode: full (perf_hooks=true)\nloader: payload v1020 active (sha256 abcdef123456, 102 hooks)\nloadfix: a active";
    expect(verifySmokeBoot(okBoot, "abcdef123456").ok).toBe(true);
    expect(verifySmokeBoot(okBoot, "999999999999").ok).toBe(false);
    expect(verifySmokeBoot(`${okBoot}\nchat: hook failed (prologue differs)`, "abcdef123456").ok).toBe(false);
    expect(verifySmokeBoot("", "abcdef123456").ok).toBe(false);
  });
});
