// Recover simple virtual forwarding methods without guessing the runtime
// subclass. Keep the implementation as an explicit, required Rust trait.
import type {SdkIndexData,WinFunc,WinIndexData} from "./winidx.ts";

export type VirtualMethod={name:string;rva:number;signature:string;abi:string};

export function virtualMethods(win:{vtables?:WinIndexData["vtables"];funcs:Pick<WinFunc,"rva"|"pretty"|"mangled">[]},
    sdk:Pick<SdkIndexData,"byName">,source:(rva:number,name:string)=>string|undefined) {
  const byClass=new Map<string,NonNullable<WinIndexData["vtables"]>>();
  for (const table of win.vtables??[]) {
    const matches=byClass.get(table.className)??[];
    matches.push(table);
    byClass.set(table.className,matches);
  }
  function zeroBases(owner:string) {
    const seen=new Set<string>(), ordered=[owner];
    for (const current of ordered) {
      if (seen.has(current)) return;
      seen.add(current);
      const record=sdk.byName.get(current);
      if (!record) return;
      const next=record.bases.filter(base=>base.offset===0);
      if (next.length>1) return;
      if (next.length) ordered.push(next[0].className);
    }
    return seen;
  }
  return (owner:string,slot:number):VirtualMethod|undefined=>{
    if (!/^\w+$/.test(owner)) return;
    const lineage=zeroBases(owner);
    const prefix="??_7"+owner+"@@6B";
    const primary=byClass.get(owner)?.filter(t=>{
      if (!t.name.startsWith(prefix)) return false;
      const subobject=t.name.slice(prefix.length);
      return subobject==="@" ||
        /^\w+@@@$/.test(subobject) && lineage?.has(subobject.slice(0,-3));
    });
    if (!lineage || primary?.length!==1) return;
    const f=win.funcs[primary[0].slots[slot]];
    if (!f) return;
    const declared=/^(\w+)::\w+$/.exec(f.pretty)?.[1];
    if (!declared || !lineage.has(declared)) return;
    const signature=source(f.rva,f.pretty);
    const abi=virtualScalarAbi(f.mangled);
    if (signature && abi) return {name:f.pretty,rva:f.rva,signature,abi};
  };
}

// The indexed source supplies names. Independently check the Windows PDB's
// mangled scalar ABI. Unrecognized signatures and adjustment thunks stay open.
function virtualScalarAbi(mangled:string) {
  const name=/^\?\w+@\w+@@[EMU]E[AB]A(X|H|_N)(.+)Z$/.exec(mangled);
  if (!name) return;
  const [,result,args]=name;
  const size={X:0,H:4,_N:1}[result];
  if (args==="X") return "8_"+size;
  const bools=/^_N(0{0,2})@$/.exec(args);
  if (bools) return "8"+"1".repeat(bools[1].length+1)+"_"+size;
}

type Table=Map<string,string|null>;
export function slots(tsv:string) {
  const table:Table=new Map();
  for (const line of tsv.split(/\r?\n/)) {
    const [kind,owner,method,index]=line.split("\t");
    if (kind!=="V" || !/^\d+$/.test(index)) continue;
    const key=owner+":"+index;
    table.set(key,table.has(key)?null:method);
  }
  return table;
}
export function forwarder(name:string,signature:string,body:string,tag:string,table:Table,signatures:Table) {
  const match=/^([A-Za-z_]\w*)::([A-Za-z_]\w*)$/.exec(name);
  if (!match || !/^[a-f0-9]+_[1-9]\d*$/.test(tag)) return;
  const [,owner,method]=match;
  if (signature!=="void "+method+"("+owner+" * this)") return;
  const call=/^\(\*\*\(code \*\*\)\(this->_padding_ \+ (0x[a-f0-9]+)\)\)\(this(?:,([01]))?\); return;$/.exec(body.replace(/\s+/g," ").trim());
  if (!call) return;
  const slot=Number(call[1])/8;
  if (!Number.isSafeInteger(slot)) return;
  const target=table.get(owner+":"+slot);
  if (!target || target===method || !/^[A-Za-z_]\w*$/.test(target)) return;
  const destination=owner+"::"+target;
  const flag=call[2];
  const expected="void "+target+"("+owner+" * this"+(flag===undefined?"":", bool param_1")+")";
  if (signatures.get(destination)!==expected) return;
  const params=flag===undefined?"":", flag: bool";
  const arg=flag===undefined?"":flag==="1"?"true":"false";
  const rust="// "+name+"\npub trait Dispatch_"+tag+" {\n    fn call_"+target+"(&mut self"+params+");\n}\n"+
    "pub fn forward_"+tag+"(s: &mut impl Dispatch_"+tag+") {\n    s.call_"+target+"("+arg+");\n}\n";
  return {slot,destination,rust};
}
