// `openark vps testmap up` refuses a missing --arkfix/--livemods and names the build it booted.
import { describe, expect, test } from "bun:test";
import { renewRefusal, requestedTestmapLibs, testmapLibScript, testmapLibVerdict } from "./testmap.ts";

const A = "a".repeat(64);
const B = "b".repeat(64);

describe("testmap library provenance", () => {
  test("reads the requested libraries from up args", () => {
    expect(requestedTestmapLibs(["up", "ko80", "--owner", "w", "--arkfix", "/tmp/x/libarkfix.so", "--wait"])).toEqual({ "libarkfix.so": "/tmp/x/libarkfix.so" });
    expect(requestedTestmapLibs(["up", "ko80", "--owner", "w"])).toEqual({});
  });

  test("the script hashes the testmap's copy and the requested file", () => {
    const s = testmapLibScript("ko80", { "libarkfix.so": "/tmp/x/libarkfix.so" });
    expect(s).toContain("/srv/ark/testmaps/ko80/libarkfix.so");
    expect(s).toContain("'/tmp/x/libarkfix.so'");
    expect(s).toContain('LIB liblivemods.so $( [ -f');
    expect(() => testmapLibScript("../etc", {})).toThrow();
  });

  test("a requested library missing on the host is refused before boot (Dec 13: PrivateTmp)", () => {
    const req = { "libarkfix.so": "/tmp/theri79/libarkfix.so" };
    const v = testmapLibVerdict(`LIB libarkfix.so ${A} missing\nLIB liblivemods.so ${B} -\n`, req, false);
    expect(v.errors).toEqual(["libarkfix.so: requested /tmp/theri79/libarkfix.so does not exist on the host"]);
    const mangled = { "libarkfix.so": "C:/Users/Jk101/AppData/Local/Temp/theri79/libarkfix.so" };
    expect(testmapLibVerdict(`LIB libarkfix.so ${A} missing\n`, mangled, false).errors[0]).toContain("Git Bash rewrote it");
  });

  test("a testmap that loads a different build than requested fails (Dec 13: stale Dec 9 libarkfix.so)", () => {
    const req = { "libarkfix.so": "/srv/ark/x/libarkfix.so" };
    const v = testmapLibVerdict(`LIB libarkfix.so ${"f14a".repeat(16)} ${"7df8".repeat(16)}\nLIB liblivemods.so ${B} -\n`, req, true);
    expect(v.errors).toEqual(["libarkfix.so: the testmap loads f14af14af14a, not the requested /srv/ark/x/libarkfix.so (7df87df87df8)"]);
  });

  test("a matching boot prints the sha of every library", () => {
    const req = { "libarkfix.so": "/srv/ark/x/libarkfix.so" };
    const v = testmapLibVerdict(`LIB libarkfix.so ${A} ${A}\nLIB liblivemods.so ${B} -\n`, req, true);
    expect(v.errors).toEqual([]);
    expect(v.lines).toEqual([
      "[testmap] libarkfix.so sha256 aaaaaaaaaaaa (requested /srv/ark/x/libarkfix.so)",
      "[testmap] liblivemods.so sha256 bbbbbbbbbbbb (host default)",
    ]);
  });
});

describe("testmap renew", () => {
  const lease = { name: "wd1", owner: "world-diff", pid: null, branch: "b", since: "2026-12-14T17:27:37.542Z", expires: "2026-12-14T19:27:37.542Z" };
  const now = Date.parse("2026-12-14T19:00:00Z");
  test("only the owner renews a live lease", () => {
    expect(renewRefusal(lease, "world-diff", now)).toBeNull();
    expect(renewRefusal(lease, "other", now)).toBe("leased by world-diff, not other");
    expect(renewRefusal(lease, undefined, now)).toBe("renew needs --owner <who>");
  });
  test("an expired or missing lease is not revived", () => {
    expect(renewRefusal(lease, "world-diff", Date.parse("2026-12-14T19:30:00Z"))).toContain("already expired");
    expect(renewRefusal(null, "world-diff", now)).toContain("no host lease");
  });
});
