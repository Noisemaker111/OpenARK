import { expect, test } from "bun:test";
import { findOffsetArithmetic, offsetLintScoped, parseAddedLines } from "./offset-lint";

const at = (text: string, file = "ark-render/crates/arkfix/src/x.rs") => ({ file, line: 1, text });

test("raw offset arithmetic on a game pointer in feature code is caught", () => {
  for (const t of [
    "let root = *((actor + 0x90) as *const usize);",
    "let p = obj_ptr.add(0x1A8);",
    "let v = base.wrapping_add(0x40) as *mut u32;",
    "let c = (pawn_addr + 0x5e0) as *const f32;",
    "let x = read::<u64>(world + 0x30);",
    "let y = (p + 0x18) as *const u8;",
  ]) expect(findOffsetArithmetic([at(t)]).length, t).toBe(1);
});

test("named fields, constants, plain hex and comments pass", () => {
  for (const t of [
    "let root = read::<usize>(actor + ACTOR_ROOT_COMPONENT);",
    "pub const ACTOR_ROOT_COMPONENT: usize = 0x90;",
    "let mask = flags & 0x10;",
    "if count > 0x10000 { return; }",
    "// actor + 0x90 is the root component",
    "let size = len + 0x10;",
  ]) expect(findOffsetArithmetic([at(t)]), t).toEqual([]);
});

test("game truth crates and tests are out of scope", () => {
  const t = "let root = actor + 0x90;";
  expect(findOffsetArithmetic([at(t, "games/evolved/ark-server-abi/src/world.rs")])).toEqual([]);
  expect(findOffsetArithmetic([at(t, "helpers/game-toolkit/src/lib.rs")])).toEqual([]);
  expect(findOffsetArithmetic([at(t, "ark-render/crates/arkfix/src/tests.rs")])).toEqual([]);
  expect(offsetLintScoped("tools/parity/run.test.ts")).toBe(false);
  expect(offsetLintScoped("installer/src/api/update.rs")).toBe(true);
});

test("git diff -U0 parses into added lines with new-file line numbers", () => {
  const diff = [
    "diff --git a/ark-render/crates/arkfix/src/a.rs b/ark-render/crates/arkfix/src/a.rs",
    "--- a/ark-render/crates/arkfix/src/a.rs",
    "+++ b/ark-render/crates/arkfix/src/a.rs",
    "@@ -10,0 +11,2 @@ fn x()",
    "+let a = 1;",
    "+let r = actor + 0x90;",
    "@@ -40 +42 @@",
    "-old",
    "+new",
  ].join("\n");
  const added = parseAddedLines(diff);
  expect(added.map((l) => l.line)).toEqual([11, 12, 42]);
  expect(findOffsetArithmetic(added)).toEqual([{ file: "ark-render/crates/arkfix/src/a.rs", line: 12, text: "let r = actor + 0x90;" }]);
});

test("code moved between files in one diff is not new", () => {
  const diff = [
    "--- a/ark-render/crates/arkfix/src/ram/mod.rs",
    "+++ b/ark-render/crates/arkfix/src/ram/mod.rs",
    "@@ -5,2 +4,0 @@",
    "-    let p = (entry + 0x10) as *const u32;",
    "-    let p = (entry + 0x10) as *const u32;",
    "--- /dev/null",
    "+++ b/ark-render/crates/arkfix/src/ram/audit.rs",
    "@@ -0,0 +1,3 @@",
    "+        let p = (entry + 0x10) as *const u32;",
    "+        let p = (entry + 0x10) as *const u32;",
    "+        let p = (entry + 0x10) as *const u32;",
  ].join("\n");
  // Two copies moved; the third is new and still reported.
  expect(findOffsetArithmetic(parseAddedLines(diff)).map((l) => l.line)).toEqual([3]);
});
