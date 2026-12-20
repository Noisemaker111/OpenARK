import {NativeSyntax, Untranslated, nativeInteger, nativeLabel, nativeScalar, type Expr} from "./native-syntax.ts";
import type {SdkFieldInfo} from "./winidx.ts";
import type {VirtualMethod} from "./dispatch.ts";

export type Method={name:string;signature:string;rva:number};
type Layout={size:number;fields:SdkFieldInfo[]};
type Target={name:string;rva:number;signature?:string};
type Value={type:string;code:string;address?:string;store?:(code:string)=>string;booleanByte?:Value};
type Local={type:string;code:string};
const pointer=(type:string)=>type.endsWith(" *");
const enumByte=(type:string)=>/^TEnumAsByte<enum \w+>$/.test(type);
const subclass=(type:string)=>/^TSubclassOf<[\w:]+>$/.test(type);
const packed=(type:string)=>type==="FName" || enumByte(type) || subclass(type);
const rustType=(type:string)=>pointer(type) || type==="FName" || subclass(type)?"u64":enumByte(type)?"u8":type;
const numeric=(type:string)=>/^[iuf](8|16|32|64)$/.test(type);
const integer=(type:string)=>/^[iu](8|16|32|64)$/.test(type);
const width=(type:string)=>type==="bool"?1:type==="()"?0:Number(rustType(type).slice(1))/8;
const abiCode=(type:string)=>type==="f32"?"f":type==="f64"?"d":String(width(type));
const sdkStorage=new Map(Object.entries({
  bool8:"bool", uchar:"u8", char:"i8", short:"i16", ushort:"u16", long:"i32", ulong:"u32",
  quad:"i64", uquad:"u64", float:"f32", double:"f64",
}));
function scalar(raw:string) {
  const storage=raw.toLowerCase();
  return nativeScalar(raw)??sdkStorage.get(storage)??(numeric(storage)?storage:undefined);
}
function typeOf(raw:string) {
  const ptr=/^([\w:]+(?:<[\w\s:,<>*]+>)?)((?: \*)+)$/.exec(raw);
  if (!ptr) return scalar(raw);
  const element=scalar(ptr[1]);
  return (element && element!=="()"?element:ptr[1])+ptr[2];
}
const fail=(message:string):never=>{throw new Untranslated(message);};

// Signature strings come from Ghidra. Separate parameters before resolving
// storage so commas in nested template types stay inside the parameter.
function parameters(text:string) {
  const args:string[]=[];
  let depth=0, start=0;
  for (let i=0;i<text.length;i++) {
    if (text[i]==="<") depth++;
    if (text[i]===">" && --depth<0) return;
    if (text[i]==="," && !depth) {
      args.push(text.slice(start,i).trim());
      start=i+1;
    }
  }
  if (!depth) return [...args,text.slice(start).trim()];
}

function prototype(method:Method,argumentType:(raw:string)=>string|undefined) {
  const parts=/^(.+)\(([^()]*)\)$/.exec(method.signature);
  const prefix=parts?.[1];
  if (!parts || !prefix) return;
  // Use the indexed name to delimit the result type, including methods with
  // spaces or nested template parameters. Each exact suffix is tried once.
  let name=method.name;
  let resultName:string;
  for (;;) {
    if (prefix.endsWith(" "+name)) {
      resultName=prefix.slice(0,-name.length-1);
      break;
    }
    const scope=name.indexOf("::");
    if (scope<0) return;
    name=name.slice(scope+2);
  }
  const paramsText=!parts[2] || parts[2]==="void"?[]:parameters(parts[2]);
  if (!paramsText) return;
  const args=new Map<string,Local>();
  for (const arg of paramsText) {
    const match=/^(.+?)\s*(\bthis|\bparam_\d+|\b__return_storage_ptr__)$/.exec(arg);
    const type=match && argumentType(match[1].trim());
    if (!match || !type || type==="()" || args.has(match[2])) return;
    args.set(match[2],{type,code:"p"+args.size});
  }
  let result=typeOf(resultName);
  const storage=args.get("__return_storage_ptr__");
  if (storage) {
    // Ghidra spells out the native return buffer when it recovered it.
    // The address is returned in RAX. Win64 uses the first argument slot
    // for a free function and the slot after this for a member function.
    if (result || storage.type!==resultName+" *" || storage.code!==(args.has("this")?"p1":"p0")) return;
    result=storage.type;
  }
  if (!result) return;
  const params=[...args.values()];
  return {result,args,params,abi:(params.map(p=>abiCode(p.type)).join("")||"v")+"_"+abiCode(result),
    decl:"("+params.map(p=>"mut "+p.code+": "+rustType(p.type)).join(", ")+") -> "+rustType(result),
    foreign:"("+params.map(p=>p.code+": "+rustType(p.type)).join(", ")+") -> "+rustType(result)};
}

