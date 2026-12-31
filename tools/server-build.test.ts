// The rules GitHub gives out builds by; the server's side of the same file is blood/panel/follow_tests.blood.
import { describe, expect, test } from "bun:test";
import { createPublicKey, generateKeyPairSync, verify } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { changesOf, namedVersion, nextVersion, oldBuilds, plan, signedBuild } from "./server-build.ts";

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

  test("is released by its number, or as the newest", () => {
    const builds = ["v0.1.27", "v0.1.100", "v0.1.30"];
    expect(namedVersion("newest", builds)).toBe("v0.1.100");
    expect(namedVersion("v0.1.30", builds)).toBe("v0.1.30");
    expect(() => namedVersion("v0.1.26", builds)).toThrow("there is no build v0.1.26");
    expect(() => namedVersion("newest", [])).toThrow("there are none");
  });

  test("compiles only what changed", () => {
    const of = (f: string[], file = false) => changesOf(f, ROOT, file);
    expect(of(["README.md", "tools/check.ts"])).toEqual({ any: false, server: false, panel: false, client: false });
    expect(of(["bin/blood-ark-server/main.blood"])).toEqual({ any: true, server: true, panel: false, client: false });
    expect(of(["blood/panel/follow.blood"])).toEqual({ any: true, server: false, panel: true, client: false });
    expect(of(["blood-ark-server/restore_main.blood"])).toEqual({ any: true, server: true, panel: true, client: false });
    expect(of(["ark-render/crates/arkfix/src/lib.rs"]).server).toBe(true);
    expect(of(["ark-render/crates/ark-render/generated/rhi.rs"]).client).toBe(true);
    expect(of(["ark-render/tools/mod/spell-book/dist/999000095.mod"])).toEqual({ any: true, server: false, panel: false, client: false });
    expect(of(["openark-blood-ui/main.blood"])).toEqual({ any: true, server: false, panel: false, client: false });
    expect(of(["ark-render/maps-art/TheIsland_relief.jpg"])).toEqual({ any: true, server: false, panel: false, client: false });
    expect(of([], true)).toEqual({ any: true, server: false, panel: false, client: false });
  });

  test("is kept while anything may go back to it", () => {
    const builds = ["v0.1.27", "v0.1.28", "v0.1.29", "v0.1.30"];
    expect(oldBuilds(builds, ["v0.1.27", undefined], 2)).toEqual(["v0.1.28"]);
  });
});

describe("release build dependencies", () => {
  const workflow = Bun.YAML.parse(readFileSync(resolve(ROOT, ".github/workflows/build.yml"), "utf8")) as {
    jobs: Record<string, { needs: string | string[]; if?: string; strategy?: { matrix: { check: string[] } }; steps: { run?: string; with?: { name?: string } }[] }>;
  };
  const { jobs } = workflow;

  test("the manual client build never signs or publishes", () => {
    expect(plan("client")).toEqual({ build: "false", server: "false", panel: "false", client: "true" });
    expect(jobs.client!.if).toContain("outputs.client == 'true'");
    for (const name of ["pack", "app"]) expect(jobs[name]!.if).toContain("outputs.build == 'true'");
  });

  test("compile before packing, then require both Windows checks on the same bundled image", () => {
    expect(jobs.app!.needs).toBe("plan");
    expect(jobs.pack!.needs).toEqual(["plan", "linux", "client"]);
    expect(jobs.pack!.steps.map(s => s.with?.name)).toEqual(expect.arrayContaining(["linux", "client"]));
    expect(jobs.prove!.needs).toEqual(["plan", "app", "pack"]);
    expect(jobs.prove!.strategy!.matrix.check).toEqual(["idle", "player"]);
    expect(jobs.keep!.needs).toContain("prove");
    expect(jobs.keep!.if).toContain("needs.prove.result == 'success'");
    expect(jobs.keep!.steps.some(s => s.run?.includes("sha256sum app/OpenARK.exe"))).toBe(true);
  });
});
