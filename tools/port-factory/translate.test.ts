import {expect,test} from "bun:test";
import {createHash} from "node:crypto";
import {readMemberOffsets,restoreMemberOffsets} from "./member-offsets.ts";
import {lower} from "./lower.ts";
import {sources,bodyOf,checkResults} from "./translate.ts";
import {dependencyClosure,frontier,lowerCalls} from "./calls.ts";
import {lowerEnumByteComparison,sameSourceName} from "./enum-byte.ts";

test("bind folded enum byte operators and retain the full Win64 comparison argument",()=>{
  const indexed="TEnumAsByte<enum ENetRole>::operator==", native="TEnumAsByte<enum_ENetRole>::operator==";
  expect(sameSourceName(indexed,native)).toBe(true);
  expect(sameSourceName(indexed,native.replace("ENetRole","EMovementMode"))).toBe(false);
  const signature="bool operator==(void * this, ENetRole param_1)";
  const compare="undefined3 hi; return (uint)*(byte *)this == CONCAT31(hi,param_1);";
  const lower=(body:string)=>lowerEnumByteComparison(native,signature,"1_32",body);
  expect(lower(compare)?.rust).toContain("u32::from(unsafe { storage.read() }) == value");
  expect(lower(compare.replace("byte *","uint *"))).toBeUndefined();
  expect(lower(compare.replace("CONCAT31(hi,param_1)","param_1"))).toBeUndefined();
});

test("recover each padding use only for the matching executable and original function text",()=>{
  const build="a".repeat(64), source="if (self->_padding_ < 3) read(self->_padding_);";
  const first=source.indexOf("_padding_"), second=source.lastIndexOf("_padding_");
  const digest=createHash("sha256").update(source).digest("hex");
  const input=`${build}\n140010000\t${digest}\t${first}:304 ${second}:0\n`;
  const offsets=readMemberOffsets(input,build).get("140010000");
  expect(restoreMemberOffsets(source,offsets)).toBe("if (self->field_0x130 < 3) read(self->field_0x0);");
  expect(restoreMemberOffsets(source+" /* drift */",offsets)).toBe(source+" /* drift */");
  expect(()=>readMemberOffsets(input,"b".repeat(64))).toThrow("different executable");
  expect(()=>restoreMemberOffsets(source,{source:digest,members:[{at:first+1,offset:304}]})).toThrow("field token");
});