const assignment=new Set(["=","+=","-=","*=","&=","|=","^="]);
const comparison=new Set(["==","!=","<",">","<=",">="]);
const wrapping=new Map([["+","wrapping_add"],["-","wrapping_sub"],["*","wrapping_mul"],
  ["<<","wrapping_shl"],[">>","wrapping_shr"]]);
const decimal=/^(?:\d+\.\d*|\.\d+|\d+[eE][+-]?\d+)(?:[eE][+-]?\d+)?[fF]?$/;

function integerSuffixType(digits:string,suffix:string,magnitude:bigint) {
  const lower=suffix.toLowerCase(), unsigned=lower.includes("u"), wide=lower.includes("ll");
  // MSVC long has the same width as int. Octal and hexadecimal literals
  // can also select the unsigned type of the same rank.
  const decimal=!/^0./.test(digits);
  const candidates=unsigned?(wide?["u64"]:["u32","u64"]):
    wide?(decimal?["i64"]:["i64","u64"]):decimal?["i32","i64"]:["i32","u32","i64","u64"];
  return candidates.find(type=>magnitude<(1n<<BigInt(8*width(type)-Number(type.startsWith("i")))));
}

export function lowerStructured(method:Method,tag:string,body:string,targets:Target[],convention:string,
    layout:(owner:string)=>Layout|undefined,virtual?:(owner:string,slot:number)=>VirtualMethod|undefined) {
  try {
    // MSVC passes this packed FName value in an integer argument slot. C++
    // returns use a different ABI, so prototype still rejects FName results.
    function argumentType(raw:string) {
      if (raw==="FName") {
        const name=layout(raw);
        if (name?.size===8 && name.fields.length===2 && name.fields.every(f=>!f.bitfield && f.size===4 &&
          (f.name==="ComparisonIndex" && f.offset===0 && scalar(f.tyName)==="i32" ||
           f.name==="Number" && f.offset===4 && scalar(f.tyName)==="u32")) &&
          name.fields[0].offset!==name.fields[1].offset) return raw;
      } else if (enumByte(raw)) {
        const wrapper=layout(raw);
        if (wrapper?.size===1 && wrapper.fields.length===1 && wrapper.fields[0].offset===0 &&
          wrapper.fields[0].size===1 && !wrapper.fields[0].bitfield && scalar(wrapper.fields[0].tyName)==="u8") return raw;
      } else if (subclass(raw)) {
        // Stock callers pass the Class pointer in the argument slot. Keep
        // the wrapper as a distinct type so .Class remains available.
        const wrapper=layout(raw), field=wrapper?.fields[0];
        if (wrapper?.size===8 && wrapper.fields.length===1 && field?.name==="Class" &&
          field.offset===0 && field.size===8 && !field.bitfield && /^UClass\s*\*$/.test(field.tyName)) return raw;
      } else {
        return typeOf(raw);
      }
    }
    const sig=prototype(method,argumentType);
    if (!sig || !/^[a-f0-9]+_[1-9]\d*$/.test(tag)) return {blocker:"function signature or ABI"};
    const receiver=sig.args.get("this");
    if (convention==="__thiscall" ? receiver?.code!=="p0" || !pointer(receiver.type) :
        convention!=="__cdecl" || receiver) return {blocker:"function receiver or ABI"};
    const owner=method.name.slice(0,method.name.lastIndexOf("::")+2);
    const imports=new Map<number,{symbol:string;decl:string}>();
    const virtualCalls:{owner:string;slot:number;destination:string;rva:number;abi:string}[]=[];
    const fields=new Set<string>();
    const control=new Set<"branch"|"loop">();
    const index=new Map<string,Target[]>();
    let serial=0;
    for (const target of targets) {
      const same=index.get(target.name)??[];
      same.push(target);
      index.set(target.name,same);
    }
    const parser=new NativeSyntax(body,name=>index.has(name) || index.has(owner+name));
    function memory(address:string,type:string):Value {
      if (type==="bool") {
        // Preserve the byte-sized native access without constructing a Rust
        // bool directly from memory. Stores use the canonical zero/one byte.
        const byte=memory(address,"u8");
        return {type,address,booleanByte:byte,code:"("+byte.code+" != 0)",
          store:code=>byte.store!("("+code+") as u8")};
      }
      const ptr="("+address+") as *";
      return {type,address,code:"unsafe { ("+ptr+"const "+rustType(type)+").read_unaligned() }",
        store:code=>"unsafe { ("+ptr+"mut "+rustType(type)+").write_unaligned("+code+") }"};
    }
    function field(base:Value,op:string,name:string):Value {
      const object=op==="->" && pointer(base.type)?base.type.slice(0,-2):base.type;
      const address=op==="->"?(pointer(base.type)?base.code:undefined):base.address;
      const byValue=op==="." && !address && packed(object);
      const record=(address || byValue) && layout(object);
      const alias=/^field_0x([\da-f]+)$/i.exec(name);
      const matches=record?record.fields.filter(f=>alias?f.offset===parseInt(alias[1],16):f.name===name):[];
      const f=matches[0];
      if (!record || matches.length!==1 || (alias && f.bitfield) || f.offset<0 || f.offset+f.size>record.size)
        return fail("unmapped or ambiguous member "+object+"::"+name);
      fields.add(object+"::"+f.name);
      const raw=f.tyName.replace(/:\d+@bit\d+$/,"").trim();
      const normalized=raw.replace(/\s*\*$/," *");
      const storage=argumentType(normalized)??raw.toLowerCase();
      if (byValue) {
        if (f.offset===0 && f.size===record.size && rustType(storage)===rustType(object))
          return {type:storage,code:base.code,store:base.store};
        return {type:storage,code:"(("+base.code+" >> "+8*f.offset+") as "+rustType(storage)+")"};
      }
      const place="("+address+").wrapping_add("+f.offset+"u64)";
      if ((storage!=="bool" && !packed(storage) && !numeric(storage) && !pointer(storage)) ||
          width(storage)!==f.size) {
        const aggregate=layout(raw);
        if (!f.bitfield && aggregate?.size===f.size)
          return {type:raw,address:place,get code():string { return fail("aggregate member used by value"); }};
        return fail("unsupported member type "+raw);
      }
      const value=memory(place,storage);
      if (!f.bitfield) return value;
      const [bit,bits]=f.bitfield;
      if (!storage.startsWith("u") || bit<0 || bits!==1 || bit>=8*f.size)
        return fail("unsupported bitfield "+object+"::"+name);
      return {type:storage,code:"(("+value.code+" >> "+bit+") & 1)",
        store:code=>"{ let address = "+place+"; let bit = "+code+"; "+
          memory("address",storage).store!("("+memory("address",storage).code+" & !(1"+storage+" << "+bit+
            ")) | ((bit & 1) << "+bit+")")+"; }"};
    }
    function truth(v:Value) {
      if (v.type==="bool") return v.code;
      if (numeric(v.type) || pointer(v.type)) return "("+v.code+" != "+(rustType(v.type).startsWith("f")?"0.0":"0")+")";
      return fail("non-scalar condition");
    }
    function dereference(value:Value):Value {
      if (!pointer(value.type)) return fail("dereference of a non-pointer");
      const element=value.type.slice(0,-2), storage=typeOf(element);
      if (storage && storage!=="()") return memory(value.code,storage);
      if (layout(element)?.size)
        return {type:element,address:value.code,get code():string { return fail("aggregate element used by value"); }};
      return fail("unsupported pointer element "+element);
    }
    function offsetPointer(value:Value,index:Value,op:string):Value {
      if (!pointer(value.type) || !integer(index.type)) return fail("unsupported pointer offset");
      const element=value.type.slice(0,-2), storage=typeOf(element);
      const stride=storage?width(storage):layout(element)?.size;
      if (!stride) return fail("unknown pointer element size "+element);
      return {type:value.type,code:"("+value.code+")."+wrapping.get(op)+"(("+
        index.code+" as u64).wrapping_mul("+stride+"u64))"};
    }
    function convert(v:Value,type:string,explicit=false) {
      if (v.type===type) return v.code;
      // Ghidra sometimes prints the entire heap allocator where stock reads
      // its single Data pointer. Resolve that inherited field before casting.
      if (explicit && (integer(type) || pointer(type)) && v.address &&
          /^TSizedHeapAllocator<(32|64),FMemory>::For(?:AnyElementType|ElementType<.+>)$/.test(v.type)) {
        const record=layout(v.type), data=record?.fields[0];
        if (record?.size===8 && record.fields.length===1 && data?.name==="Data" &&
            !data.bitfield && data.offset===0 && data.size===8 && /^FScriptContainerElement\s*\*$/.test(data.tyName))
          return convert(field(v,".","Data"),type,true);
      }
      if (explicit && enumByte(v.type) && integer(type)) return "("+v.code+" as "+type+")";
      if (subclass(type) && v.type==="UClass *") return v.code;
      if (integer(v.type) && integer(type) && width(v.type)===width(type))
        return "("+v.code+" as "+type+")";
      if (type==="bool" && (explicit || numeric(v.type))) return truth(v);
      if (v.type==="bool" && integer(type)) return "("+v.code+" as "+type+")";
      if (v.type==="bool" && explicit && (type==="f32" || type==="f64"))
        return "("+v.code+" as u8 as "+type+")";
      if (explicit && (numeric(type) || pointer(type)) && (numeric(v.type) || pointer(v.type) || v.type==="bool")) {
        if ((rustType(type).startsWith("f") || rustType(v.type).startsWith("f")) && (!numeric(type) || !numeric(v.type)))
          return fail("unsupported floating-point cast");
        // A floating-to-integer cast in Rust saturates. Native CVTT does not.
        if (rustType(v.type).startsWith("f") && !type.startsWith("f")) return fail("floating-to-integer cast");
        return "("+v.code+" as "+rustType(type)+")";
      }
      return fail("incompatible scalar types ("+v.type+" to "+type+")");
    }
    function literal(text:string,expected?:string):Value|undefined {
      if (text==="true" || text==="false") return {type:"bool",code:text};
      if (text.startsWith("'")) {
        const escaped=text.slice(1,-1);
        const table:Record<string,number>={"\\n":10,"\\r":13,"\\t":9,"\\\\":92,"\\'":39};
        const code=/^\\x/.test(escaped)?parseInt(escaped.slice(2),16):
          /^\\[0-7]+$/.test(escaped)?parseInt(escaped.slice(1),8):
          escaped.length===1?escaped.charCodeAt(0):table[escaped];
        if (code===undefined || code>255) return fail("unsupported character literal");
        return literal(String(code>=128?code-256:code),expected??"i8");
      }
      if (decimal.test(text)) {
        const type=expected==="f32" || /f$/i.test(text)?"f32":"f64";
        const n=Number(text.replace(/f$/i,""));
        if (!Number.isFinite(type==="f32"?Math.fround(n):n)) return fail("out-of-range float literal");
        return {type,code:(Number.isInteger(n)?n.toExponential():String(n))+type};
      }
      const negative=text.startsWith("-");
      const match=nativeInteger.exec(negative?text.slice(1):text);
      if (!match) return;
      const [,digits,suffix]=match;
      const octal=/^0\d+$/.test(digits);
      if (octal && /[89]/.test(digits)) return fail("invalid octal literal");
      const magnitude=BigInt(octal?"0o"+digits:digits);
      const n=negative?-magnitude:magnitude;
      if (suffix) {
        const type=integerSuffixType(digits,suffix,magnitude)??fail("out-of-range suffixed integer literal");
        const value=type.startsWith("u")?BigInt.asUintN(8*width(type),n):n;
        return {type,code:String(value)+type};
      }
      if (expected==="bool" && (n===0n || n===1n)) return {type:"bool",code:String(n===1n)};
      if (expected && pointer(expected) && n===0n) return {type:expected,code:"0u64"};
      const type=expected && /^[iu]/.test(expected) && numeric(expected)?expected:
        n>=-0x80000000n && n<=0x7fffffffn?"i32":n>=0n && n<=0xffffffffn?"u32":n<0n?"i64":"u64";
      const signed=type[0]==="i", limit=1n<<BigInt(8*width(type)-Number(signed));
      if (n<(signed?-limit:0n) || n>=limit) return fail("out-of-range integer literal");
      return {type,code:String(n)+type};
    }
    function binary(op:string,left:Value,right:Value):Value {
      if ((op==="+" || op==="-") && pointer(left.type)) return offsetPointer(left,right,op);
      // A one-bit unsigned field can participate in the decompiler's
      // Boolean comparison without changing the underlying field storage.
      if (comparison.has(op) && left.type!==right.type) {
        if (left.type==="bool" && integer(right.type)) {
          left={type:right.type,code:convert(left,right.type)};
        } else if (right.type==="bool" && integer(left.type)) {
          right={type:left.type,code:convert(right,left.type)};
        }
      }
      const leftWidth=width(left.type), rightWidth=width(right.type);
      if (left.type!==right.type && integer(left.type) && integer(right.type) && leftWidth>=4 && rightWidth>=4) {
        const type=op==="<<" || op===">>" || leftWidth>rightWidth?left.type:
          leftWidth<rightWidth?right.type:left.type.startsWith("u")?left.type:right.type;
        left={type,code:convert(left,type,true)};
        right={type,code:convert(right,type,true)};
      }
      if (left.type!==right.type) return fail("mixed operand types for "+op);
      const type=left.type, a="("+left.code+")", b="("+right.code+")";
      if (comparison.has(op) && (numeric(type) || pointer(type) || type==="bool"))
        return {type:"bool",code:a+" "+op+" "+b};
      if (numeric(type)) {
        if (type.startsWith("f") ? ["+","-","*","/"].includes(op) : ["&","|","^"].includes(op))
          return {type,code:a+" "+op+" "+b};
        const arithmetic=wrapping.get(op);
        if (arithmetic && !type.startsWith("f")) return {type,code:a+"."+arithmetic+"("+
          (op==="<<" || op===">>"?b+" as u32":b)+")"};
      }
      return fail("unsupported scalar operator "+op);
    }
    function expression(node:Expr,locals:Map<string,Local>,expected?:string,effect=false):Value {
      const read=(expr:Expr,type?:string)=>expression(expr,locals,type);
      switch (node.kind) {
        case "atom": {
          const local=locals.get(node.text);
          if (local) return {...local,store:code=>local.code+" = "+code};
          return literal(node.text,expected)??fail("unresolved value "+node.text);
        }
        case "member": return field(read(node.base),node.op,node.name);
        case "subscript": return dereference(offsetPointer(read(node.base),read(node.index),"+"));
        case "cast": {
          const type=typeOf(node.type)??fail("unsupported cast type "+node.type);
          const value=read(node.value);
          return {type,code:convert(value,type,true)};
        }
        case "call": {
          const matches=index.get(node.name)??index.get(owner+node.name);
          if (!matches || matches.length!==1) return fail("unresolved or overloaded direct call "+node.name);
          const target=matches[0], callee=target.signature && prototype({...target,signature:target.signature},argumentType);
          if (!callee || callee.params.length!==node.args.length) return fail("call signature or ABI for "+node.name);
          const symbol="dep_"+target.rva.toString(16)+"_"+callee.abi;
          imports.set(target.rva,{symbol,decl:"fn "+symbol+callee.foreign+";"});
          const args=node.args.map((arg,i)=>{
            const type=callee.params[i].type;
            return convert(read(arg,type),type);
          });
          return {type:callee.result,code:"unsafe { "+symbol+"("+args.join(", ")+") }"};
        }
        case "indirect": {
          const outer=node.callee;
          const inner=outer.kind==="unary" && outer.op==="*"?outer.value:undefined;
          const cast=inner && inner.kind==="unary" && inner.op==="*"?inner.value:undefined;
          const address=cast?.kind==="cast" && cast.type==="code * *"?cast.value:undefined;
          if (!address || address.kind!=="binary" || address.op!=="+" ||
              address.right.kind!=="atom" || !/^0x[\da-f]+$/i.test(address.right.text))
            return fail("unresolved indirect call");
          const slot=Number(address.right.text)/8;
          const base=address.left;
          const receiver=base.kind==="member" && base.name==="field_0x0" && base.op==="->"?base.base:
            base.kind==="unary" && base.op==="*" && base.value.kind==="cast" &&
              ["longlong *","ulonglong *"].includes(base.value.type)?base.value.value:undefined;
          if (!receiver || !Number.isSafeInteger(slot) || JSON.stringify(receiver)!==JSON.stringify(node.args[0]) ||
              node.args.slice(1).some(arg=>arg.kind!=="atom")) return fail("unresolved virtual receiver or arguments");
          const object=read(receiver);
          if (!pointer(object.type)) return fail("unresolved virtual receiver type");
          const owner=object.type.slice(0,-2);
          const target=virtual?.(owner,slot);
          const callee=target && prototype(target,argumentType);
          if (!target || !callee || callee.abi!==target.abi || callee.args.get("this")?.code!=="p0" ||
              callee.params.length!==node.args.length) return fail("unresolved virtual slot or ABI "+owner+"::"+slot);
          const args=node.args.slice(1).map((arg,i)=>{
            const type=callee.params[i+1].type;
            return convert(read(arg,type),type);
          });
          virtualCalls.push({owner,slot,destination:target.name,rva:target.rva,abi:target.abi});
          const signature=callee.params.map(p=>rustType(p.type)).join(", ");
          return {type:callee.result,code:`{
            let receiver = ${object.code};
            let table = unsafe { (receiver as *const u64).read_unaligned() };
            let entry = unsafe { (table as *const u64).add(${slot}).read_unaligned() };
            let call: unsafe extern "C" fn(${signature}) -> ${rustType(callee.result)} = unsafe { core::mem::transmute(entry) };
            unsafe { call(${["receiver",...args].join(", ")}) }
          }`};
        }
        case "unary": {
          if (node.op==="-" && node.value.kind==="atom") {
            const lit=literal("-"+node.value.text,expected);
            if (lit) return lit;
          }
          const value=read(node.value,expected);
          if (node.op==="!") return {type:"bool",code:"!("+truth(value)+")"};
          if (node.op==="&" && value.address) return {type:value.type+" *",code:value.address};
          if (node.op==="*") return dereference(value);
          if (numeric(value.type)) {
            const type=value.type, code="("+value.code+")";
            if (node.op==="+") return {type,code};
            if (node.op==="-") return {type,code:type.startsWith("f")?"-"+code:code+".wrapping_neg()"};
            if (node.op==="~" && !type.startsWith("f")) return {type,code:"!"+code};
            if (/^(?:post)?(?:\+\+|--)$/.test(node.op) && effect && value.store && !value.address) {
              const updated=binary(node.op.endsWith("++")?"+":"-",value,{type,code:"1"+type});
              return {type:"()",code:value.store(updated.code)};
            }
          }
          return fail("unsupported unary operator "+node.op);
        }
        case "choose": {
          control.add("branch");
          const condition=truth(read(node.condition)), yes=read(node.yes,expected);
          return {type:yes.type,code:"if "+condition+" { "+yes.code+" } else { "+
            convert(read(node.no,yes.type),yes.type)+" }"};
        }
        case "binary": {
          const {op,left,right}=node;
          if (op==="&&" || op==="||") {
            control.add("branch");
            return {type:"bool",code:"("+truth(read(left))+" "+op+" "+truth(read(right))+")"};
          }
          if (op===",") {
            const first=expression(left,locals,undefined,true), last=read(right,expected);
            return {type:last.type,code:"{ "+first.code+"; "+last.code+" }"};
          }
          if (assignment.has(op)) {
            const a=read(left);
            if (!a.store || (op!=="=" && a.address)) return fail("unsupported assignment target");
            const b=read(right,a.type);
            // Native direct copies preserve the byte. Normalize only when
            // using a Boolean value or storing the result of an expression.
            if (effect && op==="=" && a.booleanByte && b.booleanByte)
              return {type:"()",code:a.booleanByte.store!(b.booleanByte.code)};
            const result=op==="="?convert(b,a.type):binary(op[0],a,b).code;
            if (effect) return {type:"()",code:a.store(result)};
            if (a.address) return fail("assignment expression to memory");
            return {type:a.type,code:"{ "+a.store(result)+"; "+a.code+" }"};
          }
          const rightFirst=left.kind==="atom" && (nativeInteger.test(left.text) || decimal.test(left.text));
          const hint=comparison.has(op)?undefined:expected;
          const b=rightFirst?read(right,hint):undefined;
          const a=read(left,b?.type??hint);
          const rightType=pointer(a.type) && (op==="+" || op==="-")?undefined:a.type;
          return binary(op,a,b??read(right,rightType));
        }
      }
    }
    type Jump={breakTo?:string;continueTo?:string;labels?:Map<string,string>};
    type Scope=Map<string,Local>;
    function test(locals:Scope) {
      parser.need("(");
      const value=truth(expression(parser.expression(),locals));
      parser.need(")");
      return value;
    }
    function action(locals:Scope,terminator:string,declare:boolean,hoisted?:string[]) {
      const at=parser.at;
      const declaration=declare?parser.type():undefined;
      const type=declaration && argumentType(declaration);
      if (type && type!=="()" && !locals.has(type.split(/[ <]/)[0]) && /^[A-Za-z_]\w*$/.test(parser.peek())) {
        const name=parser.name(), code="v"+serial++;
        if (locals.has(name)) return fail("shadowed local "+name);
        const init=parser.take("=")?" = "+convert(expression(parser.expression(2),locals,type),type):"";
        locals.set(name,{type,code});
        parser.need(terminator);
        const binding="let mut "+code+": "+rustType(type);
        if (!hoisted) return binding+init+";\n";
        hoisted.push(binding+";\n");
        return init?code+init+";\n":"";
      }
      parser.at=at;
      const value=expression(parser.expression(),locals,undefined,true);
      parser.need(terminator);
      return value.code+";\n";
    }
    function sequence(locals:Scope,jump:Jump,end:string):string {
      const names=parser.forwardLabels();
      const labels=new Map(jump.labels), hoisted=names.length?[]:undefined;
      // A single label with a back edge can be a loop over the remainder
      // of this block. Overlapping label ranges still need general CFG lowering.
      const repeat=names.length===1 && parser.hasBackwardJump(names[0])?"'repeat_"+serial++:undefined;
      let code="";
      let exits=false;
      for (const name of names.toReversed()) {
        if (labels.has(name)) return fail("duplicated native label "+name);
        const block="'forward_"+serial++;
        labels.set(name,"break "+block);
        code+=block+": {\n";
      }
      while (parser.peek()!==end) {
        const name=parser.peek();
        if (nativeLabel.test(name) && parser.peek(1)===":") {
          exits=false;
          parser.at+=2;
          labels.delete(name);
          code+="}\n";
          if (repeat) {
            control.add("loop");
            labels.set(name,"continue "+repeat);
            code+=repeat+": loop {\n";
          }
        } else {
          if (name!==";") exits=["return","goto","break","continue"].includes(name);
          code+=statement(locals,{...jump,labels},hoisted);
        }
      }
      if (end) parser.need(end);
      if (repeat) code+=(exits?"":"break "+repeat+";\n")+"}\n";
      return (hoisted?.join("")??"")+code;
    }
    function statement(locals:Scope,jump:Jump,hoisted?:string[]):string {
      if (parser.take("{")) {
        return "{\n"+sequence(new Map(locals),jump,"}")+"}\n";
      }
      if (parser.take(";")) return "";
      if (parser.take("if")) {
        control.add("branch");
        const condition=test(locals);
        const shared=parser.siblingEntry();
        if (shared) {
          const id=serial++, join="'join_"+id, entry="'entry_"+id;
          const labels=new Map(jump.labels);
          if (labels.has(shared.label)) return fail("duplicated native label "+shared.label);
          labels.set(shared.label,"break "+entry);
          parser.at=shared.other;
          const other=statement(new Map(locals),{...jump,labels});
          parser.at=shared.entry;
          const body=sequence(new Map(locals),jump,"}");
          parser.at=shared.after;
          const guard=shared.entryOnTrue?"!("+condition+")":condition;
          return join+": {\n"+entry+": {\nif "+guard+" {\n"+other+"break "+join+";\n}\n}\n"+body+"}\n";
        }
        const yes=statement(new Map(locals),jump);
        const no=parser.take("else")?" else {\n"+statement(new Map(locals),jump)+"}":"";
        return "if "+condition+" {\n"+yes+"}"+no+"\n";
      }
      if (parser.take("return")) {
        if (parser.take(";")) {
          if (sig!.result!=="()") return fail("missing return value");
          return "return;\n";
        }
        const value=expression(parser.expression(),locals,sig!.result);
        parser.need(";");
        return "return "+convert(value,sig!.result)+";\n";
      }
      if (parser.take("break")) {
        parser.need(";");
        if (!jump.breakTo) return fail("break outside a loop or switch");
        return "break "+jump.breakTo+";\n";
      }
      if (parser.take("continue")) {
        parser.need(";");
        if (!jump.continueTo) return fail("continue outside a loop");
        return "break "+jump.continueTo+";\n";
      }
      const mode=parser.peek();
      if (mode==="for" || mode==="while" || mode==="do") {
        control.add("loop");
        parser.at++;
        const id=serial++, scope=new Map(locals);
        let condition="", initial="", update="";
        if (mode==="for") {
          parser.need("(");
          if (!parser.take(";")) initial=action(scope,";",true);
          if (!parser.take(";")) {
            condition=truth(expression(parser.expression(),scope));
            parser.need(";");
          }
          if (!parser.take(")")) update=action(scope,")",false);
        } else if (mode==="while") condition=test(scope);
        const inner=statement(new Map(scope),{...jump,breakTo:"'loop_"+id,continueTo:"'step_"+id});
        let after="";
        if (mode==="do") {
          parser.need("while");
          after=test(scope);
          parser.need(";");
        }
        const guard=(predicate:string)=>"if !("+predicate+") { break 'loop_"+id+"; }\n";
        return "{\n"+initial+"'loop_"+id+": loop {\n"+(condition?guard(condition):"")+
          "'step_"+id+": {\n"+inner+"}\n"+update+(after?guard(after):"")+"}\n}\n";
      }
      if (parser.take("goto")) {
        const name=parser.name(), label=jump.labels?.get(name);
        parser.need(";");
        if (!label) return fail("goto to a backward or nested label "+name);
        control.add("branch");
        return label+";\n";
      }
      if (parser.peek(1)===":") return fail("unsupported native label");
      if (parser.take("switch")) {
        control.add("branch");
        parser.need("(");
        const selector=expression(parser.expression(),locals);
        if (!/^[iu]\d+$/.test(selector.type)) return fail("unsupported switch selector");
        parser.need(")");
        parser.need("{");
        const id=serial++, label="'switch_"+id;
        const arms=new Map<string,number>();
        const blocks:string[]=[];
        let fallback:number|undefined;
        while (!parser.take("}")) {
          if (parser.take("case")) {
            const expr=parser.expression(3);
            const text=expr.kind==="atom"?expr.text:
              expr.kind==="unary" && expr.op==="-" && expr.value.kind==="atom"?"-"+expr.value.text:"";
            const value=literal(text,selector.type);
            if (!value || value.type!==selector.type || arms.has(value.code)) return fail("unsupported or duplicated switch case");
            arms.set(value.code,blocks.length);
          } else if (parser.take("default")) {
            if (fallback!==undefined) return fail("duplicated switch default");
            fallback=blocks.length;
          } else return fail("expected switch label");
          parser.need(":");
          const scope=new Map(locals);
          let block="";
          while (!["case","default","}"].includes(parser.peek())) {
            block+=statement(scope,{...jump,breakTo:label});
          }
          blocks.push(block);
        }
        const entry="entry_"+id;
        return label+": {\nlet "+entry+" = match "+selector.code+" {\n"+
          [...arms].map(([value,i])=>value+" => "+i+",\n").join("")+
          "_ => "+(fallback??blocks.length)+",\n};\n"+
          blocks.map((block,i)=>"if "+entry+" <= "+i+" {\n"+block+"}\n").join("")+"}\n";
      }
      return action(locals,";",true,hoisted);
    }
    const code=sequence(new Map(sig.args),{},"");
    if (!code) return {blocker:"empty structured body"};
    const symbols=[...imports.values()].map(i=>i.symbol);
    const edges=[...imports.keys()];
    const symbol=symbols.length?"flow_"+tag+"_"+sig.abi:"port_"+tag;
    const extern=symbols.length?'unsafe extern "C" {\n'+[...imports.values()].map(i=>i.decl).join("\n")+"\n}\n":"";
    const rust='#[allow(unused, unreachable_code, unused_parens)]\n#[unsafe(no_mangle)]\npub unsafe extern "C" fn '+
      symbol+sig.decl+" {\n"+extern+code+"}\n";
    const pointerArgs=!edges.length && control.size && (sig.result==="bool" || pointer(sig.result)) &&
      sig.params.length && sig.params.length<=4 && sig.params.every(p=>pointer(p.type))?
        `${sig.params.length}${pointer(sig.result)?":pointer":""}`:undefined;
    const registerAbi=!edges.length && !control.size && sig.params.length<=4 && /^[v1248]+_[01248]$/.test(sig.abi)?
      sig.abi:undefined;
    return {rust,symbol,symbols,edges,fields:[...fields],control:[...control],pointerArgs,registerAbi,virtualCalls};
  } catch (error) {
    if (error instanceof Untranslated) return {blocker:error.message};
    if (error instanceof RangeError && /call stack/.test(error.message)) return {blocker:"source nesting exceeds translator capacity"};
    throw error;
  }
}

