// The gate's Linux lane: which Linux-only crates a change needs run on the box, and what runs there.
import { describe, expect, test } from "bun:test";
import { fileURLToPath } from "node:url";
import { linuxSuite } from "../check.ts";
import { laneSteps } from "./linux.ts";
import { linuxCrates, linuxCratesTouched } from "./plan.ts";

const repo = fileURLToPath(new URL("../../", import.meta.url));
const crates = [
  { name: "arkfix", dir: "ark-render/crates/arkfix" },
  { name: "offpc", dir: "ark-render/crates/offpc" },
];

describe("linux lane", () => {
  test("the real repo's Linux-only crates are found by their Cargo.toml", () => {
    expect(linuxCrates(repo).map((c) => c.name)).toEqual(expect.arrayContaining(["arkfix", "arkhook"]));
  });
  test("a change in a crate runs that crate; shared code runs them all; anything else none", () => {
    expect(linuxCratesTouched(crates, ["ark-render/crates/arkfix/src/lib.rs"]).map((c) => c.name)).toEqual(["arkfix"]);
    expect(linuxCratesTouched(crates, ["games/evolved/ark-server-abi/src/lib.rs"]).map((c) => c.name)).toEqual(["arkfix", "offpc"]);
    expect(linuxCratesTouched(crates, ["tools/parity/run.ts", "ark-render/crates/arkfix-old/x.rs"])).toEqual([]);
  });
  test("each crate is tested, then fast-built outside the test profile (dead code only a release build fails on)", () => {
    expect(laneSteps(["arkfix", "offpc"])).toEqual([
      ["vps", "test", "arkfix", "offpc"],
      ["vps", "build", "arkfix", "--fast"],
      ["vps", "build", "offpc", "--fast"],
    ]);
    expect(linuxSuite(repo, ["arkfix"]).cmd.slice(1)).toEqual(["tools/gate/linux.ts", "arkfix"]);
  });
});