const caller={rva:0x100,name:"Actor::Use",signature:"int Use(Actor * this, int param_1)"};
const next={rva:0x200,name:"Actor::Next",signature:"int Next(Actor * this, int param_1)"};
const send={rva:0x300,name:"Base::Send",signature:"void Send(Base * this, int param_1, bool param_2)"};
const sequence="int iVar1; iVar1 = Next(this,param_1); Base::Send((Base *)this,iVar1,true); return iVar1;";
test("static functions have no implicit receiver and cannot masquerade as instance methods",()=>{
  const wrapper={name:"Run",signature:"int Run(int param_1)",rva:1};
  const target={name:"Use",signature:"int Use(int param_1)",rva:2};
  const body="int iVar1; iVar1 = Use(param_1); return iVar1;";
  expect(lowerCalls(wrapper,"1_20",body,[target],"__cdecl")?.symbol).toBe("flow_1_20_4_4");
  expect(lowerCalls(wrapper,"1_20",body,[target])).toBeUndefined();
  expect(lowerCalls(caller,"100_40",sequence,[send,next],"__cdecl")).toBeUndefined();
});
test("compile call order, constants, repeated calls and result forwarding from indexed declarations",()=>{
  const result=lowerCalls(caller,"100_40",sequence,[send,next])!;
  expect(result.symbol).toBe("flow_100_40_84_4");
  expect(result.symbols).toEqual(["dep_200_84_4","dep_300_841_0"]);
  expect(result.rust).toContain("dep_300_841_0(a0, v0, 1)");
  expect(lowerCalls(caller,"100_40",sequence.replace("return","Next(this,iVar1); return"),[next,send])?.edges)
    .toEqual([0x200,0x300,0x200]);
});
test("reject unknown, incompatible and partial call bodies and ambiguous overloaded targets",()=>{
  const tryBody=(text:string,targets=[next,send])=>lowerCalls(caller,"100_40",text,targets);
  for (const text of ["if (param_1) "+sequence,"this->item = 1; "+sequence,
    sequence.replace("Next(","Other::Next("),sequence.replace("this,param_1","param_1,this"),
    sequence.replace("true","iVar1"),sequence.replace("true","(bool)1"),sequence.replace("return iVar1","return unknown"),
    sequence.replace("int iVar1","bool iVar1"),sequence.replace("param_1","param_1 + 2"),sequence+"return;"])
    expect(tryBody(text)).toBeUndefined();
  expect(tryBody(sequence,[next])).toBeUndefined();
  expect(tryBody(sequence,[next,send,{...next,rva:0x400}])).toBeUndefined();
  expect(tryBody(sequence,[next,send,{...next,name:"Actor::Other",rva:0x400}])).toBeUndefined();
  expect(lowerCalls(caller,"101_40",sequence,[next,send])).toBeUndefined();
});
test("close only checked dependencies, including nested callers, never cycles or missing edges",()=>{
  const flow=(...targets:number[])=>({status:"call-flow",targets});
  const rows=new Map<number,{status:string;targets?:number[]}>([
    [1,flow(2,3)],[2,flow(3)],[3,{status:"identical"}],[4,flow(4)],[5,flow(6)],[6,flow(5)],
    [7,flow(8)],[9,flow(3,10)],[10,{status:"different"}],[11,{status:"unsupported-flow",targets:[3]}],
  ]);
  expect([...dependencyClosure(rows)].sort()).toEqual([1,2,3]);
  const groups=frontier(rows,dependencyClosure(rows));
  expect(groups.map(g=>[g.reason,g.affected])).toEqual([["recursive calls",3],["different",1],["outside selection",1]]);
});
test("the blocker map counts each waiting caller once across shared paths",()=>{
  const rows=new Map([ [1,{status:"call-flow",targets:[2,3,2]}],[2,{status:"call-flow",targets:[3]}] ]);
  expect(frontier(rows,new Set())).toEqual([{reason:"outside selection",affected:2,targets:[{rva:3,callers:[1,2]}]}]);
  const selected=new Map([[7,{status:"calls",blocker:"calls in structured bodies"}],[8,{status:"identical"}]]);
  expect(frontier(selected,new Set([8]),new Set([7,8]))).toEqual([
    {reason:"calls in structured bodies",affected:1,targets:[{rva:7,callers:[7]}]},
  ]);
});
test("recheck includes rejected candidates and rejects lost, changed and duplicated verdicts",()=>{
  const rows=new Map([[10,{status:"call-flow"}],[11,{status:"unsupported"}]]);
  const lines="a_32 call-flow\nb_16 unsupported";
  checkResults(lines,rows);
  for (const wrong of ["a_32 call-flow",lines+"\na_32 call-flow",lines.replace("unsupported","identical")])
    expect(()=>checkResults(wrong,rows)).toThrow();
});

const input={name:"Actor::Count",signature:"int Count(Actor * this)",tag:"1110_32",
  body:"return this->Items;",fields:[{owner:"Actor",name:"Items",offset:12,size:4,tyName:"I32"}],bytes:16};
test("bind overloads by address, line range and signature",()=>{
  const row="Actor::Count\t140001110\tsrc/a/Actor.c\t2\t4\tint Count(Actor * this)";
  const source=sources(row,0x140000000).get(0x1110)!;
  const lines=["","// Actor::Count @ 140001110","// "+input.signature,"int __thiscall Actor::Count(Actor *this)","{ return this->Items; }"];
  expect(bodyOf(lines,source)?.trim()).toBe(input.body);
  expect(bodyOf(lines,{...source,va:"140001120"})).toBeUndefined();
  expect(bodyOf(lines,{...source,line:1})).toBeUndefined();
  expect(sources(row+"\n"+row,0x140000000).get(0x1110)).toBeNull();
  expect(sources(row.replace("a/Actor","../Actor"),0x140000000).size).toBe(0);
});
test("lower only complete typed field expressions",()=>{
  expect(lower(input)?.rust).toContain("_gap_0: [u8; 12]");
  const method={...input,signature:"int Count(Actor * this, int param_1)"};
  expect(lower({...method,body:"return this->Items + param_1;"})?.rust).toContain("wrapping_add(p)");
  expect(lower({...method,signature:"void Count(Actor * this, int param_1)",body:"this->Items = param_1; return;"})?.rust).toContain("s.f_Items = p;");
  expect(lower({...input,fields:input.fields.concat(input.fields)})).toBeUndefined();
  expect(lower({...input,bytes:15})).toBeUndefined();
  for (const body of ["return this->Unknown;","return func();","side_effect(); return this->Items;",
    "return this->Items; return this->Items;","return this->Items / 0;","return this->_padding_;"])
    expect(lower({...input,body})).toBeUndefined();
});

