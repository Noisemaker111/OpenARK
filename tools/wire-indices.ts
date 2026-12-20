// 4thwall check: this PC
// bun tools/wire-indices.ts [--write] <net-layout.txt> ...
// Derive indices only for existing RPC definitions. Never infer flags or
// signatures from a name. The compiled wire_api check catches missing RPCs.
import {readFileSync,writeFileSync} from "node:fs";
import {resolve} from "node:path";
type Layout={base:number;count:number;parent:string;fields:string[]};
export function recordedIndices(inputs:string[]) {
  const all=new Map<string,Layout>();
  for (const text of inputs) {
    const seen=new Map<string,Layout>();
    let current:Layout|undefined;
    for (const line of text.split(/\r?\n/)) {
      if (!/^[NF]\t/.test(line)) continue;
      const [tag,key,a,b,parent]=line.split("\t");
      if (tag==="N") {
        if (!key || !parent || seen.has(key) || !/^\d+$/.test(a) || !/^\d+$/.test(b) || +a + +b>65535)
          throw Error("Malformed or duplicate class "+key);
        current={base:+a,count:+b,parent,fields:[]};
        seen.set(key,current);
      } else {
        if (!current || !b || !/^[PR]$/.test(a) || key!==String(current.base+current.fields.length) ||
            current.fields.includes(a+":"+b)) throw Error("Invalid recorded field "+key);
        current.fields.push(a+":"+b);
      }
    }
    if (!seen.size) throw Error("Empty class dump");
    for (const [path,layout] of seen) {
      if (layout.fields.length!==layout.count) throw Error("Incomplete table "+path);
      const parent=seen.get(layout.parent);
      if (layout.base && (!parent || parent.base+parent.count!==layout.base)) throw Error("Wrong inherited range "+path);
      if (all.has(path) && JSON.stringify(all.get(path))!==JSON.stringify(layout)) throw Error("Conflicting recordings for "+path);
      all.set(path,layout);
    }
  }
  return all;
}

export function reindex(gen:string, stock:string, tables:Map<string,Layout>) {
  const start=gen.indexOf("pub const EXTRA_GEN_CLASSES:");
  const end=gen.indexOf("];",start);
  if (start<0 || end<0) throw Error("Missing extra class table");
  const specs=new Map<string,{parent:string;line:string;base:number;count:number;rpc:string}>();
  for (const [line,path,parent,base,count,max,rpc] of gen.slice(start,end).matchAll(/GenClassSpec \{ class_path: "([^"]+)", short_name: "[^"]+", super_class: Some\("([^"]+)"\), fields_base: (\d+), field_count: (\d+), max_field_index: (\d+), rpcs: (\w+), fields: \w+ \}/g)) {
    if (+base + +count!==+max || specs.has(path)) throw Error("Inconsistent source class "+path);
    specs.set(path,{parent,line,base:+base,count:+count,rpc});
  }
  if (!specs.size || specs.size!==(gen.slice(start,end).match(/GenClassSpec \{/g)??[]).length)
    throw Error("Unrecognized generated table format");
  const done=new Map<string,number>();
  const pending=new Set<string>();
  let observed=0;
  function apply(path:string):number {
    if (done.has(path)) return done.get(path)!;
    const spec=specs.get(path)!;
    if (pending.has(path)) throw Error("Parent cycle");
    pending.add(path);
    const sampled=tables.get(path);
    const base=specs.has(spec.parent)?apply(spec.parent):spec.base;
    if (sampled && (sampled.base!==base || sampled.parent!==spec.parent)) throw Error("Unexpected parent for "+path);
    const count=sampled?.count??spec.count, max=base+count;
    if (sampled || base!==spec.base) {
      if (sampled) observed++;
      const range="fields_base: "+base+", field_count: "+count+", max_field_index: "+max;
      gen=gen.replace(spec.line,spec.line.replace(/fields_base: \d+, field_count: \d+, max_field_index: \d+/,range));
      const at=gen.indexOf("const "+spec.rpc+": &[GenRpc] = &[");
      const stop=gen.indexOf("];",at);
      if (at<0 || stop<0) throw Error("Missing RPC list for "+path);
      const chunk=gen.slice(at,stop);
      const rewritten=chunk.replace(/field_net_index: (\d+), name: "([^"]+)"/g,(_,index,name)=>{
        const offset=sampled?sampled.fields.indexOf("R:"+name):Number(index)-spec.base;
        if (offset<0 || offset>=count) throw Error("No valid index for "+path+"."+name);
        return 'field_net_index: '+(base+offset)+', name: "'+name+'"';
      });
      if (chunk.split("GenRpc {").length!==chunk.split("field_net_index: ").length)
        throw Error("Malformed RPC list for "+path);
      gen=gen.slice(0,at)+rewritten+gen.slice(stop);
      const marker='class_path: "'+path+'",';
      const pos=stock.indexOf(marker);
      if (pos>=0) {
        const finish=stock.indexOf("};",pos);
        const part=stock.slice(pos,finish);
        if (finish<0 || !part.includes("max_field_index:")) throw Error("Unknown override "+path);
        stock=stock.slice(0,pos)+part.replace(/fields_base: \d+/,"fields_base: "+base)
          .replace(/field_count: \d+/,"field_count: "+count).replace(/max_field_index: \d+/,"max_field_index: "+max)+stock.slice(finish);
      }
    }
    pending.delete(path);
    done.set(path,max);
    return max;
  }
  for (const path of specs.keys()) apply(path);
  if (!observed) throw Error("No recorded extra classes");
  // Hand-registered functions carry their declaring owner, even when
  // subclasses share the same table. Check exact matches only.
  stock=stock.replace(/StockRpcSpec \{ field_net_index: (\d+), name: "([^"]+)", owner_class: "([^"]+)"/g,
    (line,index,name,owner)=>{
      const table=tables.get(owner);
      if (!table) return line;
      const offset=table.fields.indexOf("R:"+name);
      if (offset<0) return line;
      return line.replace("field_net_index: "+index,"field_net_index: "+(table.base+offset));
    });
  return {gen,stock,observed};
}
// Additional properties and RPCs both change the wrapped index limit for
// inherited calls. A larger limit alone says nothing about new signatures.
export function dinoRanges(tables:Map<string,Layout>) {
  const root="/Game/PrimalEarth/CoreBlueprints/Dino_Character_BP.Dino_Character_BP_C";
  const base=tables.get(root);
  const ranges=new Map<string,[number,number]>();
  if (!base) return ranges;
  for (const [path,layout] of tables) {
    if (!/^\/Game\/PrimalEarth\/[\w/]+\.\w+_C$/.test(path)) continue;
    const end=layout.base+layout.count;
    if (end<=base.base+base.count) continue;
    let parent=layout.parent;
    const seen=new Set<string>();
    while (parent!==root && tables.has(parent)) {
      if (seen.has(parent)) throw Error("Recorded class cycle "+path);
      seen.add(parent);
      parent=tables.get(parent)!.parent;
    }
    if (parent===root) ranges.set(path,[layout.base,end]);
  }
  return ranges;
}

