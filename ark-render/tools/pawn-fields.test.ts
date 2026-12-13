// Offline tests for `tools/pawn-fields.ts`: the payload reads no survivor field through pawn_of.
import { describe, expect, test } from "bun:test";
import { scanPayload, scanText } from "./pawn-fields.ts";

describe("pawn_of survivor-field reads", () => {
  test("the payload source has none", () => {
    expect(scanPayload()).toEqual([]);
  });

  test("catches the Dec 13 Bronto crash shape and inline reads", () => {
    const bronto = [
      "fn map_open(pc: usize) -> bool {",
      "    let pawn = crate::ue::pawn_of(raw(pc)).addr();",
      "    let Some(weapon) = ptr_at(pawn, AShooterCharacter_CurrentWeapon) else { return false };",
      "}",
    ].join("\n");
    expect(scanText("a.rs", bronto).map((f) => f.line)).toEqual([3]);
    expect(scanText("b.rs", "fn f() { let d = read(pawn_of(pc), AShooterCharacter_RidingDino); }")).toHaveLength(1);
  });

  test("allows player_character, APrimalCharacter fields, and a binding that ends at the next fn", () => {
    const ok = [
      "fn a(pc: usize) {",
      "    let pawn = pawn_of(pc);",
      "    let s: u8 = read(pawn, APrimalCharacter_bIsDead);",
      "    let c = player_character(pc);",
      "    let w = read(c, AShooterCharacter_CurrentWeapon);",
      "}",
      "fn b(pawn: usize) {",
      "    let w = read(pawn, AShooterCharacter_CurrentWeapon);",
      "}",
      "fn c(pc: usize) {",
      "    let pawn = pawn_of(pc);",
      "    let pawn = player_character(pc);",
      "    let w = read(pawn, AShooterCharacter_CurrentWeapon);",
      "}",
    ].join("\n");
    expect(scanText("c.rs", ok)).toEqual([]);
  });
});
