import { expect, test } from "bun:test";
import { parityNeeds } from "./needs.ts";

const covers: Record<string, string[]> = {
  "arkfix-defaults": ["ark-render/crates/livemods/src/parity_probe.rs", "ark-render/crates/arkfix", "games/evolved/ark-server-abi"],
  "low-tick-when-empty": ["ark-render/crates/panel/src/config.rs"],
};
const of = (id: string) => covers[id] ?? (() => { throw new Error(`no case ${id}`); })();

test("a branch runs only the cases whose covered files it changed; the rest main owes", () => {
  const n = parityNeeds(["arkfix-defaults", "low-tick-when-empty", "arkfix-defaults"], ["ark-render/crates/arkfix/src/lib.rs", "tools/check.ts"], of);
  expect(n).toEqual({ run: ["arkfix-defaults"], mainOwes: ["low-tick-when-empty"] });
});

test("a branch that touched no covered file runs nothing (no 10-minute box run for a tools change)", () => {
  expect(parityNeeds(["arkfix-defaults"], ["tools/check.ts"], of)).toEqual({ run: [], mainOwes: ["arkfix-defaults"] });
});

test("a directory cover matches files under it, not a sibling with the same prefix", () => {
  expect(parityNeeds(["arkfix-defaults"], ["ark-render/crates/arkfix-extra/x.rs"], of).run).toEqual([]);
  expect(parityNeeds(["arkfix-defaults"], ["games/evolved/ark-server-abi/src/a.rs"], of).run).toEqual(["arkfix-defaults"]);
});