test("generate typed branches from their complete native return paths",()=>{
  const method={...input,signature:"int Count(Actor * this, int param_1)"};
  const body="if (this->Items > param_1) { return this->Items; } return param_1;";
  const generated=lower({...method,body});
  expect(generated?.kind).toBe("branch");
  expect(generated?.rust).toContain("if s.f_Items > p {\n        s.f_Items\n    } else {\n        p\n    }");
  expect(lower({...method,body:body.replace("} return param_1;","} else { return param_1; }")})?.rust)
    .toBe(generated?.rust);
  const wrong=body.replace("Items >","Items <");
  expect(lower({...method,body:wrong})?.rust).toContain("if s.f_Items < p");
  for (const incomplete of [body.replace("return param_1;",""),body.replace("} return","} Call(); return"),
    body.replace("return this->Items;","return Bad();"),body.replace("this->Items > param_1","this->Items"),
    body.replace("return this->Items;","this->Items = param_1; return this->Items;")]) {
    expect(lower({...method,body:incomplete})).toBeUndefined();
  }
});
test("a Boolean field must use the mapped bit",()=>{
  const bit={...input,signature:"bool Count(Actor * this)",fields:[{...input.fields[0],tyName:"U32:1@bit9",bitfield:[9,1] as [number,number]}]};
  expect(lower(bit)?.rust).toContain("s.f_Items >> 9");
  bit.fields[0].bitfield[0]=32;
  expect(lower(bit)).toBeUndefined();
});

import {forwarder,slots,virtualMethods} from "./dispatch.ts";
test("virtual forwarding requires the exact target signature and slot",()=>{
  const row="V\tActor\tUse\t5";
  const sig=new Map([["Actor::Use","void Use(Actor * this, bool param_1)"]]);
  const resolve=(arg:string,tsv=row)=>forwarder("Actor::Request","void Request(Actor * this)",
    "(**(code **)(this->_padding_ + 0x28))(this,"+arg+"); return;","100_12",slots(tsv),sig);
  expect(resolve("1")?.rust).toContain("s.call_Use(true)");
  expect(resolve("0")?.rust).toContain("s.call_Use(false)");
  expect(resolve("2")).toBeUndefined();
  expect(resolve("1",row+"\n"+row)).toBeUndefined();
  expect(resolve("1",row.replace("Actor","Other"))).toBeUndefined();
  sig.set("Actor::Use","void Use(Actor * this, int param_1)");
  expect(resolve("1")).toBeUndefined();
});

test("primary dispatch uses the zero-offset PDB subobject and mangled signature",()=>{
  const primary={rva:0x11,name:"??_7Item@@6BObject@@@",className:"Item",slots:Uint32Array.of(0)};
  const secondary={rva:0x22,name:"??_7Item@@6BIWidget@@@",className:"Item",slots:Uint32Array.of(1)};
  const win={
    vtables:[primary,secondary],
    funcs:[
      {rva:0x100,pretty:"Item::Quantity",mangled:"?Quantity@Item@@UEAAHXZ"},
      {rva:0x200,pretty:"Item::Other",mangled:"?Other@Item@@UEAA_NXZ"},
    ],
  };
  const sdk={byName:new Map([
    ["Item",{name:"Item",size:16,fields:[],bases:[{offset:0,className:"Object"},{offset:8,className:"IWidget"}]}],
    ["Object",{name:"Object",size:8,fields:[],bases:[]}],
    ["IWidget",{name:"IWidget",size:8,fields:[],bases:[]}],
  ])};
  const source=(_:number,name:string)=>name==="Item::Quantity"?"int Quantity(Item * this)":undefined;
  expect(virtualMethods(win,sdk,source)("Item",0)).toEqual({
    name:"Item::Quantity",rva:0x100,signature:"int Quantity(Item * this)",abi:"8_4",
  });
  expect(virtualMethods({...win,vtables:[secondary]},sdk,source)("Item",0)).toBeUndefined();
  expect(virtualMethods({...win,vtables:[primary,primary]},sdk,source)("Item",0)).toBeUndefined();
  expect(dependencyClosure(new Map([[0x900,{status:"identical",virtualCalls:[
    {owner:"Item",slot:0,destination:"Item::Quantity",rva:0x100,abi:"8_4"},
  ]}]]))).toEqual(new Set());
});
