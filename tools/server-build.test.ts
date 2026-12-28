// The rules GitHub gives out builds by; the server's side of the same file is blood/panel/follow_tests.blood.
import { describe, expect, test } from "bun:test";
import { createPublicKey, generateKeyPairSync, verify } from "node:crypto";
import { resolve } from "node:path";
import { changesOf, namedVersion, nextVersion, oldBuilds, outcome, signedBuild, wantedVersion } from "./server-build.ts";

const ROOT = resolve(import.meta.dir, "..");

describe("a build for the server", () => {
  test("is signed over the text it carries", () => {
    const { privateKey } = generateKeyPairSync("ed25519");
    const b = { version: "v0.1.27", commit: "abc", sha256: "0".repeat(64), programs: { "ark-restore": "1".repeat(64) } };
    const out = JSON.parse(signedBuild(b, privateKey)) as { build: string; sig: string };
    expect(JSON.parse(out.build)).toEqual(b);
    expect(verify(null, Buffer.from(`openark-server-build-v1\n${out.build}`), createPublicKey(privateKey), Buffer.from(out.sig, "hex"))).toBe(true);
  });

  test("gets a number above every number ever given out", () => {
    expect(nextVersion(["v0.1.20", "payload-v0.1.26", "build-v0.1.31.json", "openark-server-v0.1.30.tar.gz", "payload-v17", "server", "build.json"])).toBe("v0.1.32");
  });

  test("server.json names it: every merge, or one that stays", () => {
    const builds = ["v0.1.27", "v0.1.100", "v0.1.30"];
    expect(wantedVersion("latest", builds)).toBe("v0.1.100");
    expect(wantedVersion("v0.1.30", builds)).toBe("v0.1.30");
    expect(wantedVersion("v0.1.26", builds)).toBeNull();
    expect(namedVersion("newest", builds)).toBe("v0.1.100");
    expect(namedVersion("latest", builds)).toBe("latest");
    expect(() => namedVersion("v0.1.26", builds)).toThrow("there is no build v0.1.26");
  });

  test("compiles only what changed", () => {
    const of = (f: string[], file = false) => changesOf(f, ROOT, file);
    expect(of(["README.md", "blood-ark-server/src/main.blood", "tools/check.ts"])).toEqual({ any: false, server: false, panel: false, client: false });
    expect(of(["blood/panel/follow.blood"])).toEqual({ any: true, server: false, panel: true, client: false });
    expect(of(["blood-ark-server/restore_main.blood"])).toEqual({ any: true, server: false, panel: true, client: false });
    expect(of(["ark-render/crates/arkfix/src/lib.rs"]).server).toBe(true);
    expect(of(["ark-render/crates/ark-render/generated/rhi.rs"]).client).toBe(true);
    expect(of(["ark-render/tools/mod/spell-book/dist/999000095.mod"])).toEqual({ any: true, server: false, panel: false, client: false });
    expect(of([], true)).toEqual({ any: true, server: false, panel: false, client: false });
  });

  test("reaches players only when the server says it runs", () => {
    expect(outcome({ live: { version: "v0.1.27" }, refused: null }, "v0.1.28")).toBeNull();
    expect(outcome({ live: { version: "v0.1.28" }, refused: { version: "v0.1.27" } }, "v0.1.28")!.ok).toBe(true);
    expect(outcome({ live: { version: "v0.1.27" }, refused: { version: "v0.1.28", why: "the map crashed" } }, "v0.1.28")).toEqual({ ok: false, why: "the server went back from v0.1.28: the map crashed" });
  });

  test("is kept while anything may go back to it", () => {
    const builds = ["v0.1.27", "v0.1.28", "v0.1.29", "v0.1.30"];
    expect(oldBuilds(builds, ["v0.1.27", undefined], 2)).toEqual(["v0.1.28"]);
  });
});
