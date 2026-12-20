import {expect,test} from "bun:test";
import {existsSync,mkdtempSync,utimesSync,writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {addresses,calleesOf,citations,codeOnly,isDriftScoped,numbersIn,portCheckNote,portHash,portLines,readPortTree,rustPorts,scanFile,withPortLock,type PortCheck} from "./stock-drift.ts";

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

test("movement call tree follows qualified, same-class and virtual calls on the component",()=>{
  const slots=new Map([[194,"UCharacterMovementComponent::SetMovementMode"],[282,"UCharacterMovementComponent::ComputePerchResult"],[10,"AActor::GetWorld"]]);
  const known=new Set(["UCharacterMovementComponent::CheckFall","UCharacterMovementComponent::PhysWalking"]);
  const text=[
    "void PhysWalking(UCharacterMovementComponent * this) {",
    "  UMovementComponent::SafeMoveUpdatedComponent(this,&d);",
    "  bVar11 = CheckFall(this,(FHitResult *)local_3f8);",
    "  (**(code **)(this->_padding_ + 0x610))(this,1);",
    "  lVar10 = this->_padding_;",
    "  cVar5 = (**(code **)(lVar10 + 0x8d0))();",
    "  (**(code **)(this->CharacterOwner->_padding_ + 0xe90))();",
    "  (**(code **)(this->_padding_ + 0x50))(this);",
    "  FVector::operator+(this,&x);",
    "}",
  ].join("\n");
  expect(calleesOf("UCharacterMovementComponent::PhysWalking",text,n=>known.has(n),slots).calls).toEqual([
    "UCharacterMovementComponent::CheckFall",
    "UCharacterMovementComponent::ComputePerchResult",
    "UCharacterMovementComponent::SetMovementMode",
    "UMovementComponent::SafeMoveUpdatedComponent",
  ]);
});

test("committed movement tree covers the stock server movement path and checks go stale when Rust changes",()=>{
  const tree=readPortTree()!;
  const names=new Set(tree.rows.map(r=>r.name));
  for (const n of ["ServerMove_Implementation","ServerMoveHandleClientError","MoveAutonomous","PerformMovement","PhysWalking","PhysFalling","PhysSwimming","PhysFlying","FindFloor","StepUp","CheckFall"])
    expect(names.has("UCharacterMovementComponent::"+n)).toBe(true);
  for (const n of ["UShooterCharacterMovement::ResolvePenetrationImpl","UShooterCharacterMovement::SlideAlongSurface","UShooterCharacterMovement::PhysCustom","APrimalCharacter::UpdateSwimmingState"])
    expect(names.has(n)).toBe(true);
  expect(names.size).toBe(tree.rows.length);
  const name="UCharacterMovementComponent::PhysWalking";
  const rust=rustPorts(tree.rows).get(name)!;
  expect(rust.length).toBeGreaterThan(0);
  const status=(check?:PortCheck)=>portLines({...tree,rows:tree.rows.map(r=>r.name===name?{...r,check}:r)}).find(l=>l.name===name)!.status;
  expect(status(undefined)).toBe("ported");
  expect(status({by:"t",date:"d",kind:"port",hash:portHash(rust)})).toBe("verified");
  expect(status({by:"t",date:"d",kind:"port",hash:"0000000000000000"})).toBe("stale");
  expect(status({by:"t",date:"d",kind:"not-needed",hash:"",note:"client only"})).toBe("not-needed");
});

test("port verify writes the check as a shared portmap note",()=>{
  expect(portCheckNote("UCharacterMovementComponent::CanWalkOffLedges",{by:"reviewer",date:"d",hash:"h",kind:"port"},["modes.rs::can_walk_off_ledges"]))
    .toBe("Checked line by line against stock by reviewer: Rust matches UCharacterMovementComponent::CanWalkOffLedges branch for branch. Rust: modes.rs::can_walk_off_ledges (rust-loop port verify; editing the Rust marks it stale).");
  expect(portCheckNote("X::Y",{by:"r",date:"d",hash:"",kind:"not-needed",note:"client only"},[])).toBe("Not needed on the server: client only. Recorded by r (rust-loop port verify).");
});

test("parallel port verify runs never overwrite each other",()=>{
  const dir=mkdtempSync(join(tmpdir(),"port-lock-"));
  const lock=join(dir,"x.lock");
  let inside=0, overlap=false;
  const run=()=>withPortLock(()=>{ inside++; if (inside>1) overlap=true; inside--; return 1; },lock);
  expect(run()+run()).toBe(2);
  expect(overlap).toBe(false);
  expect(existsSync(lock)).toBe(false);
  // A held lock refuses at once instead of overwriting another reviewer's check.
  writeFileSync(lock,"");
  expect(()=>withPortLock(()=>0,lock)).toThrow(/rerun/);
  // A lock left by a crashed reviewer more than a minute ago is taken over.
  writeFileSync(lock,"");
  const old=new Date(Date.now()-120_000);
  utimesSync(lock,old,old);
  expect(withPortLock(()=>7,lock)).toBe(7);
  expect(existsSync(lock)).toBe(false);
});
