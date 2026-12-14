import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { posix, resolve } from "node:path";
import { arkpkgScript, CLASS_DEFAULTS_REQ, CLASS_DEFAULTS_TXT, CONTENT, DUMP_LINE, dumpWaitScript, keptDump, PKG_PATHS, pkgWorkspace, placeScript, requestScript, underContent } from "./pkg.ts";

const read = (p: string) => readFileSync(resolve(import.meta.dir, "..", p), "utf8");

describe("openark pkg", () => {
  test("paths stay under the host's Content", () => {
    expect(underContent()).toBe(CONTENT);
    expect(underContent("PrimalEarth\\Dinos/")).toBe(`${CONTENT}/PrimalEarth/Dinos`);
    expect(() => underContent("../Saved")).toThrow(/under Content/);
  });

  test("the dump's file names and log line are the server's own", () => {
    const contract = read("helpers/ark-contracts/src/class_defaults.rs");
    expect(contract).toContain(`pub const CLASS_DEFAULTS_REQ: &str = "${CLASS_DEFAULTS_REQ}";`);
    expect(contract).toContain(`pub const CLASS_DEFAULTS_TXT: &str = "${CLASS_DEFAULTS_TXT}";`);
    expect(read("ark-render/crates/arkfix/src/class_defaults.rs")).toContain(`"${DUMP_LINE}{objects} default objects`);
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

  test("arkfix answers a request before livemods' pass in the same game-mode tick", () => {
    // The boot-time dump holds the defaults as the game loaded them only while this order holds.
    const lib = read("ark-render/crates/arkfix/src/lib.rs");
    const tick = lib.slice(lib.indexOf("extern \"C\" fn game_mode_tick("));
    const body = tick.slice(0, tick.indexOf("\n}\n"));
    expect(body.indexOf("class_defaults::on_tick();")).toBeGreaterThan(0);
    expect(body.indexOf("class_defaults::on_tick();")).toBeLessThan(body.indexOf("tick_livemods_fn)(gm)"));
  });

  test("the request comes whole from the packages, lands in the state dir in one rename, and an empty dump fails", () => {
    const st = "/srv/ark/testmaps/pkgdef-x/state";
    const r = requestScript("/ws/arkpkg", "/ws/x.req");
    expect(r).toContain(`'/ws/arkpkg' defaults-request ${CONTENT} > '/ws/x.req.tmp'`);
    expect(r.indexOf("> '/ws/x.req.tmp'")).toBeLessThan(r.indexOf("mv '/ws/x.req.tmp' '/ws/x.req'"));
    expect(r.startsWith("set -eu")).toBe(true);
    expect(placeScript("pkgdef-x", "/ws/x.req")).toBe(`cp '/ws/x.req' ${st}/.class-defaults.req && mv ${st}/.class-defaults.req ${st}/class-defaults.req && rm -f '/ws/x.req'`);
    const w = dumpWaitScript("pkgdef-x", "/ws/kept.txt", 30);
    // From the unit's start: the dump on the first game-mode tick may come before the wait begins.
    expect(w).toContain("timeout 30 journalctl --user -u ark-test-pkgdef-x.service -o cat -n all -f");
    expect(w).not.toContain("--since");
    expect(w).toContain(`[ -s ${st}/class-defaults.txt ] && cp ${st}/class-defaults.txt '/ws/kept.txt'`);
    expect(keptDump("TheIsland")).toBe(`${pkgWorkspace().top}/class-defaults-TheIsland.txt`);
  });
});
