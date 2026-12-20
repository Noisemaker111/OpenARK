// Is the Rust server a port of stock, or does it carry invented rules? For every
// float literal in server gameplay code, find the stock function the surrounding
// code cites and look for the same value in that function's decompile.
//   in-stock    the cited stock function contains this value
//   not-in-stock cited functions were read and none contains it (drift candidate)
//   uncited     no stock function is named nearby, so nothing vouches for it
//   unread      the cited names are fields, globals or missing from the decompile
// A literal can still be correct when Ghidra folded it differently. This is a
// worklist and a ratchet, not proof either way.
import {closeSync,existsSync,openSync,readFileSync,readdirSync,rmSync,statSync,writeFileSync} from "node:fs";
import {join,relative,resolve} from "node:path";
import type {Row} from "./decompile.ts";

const root=resolve(import.meta.dir,"..");
export const driftRoots=["games/evolved/ark-movement/src","games/evolved/ark-server/src"];
// Values with no information content: identity, halves, doubling.
const trivial=new Set([0,1,2,0.5,-1]);

export type Verdict="in-stock"|"not-in-stock"|"uncited"|"unread";
export type Literal={file:string;line:number;text:string;value:number;fn:string;cites:string[];verdict:Verdict};

/** Replace comments and string contents with spaces, keeping offsets and newlines. */
// One left-to-right pass: whichever of comment, string or char literal starts first wins.
const blankable=/\/\/[^\n]*|\/\*[\s\S]*?(?:\*\/|$)|"(?:\\[\s\S]|[^"\\])*"?|'(?:\\.|[^\\'\n])'/g;
export function codeOnly(src:string) {
  return src.replace(blankable,m=>m[0]==='"' ? '"'+m.slice(1,-1).replace(/[^\n]/g," ")+'"' : m.replace(/[^\n]/g," "));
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
  const found:{name:string;start:number;end:number;comments:string;doc:string}[]=[];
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
    const doc=above(line);
    found.push({name:m[1],start:m.index!,end:j,doc,comments:doc+"\n"+src.slice(m.index!,j).split("\n").filter(l=>l.includes("//")).join("\n")});
  }
  for (const m of code.matchAll(/\b(?:const|static)\s+(\w+)\s*:[^=;]*=[^;]*;/g)) {
    const doc=above(lineAt(m.index!));
    found.push({name:m[1],start:m.index!,end:m.index!+m[0].length,doc,comments:doc});
  }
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

// ── Movement port checklist ──────────────────────────────────────────────────────────────
// Movement is scored by how much of stock's server movement call tree is copied into Rust
// and checked line by line against the decompile, not by how many replay replies differ.
// tools/movement-port.json holds the stock tree from ServerMove_Implementation down
// (static calls from the decompile, virtual calls through the UShooterCharacterMovement
// vtable) plus each line-by-line check. A check pins a hash of the Rust functions whose doc
// comment cites that stock function, so editing them makes the row stale until re-checked.

export const portFile=join(root,"tools","movement-port.json");
// The server receives moves through the ServerMove RPCs, answers through SendClientAdjustment,
// and AShooterCharacter::Tick flips swimming/falling after the moves (UpdateSwimmingState).
export const portRoots=[
  "UCharacterMovementComponent::ServerMove_Implementation",
  "UCharacterMovementComponent::ServerMoveDual_Implementation",
  "UCharacterMovementComponent::ServerMoveOld_Implementation",
  "UCharacterMovementComponent::ServerMoveOnlyRotation_Implementation",
  "UCharacterMovementComponent::SendClientAdjustment",
  "AShooterCharacter::UpdateSwimmingState",
  "APrimalCharacter::UpdateSwimmingState",
];
const portScope=/^(UCharacterMovementComponent|UShooterCharacterMovement|UMovementComponent|UPawnMovementComponent|UNavMovementComponent|MovementBaseUtility)::/;

export type PortCheck={by:string;date:string;hash:string;kind:"port"|"not-needed";note?:string};
export type PortRow={name:string;address:string;depth:number;via:string|null;calls:string[];check?:PortCheck};
export type PortTree={roots:string[];generated:string;unresolvedVirtualCalls:number;rows:PortRow[]};
export type PortStatus="verified"|"not-needed"|"stale"|"ported"|"missing";
export type PortLine=PortRow&{status:PortStatus;rust:string[]};

