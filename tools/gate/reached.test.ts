import { expect, test } from "bun:test";
import { isRustLint, linuxBuildSuites } from "../check.ts";
import { type CargoWorkspace, reachedPackages, testedPackages } from "./plan.ts";

const crates = [
  { name: "movement", dir: "games/movement", needs: [] },
  { name: "server", dir: "games/server", needs: ["games/movement"] },
  { name: "host", dir: "tools/host", needs: ["games/server"] },
  { name: "studio", dir: "tools/studio", needs: [] },
];

test("a change reaches the crate that owns it and every crate built from that one, and no other", () => {
  expect([...reachedPackages(crates, ["games/movement/src/fall.rs"])].sort()).toEqual(["games/movement", "games/server", "tools/host"]);
  expect([...reachedPackages(crates, ["games/server/tests/data/walk.json", "README.md"])].sort()).toEqual(["games/server", "tools/host"]);
  expect(reachedPackages(crates, ["docs/a.md"]).size).toBe(0);
});

test("a new lock file or compiler reaches every crate", () => {
  expect(reachedPackages(crates, ["games/server/Cargo.lock"]).size).toBe(crates.length);
  expect(reachedPackages(crates, ["rust-toolchain.toml"]).size).toBe(crates.length);
});

test("a crate of a paused product is tested only for a change in that product, not for one it shares with what ships", () => {
  const all = [...crates, { name: "shared", dir: "helpers/shared", needs: [] }, { name: "live", dir: "live", needs: ["helpers/shared"] }, { name: "old", dir: "games/old", needs: ["helpers/shared", "games/movement"] }];
  const tested = (...f: string[]) => [...testedPackages(all, f, ["live", "helpers/shared"])].sort();
  expect(tested("helpers/shared/src/lib.rs")).toEqual(["helpers/shared", "live"]);
  expect(tested("games/movement/src/fall.rs")).toEqual(["games/movement", "games/old", "games/server", "tools/host"]);
});

test("a reached Linux-only crate also gets its non-test build, a Rust lint the queue runs", () => {
  const render = { dir: "ark-render", manifest: "ark-render/Cargo.toml", only: ["arkfix", "livemods"] } as CargoWorkspace;
  const linux = [{ name: "arkfix", dir: "ark-render/crates/arkfix" }, { name: "offpc", dir: "ark-render/crates/offpc" }];
  const [suite] = linuxBuildSuites(".", [render], linux);
  expect(suite!.cmd.slice(1)).toEqual(["build", "--manifest-path", "ark-render/Cargo.toml", "--profile", "fast", "-p", "arkfix"]);
  expect(isRustLint(suite!)).toBe(true);
  expect(linuxBuildSuites(".", [{ ...render, skip: "nothing" }], linux)).toEqual([]);
});