export function updateDinoRanges(source:string,tables:Map<string,Layout>) {
  const rows=new Map<string,[number,number]>();
  const slots=new Map<string,string[]>();
  for (const [,path,start,end] of source.matchAll(/    \("([^"]+)", (\d+), (\d+)\),/g)) {
    rows.set(path,[+start,+end]);
  }
  // A single recording may only cover a few species. Retain absent classes.
  for (const [line,path] of source.matchAll(/^    \("([^"]+)", \d+, "[^"]+", "[^"]+"\),$/gm))
    slots.set(path,[...(slots.get(path)??[]),line]);
  for (const key of tables.keys()) {rows.delete(key);slots.delete(key);}
  for (const [key,range] of dinoRanges(tables)) {
    rows.set(key,range);
    const fields:string[]=[];
    let owner=key;
    while (owner!=="/Game/PrimalEarth/CoreBlueprints/Dino_Character_BP.Dino_Character_BP_C") {
      const layout=tables.get(owner)!;
      layout.fields.forEach((f,i)=>{
        if (!f.startsWith("R:")) return;
        if (!/^\/Game\/PrimalEarth\/[\w/]+\.\w+_C$/.test(owner) || !/^R:[\w ]+$/.test(f))
          throw Error("Unsupported dino RPC identifier");
        fields.push('    ("'+key+'", '+(layout.base+i)+', "'+owner+'", "'+f.slice(2)+'"),');
      });
      owner=layout.parent;
    }
    slots.set(key,fields);
  }
  return ["// Generated by tools/wire-indices.ts from verified stock class ranges.",
    "pub const DINO_RPC_RANGES: &[(&str, u32, u32)] = &[",
    ...[...rows.keys()].sort().map(path=>'    ("'+path+'", '+rows.get(path)!.join(", ")+'),'),
    "];","","pub const DINO_RPC_FIELDS: &[(&str, u32, &str, &str)] = &[",
    ...[...slots.keys()].sort().flatMap(path=>slots.get(path)!),"];",""].join("\n");
}

// Blueprint-only properties can change WriteIntWrapped even for actors
// with zero extra methods. Reuse only a registered ancestor's RPCs.
const inheritedRoots=new Set(["/Script/Engine.Actor","/Script/Engine.MatineeActor",
  "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C",
  ...["PrimalBuff","PrimalStructure","PrimalStructureDoor","PrimalStructureBed",
    "PrimalStructureItemContainer","PrimalStructureItemContainer_SupplyCrate"].map(k=>"/Script/ShooterGame."+k)]);
const nativeLeaves=new Set(["/Script/Engine.InstancedFoliageActor","/Script/Engine.LevelScriptActor",
  "/Script/ShooterGame.PrimalStructureItemContainer_VisualItems"]);
export function updateInheritedRanges(source:string,tables:Map<string,Layout>) {
  const rows=new Map<string,string>();
  const slots=new Map<string,string[]>();
  for (const [line,path] of source.matchAll(/^    \("([^"]+)", "\w+", \d+, \d+\),$/gm))
    rows.set(path,line);
  for (const [line,path] of source.matchAll(/^    \("([^"]+)", \d+, "[^"]+", "[^"]+"\),$/gm))
    slots.set(path,[...(slots.get(path)??[]),line]);
  for (const [key,layout] of tables) {
    rows.delete(key);
    slots.delete(key);
    if (inheritedRoots.has(key) || (!/^\/Game\/[\w/]+\.\w+_C$/.test(key) && !nativeLeaves.has(key))) continue;
    let owner=key;
    const seen=new Set<string>();
    while (!inheritedRoots.has(owner) && tables.has(owner)) {
      if (seen.has(owner)) throw Error("Recorded class cycle "+key);
      seen.add(owner);
      const entry=tables.get(owner)!;
      if (owner.startsWith("/Script/") && (!nativeLeaves.has(owner) || entry.fields.some(f=>f.startsWith("R:")))) break;
      owner=entry.parent;
    }
    if (!inheritedRoots.has(owner) || !tables.has(owner)) continue;
    rows.set(key,'    ("'+key+'", "'+owner.split(".")[1]+'", '+layout.base+', '+(layout.base+layout.count)+'),');
    const fields:string[]=[];
    for (const path of seen) {
      const entry=tables.get(path)!;
      entry.fields.forEach((f,i)=>{
        if (!f.startsWith("R:")) return;
        if (!/^\/Game\/[\w/]+\.\w+_C$/.test(path) || !/^R:[\w ]+$/.test(f))
          throw Error("Unsupported Blueprint RPC identifier");
        fields.push('    ("'+key+'", '+(entry.base+i)+', "'+path+'", "'+f.slice(2)+'"),');
      });
    }
    slots.set(key,fields);
  }
  return ["// Generated by tools/wire-indices.ts. Method slots require independent cooked signatures.",
    "pub const INHERITED_RPC_RANGES: &[(&str, &str, u32, u32)] = &[",
    ...[...rows.keys()].sort().map(path=>rows.get(path)!),"];","",
    "pub const BLUEPRINT_RPC_FIELDS: &[(&str, u32, &str, &str)] = &[",
    ...[...slots.keys()].sort().flatMap(path=>slots.get(path)!),"];",""].join("\n");
}

export function compareIndices(root:string,files:string[]) {
  const dir=resolve(root,"games/evolved/ark-server-net/src");
  const g=resolve(dir,"gen_layouts.rs"),s=resolve(dir,"stock_layouts.rs");
  const read=(file:string)=>readFileSync(file,"utf8");
  const gen=read(g),stock=read(s);
  const tables=recordedIndices(files.map(read));
  const next=reindex(gen,stock,tables);
  const d=resolve(dir,"dino_rpc_ranges.rs");
  const current=tables.has("/Game/PrimalEarth/CoreBlueprints/Dino_Character_BP.Dino_Character_BP_C")
    ? read(d).replaceAll("\r\n","\n") : undefined;
  const ranges=current===undefined?undefined:updateDinoRanges(current,tables);
  const inherited=resolve(dir,"inherited_rpc_ranges.rs");
  const prev=[...inheritedRoots].some(path=>tables.has(path))
    ? read(inherited).replaceAll("\r\n","\n") : undefined;
  const updated=prev===undefined?undefined:updateInheritedRanges(prev,tables);
  const changed=gen!==next.gen || stock!==next.stock || ranges!==current || updated!==prev;
  return {g,s,d,gen,stock,next,changed,current,ranges,inherited,prev,updated};
}
if (import.meta.main) {
  const t=performance.now();
  const files=process.argv.slice(2);
  const write=files[0]==="--write";
  if (write) files.shift();
  if (!files.length || files.some(f=>f.startsWith("--"))) throw Error("Expected [--write] <net-layout.txt> ...");
  const {g,s,d,gen,stock,next,changed,current,ranges,inherited,prev,updated}=compareIndices(resolve(import.meta.dir,".."),files);
  if (write && changed) {
    if (gen!==next.gen) writeFileSync(g,next.gen);
    if (stock!==next.stock) writeFileSync(s,next.stock);
    if (ranges!==undefined && ranges!==current) writeFileSync(d,ranges);
    if (updated!==undefined && updated!==prev) writeFileSync(inherited,updated);
  }
  console.log(next.observed,"recorded extra classes across",files.length,"dumps,",changed?(write?"updated":"drift found"):"indices current",Math.round(performance.now()-t),"ms");
  if (!write && changed) process.exitCode=1;
}