/** Slot -> most-derived implementation in UShooterCharacterMovement's UObject vtable. */
function vtableSlots() {
  const out=Bun.spawnSync(["bun",join(root,"tools","openark.ts"),"pdb","server","vtable","UShooterCharacterMovement"],{cwd:root}).stdout.toString();
  const section=out.split(/^const /m).find(s=>s.includes("{for `UObject'}"));
  if (!section) throw Error("UShooterCharacterMovement's UObject vtable is missing from openark pdb server vtable");
  const slots=new Map<number,string>();
  for (const line of section.split("\n")) {
    const m=line.match(/^\s*(\d+)\s.*?\b(\w+::~?\w+)\(/);
    if (m) slots.set(Number(m[1]),m[2]);
  }
  return slots;
}

const staticCall=/\b(\w+::~?\w+)\s*\(/g;
const aliasCall=/\(\*\*\(code \*\*\)\(([a-zA-Z]\w*) \+ (0x[0-9a-f]+)\)\)/g;
const unqualifiedCall=/(?<![\w:>.])([A-Z]\w*)\s*\(\s*this\b/g;
const classChain=["UShooterCharacterMovement","UCharacterMovementComponent","UPawnMovementComponent","UNavMovementComponent","UMovementComponent"];
// Ghidra prints a virtual call on the component as (**(code **)(this->_padding_ + 0x610))(...).
const virtualCall=/\(\*\*\(code \*\*\)\((?:this->_padding_|\*\(longlong \*\)this)\s*\+\s*(0x[0-9a-f]+)\)\)/g;

/** Movement-component functions one stock function calls: qualified, same-hierarchy unqualified, and virtual on `this`. */
export function calleesOf(name:string, text:string, exists:(n:string)=>boolean, slots:Map<number,string>) {
  const callees=new Set<string>();
  let unresolved=0;
  for (const m of text.matchAll(staticCall)) if (portScope.test(m[1]) && m[1]!==name) callees.add(m[1]);
  // Ghidra drops the class on calls within the hierarchy: CheckFall(this,...). Resolve up the chain.
  const own=name.split("::")[0], from=classChain.indexOf(own);
  const lookIn=from<0?[own]:classChain.slice(from);
  for (const m of text.matchAll(unqualifiedCall)) {
    const hit=lookIn.map(c=>c+"::"+m[1]).find(exists);
    if (hit && hit!==name) callees.add(hit);
  }
  // ...and through a local holding the vtable: lVar10 = this->_padding_; ... (**(code **)(lVar10 + 0x8d0))()
  const aliased=[...text.matchAll(aliasCall)].filter(m=>{
    const at=text.lastIndexOf(m[1]+" = ",m.index);
    return at>=0 && text.slice(at+m[1].length+3,text.indexOf(";",at)).trim()==="this->_padding_";
  }).map(m=>[m[0],m[2]] as const);
  for (const m of [...text.matchAll(virtualCall),...aliased]) {
    const hit=slots.get(parseInt(m[1],16)/8);
    if (!hit) unresolved++;
    else if (portScope.test(hit) && hit!==name) callees.add(hit);
  }
  return {calls:[...callees].sort(),unresolved};
}

export async function buildPortTree(previous?:PortTree):Promise<PortTree> {
  const d=await loadDecompile();
  if (!d) throw Error("No server decompile. See openark decompile where");
  const slots=vtableSlots(), files=new Map<string,string[]>();
  const body=(name:string)=>{
    const row=d.rows.get(name)?.[0];
    if (!row) return;
    let lines=files.get(row.file);
    if (!lines) files.set(row.file,lines=readFileSync(join(d.dir,row.file),"utf8").split("\n"));
    return {row,text:lines.slice(row.line-1,row.line-1+row.lines).join("\n")};
  };
  const checks=new Map((previous?.rows??[]).flatMap(r=>r.check?[[r.name,r.check] as const]:[]));
  const rows=new Map<string,PortRow>(portRoots.map(r=>[r,{name:r,address:"",depth:0,via:null,calls:[]}]));
  const queue=[...portRoots];
  let unresolved=0;
  while (queue.length) {
    const row=rows.get(queue.shift()!)!;
    const b=body(row.name);
    if (!b) continue;
    row.address=b.row.address;
    const {calls,unresolved:u}=calleesOf(row.name,b.text,n=>d.rows.has(n),slots);
    unresolved+=u;
    row.calls=calls;
    for (const c of row.calls) if (!rows.has(c)) { rows.set(c,{name:c,address:"",depth:row.depth+1,via:row.name,calls:[]}); queue.push(c); }
  }
  for (const r of rows.values()) { const c=checks.get(r.name); if (c) r.check=c; }
  return {roots:portRoots,generated:new Date().toISOString().slice(0,10),unresolvedVirtualCalls:unresolved,rows:[...rows.values()]};
}

export function readPortTree():PortTree|undefined {
  return existsSync(portFile)?JSON.parse(readFileSync(portFile,"utf8")):undefined;
}

/** Rust functions whose doc comment cites each stock function by name or address. */
export function rustPorts(rows:PortRow[]) {
  const byAddress=new Map(rows.filter(r=>r.address).map(r=>[parseInt(r.address,16)-0x140000000,r.name]));
  const names=new Set(rows.map(r=>r.name));
  const ports=new Map<string,{where:string;text:string}[]>();
  for (const file of driftRoots.flatMap(p=>rustFiles(resolve(root,p)))) {
    const src=readFileSync(file,"utf8").replaceAll("\r\n","\n"), rel=relative(root,file).replaceAll("\\","/");
    for (const u of units(src).found) {
      const cited=new Set([...u.doc.matchAll(/\b(\w+::~?\w+)/g)].map(m=>m[1]).filter(n=>names.has(n)));
      for (const a of addresses(u.doc)) { const n=byAddress.get(a); if (n) cited.add(n); }
      for (const n of cited) { const l=ports.get(n)??[]; l.push({where:rel+"::"+u.name,text:src.slice(u.start,u.end+1)}); ports.set(n,l); }
    }
  }
  return ports;
}

export const portHash=(rust:{where:string;text:string}[])=>
  new Bun.CryptoHasher("sha1").update(rust.toSorted((a,b)=>a.where<b.where?-1:1).map(p=>p.where+"\n"+p.text).join("\n")).digest("hex").slice(0,16);

export function portLines(tree:PortTree):PortLine[] {
  const ports=rustPorts(tree.rows);
  return tree.rows.map(r=>{
    const rust=ports.get(r.name)??[];
    const status:PortStatus=r.check?.kind==="not-needed"?"not-needed":r.check?(rust.length && r.check.hash===portHash(rust)?"verified":"stale"):rust.length?"ported":"missing";
    return {...r,status,rust:rust.map(p=>p.where)};
  });
}

export function portHeadline(lines:PortLine[]) {
  const n=(s:PortStatus)=>lines.filter(l=>l.status===s).length;
  return [
    `Movement functions copied and verified ${n("verified")+n("not-needed")}/${lines.length} | goal ${lines.length}/${lines.length}`,
    `  checked line by line ${n("verified")} | not needed on the server ${n("not-needed")} | ported, never checked ${n("ported")} | changed since its check ${n("stale")} | not ported ${n("missing")}`,
  ];
}

/** Every function under `name` in the spanning tree (first caller found from the root). */
export function subtree(lines:PortLine[], name:string) {
  const kids=new Map<string,PortLine[]>();
  for (const l of lines) if (l.via) { const k=kids.get(l.via)??[]; k.push(l); kids.set(l.via,k); }
  const out:PortLine[]=[], walk=(n:string)=>{ const l=lines.find(x=>x.name===n); if (!l) return; out.push(l); for (const k of kids.get(n)??[]) walk(k.name); };
  walk(name);
  return {out,kids};
}

const done=(s:PortStatus)=>s==="verified"||s==="not-needed";

/** Subtrees to hand out as assignments: biggest unfinished first, nested ones folded into their parent. */
export function portWork(lines:PortLine[], limit=8) {
  const {kids}=subtree(lines,portRoots[0]);
  const size=(n:string):PortLine[]=>subtree(lines,n).out;
  const picks:{name:string;total:number;open:number}[]=[];
  // A node is an assignment when it has 4..40 functions under it; bigger ones split into children.
  const visit=(n:string)=>{
    const all=size(n), open=all.filter(l=>!done(l.status)).length;
    if (!open) return;
    if (all.length<=40 || !(kids.get(n)??[]).length) { picks.push({name:n,total:all.length,open}); return; }
    const own=lines.find(l=>l.name===n)!;
    if (!done(own.status)) picks.push({name:n+" (own body)",total:1,open:1});
    for (const k of kids.get(n)??[]) visit(k.name);
  };
  for (const r of portRoots) visit(r);
  return picks.filter(p=>p.total>=4 || p.name.endsWith("(own body)")).toSorted((a,b)=>b.open-a.open).slice(0,limit);
}

/** The portmap note `rust-loop port verify` records alongside the checklist entry. */
export function portCheckNote(name:string, check:PortCheck, rust:string[]) {
  return check.kind==="not-needed"
    ? `Not needed on the server: ${check.note}. Recorded by ${check.by} (rust-loop port verify).`
    : `Checked line by line against stock by ${check.by}: ${check.note??"Rust matches "+name+" branch for branch"}. Rust: ${rust.join(", ")} (rust-loop port verify; editing the Rust marks it stale).`;
}

const mark:Record<PortStatus,string>={verified:"[x]","not-needed":"[-]",stale:"[!]",ported:"[~]",missing:"[ ]"};

/** Run `f` holding an exclusive lock beside tools/movement-port.json. A held lock fails fast so the
 * reviewer reruns; a lock older than a minute was left by a crashed run and is taken over. */
export function withPortLock<T>(f:()=>T, lock=portFile+".lock"):T {
  try { closeSync(openSync(lock,"wx")); }
  catch (e) {
    if ((e as NodeJS.ErrnoException).code!=="EEXIST") throw e;
    if (Date.now()-statSync(lock).mtimeMs<60_000) throw Error(`Another rust-loop port verify is recording right now (${lock}); rerun this command.`);
    rmSync(lock,{force:true});
    closeSync(openSync(lock,"wx"));
  }
  try { return f(); } finally { rmSync(lock,{force:true}); }
}

export async function port(args:string[]) {
  const flag=(f:string)=>{ const i=args.indexOf(f); return i>=0?args[i+1]:undefined; };
  if (args[0]==="verify") {
    const name=args[1], by=flag("--by"), notNeeded=flag("--not-needed"), note=flag("--note");
    if (!by) throw Error("Name who compared it line by line: --by <agent or thread>");
    // Several reviewers record checks at once: read, update and write the tree under a lock.
    const {check,rust}=withPortLock(()=>{
      const tree=readPortTree();
      if (!tree) throw Error("No movement tree. Run openark rust-loop port --refresh");
      const row=tree.rows.find(r=>r.name===name);
      if (!name || !row) throw Error(`Not in the stock movement tree: ${name}`);
      const rust=rustPorts(tree.rows).get(name)??[];
      if (!notNeeded && !rust.length) throw Error(`No Rust function's doc comment cites ${name}; port it first or pass --not-needed <reason>`);
      const check:PortCheck={by,date:new Date().toISOString().slice(0,10),hash:notNeeded?"":portHash(rust),kind:notNeeded?"not-needed":"port",...(notNeeded||note?{note:notNeeded??note}:{})};
      row.check=check;
      writeFileSync(portFile,JSON.stringify(tree,null,1)+"\n");
      return {check,rust};
    });
    console.log(`${name} checked against stock by ${by}${rust.length?" | Rust "+rust.map(p=>p.where).join(", "):""}`);
    // Every independent check becomes shared memory for the next agent that opens this function.
    const shared=portCheckNote(name,check,rust.map(p=>p.where));
    const pm=Bun.spawnSync(["portmap","-C",root,"note",name,shared],{stdout:"pipe",stderr:"pipe"});
    console.log(pm.success?`portmap note written: ${shared}`:`portmap note not written (${pm.stderr.toString().trim()||"portmap unavailable"}); run: portmap note ${name} "${shared}"`);
    return 0;
  }
  let tree=readPortTree();
  if (args.includes("--refresh") || !tree) {
    tree=await buildPortTree(tree);
    writeFileSync(portFile,JSON.stringify(tree,null,1)+"\n");
  }
  const lines=portLines(tree);
  if (args.includes("--json")) { console.log(JSON.stringify(lines,null,1)); return 0; }
  const only=flag("--subtree");
  if (args.includes("--tree") || only) {
    const {kids}=subtree(lines,portRoots[0]);
    const show=(n:string,indent:string)=>{
      const l=lines.find(x=>x.name===n)!;
      console.log(`${indent}${mark[l.status]} ${l.name}${l.rust.length?"  -> "+l.rust.join(", "):""}${l.check?.note?"  ("+l.check.note+")":""}`);
      for (const k of kids.get(n)??[]) show(k.name,indent+"  ");
    };
    for (const r of only?[only]:portRoots) show(r,"");
    console.log("[x] checked line by line  [-] not needed on the server  [~] ported, never checked  [!] changed since its check  [ ] not ported");
    return 0;
  }
  console.log(portHeadline(lines).join("\n"));
  console.log(`Stock tree from the ServerMove RPCs, SendClientAdjustment and UpdateSwimmingState (decompile + vtable, ${tree.generated}); ${tree.unresolvedVirtualCalls} virtual calls on the component had no vtable slot. Calls into the owning character are not followed yet.`);
  console.log("Assign by subtree, biggest unfinished first:");
  for (const w of portWork(lines)) console.log(`  ${w.name}  ${w.open} of ${w.total} unfinished`);
  console.log("Tree: openark rust-loop port --tree | --subtree <Class::Function>. After a line-by-line check: openark rust-loop port verify <Class::Function> --by <who> [--note <text>] | --not-needed <reason>");
  console.log("Once a subtree is fully checked, a remaining replay difference is a data gap (structures, cooked values, collision), not a reason to patch code.");
  return 0;
}
