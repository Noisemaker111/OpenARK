import { expect, test } from "bun:test";
import { reachedPackages } from "./plan.ts";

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
