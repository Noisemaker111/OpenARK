import {expect,test} from "bun:test";
import {mkdtempSync,writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {addresses,citations,codeOnly,isDriftScoped,numbersIn,scanFile} from "./stock-drift.ts";

// A two-function decompile: PhysFalling stores 120.0 as raw float bits, as Ghidra prints it.
function decompile() {
  const dir=mkdtempSync(join(tmpdir(),"drift-"));
  writeFileSync(join(dir,"u.c"),[
    "// UCharacterMovementComponent::PhysFalling @ 1424c5760",
    "void PhysFalling(void) {",
    "  *pfVar1 = 200.0;",
    "  *(undefined4 *)(this + 4) = 0x42f00000;",
    "}",
    "// UCharacterMovementComponent::ServerMoveHandleClientError @ 1424d0000",
    "void ServerMoveHandleClientError(void) { if (err < 25.0) return; if (err < 300.0) return; }",
  ].join("\n"));
  const row=(name:string,address:string,line:number,lines:number)=>({name,address,file:"u.c",line,lines,signature:""});
  const rows=[row("UCharacterMovementComponent::PhysFalling","1424c5760",1,5),row("UCharacterMovementComponent::ServerMoveHandleClientError","1424d0000",6,2)];
  return {dir,rows:new Map(rows.map(r=>[r.name,[r]])),sorted:rows,cache:new Map()};
}

test("comments and strings never contribute literals or hide code", () => {
  const code=codeOnly('let a = 1.5; // 2.5 here\nlet s = "3.5"; /* 4.5 */ let c = \'x\';');
  expect(code).not.toMatch(/2\.5|3\.5|4\.5/);
  expect(code).toContain("1.5");
  expect(code.split("\n").length).toBe(2);
});

test("citations and both address spellings are read from comments", () => {
  expect(citations("/// `UCharacterMovementComponent::PhysFalling` and AActor::Tick, not std::mem")).toEqual(["UCharacterMovementComponent::PhysFalling","AActor::Tick"]);
  expect(addresses("(`0x024d5510`) or (`0x1424c5760`)")).toEqual([0x024d5510,0x24c5760]);
});

test("decompiled numbers include raw float bit patterns", () => {
  const n=numbersIn("x = 0x42f00000; y = 0.001; z = 7;");
  expect(n.has(120)).toBe(true);
  expect(n.has(Math.fround(0.001))).toBe(true);
  expect(n.has(7)).toBe(true);
});

test("each literal is judged against the stock function its own code cites", () => {
  const src=[
    "//! Module header cites nothing.",
    "/// Port of `UCharacterMovementComponent::PhysFalling`.",
    "fn phys_falling(v: &mut [f32; 3]) {",
    "    v[0] = 200.0;",
    "    v[2] = 120.0;",
    "    v[1] = 7.25;",
    "}",
    "",
    "/// Keeps players out of rubber-band loops near structures.",
    "fn handle_server_move(dt: f32) -> bool {",
    "    let max_horiz = 492.8 * 1.65 * dt.max(0.033) + 120.0;",
    "    max_horiz > 0.5",
    "}",
    "/// `UCharacterMovementComponent::ServerMoveHandleClientError` tolerance.",
    "const TOLERANCE: f32 = 25.0;",
    "#[cfg(test)]",
    "mod tests { fn t() { let x = 99.5; } }",
  ].join("\n");
  const lits=scanFile("games/evolved/ark-server/src/x.rs",src,decompile());
  expect(lits.map(l=>[l.line,l.fn,l.text,l.verdict])).toEqual([
    [4,"phys_falling","200.0","in-stock"],
    [5,"phys_falling","120.0","in-stock"],
    [6,"phys_falling","7.25","not-in-stock"],
    [11,"handle_server_move","492.8","uncited"],
    [11,"handle_server_move","1.65","uncited"],
    [11,"handle_server_move","0.033","uncited"],
    [11,"handle_server_move","120.0","uncited"],
    [15,"TOLERANCE","25.0","in-stock"],
  ]);
  // Without a decompile (CI), cited values cannot be read but uncited ones are still counted.
  expect(scanFile("x.rs",src,undefined).filter(l=>l.verdict==="uncited").length).toBe(4);
});

test("a nested helper does not inherit its parent's citation", () => {
  const src=[
    "/// `UCharacterMovementComponent::PhysFalling`.",
    "fn outer() -> f32 {",
    "    fn inner() -> f32 { 7.75 }",
    "    inner() + 200.0",
    "}",
  ].join("\n");
  expect(scanFile("x.rs",src,decompile()).map(l=>[l.fn,l.verdict])).toEqual([["inner","uncited"],["outer","in-stock"]]);
});

test("only production gameplay sources are in scope", () => {
  expect(isDriftScoped("games/evolved/ark-server/src/gameplay_world.rs")).toBe(true);
  expect(isDriftScoped("games/evolved/ark-movement/src/modes.rs")).toBe(true);
  expect(isDriftScoped("games/evolved/ark-server/src/tests.rs")).toBe(false);
  expect(isDriftScoped("games/evolved/ark-server/src/gameplay_world/tests/move.rs")).toBe(false);
  expect(isDriftScoped("games/evolved/ark-server/tests/e2e.rs")).toBe(false);
  expect(isDriftScoped("games/evolved/ark-net/src/lib.rs")).toBe(false);
});
