// Jon, Dec 20: never boot a second ARK for a change hot reload can carry; Dec 21: never reload into his game
// mid-work, verify offline and reload once after landing. These fail if land, its gate messages or the repo's
// instructions route a hot-reloadable change to the rig, ask for a reload before landing, or drop those steps.
import { describe, expect, test } from "bun:test";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { coldFiles, hotClientFiles, realUseRoute } from "./real-use.ts";

const root = resolve(import.meta.dir, "../..");
const read = (p: string) => readFileSync(join(root, p), "utf8");

describe("land's real-use route", () => {
  test("a client payload change never boots the rig and never asks for a reload before landing", () => {
    const changed = ["ark-render/crates/ark-render/src/map/ui.rs", "helpers/ark-ue/src/lib.rs", "tools/dev.ts"];
    for (const open of [true, false]) expect(realUseRoute(changed, open)).toEqual({ kind: "after-land", files: changed });
  });
  test("server mods and tooling need no rig (they are verified on testmaps)", () => {
    expect(realUseRoute(["ark-render/crates/livemods/src/map_social.rs", "tools/land.ts", "tools/accept/gate.ts"], true).kind).toBe("none");
  });
  test("only what hot reload cannot carry goes to the rig, each with its reason", () => {
    for (const f of ["ark-render/crates/ark-loader/src/local_swap.rs", "ark-render/crates/ark-loader-abi/src/lib.rs", "installer/src/main.rs", "helpers/ark-contracts/src/release.rs", "tools/accept/rig.ts", "accept.json"]) {
      const r = realUseRoute(["ark-render/crates/ark-render/src/lib.rs", f], true);
      expect(r.kind).toBe("rig");
      if (r.kind === "rig") expect(r.files[0]!.why.length).toBeGreaterThan(10);
    }
    expect(hotClientFiles(["helpers/ark-contracts/src/x.rs"])).toEqual([]);
    expect(coldFiles(["ark-render/crates/ark-render/src/lib.rs"])).toEqual([]);
    expect(realUseRoute(["installer/src/main.rs"], false).kind).toBe("none");
  });
});

describe("land.ts", () => {
  const land = read("tools/land.ts");
  test("boots `accept run` only on the rig route and never asks for a reload before landing", () => {
    expect(land).not.toMatch(/if \(acceptOpen\) \{/);
    const rigAt = land.indexOf('route.kind === "rig"');
    const runAt = land.indexOf('[accept, "run"');
    expect(rigAt).toBeGreaterThan(0);
    expect(runAt).toBeGreaterThan(rigAt);
    expect(land).toContain("realUseRoute(");
    expect(land).not.toMatch(/hotReloadAsk|findProof|hot-reload-proofs/);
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
  test("AGENTS.md says: verify offline, land, then one in-game reload; the rig only for what hot reload cannot carry", () => {
    const agents = read("AGENTS.md");
    expect(agents).toContain("## Trying a change in the game");
    const section = agents.slice(agents.indexOf("## Trying a change in the game"), agents.indexOf("## Rust server parity loop"));
    expect(section).toMatch(/Never reload into his game or The Island while you work/);
    expect(section).toMatch(/never boot a second ARK/);
    expect(section).toMatch(/openark sim run <scenario> --testmap <name>/);
    expect(section).toMatch(/After you land on `main`/);
    expect(section).toMatch(/openark dev --server <map>/);
    expect(section).toMatch(/cannot carry/);
    // Jon (via Ops): seamless for all players is the core feature, so a reload never waits for him to be alone.
    expect(section).toMatch(/seamless for all of them/);
    expect(agents).not.toMatch(/besides Jon|stop and ask Jon|Jon (is|to be) alone/);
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
