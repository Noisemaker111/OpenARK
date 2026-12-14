import { describe, expect, test } from "bun:test";
import { abiConsts, judge, parseIndex, report } from "./map-check.ts";

const INDEX = [
  "S\tUObjectBase\t0x28\t-",
  "S\tAActor\t0x478\tUObject@0x0",
  "S\tUObject\t0x28\tUObjectBase@0x0",
  "F\tUObjectBase\tName\t0x18\t-",
  "F\tAActor\tbStasised\t0x90\t6",
  "F\tAActor\tOwner\t0x98\t-",
  "F\tAActor\tRootComponent\t0x250\t-",
  "F\tAActor\tChildren\t0x300\t-",
  "LF\tAActor\tbStasised\t0x88\t6\tb",
  "LF\tAActor\tOwner\t0x90\t-\tr",
  "L\tUNetDriver::TickFlush\t0x2733500",
  "L\tAShooterGameMode::Tick\t0xe7e1e0",
].join("\n");

describe("openark map check", () => {
  test("constants carry their own doc, or their group's", () => {
    const c = abiConsts("o.rs", "/// `AActor::Owner`.\npub const ACTOR_OWNER: usize = 0x90;\npub const NEXT: usize = 1_0;\n\npub const LONE: usize = 0x5_0;\nconst PRIVATE: usize = 1;\npub const F: f32 = 1.0;\n");
    expect(c.map((x) => [x.name, x.value, x.doc, x.groupDoc, x.line])).toEqual([
      ["ACTOR_OWNER", 0x90, "`AActor::Owner`.", false, 2],
      ["NEXT", 10, "`AActor::Owner`.", true, 3],
      ["LONE", 0x50, "", false, 5],
    ]);
  });

  test("fields compare against the proven Linux offset, else the Windows one, inherited ones too", () => {
    const ix = parseIndex(INDEX);
    const k = (name: string, value: number, doc = "") => judge(ix, { file: "o.rs", line: 1, name, value, doc, groupDoc: false });
    expect(k("ACTOR_OWNER", 0x90, "`AActor::Owner` (+0x90)")).toMatchObject({ status: "linux-equal", via: "doc AActor::Owner" });
    expect(k("ACTOR_OWNER", 0x98)).toMatchObject({ status: "linux-differs", want: 0x90 });
    expect(k("ACTOR_STASIS_OFF", 0x88)).toMatchObject({ status: "linux-equal", via: "name+value AActor::bStasised" });
    expect(k("ACTOR_ROOT_COMPONENT", 0x248)).toMatchObject({ status: "win-differs", want: 0x250 });
    expect(k("OBJ_NAME", 0x18)).toMatchObject({ status: "win-equal", via: "name UObjectBase::Name" });
    expect(k("ACTOR_NAME", 0x18)).toMatchObject({ status: "win-equal", via: "name UObjectBase::Name" });
    expect(k("ACTOR_CHILDREN_NUM", 0x308)).toMatchObject({ status: "win-equal", via: "name AActor::Children + 8" });
    // Sizes, slots and strides are not offsets, whatever their doc says.
    expect(k("ACTOR_OWNER_SIZE", 0x90, "`AActor::Owner`")).toMatchObject({ status: "unlinked" });
  });

  test("addresses tie to functions: a doc naming the caller is context, not the constant", () => {
    const ix = parseIndex(INDEX);
    const k = (name: string, value: number, doc: string) => judge(ix, { file: "o.rs", line: 1, name, value, doc, groupDoc: false });
    expect(k("NET_DRIVER_TICK_FLUSH", 0x2733500, "`UNetDriver::TickFlush(float)`")).toMatchObject({ status: "addr-equal" });
    expect(k("NET_DRIVER_TICK_FLUSH", 0x2733000, "`UNetDriver::TickFlush(float)`")).toMatchObject({ status: "addr-differs", want: 0x2733500 });
    expect(k("TAG_FRIENDLY_STRUCTURES", 0xa39f10, "called from `AShooterGameMode::Tick`")).toMatchObject({ status: "unlinked" });
    expect(k("ACTOR_THROTTLED_TICK", 0x2d1d520, "replaces the call in `AShooterGameMode::Tick`")).toMatchObject({ status: "unlinked" });
    // An address never ties to a field, an offset never to a function.
    expect(k("OWNER_FN", 0x2519467, "`AActor::Owner`")).toMatchObject({ status: "unlinked" });
  });

  test("the report counts every verdict and fails only on a proven disagreement", () => {
    const ix = parseIndex(INDEX);
    const c = (name: string, value: number) => judge(ix, { file: "o.rs", line: 1, name, value, doc: "", groupDoc: false });
    const r = report([c("ACTOR_OWNER", 0x90), c("ACTOR_ROOT_COMPONENT", 0x248), c("WHATEVER", 3)], false);
    expect(r.bad).toBe(0);
    expect(r.text).toContain("3 usize constants in the server ABI; tied to the map: 2");
    expect(r.text).toContain("win-differs   o.rs:1 ACTOR_ROOT_COMPONENT = 0x248; map 0x250");
    expect(report([c("ACTOR_OWNER", 0x98)], false).bad).toBe(1);
  });
});
