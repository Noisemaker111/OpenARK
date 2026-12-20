import {NativeSyntax, Untranslated, type Expr} from "./native-syntax.ts";
import type {SdkFieldInfo} from "./winidx.ts";

type Layout={size:number;fields:SdkFieldInfo[]};
type Field={offset:number;width:number};

// Link the printed conjunction to PDB field addresses before considering a
// native zero test. A decompiled == says nothing about the NaN branch.
export function zeroFields(signature:string,body:string,layout:(name:string)=>Layout|undefined) {
  const owner=/^bool [\w:]+\((\w+) \* this\)$/.exec(signature)?.[1];
  if (!owner || !/==\s*0/.test(body)) return;
  try {
    const parser=new NativeSyntax(body);
    const branch=parser.take("if");
    parser.need(branch?"(":"return");
    const expr=parser.expression();
    if (branch) {
      for (const token of [")","{","return","true",";","}","return","false"]) parser.need(token);
    }
    parser.need(";");
    if (parser.peek()) return;
    function place(node:Expr):{type:string;offset:number;width?:number}|undefined {
      if (node.kind==="atom" && node.text==="this") return {type:owner!,offset:0};
      if (node.kind!=="member" || (node.base.kind==="atom"?node.op!=="->":node.op!==".")) return;
      const base=place(node.base), record=base && layout(base.type);
      const matches=record?.fields.filter(f=>f.name===node.name);
      if (!base || !record || matches?.length!==1) return;
      const field=matches[0];
      if (field.bitfield || field.offset<0 || field.offset+field.size>record.size) return;
      return {type:field.tyName,offset:base.offset+field.offset,width:field.size};
    }
    function collect(node:Expr):Field[]|undefined {
      if (node.kind!=="binary") return;
      if (node.op==="&&") {
        const left=collect(node.left),right=collect(node.right);
        return left && right?[...left,...right]:undefined;
      }
      if (node.op!=="==" || node.right.kind!=="atom" || !/^0+(?:\.0+)?[fF]?$/.test(node.right.text)) return;
      const field=place(node.left);
      if (field?.width===4 && /^(f32|float)$/i.test(field.type) ||
          field?.width===8 && /^(f64|double)$/i.test(field.type))
        return [{offset:field.offset,width:field.width}];
    }
    return collect(expr);
  } catch (error) {
    if (!(error instanceof Untranslated)) throw error;
  }
}

export function lowerZeroGuard(tag:string,fields:Field[],tested:string) {
  const comparisons=tested.split(" ");
  if (fields.length!==comparisons.length || !/^[a-f0-9]+_[1-9]\d*$/.test(tag)) return;
  const rust:string[]=[];
  for (const [i,field] of fields.entries()) {
    const [offset,width,signals,unordered]=comparisons[i].split(":");
    if (offset!==String(field.offset) || width!==String(field.width) ||
        !/^[01]$/.test(signals) || !/^[01]$/.test(unordered)) return;
    const suffix=width==="4"?"ss":"sd", size=width==="4"?"dword":"qword";
    const operation=(signals==="0"?"ucomi":"comi")+suffix;
    const ordered=unordered==="0";
    rust.push(`let equal: u8;
${ordered?"let ordered: u8;\n":""}unsafe {
    core::arch::asm!("xorps xmm0, xmm0",
        "${operation} xmm0, ${size} ptr [{object} + ${offset}]",
        "sete {equal}",${ordered?' "setnp {ordered}",':""}
        object = in(reg) object, equal = lateout(reg_byte) equal,
        ${ordered?"ordered = lateout(reg_byte) ordered, ":""}lateout("xmm0") _, options(nostack, readonly));
}
if ${ordered?"equal & ordered":"equal"} == 0 { return false; }`);
  }
  if (!rust.length) return;
  return `#[unsafe(no_mangle)]
pub unsafe extern "C" fn port_${tag}(object: u64) -> bool {
${rust.join("\n")}
true
}
`;
}
