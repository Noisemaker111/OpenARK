import {expect,test} from "bun:test";
import {mkdtempSync,rmSync,writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {lowerStructured} from "./structured.ts";
import {lowerZeroGuard,zeroFields} from "./float-guards.ts";

const caller={name:"Run",rva:0x100,signature:"int Run(int param_1)"};
const next={name:"Observe",rva:0x200,signature:"int Observe(int param_1, int param_2)"};
const lower=(body:string)=>lowerStructured(caller,"100_80",body,[next],"__cdecl",()=>undefined);

test("compile and run nested branches and loops with the original call order",()=>{
  const result=lower(`
    int sum;
    int i;
    int j;
    sum = 0;
    if (param_1 < 0) return -1;
    for (i = 0; i < param_1; i++) {
      if (i == 1) continue;
      j = 0;
      do {
        j++;
        if (j == 2) continue;
        if (i == 3 && j == 3) break;
        sum = Observe(sum,i * 10 + j);
      } while (j < 3);
    }
    i = 0;
    while (i < param_1) {
      i++;
      if (i == 2) return sum;
    }
    return sum;
  `);
  expect(result.blocker).toBeUndefined();
  expect(result.symbols).toEqual(["dep_200_44_4"]);
  expect(result.control).toEqual(["branch","loop"]);
  const switchMethod={name:"Choose",rva:0x300,signature:"int Choose(int param_1)"};
  const chosen=lowerStructured(switchMethod,"300_40",`
    int i;
    int sum;
    sum = 0;
    for (i = 0; i < param_1; i++) {
      switch (i) {
        case 0: sum += 1;
        case 1: sum += 2; break;
        case 2: continue;
        default: sum += 4;
      }
      sum += 10;
    }
    return sum;
  `,[],"__cdecl",()=>undefined);
  expect(chosen.blocker).toBeUndefined();
  const skipMethod={name:"Skip",rva:0x400,signature:"int Skip(int param_1)"};
  const skipped=lowerStructured(skipMethod,"400_40",`
    int sum = 10;
    if (param_1 < 0) goto LAB_ab;
    int add = param_1 + 1;
    sum += add;
    if (param_1 == 2) goto LAB_cd;
    sum += add;
    LAB_ab:
    sum += 1;
    LAB_cd:
    return sum;
  `,[],"__cdecl",()=>undefined);
  expect(skipped.blocker).toBeUndefined();
  const flags=lowerStructured({name:"Flags::Finish",rva:0x500,
    signature:"int Finish(Flags * this, bool param_1)"},"500_32",`
    while (this->Pending != false) {
      this->Pending = false;
      this->Ready = param_1;
    }
    this->Saved = this->Ready;
    if (this->Ready == true) return (int)this->Ready;
    return 0;
  `,[],"__thiscall",owner=>owner==="Flags"?{size:6,fields:[
    {owner,name:"Pending",offset:0,size:4,tyName:"U32:1@bit3",bitfield:[3,1]},
    {owner,name:"Ready",offset:4,size:1,tyName:"Bool8"},
    {owner,name:"Saved",offset:5,size:1,tyName:"Bool8"},
  ]}:undefined);
  expect(flags.blocker).toBeUndefined();
  expect(flags.control).toEqual(["loop","branch"]);
  const scan=lowerStructured({name:"Scan",rva:0x600,
    signature:"uint Scan(UShort * param_1, int param_2)"},"600_32",`
    ushort * values;
    int i;
    uint sum;
    values = param_1 + 1;
    sum = (uint)values[-1];
    for (i = 0; i < param_2 && values[i] != 0; ++i) {
      if (i == 1) continue;
      sum += (uint)*(values + i);
    }
    return sum;
  `,[],"__cdecl",()=>undefined);
  expect(scan.blocker).toBeUndefined();
  const mask=lowerStructured({name:"Mask",rva:0x710,signature:"bool Mask(int param_1)"},"710_16",
    "return (param_1 & 0xfffffffdU) == 0;",[],"__cdecl",()=>undefined);
  const range=lowerStructured({name:"InRange",rva:0x720,signature:"bool InRange(int param_1)"},"720_16",
    "return param_1 - 200U < 200;",[],"__cdecl",()=>undefined);
  const wide=lowerStructured({name:"Wide",rva:0x730,signature:"ulong64 Wide(ulong64 param_1)"},"730_16",
    "return ((param_1 + 01UL) & 0x8000000000000000ULL) | -01U;",[],"__cdecl",()=>undefined);
  const lookup={name:"Table::Find<Pair<int,Box<int>>>",rva:0x810,
    signature:"int Find<Pair<int,Box<int>>>(Pair<int,Box<int>> * param_1, FName param_2)"};
  const boundName=lowerStructured({name:"BoundName",rva:0x800,
    signature:"int BoundName(Pair<int,Box<int>> * param_1, FName param_2)"},"800_32",`
      if (param_2.ComparisonIndex < 0 || param_2.Number == 0) return -1;
      return Table::Find<Pair<int,Box<int>>>(param_1,param_2);
  `,[lookup],"__cdecl",name=>name==="FName"?{size:8,fields:[
    {owner:name,name:"ComparisonIndex",offset:0,size:4,tyName:"I32"},
    {owner:name,name:"Number",offset:4,size:4,tyName:"U32"},
  ]}:undefined);
  expect(boundName.blocker).toBeUndefined();
  expect(boundName.symbols).toEqual(["dep_810_88_4"]);
  const itemClass="TSubclassOf<Item>";
  const selectClass=lowerStructured({name:"SelectClass",rva:0x840,
    signature:`UClass * SelectClass(${itemClass} param_1, UClass * param_2)`},"840_32",`
      TSubclassOf<Item> selected;
      selected.Class = param_1.Class;
      if (selected.Class == (UClass *)0x0) selected.Class = param_2;
      return selected.Class;
  `,[],"__cdecl",name=>name===itemClass?{size:8,fields:[
    {owner:name,name:"Class",offset:0,size:8,tyName:"UClass*"},
  ]}:undefined);
  expect(selectClass.blocker).toBeUndefined();
  const inventoryItem=inventorySlot("TSizedHeapAllocator<32,FMemory>::ForElementType<Item *>");
  expect(inventoryItem.blocker).toBeUndefined();
  expect(inventoryItem.fields).toContain("TSizedHeapAllocator<32,FMemory>::ForElementType<Item *>::Data");
  const namedLoop=lowerStructured({name:"NamedLoop",rva:0x860,signature:"int NamedLoop(int param_1)"},"860_32",`
    int sum = 0;
    LAB_a:
    if (param_1 > 0) {
      sum += param_1;
      param_1--;
      if (sum > 6) goto LAB_b;
      goto LAB_a;
    } else {
      LAB_b:
      sum += 10;
    }
    return sum;
  `,[],"__cdecl",()=>undefined);
  expect(namedLoop.blocker).toBeUndefined();
  expect(namedLoop.control).toEqual(["loop","branch"]);
  expect(mask.blocker).toBeUndefined();
  expect(range.blocker).toBeUndefined();
  expect(wide.blocker).toBeUndefined();
  if (!result.rust || !chosen.rust || !skipped.rust || !flags.rust || !scan.rust || !mask.rust || !range.rust ||
      !wide.rust || !boundName.rust || !selectClass.rust || !inventoryItem.rust || !namedLoop.rust)
    throw Error("Expected all control-flow fixtures to lower");
  const directory=mkdtempSync(join(tmpdir(),"openark-structured-"));
  try {
    const file=join(directory,"candidate.rs");
    writeFileSync(join(directory,"Cargo.toml"),`
      [package]
      name = "openark-structured-test"
      version = "0.0.0"
      edition = "2024"
      [[bin]]
      name = "candidate"
      path = "candidate.rs"
    `);
    writeFileSync(file,result.rust+chosen.rust+skipped.rust+flags.rust+scan.rust+mask.rust+range.rust+wide.rust+
      boundName.rust+selectClass.rust+inventoryItem.rust+namedLoop.rust+`
      static CALLS: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
      #[unsafe(export_name = "dep_200_44_4")]
      pub extern "C" fn observe(prior: i32, item: i32) -> i32 {
        CALLS.lock().unwrap().push(item);
        prior + item
      }
      #[unsafe(export_name = "dep_810_88_4")]
      pub extern "C" fn lookup(table: u64, name: u64) -> i32 {
        assert_eq!(table, 42);
        assert_eq!(name, 0x8000_0000_0000_0007);
        17
      }
      fn main() {
        for (count, expected, calls) in [
          (-1, -1, &[][..]),
          (0, 0, &[][..]),
          (1, 4, &[1, 3][..]),
          (4, 79, &[1, 3, 21, 23, 31][..])
        ] {
          assert_eq!(unsafe { flow_100_80_4_4(count) }, expected);
          assert_eq!(CALLS.lock().unwrap().as_slice(), calls);
          CALLS.lock().unwrap().clear();
        }
        for (input, result) in [(0, 0), (1, 13), (2, 25), (3, 25), (4, 39)] {
          assert_eq!(unsafe { port_300_40(input) }, result);
        }
        for (input, result) in [(-1, 11), (0, 13), (2, 13), (3, 19)] {
          assert_eq!(unsafe { port_400_40(input) }, result);
        }
        for (bits, ready, input, result, saved) in [
          (0x8a, 1, false, 0, 0), (0x8a, 0, true, 1, 1), (0x82, 1, false, 1, 1), (0x82, 0x80, false, 1, 0x80)
        ] {
          let mut native: [u8; 6] = [bits, 0x45, 0x27, 0xff, ready, 0];
          assert_eq!(unsafe { port_500_32(native.as_mut_ptr() as u64, input) }, result);
          assert_eq!(native, [0x82, 0x45, 0x27, 0xff, saved, saved]);
        }
        let values = [256u16, 4, 12, 3, 0, 91];
        for (count, expected) in [(0, 256), (1, 260), (2, 260), (3, 263), (5, 263)] {
          assert_eq!(unsafe { port_600_32(values.as_ptr() as u64, count) }, expected);
        }
        for (input, expected) in [(i32::MIN, false), (-1, false), (0, true), (1, false), (2, true), (3, false)] {
          assert_eq!(unsafe { port_710_16(input) }, expected);
        }
        for (input, expected) in [(-1, false), (199, false), (200, true), (399, true), (400, false)] {
          assert_eq!(unsafe { port_720_16(input) }, expected);
        }
        assert_eq!(unsafe { port_730_16(u64::MAX) }, 0xffff_ffff);
        assert_eq!(unsafe { port_730_16(0x7fff_ffff_ffff_ffff) }, 0x8000_0000_ffff_ffff);
        assert_eq!(unsafe { flow_800_32_88_4(42, 7) }, -1);
        assert_eq!(unsafe { flow_800_32_88_4(42, 0x8000_0000_8000_0007) }, -1);
        assert_eq!(unsafe { flow_800_32_88_4(42, 0x8000_0000_0000_0007) }, 17);
        assert_eq!(unsafe { port_840_32(0x8000_0000_0000_0007, 1) }, 0x8000_0000_0000_0007);
        assert_eq!(unsafe { port_840_32(0, 0x8000_0000_0000_0007) }, 0x8000_0000_0000_0007);
        let items = [0x47_u64, 0x8000_0000_0000_0057, 0x67];
        let slots = [items.as_ptr() as u64, 0x3456_7890_0000_0002];
        for (index, expected) in [(-1, 0), (0, items[0]), (1, items[1]), (2, 0)] {
          assert_eq!(unsafe { port_850_32(slots.as_ptr() as u64, index) }, expected);
        }
        for (count, expected) in [(-1, 10), (0, 10), (3, 16), (4, 17), (8, 18)] {
          assert_eq!(unsafe { port_860_32(count) }, expected);
        }
      }
    `);
    const cargo=process.platform==="win32"?"cargo.exe":"cargo";
    const run=Bun.spawnSync([cargo,"run","--quiet","--offline","--target-dir",join(directory,"target")],
      {cwd:directory,stderr:"pipe"});
    if (run.exitCode!==0) throw Error(run.stderr.toString());
  } finally {
    rmSync(directory,{recursive:true,force:true});
  }
});

function inventorySlot(allocator:string,dataOffset=0) {
  return lowerStructured({name:"Slot",rva:0x850,signature:"Item * Slot(Inventory * param_1, int param_2)"},"850_32",`
      if (param_2 < 0 || param_2 >= param_1->Items.ArrayNum) return (Item *)0x0;
      return *(Item **)((longlong)param_1->Items.AllocatorInstance + (longlong)param_2 * 8);
    `,[],"__cdecl",owner=>{
    if (owner==="Inventory") return {size:16,fields:[{owner,name:"Items",offset:0,size:16,tyName:"Slots"}]};
    if (owner==="Slots") return {size:16,fields:[
      {owner,name:"AllocatorInstance",offset:0,size:8,tyName:allocator},
      {owner,name:"ArrayNum",offset:8,size:4,tyName:"I32"},
      {owner,name:"ArrayMax",offset:12,size:4,tyName:"I32"},
    ]};
    if (owner===allocator) return {size:8,fields:[
      {owner,name:"Data",offset:dataOffset,size:8,tyName:"FScriptContainerElement*"},
    ]};
  });
}

test("allocator casts require the heap layout with the inherited pointer at zero",()=>{
  expect(inventorySlot("TSizedHeapAllocator<32,FMemory>::ForElementType<Item *>",4).blocker)
    .toContain("incompatible scalar types");
  expect(inventorySlot("TSizedInlineAllocator<1,32,Heap>::ForElementType<Item *>").blocker)
    .toContain("incompatible scalar types");
});

test("unresolved branches fail the whole candidate",()=>{
  for (const body of [
    "if (param_1) return Missing(param_1); return 0;",
    "if (param_1) continue; return 0;",
    "LAB_1: param_1--; LAB_2: if (param_1 > 0) goto LAB_1; if (param_1 < 0) goto LAB_2; return 0;",
    "if (param_1) goto LAB_1; if (param_1 < 0) { LAB_1: return 1; } return 0;",
    "if (param_1) { param_1++; LAB_1: return 1; } else { goto LAB_1; }",
    "while (param_1) { return Observe(param_1); } return 0;",
    "for (;;) { if (param_1) return; }",
  ]) expect(lower(body).blocker).toBeDefined();
});

test("pointer offsets require an indexed element width and an integral index",()=>{
  const offset=(type:string,body:string)=>lowerStructured({name:"Read",rva:0x700,
    signature:"int Read("+type+" * param_1)"},"700_32",body,[],"__cdecl",()=>undefined);
  expect(offset("void","return param_1[0];").blocker).toBe("unknown pointer element size void");
  expect(offset("float","return (int)param_1[0.5f];").blocker).toBe("unsupported pointer offset");
  expect(offset("short","ushort * p = param_1; return (int)*p;").blocker).toBeDefined();
});

test("aggregate ABI requires the explicit return buffer in the Win64 slot",()=>{
  const layout=(owner:string)=>owner==="Vector"?{size:4,fields:[
    {owner,name:"X",offset:0,size:4,tyName:"F32"},
  ]}:undefined;
  const body="__return_storage_ptr__->X = param_1; return __return_storage_ptr__;";
  const compile=(signature:string)=>lowerStructured({name:"Owner::Copy",rva:0x820,signature},"820_32",body,[],"__thiscall",layout);
  expect(compile("Vector Copy(Owner * this, Vector * __return_storage_ptr__, float param_1)").rust)
    .toContain("fn port_820_32(mut p0: u64, mut p1: u64, mut p2: f32) -> u64");
  expect(compile("Vector Copy(Owner * this, float param_1, Vector * __return_storage_ptr__)").blocker).toBe("function signature or ABI");
  expect(compile("Vector Copy(Owner * this, Other * __return_storage_ptr__, float param_1)").blocker).toBe("function signature or ABI");
  expect(compile("Vector Copy(Owner * this, float param_1)").blocker).toBe("function signature or ABI");
});

test("enum bytes keep the wrapper field and the use-site storage offset",()=>{
  const role="TEnumAsByte<enum ENetRole>";
  const layout=(owner:string)=>owner==="Actor"?{size:8,fields:[
    {owner,name:"RemoteRole",offset:2,size:1,tyName:role},
    {owner,name:"Role",offset:5,size:1,tyName:role},
  ]}:owner===role?{size:1,fields:[
    {owner,name:"Value",offset:0,size:1,tyName:"UChar"},
  ]}:undefined;
  const method={name:"Actor::Authority",rva:0x830,signature:"bool Authority(Actor * this)"};
  const result=lowerStructured(method,"830_16","return (byte)this->field_0x5 == this->RemoteRole.Value;",
    [],"__thiscall",layout);
  expect(result.blocker).toBeUndefined();
  expect(result.fields).toEqual(["Actor::Role","Actor::RemoteRole",role+"::Value"]);
  expect(lowerStructured(method,"830_16","return (byte)this->field_0x0 == 3;",
    [],"__thiscall",layout).blocker).toContain("unmapped or ambiguous member");
});

test("virtual calls require the actual receiver, ABI and arguments",()=>{
  const method={name:"Weapon::Refresh",rva:0x870,signature:"void Refresh(Weapon * this)"};
  const body=`
    int count;
    count = (**(code **)(this->Item->field_0x0 + 0x2e8))(this->Item);
    if (count != this->Ammo) {
      this->Ammo = count;
      (**(code **)(this->field_0x0 + 0x7c0))(this,0,0,0);
    }
    return;
  `;
  const layout=(owner:string)=>owner==="Weapon"?{size:24,fields:[
    {owner,name:"Item",offset:8,size:8,tyName:"Item*"},
    {owner,name:"Ammo",offset:16,size:4,tyName:"I32"},
  ]}:undefined;
  const resolve=(owner:string,slot:number)=>owner==="Item" && slot===93?
    {name:"Item::Quantity",rva:0x880,signature:"int Quantity(Item * this)",abi:"8_4"}:
    owner==="Weapon" && slot===248?
      {name:"Actor::Force",rva:0x890,signature:"void Force(Actor * this, bool param_1, bool param_2, bool param_3)",abi:"8111_0"}:undefined;
  const translate=(text:string)=>lowerStructured(method,"870_32",text,[],"__thiscall",layout,resolve);
  const route=translate(body);
  expect(route.blocker).toBeUndefined();
  expect(route.virtualCalls?.map(v=>[v.owner,v.slot,v.abi])).toEqual([["Item",93,"8_4"],["Weapon",248,"8111_0"]]);
  expect(route.rust).toContain("fn(u64, bool, bool, bool) -> ()");
  expect(translate(body.replace("this,0,0,0","this,0,0")).blocker).toContain("slot or ABI");
  expect(translate(body.replace("))(this->Item);","))(this);")).blocker).toContain("virtual receiver");
  expect(translate(body.replace("0x2e8","0x2e0")).blocker).toContain("slot or ABI");
  expect(translate(body.replace("field_0x0","_padding_")).blocker).toContain("virtual receiver");
});

test("native floating guards must agree with the indexed field order and widths",()=>{
  const layout=(owner:string)=>owner==="Shape"?{size:16,fields:[
    {owner,name:"Radius",offset:4,size:4,tyName:"F32"},
    {owner,name:"Height",offset:8,size:8,tyName:"F64"},
  ]}:undefined;
  const fields=zeroFields("bool IsZero(Shape * this)",
    "if ((this->Radius == 0.0) && (this->Height == 0.0)) { return true; } return false;",layout);
  expect(fields).toEqual([{offset:4,width:4},{offset:8,width:8}]);
  const lowered=lowerZeroGuard("900_80",fields!,"4:4:0:1 8:8:1:0");
  expect(lowered).toContain("ucomiss xmm0, dword ptr");
  expect(lowered).toContain("comisd xmm0, qword ptr");
  expect(lowered).toContain("setnp {ordered}");
  expect(lowerZeroGuard("900_80",fields!,"8:8:1:0 4:4:0:1")).toBeUndefined();
  expect(zeroFields("bool IsZero(Shape * this)","return this->Radius != 0.0;",layout)).toBeUndefined();
});

test("a decompiled operator template binds only to its indexed call target",()=>{
  const caller={name:"Uses",rva:0x910,signature:"bool Uses(int param_1,int param_2)"};
  const target={name:"operator==<int,int>",rva:0x920,
    signature:"bool operator==<int,int>(int param_1, int param_2)"};
  const body="return operator==<int,int>(param_1,param_2);";
  expect(lowerStructured(caller,"910_40",body,[target],"__cdecl",()=>undefined).symbols).toEqual(["dep_920_44_1"]);
  expect(lowerStructured(caller,"910_40",body,[{...target,name:"operator!=<int,int>"}],"__cdecl",()=>undefined).blocker)
    .toBeDefined();
});
