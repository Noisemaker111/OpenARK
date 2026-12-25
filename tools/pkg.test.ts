import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { posix, resolve } from "node:path";
import { arkpkgScript, CONTENT, PKG_PATHS, pkgWorkspace, underContent } from "./pkg.ts";

const read = (p: string) => readFileSync(resolve(import.meta.dir, "..", p), "utf8");

describe("openark pkg", () => {
  test("paths stay under the host's Content", () => {
    expect(underContent()).toBe(CONTENT);
    expect(underContent("PrimalEarth\\Dinos/")).toBe(`${CONTENT}/PrimalEarth/Dinos`);
    expect(() => underContent("../Saved")).toThrow(/under Content/);
  });

  test("the box build syncs every crate arkpkg reaches by path, and never hands back a stale binary", () => {
    // Walk the path deps from ark-package, so a new one can't be left off the box.
    const seen = new Set<string>();
    const walk = (dir: string) => {
      if (seen.has(dir)) return;
      seen.add(dir);
      for (const m of read(`${dir}/Cargo.toml`).matchAll(/\{[^}]*\bpath\s*=\s*"([^"]+)"/g)) walk(posix.normalize(`${dir}/${m[1]}`));
    };
    walk("games/evolved/ark-package");
    expect([...seen].map((d) => `../${d}`).sort()).toEqual(PKG_PATHS.filter((p) => !p.endsWith(".lock")).sort());
    const { top, ws } = pkgWorkspace();
    expect(ws).toBe(`${top}/ark-render`);
    const s = arkpkgScript();
    expect(s.indexOf("rm -f target/release/arkpkg")).toBeLessThan(s.indexOf("cargo build --release -p ark-package"));
    expect(s).toContain(`echo "ARKPKG ${top}/target/release/arkpkg"`);
  });

});
