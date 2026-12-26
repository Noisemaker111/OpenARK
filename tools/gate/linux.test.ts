// The gate's Linux lane: which Linux-only crates a change needs run on the box, and what runs there.
import { describe, expect, test } from "bun:test";
import { fileURLToPath } from "node:url";
import { linuxCratesTouched } from "./plan.ts";

const repo = fileURLToPath(new URL("../../", import.meta.url));
const crates = [
  { name: "arkfix", dir: "ark-render/crates/arkfix" },
  { name: "offpc", dir: "ark-render/crates/offpc" },
];

describe("linux lane", () => {
  test("a change in a crate runs that crate; shared code runs them all; anything else none", () => {
    expect(linuxCratesTouched(crates, ["ark-render/crates/arkfix/src/lib.rs"]).map((c) => c.name)).toEqual(["arkfix"]);
    expect(linuxCratesTouched(crates, ["games/evolved/ark-server-abi/src/lib.rs"]).map((c) => c.name)).toEqual(["arkfix", "offpc"]);
    expect(linuxCratesTouched(crates, ["tools/parity/run.ts", "ark-render/crates/arkfix-old/x.rs"])).toEqual([]);
  });
  test("only confirmed unrelated Rust changes avoid the plugin builds", () => {
    const game = "games/evolved/ark-server/tests/survival_loop_craft_build_e2e.rs";
    // Cargo's answer is given here: asking it costs a toolchain download on a fresh machine.
    const packages = () => new Set([...crates.map((c) => c.dir), "games/evolved/ark-server-abi", "helpers/ark-contracts"]);
    const touched = (changed: string[], answer: () => Set<string> | undefined = packages) => linuxCratesTouched(crates, changed, repo, answer);
    expect(touched([game])).toEqual([]);
    expect(touched([game], () => undefined)).toEqual(crates);
    expect(linuxCratesTouched(crates, [game])).toEqual(crates);
    expect(touched([game, "games/evolved/ark-server-abi/src/lib.rs"])).toEqual(crates);
    expect(touched([game, "helpers/ark-contracts/src/lib.rs"])).toEqual(crates);
    expect(touched(["games/evolved/ark-server/Cargo.toml"])).toEqual(crates);
    expect(touched(["games/evolved/unknown/src/file.rs"])).toEqual(crates);
  });
});
