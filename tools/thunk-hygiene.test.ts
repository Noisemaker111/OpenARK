import { expect, test } from "bun:test";
import { constantArms, newConstants } from "./thunk-hygiene";

const source = (arms: string) => `
pub fn has_ark_ext_thunk(name: str) -> bool {
    match name { "works" | "missing" => true _ => false }
}
pub fn call_ark_ext_thunk(name: str) -> Option<Value> {
    match name {
        ${arms}
        _ => return .None
    }
}`;

test("audit every alternative, including blocks, typed defaults and empty collections", () => {
  const arms = constantArms(source(`
    "stop" | "start"
      | "move" => .None // "noise" => .None
    "place" => { return .Some(.Object(.None)) }
    "flight" => .Some(.Bool(false))
    "actors" => .Some(.Array([]))
    "time" => .Some(.Float(-1.0f32))
    "label" => .Some(.Str("a//b"))
    "point" => .Some(.Vector(Vec3.zero()))
    "empty" => {}
    "structured" => .Some(.Struct { type_name: "Info", fields: [] })
  `));
  expect(arms.map(a => a.name)).toEqual(["stop", "start", "move", "place", "flight", "actors", "time", "label", "point", "empty", "structured"]);
});

test("ignore the registry, real writes, variable results and nested dispatch", () => {
  expect(constantArms(source(`
    "set" => { host.keep(obj, "Flag", .Bool(true)) .None }
    "get" => .Some(.Int(arg_at(args, 0).as_i32()))
    "query" => .Some(.Bool(match target { .Some(x) => actual(x) .None => false }))
    "text" => .Some(.Str("$name"))
    "other" => { if ready { return .None } dispatch(host) }
  `))).toEqual([]);
});

test("removing an old stub cannot buy a new name or change a constant result", () => {
  const before = source('"old" | "same" => .None "flag" => .Some(.Bool(true))');
  const after = source('"same" | "new" => .None "flag" => .Some(.Bool(false))');
  expect(newConstants(after, before).map(a => a.name)).toEqual(["new", "flag"]);
});

test("the gate rejects a newly added file and names every empty handler", async () => {
  const { mkdtempSync, mkdirSync, rmSync, writeFileSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const { checkThunks } = await import("./thunk-hygiene");
  const root = mkdtempSync(join(tmpdir(), "thunk-audit-"));
  try {
    const folder = join(root, "blood-ark-bpvm");
    mkdirSync(folder);
    writeFileSync(join(folder, "thunks_ark_ext42.blood"), source('"ride" | "stop" => .None'));
    writeFileSync(join(folder, "thunks_actor.blood"), source('"noop_actor" => .Some(.Bool(false))'));
    writeFileSync(join(folder, "thunks_ark_ext42_tests.blood"), source('"testonly" => .None'));
    const failures: string[] = [];
    checkThunks(root, (_, ok, detail) => { if (!ok) failures.push(detail); });
    expect(failures).toHaveLength(2);
    expect(failures.some((f) => f.includes("ride at line") && f.includes("stop at line"))).toBe(true);
    expect(failures.some((f) => f.includes("noop_actor at line"))).toBe(true);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
