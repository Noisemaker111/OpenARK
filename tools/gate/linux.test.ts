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
  test("only confirmed unrelated Rust changes avoid the plugin builds",()=>{
    const game="games/evolved/ark-server/tests/survival_loop_craft_build_e2e.rs";
    expect(linuxCratesTouched(crates,[game])).toEqual(crates);
    expect(linuxCratesTouched(crates,[game,"games/evolved/ark-server-abi/src/lib.rs"],repo)).toEqual(crates);
    expect(linuxCratesTouched(crates,[game,"helpers/ark-contracts/src/lib.rs"],repo)).toEqual(crates);
    expect(linuxCratesTouched(crates,["games/evolved/ark-server/Cargo.toml"],repo)).toEqual(crates);
    expect(linuxCratesTouched(crates,["games/evolved/unknown/src/file.rs"],repo)).toEqual(crates);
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
