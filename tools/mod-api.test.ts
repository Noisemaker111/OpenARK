import { describe, expect, test } from "bun:test";
import { buildFieldIndex, checkContract, checkReflect, didYouMean, filesContentKey, reflectRefs, rustStrings, sourcesContentKey } from "./mod-api.ts";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

describe("rustStrings", () => {
  test("stays in sync past char literals, byte literals, raw strings, lifetimes and comments", () => {
    const src = [
      `let q = '"'; let b = b'"'; let e = '\\''; fn f<'a>(x: &'a str) {}`,
      `let p = r"C:\\Program Files\\"; let h = r#"say "hi""#;`,
      `// "not a literal"`,
      `/* "nor this" /* nested */ */`,
      `const S: &str = "?StaticClass@UPreviewImage@@SAPEAVUClass@@XZ";`,
    ].join("\n");
    const lits = rustStrings(src);
    expect(lits.map((l) => l.value)).toEqual([`C:\\Program Files\\`, `say "hi"`, "?StaticClass@UPreviewImage@@SAPEAVUClass@@XZ"]);
    expect(lits.at(-1)!.line).toBe(5);
  });
});

const INDEX = buildFieldIndex([
  { class: "AShooterCharacter", field: "SeatingStructure", type: "TWeakObjectPtr<APrimalStructureSeating>", size: 8 },
  { class: "AShooterCharacter", field: "bIsOnSeatingStructure", type: "Bool8", size: 1 },
  { class: "ACharacter", field: "bIsCrouched", type: "U32:1@bit0", size: 4 },
  { class: "APrimalCharacter", field: "TargetingTeam", type: "I32", size: 4 },
  { class: "FHitResult", field: "BoneName", type: "FName", size: 8 },
]);

describe("checkReflect", () => {
  const refs = (body: string) => reflectRefs("live.rs", body);

  test("a name ShooterGameServer lacks fails, with the real one suggested", () => {
    const f = checkReflect(refs(`let s = reflect::get::<WeakPtr>(survivor, "SeatedStructure");`), INDEX);
    expect(f).toHaveLength(1);
    expect(f[0]).toMatchObject({ level: "error", at: "live.rs:1" });
    expect(f[0]!.msg).toContain("did you mean SeatingStructure");
  });

  test("the Rust type must fit the field", () => {
    const f = checkReflect(refs([
      `reflect::get_bool(c, "TargetingTeam");`,
      `reflect::get::<u8>(c, "bIsCrouched");`,
      `reflect::get::<f32>(c, "TargetingTeam");`,
      `reflect::get::<u64>(c, "TargetingTeam");`,
    ].join("\n")), INDEX);
    expect(f.map((x) => x.at)).toEqual(["live.rs:1", "live.rs:2", "live.rs:3", "live.rs:4"]);
    expect(f[1]!.msg).toContain("bitfield");
  });

  test("fitting reads, Blueprint-marked names and multi-line calls pass", () => {
    const f = checkReflect(refs([
      `reflect::get_bool(c, "bIsOnSeatingStructure");`,
      `reflect::get_bool(c, "bIsCrouched");`,
      `reflect::get::<i32>(hit, "BoneName");`,
      `reflect::get::<f32>(dino, "BpOnlyScale"); // bp-field`,
      `reflect::get::<i32>(`,
      `    actor,`,
      `    "TargetingTeam",`,
      `);`,
    ].join("\n")), INDEX);
    expect(f).toEqual([]);
  });

  test("is_a on a class the server lacks only warns (Blueprint classes are real)", () => {
    const f = checkReflect(refs(`reflect::is_a(obj, "BTTask_AttackTarget")`), INDEX);
    expect(f).toEqual([expect.objectContaining({ level: "warn" })]);
  });
});

describe("checkContract", () => {
  test("a verb one side sends that the other never names is flagged", () => {
    const client = [{ file: "c.rs", src: `send("arkmods tamesumon 5"); match v { "tamesummon_res" => {} }` }];
    const server = [{ file: "s.rs", src: `match v { "tamesummon" => players::send(p, &format!("tamesummon_res ok|{n}")), _ => {} }\nplayers::send(p, "skins_part 1/2")` }];
    const f = checkContract(client, server);
    expect(f.map((x) => x.msg)).toEqual([
      expect.stringContaining(`the client sends "tamesumon"`),
      expect.stringContaining(`the server sends "skins_part"`),
    ]);
    expect(f[0]!.msg).toContain("did you mean tamesummon");
  });
});

test("didYouMean prefers a case-only match, then the nearest spelling", () => {
  expect(didYouMean("bisCrouched", ["bIsCrouched", "bIsProne"])).toEqual(["bIsCrouched"]);
  expect(didYouMean("SeatedStructure", ["SeatingStructure", "Unrelated"])).toEqual(["SeatingStructure"]);
});

test("content cache keys change whenever any input file or salt changes", () => {
  const k1 = sourcesContentKey([{ file: "a.rs", src: "fn a() {}" }, { file: "b.rs", src: "fn b() {}" }], ["pdb1"]);
  const k2 = sourcesContentKey([{ file: "b.rs", src: "fn b() {}" }, { file: "a.rs", src: "fn a() {}" }], ["pdb1"]);
  const k3 = sourcesContentKey([{ file: "a.rs", src: "fn a() { 1 }" }, { file: "b.rs", src: "fn b() {}" }], ["pdb1"]);
  const k4 = sourcesContentKey([{ file: "a.rs", src: "fn a() {}" }, { file: "b.rs", src: "fn b() {}" }], ["pdb2"]);
  expect(k1).toBe(k2);
  expect(k1).not.toBe(k3);
  expect(k1).not.toBe(k4);

  const tmp = mkdtempSync(path.join(tmpdir(), "openark-modapi-"));
  try {
    const f = path.join(tmp, "x.rs");
    writeFileSync(f, "v1");
    const f1 = filesContentKey([f], ["s"], tmp);
    writeFileSync(f, "v2");
    const f2 = filesContentKey([f], ["s"], tmp);
    expect(f1).not.toBe(f2);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});
