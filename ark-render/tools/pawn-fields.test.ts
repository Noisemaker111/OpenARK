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
    // The bench/combat shape: a raw `f.pawn` read feeding CurrentWeapon (Dec 13 fix).
    const combat = [
      "fn current_weapon(pc: *mut c_void) -> Option<*mut c_void> {",
      "    let pawn = unsafe { *((pc as *const u8).add(f.pawn) as *const *const u8) };",
      "    let w = unsafe { *(pawn.add(AShooterCharacter_CurrentWeapon) as *const *const u8) };",
      "}",
    ].join("\n");
    expect(scanText("combat.rs", combat).map((f) => f.line)).toEqual([3]);
  });

  test("catches the weapons tick shape (Stage 61.1): pawn sampled into a survivor-field reader", () => {
    const weapons = [
      "fn on_refused() {",
      "    let pawn = LOCAL_PAWN.load(Acquire);",
      "    let w: usize = rd(pawn, AShooterCharacter_CurrentWeapon);",
      "}",
      "fn sample(pawn: usize) -> Option<Sample> {",
      "    let w: usize = rd(pawn, AShooterCharacter_CurrentWeapon);",
      "    Some(Sample { weapon: w })",
      "}",
      "fn tick(pc: usize) {",
      "    let pawn: usize = rd(pc, AController_Pawn);",
      "    let s = sample(pawn);",
      "}",
    ].join("\n");
    const lines = scanText("weapons.rs", weapons).map((f) => f.line);
    expect(lines).toContain(3);
    expect(lines).toContain(6);
    expect(lines).toContain(11);
  });

  test("allows the Block 1 handle shape: survivor from player_character only", () => {
    const ok = [
      "fn tick(pc: usize) {",
      "    let survivor = crate::ue::player_character(pc as *mut c_void).map_or(0, |s| s.ptr() as usize);",
      "    let s = sample(survivor);",
      "    let w: usize = rd(survivor, AShooterCharacter_CurrentWeapon);",
      "}",
      "fn sample(survivor: usize) -> Option<Sample> {",
      "    let w: usize = rd(survivor, AShooterCharacter_CurrentWeapon);",
      "    Some(Sample { weapon: w })",
      "}",
    ].join("\n");
    expect(scanText("ok.rs", ok)).toEqual([]);
  });

  test("allows player_character, APrimalCharacter fields, and a binding that ends at the next fn", () => {
    const ok = [
      "fn a(pc: usize) {",
      "    let pawn = pawn_of(pc);",
      "    let s: u8 = read(pawn, APrimalCharacter_bIsDead);",
      "    let c = player_character(pc);",
      "    let w = read(c, AShooterCharacter_CurrentWeapon);",
      "}",
      "fn c(pc: usize) {",
      "    let pawn = pawn_of(pc);",
      "    let pawn = player_character(pc);",
      "    let w = read(pawn, AShooterCharacter_CurrentWeapon);",
      "}",
    ].join("\n");
    expect(scanText("c.rs", ok)).toEqual([]);
  });

  test("a pawn-named parameter is never a survivor (Block 1 naming rule)", () => {
    const bad = [
      "fn b(pawn: usize) {",
      "    let w = read(pawn, AShooterCharacter_CurrentWeapon);",
      "}",
    ].join("\n");
    expect(scanText("b.rs", bad).map((f) => f.line)).toEqual([2]);
  });
});
