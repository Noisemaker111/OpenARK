// Is the Rust server a port of stock, or does it carry invented rules? For every
// float literal in server gameplay code, find the stock function the surrounding
// code cites and look for the same value in that function's decompile.
//   in-stock    the cited stock function contains this value
//   not-in-stock cited functions were read and none contains it (drift candidate)
//   uncited     no stock function is named nearby, so nothing vouches for it
//   unread      the cited names are fields, globals or missing from the decompile
// A literal can still be correct when Ghidra folded it differently. This is a
// worklist and a ratchet, not proof either way.
import {existsSync,readFileSync,readdirSync,statSync} from "node:fs";
import {join,relative,resolve} from "node:path";
import type {Row} from "./decompile.ts";

const root=resolve(import.meta.dir,"..");
export const driftRoots=["games/evolved/ark-movement/src","games/evolved/ark-server/src"];
// Values with no information content: identity, halves, doubling.
const trivial=new Set([0,1,2,0.5,-1]);

export type Verdict="in-stock"|"not-in-stock"|"uncited"|"unread";
export type Literal={file:string;line:number;text:string;value:number;fn:string;cites:string[];verdict:Verdict};

/** Replace comments and string contents with spaces, keeping offsets and newlines. */
export function codeOnly(src:string) {
  let out="";
  for (let i=0;i<src.length;) {
    if (src.startsWith("//",i)) { const j=src.indexOf("\n",i); const end=j<0?src.length:j; out+=" ".repeat(end-i); i=end; }
    else if (src.startsWith("/*",i)) { const j=src.indexOf("*/",i+2); const end=j<0?src.length:j+2; out+=src.slice(i,end).replace(/[^\n]/g," "); i=end; }
    else if (src[i]==='"') {
      let j=i+1; while (j<src.length && src[j]!=='"') j+=src[j]==="\\"?2:1;
      out+='"'+src.slice(i+1,j).replace(/[^\n]/g," ")+'"'; i=j+1;
    }
    else if (src[i]==="'" && /^'(\\.|[^\\'])'/.test(src.slice(i,i+4))) { const m=/^'(\\.|[^\\'])'/.exec(src.slice(i,i+4))!; out+=" ".repeat(m[0].length); i+=m[0].length; }
    else { out+=src[i]; i++; }
  }
  return out;
}

const citeRe=/\b([AUF][A-Z]\w*)::(~?\w+)/g;
// `0x024d5510` (RVA) or `0x1424c5760` (image address), as the code comments write them.
const rvaRe=/\b0x(?:0?(0[0-9a-f]{7})|(14[0-9a-f]{7}))\b/gi;
export const citations=(text:string)=>[...new Set([...text.matchAll(citeRe)].map(m=>m[1]+"::"+m[2]))];
export const addresses=(text:string)=>[...text.matchAll(rvaRe)].map(m=>m[1]?parseInt(m[1],16):parseInt(m[2],16)-0x140000000);

