// Translate a whole sequence of direct calls. Resolve overloads only within
// the caller's indexed edges. The generated object has unresolved imports
// until the actual implementations exist. Never emit a default callee.
type Method={name:string;signature:string;rva:number};
type Binding={code:string;type:string};
const integers=new Map(Object.entries({bool:"u8",byte:"u8",uchar:"u8",ushort:"u16",short:"i16",
  uint:"u32",int:"i32",ulonglong:"u64",longlong:"i64",ulong64:"u64",long64:"i64",void:"()"}));
function scalar(raw:string) {
  return /^[\w:<> ]+\s*\*$/.test(raw) ? "u64" : integers.get(raw.trim());
}
function signature(method:Method) {
  const m=/^(.+?) ([\w~<>:]+)\((.*)\)$/.exec(method.signature);
  if (!m || !(method.name===m[2] || method.name.endsWith("::"+m[2]))) return;
  const result=scalar(m[1]);
  if (!result) return;
  const args=new Map<string,Binding>();
  for (const p of m[3]==="void"?[]:m[3].split(", ")) {
    const match=/^(.+) (this|param_\d+)$/.exec(p);
    if (!match || args.has(match[2]) || args.size>=4) return;
    const type=scalar(match[1]);
    if (!type || type==="()") return;
    args.set(match[2],{code:"a"+args.size,type});
  }
  const params=[...args.values()];
  const width=(t:string)=>t==="()"?0:Number(t.slice(1))/8;
  return {args,params,result,abi:(params.map(p=>width(p.type)).join("")||"v")+"_"+width(result),
    decl:"("+params.map(p=>p.code+": "+p.type).join(", ")+") -> "+result};
}

function operand(token:string,expected:string,variables:Map<string,Binding>) {
  const cast=/^\(([\w:<> ]+\*)\)\s*(.*)$/.exec(token);
  if (cast && expected!=="u64") return;
  const value=cast?.[2]??token;
  const variable=variables.get(value);
  if (variable) return variable.type===expected?variable.code:undefined;
  if (value==="true" || value==="false") return expected==="u8"?(value==="true"?"1":"0"):undefined;
  if (!/^-?(?:0|[1-9]\d*|0x[\da-f]+)$/.test(value)) return;
  const n=Number(value), signed=expected.startsWith("i"), max=2**(Number(expected.slice(1))-Number(signed));
  if (Number.isSafeInteger(n) && n>=(signed?-max:0) && n<max) return String(n);
}

export function lowerCalls(caller:Method,tag:string,body:string,targets:Method[],convention="__thiscall") {
  if (!/^[a-f0-9]+_[1-9]\d*$/.test(tag) || !tag.startsWith(caller.rva.toString(16)+"_") || !targets.length ||
      targets.some(t=>!Number.isSafeInteger(t.rva) || t.rva<=0 || t.rva>0xffffffff)) return;
  const sig=signature(caller);
  if (!sig) return;
  // Both use the Win64 register convention. Never invent a receiver.
  if (convention==="__thiscall") {
    if (sig.args.get("this")?.code!=="a0" || sig.args.get("this")?.type!=="u64") return;
  } else if (convention!=="__cdecl" || sig.args.has("this")) return;
  const owner=caller.name.includes("::")?caller.name.slice(0,caller.name.lastIndexOf("::")+2):"";
  const vars=new Map(sig.args), locals=new Map<string,string>(), imports=new Map<number,string>();
  const statements=body.trim().replace(/\s+/g," ").split(/;\s*/);
  if (statements.pop()!=="") return;
  const ret=/^return(?: (\w+))?$/.exec(statements.pop()??"");
  if (!ret) return;
  const rust:string[]=[],edges:number[]=[],symbols:string[]=[];
  for (const stmt of statements) {
    const declaration=/^([\w:<>]+ (?:\*\s*)?)([a-zA-Z_]\w*Var\d+|local_[a-f0-9]+)$/.exec(stmt);
    if (declaration) {
      const t=scalar(declaration[1]);
      if (!t || t==="()" || vars.has(declaration[2]) || locals.has(declaration[2])) return;
      locals.set(declaration[2],t);
      continue;
    }
    const call=/^(?:(\w+) = )?([\w:<>~]+)\((.*)\)$/.exec(stmt);
    if (!call) return;
    const [,assign,name,raw]=call;
    const [target,other]=targets.filter(t=>t.name===name || (!name.includes("::") && t.name===owner+name));
    if (!target || other) return;
    const callee=signature(target);
    if (!callee || (assign && locals.get(assign)!==callee.result)) return;
    const params=raw?raw.split(/,\s*/):[];
    if (params.length!==callee.params.length) return;
    const args=params.map((p,i)=>operand(p,callee.params[i].type,vars));
    if (args.includes(undefined)) return;
    const symbol="dep_"+target.rva.toString(16)+"_"+callee.abi;
    imports.set(target.rva,"        fn "+symbol+callee.decl+";");
    const value="v"+edges.length;
    rust.push("    "+(assign?"let "+value+" = ":"")+"unsafe { "+symbol+"("+args.join(", ")+") };");
    edges.push(target.rva);
    symbols.push(symbol);
    if (assign) vars.set(assign,{code:value,type:callee.result});
  }
  if (imports.size!==targets.length) return;
  const returned=ret[1]?vars.get(ret[1]):{code:"()",type:"()"};
  if (!returned || returned.type!==sig.result) return;
  const symbol="flow_"+tag+"_"+sig.abi;
  return {edges,symbol,symbols,rust:[
    '#[unsafe(no_mangle)]','pub unsafe extern "C" fn '+symbol+sig.decl+' {',
    '    unsafe extern "C" {',...imports.values(),'    }',...rust,"    "+returned.code,"}","",
  ].join("\n")};
}

