import {expect,test} from "bun:test";
import {recordedIndices,reindex,updateDinoRanges,updateInheritedRanges} from "./wire-indices.ts";
import {apiSummary,quick} from "./rust-quick.ts";
import {mkdirSync,mkdtempSync,readFileSync,rmSync,writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";

const dump="N\tRoot\t0\t1\t-\nF\t0\tP\tBase\nN\tA\t1\t3\tRoot\nF\t1\tR\tFire\nF\t2\tP\tClip\nF\t3\tR\tReload\n";
const gen=[
  "pub const EXTRA_GEN_CLASSES: &[GenClassSpec] = &[",
  'GenClassSpec { class_path: "B", short_name: "B", super_class: Some("A"), fields_base: 3, field_count: 1, max_field_index: 4, rpcs: B_RPCS, fields: B_FIELDS },',
  'GenClassSpec { class_path: "A", short_name: "A", super_class: Some("Root"), fields_base: 1, field_count: 2, max_field_index: 3, rpcs: A_RPCS, fields: A_FIELDS },',
  "];",
  'const A_RPCS: &[GenRpc] = &[GenRpc { field_net_index: 2, name: "Fire" }, GenRpc { field_net_index: 1, name: "Reload" }];',
  'const B_RPCS: &[GenRpc] = &[GenRpc { field_net_index: 3, name: "Child" }];',
].join("\n");
test("quick discovers local evidence, catches swapped calls without rewriting, and refuses missing inputs",()=>{
  const root=mkdtempSync(join(tmpdir(),"rpc-quick-"));
  try {
    const dir=join(root,"games/evolved/ark-server-net/src"), net=join(root,"target/net/netrec-small");
    mkdirSync(dir,{recursive:true});
    mkdirSync(net,{recursive:true});
    const source=join(dir,"gen_layouts.rs"),file=join(net,"net-layout.txt");
    writeFileSync(source,gen);
    writeFileSync(join(dir,"stock_layouts.rs"),"");
    expect(()=>quick(root,"no-cargo",[])).toThrow("Unverified");
    writeFileSync(file,dump);
    expect(()=>quick(root,"no-cargo",["--write",file])).toThrow("Usage");
    expect(quick(root,"no-cargo",[])).toBe(1);
    expect(readFileSync(source,"utf8")).toBe(gen);
    writeFileSync(source,reindex(gen,"",recordedIndices([dump])).gen);
    expect(quick(root,"no-cargo",[file])).toBe(0);
    writeFileSync(file,"");
    expect(()=>quick(root,"no-cargo",["--api"])).toThrow("Empty class dump");
  } finally {rmSync(root,{recursive:true,force:true});}
});
test("startup map keeps missing methods, unresolved classes and collisions distinct across dumps",()=>{
  const map=(status:string)=>"class\tdeclared_by\trpc\tstock_id\trust_id\trust_name_at_stock_id\tstock_max\trust_max\tstatus\n"+
    "Child\tWeapon\tFire\t48\t\t\t56\t\t"+status+"\n";
  expect(apiSummary([map("same-index")]).code).toBe(0);
  expect(apiSummary([map("spawn-table")])).toMatchObject({code:0,matched:0,spawned:1});
  expect(apiSummary([map("inherited-table")])).toMatchObject({code:0,matched:0,inherited:1});
  const unknown=map("no-direct-table").replace("Child\tWeapon","Weapon\tWeapon");
  expect(apiSummary([unknown,unknown])).toMatchObject({code:2,unchecked:["Weapon.Fire"],unresolvedClasses:["Weapon"]});
  expect(apiSummary([map("no-direct-table")])).toMatchObject({code:2,missing:[],unresolved:1});
  expect(apiSummary(["missing","missing","no-direct-table","collision"].map(map)))
    .toMatchObject({code:1,missing:["Weapon.Fire"],unresolved:1,drift:["collision Child.Fire at 48"]});
  expect(()=>apiSummary([""])).toThrow();
  expect(()=>apiSummary([map("unknown")])).toThrow();
});
test("the Blueprint range includes inherited fields, even when the leaf adds none",()=>{
  const root="/Game/PrimalEarth/CoreBlueprints/Dino_Character_BP.Dino_Character_BP_C";
  const parent="/Game/PrimalEarth/Dinos/Base.Base_C", child="/Game/PrimalEarth/Dinos/Leaf.Leaf_C";
  const source="N\t"+root+"\t0\t1\t-\nF\t0\tR\tRun\n";
  const extra="N\t"+parent+"\t1\t2\t"+root+"\nF\t1\tP\tShield\nF\t2\tR\tStop\n";
  const all=recordedIndices([source+extra+"N\t"+child+"\t3\t0\t"+parent+"\n"]);
  const result=updateDinoRanges("",all);
  expect(result).toContain('("'+child+'", 3, 3)');
  expect(updateDinoRanges(result,recordedIndices([source+extra]))).toBe(result);
});
test("structure RPCs inherit through property-only parents but cannot skip an unknown method",()=>{
  const root="/Script/ShooterGame.PrimalStructure", parent="/Game/M/A.A_C", leaf="/Game/M/B.B_C";
  const source="N\t"+root+"\t0\t1\t-\nF\t0\tR\tOpen\nN\t"+parent+"\t1\t1\t"+root+
    "\nF\t1\tP\tColor\nN\t"+leaf+"\t2\t0\t"+parent+"\n";
  const ranges=updateInheritedRanges("",recordedIndices([source]));
  expect(ranges).toContain('("'+leaf+'", "PrimalStructure", 2, 2)');
  expect(updateInheritedRanges(ranges,recordedIndices([dump]))).toBe(ranges);
  const changed=updateInheritedRanges(ranges,recordedIndices([source.replace("P\tColor","R\tColor")]));
  expect(changed).toContain('("'+leaf+'", 1, "'+parent+'", "Color")');
  expect(changed).toContain('("'+parent+'", 1, "'+parent+'", "Color")');
  expect(updateInheritedRanges(changed,recordedIndices([source]))).toBe(ranges);
});
test("recorded RPC numbers include properties and inherited ranges",()=>{
  const prior='StockRpcSpec { field_net_index: 1, name: "Reload", owner_class: "A" }';
  const tables=recordedIndices([dump,dump]);
  const run=reindex(gen,prior,tables);
  expect(run.gen).toContain('field_net_index: 1, name: "Fire"');
  expect(run.gen).toContain('field_net_index: 3, name: "Reload"');
  expect(run.gen).toContain('field_net_index: 4, name: "Child"');
  expect(run.stock).toContain('field_net_index: 3, name: "Reload"');
  expect(reindex(run.gen,run.stock,tables)).toEqual(run);
});
test("fail before writing ambiguous, partial or changed RPC tables",()=>{
  expect(()=>recordedIndices([dump,dump.replace("Fire","Other")])).toThrow("Conflicting");
  expect(()=>recordedIndices([dump.replace("F\t3\tR","F\t1\tR")])).toThrow("Invalid recorded field");
  expect(()=>recordedIndices([dump.slice(0,dump.lastIndexOf("F\t"))])).toThrow("Incomplete");
  expect(()=>reindex(gen,"",recordedIndices([dump.replace("Fire","Gone")]))).toThrow("No valid index");
});