/** Functions and consts with their cited stock names: doc/comment block above, comments inside. */
export function units(src:string) {
  const code=codeOnly(src);
  const lines=src.split("\n");
  const lineAt=(i:number)=>src.slice(0,i).split("\n").length;
  const header=lines.filter(l=>l.trimStart().startsWith("//!")).join("\n");
  const above=(line:number)=>{
    const out:string[]=[];
    for (let k=line-2;k>=0;k--) {
      const t=lines[k].trim();
      if (t.startsWith("//") || t.startsWith("#[") || t.startsWith("*") || t.startsWith("/*")) out.push(t);
      else if (t) break;
    }
    return out.join("\n");
  };
  const found:{name:string;start:number;end:number;comments:string}[]=[];
  for (const m of code.matchAll(/\bfn\s+(\w+)/g)) {
    // The body opens at the first `{` outside the signature's (), [] and <>; a `;` there means no body.
    let j=m.index!+m[0].length, nest=0;
    for (;j<code.length;j++) {
      const c=code[j];
      if ("([<".includes(c)) nest++;
      else if (")]".includes(c) || c===">" && code[j-1]!=="-") nest--;
      else if (nest<=0 && (c==="{" || c===";")) break;
    }
    if (code[j]!=="{") continue;
    let depth=0;
    for (;j<code.length;j++) { if (code[j]==="{") depth++; else if (code[j]==="}" && --depth===0) break; }
    const line=lineAt(m.index!);
    found.push({name:m[1],start:m.index!,end:j,comments:above(line)+"\n"+src.slice(m.index!,j).split("\n").filter(l=>l.includes("//")).join("\n")});
  }
  for (const m of code.matchAll(/\b(?:const|static)\s+(\w+)\s*:[^=;]*=[^;]*;/g))
    found.push({name:m[1],start:m.index!,end:m.index!+m[0].length,comments:above(lineAt(m.index!))});
  // Innermost unit wins, so a nested fn's citations do not leak to its parent's literals.
  found.sort((a,b)=>(a.end-a.start)-(b.end-b.start));
  return {code,header,found,lineAt};
}

const bits=new DataView(new ArrayBuffer(4));
/** Every number a decompiled function mentions, including float stores Ghidra prints as raw bits (`0x3f35c28f`). */
export function numbersIn(text:string) {
  const code=codeOnly(text), out=new Set<number>();
  for (const m of code.matchAll(/(?<![\w.])\d+\.\d+(?:e[-+]?\d+)?|(?<![\w.])\d+(?![\w.])/gi)) out.add(Math.fround(Number(m[0])));
  for (const m of code.matchAll(/\b0x([0-9a-f]{7,8})\b/gi)) {
    bits.setUint32(0,parseInt(m[1],16));
    const f=bits.getFloat32(0);
    if (Number.isFinite(f)) out.add(Math.fround(Math.abs(f)));
  }
  return out;
}

type Decompile={rows:Map<string,Row[]>;sorted:Row[];dir:string;cache:Map<string,Set<number>>};
// Loaded only by the report: hygiene-check imports this file and must not pull in the engine tooling.
export async function loadDecompile(engine?:string):Promise<Decompile|undefined> {
  const {parseIndex}=await import("./decompile.ts");
  engine??=(await import("./map.ts")).engineRepo();
  const dir=join(engine,"decompile","server"), index=join(dir,"index.tsv");
  if (!existsSync(index)) return;
  const all=parseIndex(readFileSync(index,"utf8"));
  const rows=new Map<string,Row[]>();
  for (const r of all) { const l=rows.get(r.name)??[]; l.push(r); rows.set(r.name,l); }
  return {rows,sorted:all.filter(r=>/^1[0-9a-f]{8}$/i.test(r.address)).sort((a,b)=>parseInt(a.address,16)-parseInt(b.address,16)),dir,cache:new Map()};
}

function stockNumbers(d:Decompile, row:Row) {
  const key=row.file+":"+row.line;
  let set=d.cache.get(key);
  if (!set) {
    const text=readFileSync(join(d.dir,row.file),"utf8").split("\n").slice(row.line-1,row.line-1+row.lines).join("\n");
    d.cache.set(key,set=numbersIn(text));
  }
  return set;
}

function containing(d:Decompile, rva:number) {
  const va=0x140000000+rva;
  let lo=0, hi=d.sorted.length-1, best:Row|undefined;
  while (lo<=hi) { const mid=(lo+hi)>>1; if (parseInt(d.sorted[mid].address,16)<=va) {best=d.sorted[mid];lo=mid+1;} else hi=mid-1; }
  return best;
}