// A matching sequence of calls only proves the caller, conditional on its
// imports. Cycles, missing bodies and out-of-batch edges must remain open.
export const matchedBody=(status:string)=>["identical","home-slots","pointer-flow","register-flow","float-flow"].includes(status);

export function dependencyClosure(rows:Map<number,Pick<Row,"status"|"targets"|"virtualCalls">>) {
  const closed=new Set<number>();
  const pending=new Map<number,number[]>();
  for (const [rva,row] of rows) {
    if (row.virtualCalls?.length) continue;
    if (matchedBody(row.status)) closed.add(rva);
    if (row.status==="call-flow" && row.targets?.length) pending.set(rva,row.targets);
  }
  for (;;) {
    const before=closed.size;
    for (const [rva,targets] of pending) {
      if (targets.every(id=>closed.has(id))) {
        closed.add(rva);
        pending.delete(rva);
      }
    }
    if (before===closed.size) break;
  }
  return closed;
}

// Group by missing translator capability. Count roots once even if they
// reach the same missing implementation by several paths.
export type Row={status:string;targets?:number[];blocker?:string;
  virtualCalls?:{owner:string;slot:number;destination:string;rva:number;abi:string}[]};
export function frontier(rows:Map<number,Row>,closed:Set<number>,selected?:Set<number>) {
  const groups=new Map<string,{roots:Set<number>;targets:Map<number,Set<number>>}>();
  for (const [root,row] of rows) {
    if (closed.has(root) || (selected ? !selected.has(root) : row.status!=="call-flow")) continue;
    const seen=new Set<number>(), active=new Set<number>();
    function walk(id:number) {
      if (closed.has(id)) return;
      const child=rows.get(id),cycle=active.has(id);
      if (!cycle && child?.status==="call-flow" && child.targets?.length) {
        if (seen.has(id)) return;
        seen.add(id);
        active.add(id);
        for (const target of child.targets) walk(target);
        active.delete(id);
        return;
      }
      const reason=cycle?"recursive calls":child?.blocker??child?.status??"outside selection";
      const group=groups.get(reason)??{roots:new Set<number>(),targets:new Map<number,Set<number>>()};
      const affected=group.targets.get(id)??new Set<number>();
      affected.add(root);
      group.targets.set(id,affected);
      group.roots.add(root);
      groups.set(reason,group);
    }
    walk(root);
  }
  return [...groups].map(([reason,g])=>({reason,affected:g.roots.size,
    targets:[...g.targets].map(([rva,roots])=>({rva,callers:[...roots]}))
      .sort((a,b)=>b.callers.length-a.callers.length || a.rva-b.rva)}))
    .sort((a,b)=>b.affected-a.affected || a.reason.localeCompare(b.reason));
}
