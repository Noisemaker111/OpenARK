// Strict subset of the typed decompiler output. Never paste C tokens into Rust.
// A candidate must also survive independent comparison to the actual executable.
import type {SdkFieldInfo} from "./winidx.ts";

const scalars = new Map(Object.entries({
  bool:"bool", byte:"u8", uchar:"u8", ushort:"u16", short:"i16", int:"i32", uint:"u32",
  long64:"i64", ulong64:"u64", longlong:"i64", ulonglong:"u64", float:"f32", double:"f64", void:"()",
}));
const sdkScalars = new Map(Object.entries({
  bool8:"bool", uchar:"u8", char:"i8", short:"i16", ushort:"u16", long:"i32", ulong:"u32", quad:"i64", uquad:"u64",
}));
const size = new Map(Object.entries({bool:1,u8:1,i8:1,u16:2,i16:2,u32:4,i32:4,u64:8,i64:8,f32:4,f64:8}));
function type(name:string) {
  return /^[A-Za-z_]\w* \*$/.test(name) ? "u64" : scalars.get(name);
}

type Input = {name:string; signature:string; body:string; fields:SdkFieldInfo[]; bytes:number; tag:string};

type ReturnTree = {value:string} | {condition:string;yes:ReturnTree;no:ReturnTree};

// Parse complete return paths. A body with any unconsumed effect, branch or
// fallthrough is outside this subset, even if its first return looks simple.
function returnTree(body:string):ReturnTree|undefined {
  let rest=body;
  function take(pattern:RegExp) {
    const m=pattern.exec(rest);
    if (m) rest=rest.slice(m[0].length).trimStart();
    return m;
  }
  function tree(depth:number):ReturnTree|undefined {
    if (depth>16) return;
    const returned=take(/^return ([^;{}]+);/);
    if (returned) return {value:returned[1].trim()};
    const branch=take(/^if\s*\(([^(){}]+)\)\s*\{/);
    if (!branch) return;
    const yes=tree(depth+1);
    if (!yes || !take(/^}/)) return;
    const otherwise=take(/^else\s*\{/);
    const no=tree(depth+1);
    if (!no || (otherwise && !take(/^}/))) return;
    return {condition:branch[1].trim(),yes,no};
  }
  const result=tree(0);
  return rest?undefined:result;
}