export function scanFile(file:string, src:string, d:Decompile|undefined):Literal[] {
  const {code,header,found,lineAt}=units(src);
  const out:Literal[]=[];
  const testStart=code.search(/#\[cfg\(test\)\]\s*mod\s+\w+/);
  for (const m of code.matchAll(/(?<![\w.])(\d+\.\d+(?:e[-+]?\d+)?)(?:_?f(?:32|64))?(?![\w.])|(?<![\w.])(\d+)_?f(?:32|64)\b/gi)) {
    if (testStart>=0 && m.index!>testStart) break;
    const text=m[1]??m[2], value=Math.fround(Number(text));
    if (trivial.has(value)) continue;
    const unit=found.find(u=>m.index!>=u.start && m.index!<=u.end);
    const context=(unit?.comments??"")+"\n"+header;
    const cites=citations(unit?.comments??"");
    const names=cites.length?cites:citations(header);
    let verdict:Verdict="uncited";
    if (names.length || addresses(context).length) {
      const rows=d ? [...names.flatMap(n=>d.rows.get(n)??[]),...addresses(context).flatMap(a=>containing(d,a)??[])] : [];
      verdict=!rows.length?"unread":rows.some(r=>stockNumbers(d!,r).has(value))?"in-stock":"not-in-stock";
    }
    out.push({file,line:lineAt(m.index!),text,value,fn:unit?.name??"(module)",cites:names,verdict});
  }
  return out;
}

/** Production Rust under the drift roots: no tests/ dirs, no tests.rs. */
export const isDriftScoped=(rel:string)=>driftRoots.some(r=>rel.startsWith(r+"/")) && rel.endsWith(".rs") && !/\/tests(\/|\.rs$)/.test(rel.slice(rel.indexOf("/src/")));

function rustFiles(dir:string):string[] {
  if (!statSync(dir).isDirectory()) return dir.endsWith(".rs")?[dir]:[];
  return readdirSync(dir,{recursive:true,encoding:"utf8"}).map(n=>join(dir,n))
    .filter(p=>isDriftScoped(relative(root,p).replaceAll("\\","/")));
}

export function scan(paths:string[], d:Decompile|undefined) {
  return paths.flatMap(p=>rustFiles(resolve(root,p))).flatMap(f=>scanFile(relative(root,f).replaceAll("\\","/"),readFileSync(f,"utf8"),d));
}

export function perFile(lits:Literal[]) {
  const counts:Record<string,number>={};
  for (const l of lits) if (l.verdict==="uncited" || l.verdict==="not-in-stock") counts[l.file]=(counts[l.file]??0)+1;
  return Object.fromEntries(Object.entries(counts).sort());
}

export async function drift(args:string[]) {
  const d=await loadDecompile();
  if (!d) throw Error("No server decompile. See openark decompile where");
  const json=args.includes("--json");
  const paths=args.filter(a=>!a.startsWith("--"));
  const lits=scan(paths.length?paths:driftRoots,d);
  if (json) { console.log(JSON.stringify(lits,null,2)); return 0; }
  const by=(v:Verdict)=>lits.filter(l=>l.verdict===v);
  console.log(`Float literals in server gameplay code: ${lits.length}`);
  console.log(`  in-stock      ${by("in-stock").length}  value found in the cited stock function`);
  console.log(`  not-in-stock  ${by("not-in-stock").length}  cited stock functions do not contain it (likely invented or tuned)`);
  console.log(`  uncited       ${by("uncited").length}  no stock function named nearby`);
  console.log(`  unread        ${by("unread").length}  cites fields or names missing from the decompile`);
  const files=Object.entries(perFile(lits)).sort((a,b)=>b[1]-a[1]);
  console.log("Files with the most unexplained literals:");
  for (const [f,n] of files.slice(0,12)) console.log(String(n).padStart(5)," ",f);
  console.log("Not in the cited stock function (first 25):");
  for (const l of by("not-in-stock").slice(0,25)) console.log(`  ${l.file}:${l.line} ${l.fn} ${l.text}  cites ${l.cites.slice(0,2).join(", ")||"module header"}`);
  console.log("Full list: openark rust-loop drift --json. Narrow: openark rust-loop drift <path>");
  return 0;
}
