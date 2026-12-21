// Jon, Dec 20: in-game changes are tried by hot reload into the game and servers he runs, never by booting a
// second ARK. These fail if land, its gate messages or the repo's instructions route a hot-reloadable change to
// the accept rig again, or stop naming the hot-reload steps.
import { describe, expect, test } from "bun:test";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { coldFiles, hotClientFiles, realUseRoute, type HotReloadProof } from "./real-use.ts";

const root = resolve(import.meta.dir, "../..");
const read = (p: string) => readFileSync(join(root, p), "utf8");
const proof: HotReloadProof = { key: "k", at: "2026-12-20T00:00:00Z", head: "abc", version: "v0.1.20 x", target: "client tiny", reason: "swapped" };

describe("land's real-use route", () => {
  test("a client payload change never boots the rig: it asks for openark dev, then takes its record", () => {
    const changed = ["ark-render/crates/ark-render/src/map/ui.rs", "helpers/ark-ue/src/lib.rs", "tools/dev.ts"];
    expect(realUseRoute(changed, true, null).kind).toBe("hot-reload");
    expect(realUseRoute(changed, true, proof)).toEqual({ kind: "proven", proof });
  });
  test("server mods and tooling need no rig (server hot reload is openark dev --server)", () => {
    expect(realUseRoute(["ark-render/crates/livemods/src/map_social.rs", "tools/land.ts", "tools/accept/gate.ts"], true, null).kind).toBe("none");
  });
  test("only what hot reload cannot carry goes to the rig, each with its reason", () => {
    for (const f of ["ark-render/crates/ark-loader/src/local_swap.rs", "ark-render/crates/ark-loader-abi/src/lib.rs", "installer/src/main.rs", "helpers/ark-contracts/src/release.rs", "tools/accept/rig.ts", "accept.json"]) {
      const r = realUseRoute(["ark-render/crates/ark-render/src/lib.rs", f], true, proof);
      expect(r.kind).toBe("rig");
      if (r.kind === "rig") expect(r.files[0]!.why.length).toBeGreaterThan(10);
    }
    expect(hotClientFiles(["helpers/ark-contracts/src/x.rs"])).toEqual([]);
    expect(coldFiles(["ark-render/crates/ark-render/src/lib.rs"])).toEqual([]);
  });
  test("nothing to prove when accept is already green", () => {
    expect(realUseRoute(["installer/src/main.rs"], false, null).kind).toBe("none");
  });
});

// Ops relaying Jon, Dec 21: proof is offline during work; landing starts the in-game reload; Jon's game being closed
// never blocks a land. These fail if land refuses a client commit for lack of a live swap again.
describe("a client-payload commit lands with Jon's game closed, and a reload is queued", () => {
  const land = read("tools/land.ts");
  test("land does not fail on the hot-reload route: it says openark reload takes it after the push", () => {
    const at = land.indexOf('route.kind === "hot-reload"');
    expect(at).toBeGreaterThan(0);
    const line = land.slice(at, land.indexOf("\n", at));
    expect(line).not.toMatch(/fail\(/);
    expect(line).toContain("openark reload");
  });
  test("after the push land starts openark reload (seeded from the pre-push origin/main on its first run)", () => {
    const push = land.indexOf('"push", "-q", "origin", "main:main"');
    const spawn = land.indexOf('join(root, "tools", "reload.ts")');
    expect(push).toBeGreaterThan(0);
    expect(spawn).toBeGreaterThan(push);
    expect(land).toContain('["--since", originBefore]');
  });
});

describe("land.ts", () => {
  const land = read("tools/land.ts");
  test("boots `accept run` only on the rig route", () => {
    expect(land).not.toMatch(/if \(acceptOpen\) \{/);
    const rigAt = land.indexOf('route.kind === "rig"');
    const runAt = land.indexOf('[accept, "run"');
    expect(rigAt).toBeGreaterThan(0);
    expect(runAt).toBeGreaterThan(rigAt);
    expect(land).toContain("realUseRoute(");
  });
});

/** Instruction text agents follow: root docs, docs/, repo skills, and the gate/land messages and headers. */
function instructionFiles(): string[] {
  const out = ["AGENTS.md", "README.md", "tools/land.ts", "tools/accept/gate.ts", "tools/dev.ts"];
  const walk = (dir: string) => {
    const abs = join(root, dir);
    if (!existsSync(abs)) return;
    for (const name of readdirSync(abs)) {
      const p = join(abs, name);
      if (statSync(p).isDirectory()) walk(relative(root, p));
      else if (name.endsWith(".md")) out.push(relative(root, p).replaceAll("\\", "/"));
    }
  };
  walk("docs");
  walk(".agents/skills");
  return out;
}

describe("instructions say hot reload", () => {
  test("AGENTS.md names the hot-reload step per kind of change and keeps the rig for what it cannot carry", () => {
    const agents = read("AGENTS.md");
    const section = agents.slice(agents.indexOf("## Trying a change in the game"));
    expect(agents).toContain("## Trying a change in the game");
    expect(section).toMatch(/`bun tools\/openark\.ts dev`/);
    expect(section).toMatch(/openark dev --server <map>/);
    expect(section).toMatch(/Never boot a second ARK/);
    expect(section).toMatch(/cannot carry/);
  });
  test("every line that sends an agent to the rig says it is for what hot reload cannot carry", () => {
    const bad: string[] = [];
    for (const f of instructionFiles()) {
      const lines = read(f).split(/\r?\n/);
      lines.forEach((line, i) => {
        if (!/accept run|rig\.ts up|second ARK/.test(line)) return;
        // The line and the two before it (a wrapped comment or bullet) must give the reason.
        const near = lines.slice(Math.max(0, i - 2), i + 1).join(" ");
        if (/cannot carry|can't carry|hot[- ]reload|loader|installer|app-release|never boots|Never boot/i.test(near)) return;
        bad.push(`${f}:${i + 1}: ${line.trim()}`);
      });
    }
    expect(bad).toEqual([]);
  });
});