export function lower({name,signature,body,fields,bytes,tag}:Input) {
  const method = /^([A-Za-z_]\w*)::([A-Za-z_]\w*)$/.exec(name);
  if (!method || !/^[a-f0-9]+_[1-9]\d*$/.test(tag)) return;
  const [,owner,fn] = method;
  const sig = /^(\w+(?: \*)?) (\w+)\((\w+) \* this(?:, (\w+(?: \*)?) param_1)?\)$/.exec(signature);
  if (!sig || sig[2]!==fn || sig[3]!==owner) return;
  const ret = type(sig[1]), arg = sig[4] && type(sig[4]);
  if (!ret || (sig[4] && (!arg || arg==="()"))) return;
  const normalized = body.replace(/\s+/g," ").trim();
  const getter = returnTree(normalized);
  const setter = /^this->(\w+) = param_1; return;$/.exec(normalized);
  if ((!getter && !setter) || (setter && (!arg || ret!=="()"))) return;
  const used = new Map<string,SdkFieldInfo>();
  function field(key:string) {
    const found=fields.filter(f=>f.name===key);
    if (found.length!==1 || !/^[A-Za-z_]\w*$/.test(key)) return;
    const f=found[0];
    const t=storage(f);
    if (!t || size.get(t)!==f.size || !Number.isSafeInteger(f.offset) || f.offset<0 ||
        f.offset+f.size>bytes || f.offset>65536) return;
    used.set(key,f);
    const code="s.f_"+key;
    if (f.bitfield) {
      const [bit,width]=f.bitfield;
      if (width!==1 || bit<0 || bit>=8*f.size || !t.startsWith("u")) return;
      return {t:"bool",code:"(("+code+" >> "+bit+") & 1 != 0)"};
    }
    return {t,code};
  }
  function storage(f:SdkFieldInfo) {
    const t=f.tyName.split(":")[0].toLowerCase();
    return t.endsWith("*") ? "u64" : size.has(t) ? t : sdkScalars.get(t);
  }
  function value(expr:string, expected:string) {
    if (expr.startsWith("this->")) return field(expr.slice(6));
    if (expr==="param_1" && arg) return {code:"p",t:arg};
    if (/^(true|false)$/.test(expr)) return {code:expr,t:"bool"};
    if (/^\(\w+ \*\)0x0$/.test(expr)) return {code:"0",t:"u64"};
    if (expected.startsWith("f") && /^-?\d+\.\d+(e[+-]?\d+)?$/.test(expr) && Number.isFinite(Number(expr)))
      return {code:expr,t:expected};
    if (/^[iu]\d+$/.test(expected) && /^-?(0|[1-9]\d*)$/.test(expr)) {
      const signed=expected[0]==="i", limit=2**(Number(expected.slice(1))-Number(signed));
      if (Number.isSafeInteger(+expr) && +expr >= (signed?-limit:0) && +expr<limit) return {code:expr,t:expected};
    }
    return;
  }

  function expression(expr:string,result:string):{code:string;kind:string}|undefined {
    if (result==="bool" && expr.startsWith("!")) {
      const v=value(expr.slice(1).trim(),"bool");
      return v?.t==="bool"?{code:"!"+v.code,kind:"compare"}:undefined;
    }
    const binary=/^(this->\w+|param_1) (==|!=|<=|>=|<|>|\+|-|\*|\/|&|\||\^) (.+)$/.exec(expr);
    if (binary) {
      const [,x,op,y]=binary;
      const a=value(x,result);
      if (!a) return;
      const b=value(y,a.t);
      if (!b || a.t!==b.t) return;
      const compare=["==","!=","<=",">=","<",">"].includes(op);
      if ((compare?"bool":a.t)!==result) return;
      if (compare || (a.t.startsWith("f") ? ["+","-","*","/"] : ["&","|","^"]).includes(op))
        return {code:a.code+" "+op+" "+b.code,kind:compare?"compare":"arithmetic"};
      const fun=new Map([["+","wrapping_add"],["-","wrapping_sub"],["*","wrapping_mul"]]).get(op);
      if (a.t==="bool" || !fun) return;
      return {code:a.code+"."+fun+"("+b.code+")",kind:"arithmetic"};
    }
    const v=value(expr,result);
    if (!v || v.t!==result) return;
    return {code:v.code,kind:used.size?"read":"constant or identity"};
  }

  function lowerTree(tree:ReturnTree, result:string, indent:string):{code:string;kind:string}|undefined {
    if ("value" in tree) return expression(tree.value,result);
    const cond=expression(tree.condition,"bool");
    if (!cond) return;
    const inner=indent+"    ";
    const a=lowerTree(tree.yes,result,inner), b=lowerTree(tree.no,result,inner);
    if (!a || !b) return;
    return {kind:"branch",code:`if ${cond.code} {\n${inner}${a.code}\n${indent}} else {\n${inner}${b.code}\n${indent}}`};
  }

  let lowered:{code:string;kind:string}|undefined;
  if (setter) {
    const target=field(setter[1]);
    if (!target || target.t!==arg || used.get(setter[1])?.bitfield) return;
    lowered={code:target.code+" = p;",kind:"write"};
  } else {
    lowered=lowerTree(getter!,ret,"    ");
    if (!lowered) return;
  }
  // Each view contains just the fields this method accesses. Keep packed reads by value.
  const layout:string[]=[];
  let end=0;
  for (const f of [...used.values()].sort((a,b)=>a.offset-b.offset)) {
    if (end>f.offset) return;
    if (end<f.offset) layout.push("    _gap_"+end+": [u8; "+(f.offset-end)+"],");
    layout.push("    pub f_"+f.name+": "+storage(f)+",");
    end=f.offset+f.size;
  }
  const view="View_"+tag;
  const def=layout.length?"#[repr(C, packed)]\npub struct "+view+" {\n"+layout.join("\n")+"\n}\n":"";
  const receiver=layout.length?"s: &"+(setter?"mut ":"")+view:"_s: *const u8";
  const params=receiver+(arg?", "+(setter || /\bparam_1\b/.test(normalized)?"p":"_p")+": "+arg:"");
  const rust="// "+name+"\n"+def+"#[unsafe(no_mangle)]\npub extern \"C\" fn port_"+tag+"("+params+") -> "+ret+" {\n    "+lowered.code+"\n}\n";
  return {kind:lowered.kind,rust,fields:[...used.keys()]};
}
