// 4thwall check: this PC
// bun tools/port-factory/translate.ts [--batch <plan packet>] [--scope ark|server]
// Private output in the engine checkout. Only the translation rules belong in OpenARK.
import {createHash} from "node:crypto";
import {readFileSync,writeFileSync,mkdirSync,mkdtempSync} from "node:fs";
import {isAbsolute,join,relative,resolve,sep} from "node:path";
import {engineRepo} from "../map.ts";
import {imageFor,localPdb} from "../openark-pdb.ts";
import {categorizeModule,classifyWinFuncModule} from "./coverage.ts";
import {ensureServerIndices,extractClassName,loadSdkIndex,loadWinIndex,resolveSdkClassFields,type WinIndexData} from "./winidx.ts";
import {COMPILER_STUB_RE, type BatchPacket} from "./plan.ts";
import {forwarder,slots,virtualMethods} from "./dispatch.ts";
import {lower} from "./lower.ts";
import {dependencyClosure,frontier,lowerCalls,matchedBody,type Row} from "./calls.ts";
import {lowerStructured} from "./structured.ts";
import {readMemberOffsets,restoreMemberOffsets,type MemberOffsets} from "./member-offsets.ts";
import {lowerZeroGuard,zeroFields} from "./float-guards.ts";
import {lowerEnumByteComparison,sameSourceName} from "./enum-byte.ts";

const root=resolve(import.meta.dir,"../..");
const hash=(p:string)=>createHash("sha256").update(readFileSync(p)).digest("hex");
type Source={name:string;file:string;line:number;count:number;signature:string;va:string};
export function sources(tsv:string,base:number) {
  const rows=new Map<number,Source|null>();
  for (const line of tsv.split(/\r?\n/)) {
    const [name,va,file,start,len,signature]=line.split("\t");
    if (!signature || !/^[a-f0-9]+$/i.test(va) || !/^src\/\w+\/[\w.-]+\.c$/.test(file) ||
        !/^[1-9]\d*$/.test(start) || !/^[1-9]\d*$/.test(len)) continue;
    const rva=parseInt(va,16)-base;
    if (rva<0 || rva>0xffffffff) continue;
    rows.set(rva,rows.has(rva)?null:{name,va,file,line:+start,count:+len,signature});
  }
  return rows;
}
function inspectBody(lines:string[],s:Source,offsets?:MemberOffsets) {
  const block=lines.slice(s.line-1,s.line-1+s.count);
  if (block.length!==s.count || block[0]!=="// "+s.name+" @ "+s.va || block[1]!=="// "+s.signature)
    return {blocker:"source range or signature"};
  const text=restoreMemberOffsets(block.slice(2).join("\n"),offsets).replace(/\/\*[\s\S]*?\*\//g," ");
  const convention=/^[^{}]*?\b(__thiscall|__cdecl)\b/.exec(text)?.[1];
  if (!convention) return {blocker:"calling convention"};
  const body=/^[^{}]*\{([\s\S]*)\}\s*$/.exec(text)?.[1];
  return body?{body,convention}:{blocker:"incomplete body"};
}
export function bodyOf(lines:string[],s:Source) {
  return inspectBody(lines,s).body;
}
function run(cmd:string[]) {
  const r=Bun.spawnSync(cmd,{cwd:root,stdout:"pipe",stderr:"pipe"});
  if (r.exitCode!==0) throw Error(cmd[0]+" failed\n"+r.stderr.toString().slice(-1800));
  return r.stdout.toString().trim();
}
function compileCommand(source:string,obj:string) {
  return ["rustc.exe","--edition=2024","--crate-type=lib","--emit=obj","-O","-C","panic=abort","-o",obj,source];
}

// Let Rust check definite assignment across joins and loops. A rejection in
// one speculative translation must never hide the other indexed functions.
function compileCandidates(source:string,obj:string,header:string,code:Map<string,string>,reject:(tag:string,reason:string)=>void) {
  for (;;) {
    const lines:string[]=[],chunks=[header];
    for (const [tag,rust] of code) {
      const chunk=rust+"\n";
      chunks.push(chunk);
      for (let i=0;i<chunk.length;i++) if (chunk[i]==="\n") lines.push(tag);
    }
    writeFileSync(source,chunks.join(""));
    if (!code.size) return;
    const r=Bun.spawnSync([...compileCommand(source,obj),"--error-format=json"],{cwd:root,stderr:"pipe",stdout:"pipe"});
    if (r.exitCode===0) return;
    const rejected=new Map<string,string>();
    const diagnostic=r.stderr.toString();
    const headerLines=header.split("\n").length-1;
    for (const line of diagnostic.trim().split(/\r?\n/)) {
      const item=JSON.parse(line);
      if (item.level!=="error") continue;
      for (const span of item.spans??[]) {
        const tag=span.is_primary && lines[span.line_start-headerLines-1];
        if (tag) rejected.set(tag,item.code?.code??item.message);
      }
    }
    if (!rejected.size) throw Error("Candidate compilation failed\n"+diagnostic.slice(-1800));
    for (const [tag,reason] of rejected) {
      code.delete(tag);
      reject(tag,reason);
    }
  }
}
export function checkResults(lines:string, expected:Map<number,Row>) {
  const pending=new Map(expected);
  for (const line of lines.split(/\r?\n/)) {
    const match=/^([a-f0-9]+)_[1-9]\d* ([a-z-]+)$/.exec(line);
    if (!match) throw Error("Invalid checked symbol "+line);
    const id=parseInt(match[1],16);
    if (pending.get(id)?.status!==match[2]) throw Error("Changed or unexpected result "+line);
    pending.delete(id);
  }
  if (pending.size) throw Error("Missing compiled results");
}
function recheck(dest:string,verify:string[],build:string,winidx:string) {
  const report=JSON.parse(readFileSync(join(dest,"report.json"),"utf8"));
  if (build!==report.build || hash(winidx)!==report.winidx) throw Error("Server build or symbol index changed");
  const checked=(file:string,digest:string)=>{
    const path=join(dest,file);
    if (hash(path)!==digest) throw Error("Changed batch input "+file);
    return path;
  };
  const rows=new Map(Object.entries(report.functions as Record<string,Row>).map(([id,row])=>[Number(id),row] as const));
  const compiled=new Map([...rows].filter(([,r])=>matchedBody(r.status) || ["different","unsupported","relocation",
    "call-flow","different-flow","unsupported-flow","different-float"].includes(r.status)));
  if (!compiled.size || compiled.size!==report.summary.compiled) throw Error("Incomplete batch");
  checked("candidates.rs",report.candidates);
  checkResults(run([...verify,checked("candidates.obj",report.object),checked("flows.tsv",report.flows)]),compiled);
  const closed=dependencyClosure(rows), chain=new Map<number,Row>();
  for (const id of closed) {
    const row=rows.get(id)!;
    if (row.status!=="call-flow") continue;
    chain.set(id,row);
    for (const target of row.targets!) chain.set(target,rows.get(target)!);
  }
  const link=report.linked;
  if (chain.size || link) {
    if (chain.size!==link?.exports) throw Error("Incomplete linked batch");
    checked("closed.rs",link.source);
    checked("closed.rsp",link.bindings);
    checkResults(run([...verify,checked("closed.obj",link.object),checked("closed.tsv",link.flows),
      checked("closed.dll",link.image)]),chain);
  }
  console.log("Reproduced saved Windows static verdicts",{compiled:compiled.size,linkedChainFunctions:chain.size});
  console.log("Includes rejected candidates. This checks existing binaries only, without regenerating sources.");
}

// Compile only the closed subset, without stubs or runtime libraries. Export
// each definition separately so the verifier can check the actual destinations.
function linkBatch(dest:string,header:string,code:Map<string,string>,manifests:string[],
    leafChecks:Map<string,string>,closed:Set<number>,verify:string[],report:Map<number,{status:string}>) {
  const source=join(dest,"closed.rs"),obj=join(dest,"closed.obj"),image=join(dest,"closed.dll");
  const flows=join(dest,"closed.tsv"),rsp=join(dest,"closed.rsp");
  const names=new Map<number,string>(),labels=new Set<string>(),selected:string[]=[];
  for (const line of manifests) {
    const [symbol,imports]=line.split("\t");
    const rva=parseInt(symbol.split("_")[1],16);
    if (!closed.has(rva)) continue;
    selected.push(line);
    names.set(rva,symbol);
    for (const label of imports.split(" ")) labels.add(label);
  }
  // Only link call chains. Standalone leaves (including floating point
  // methods outside the integer calling convention) stay in matched.rs.
  if (!selected.length) return;
  const needed=new Set([...labels].map(label=>parseInt(label.split("_")[1],16)));
  const units=new Map<string,string>();
  for (const [tag,rust] of code) {
    const rva=parseInt(tag,16);
    if (!closed.has(rva) || (!needed.has(rva) && !names.has(rva))) continue;
    if (!names.has(rva)) names.set(rva,"port_"+tag);
    const leafCheck=leafChecks.get(tag);
    if (leafCheck) selected.push(leafCheck);
    units.set(tag,rust);
  }
  const options=[...names.values()].map(name=>"/export:"+name);
  for (const label of labels) {
    const target=names.get(parseInt(label.split("_")[1],16));
    if (!target) throw Error("No implementation for "+label);
    options.push("/alternatename:"+label+"="+target);
  }
  writeFileSync(source,header+[...units.values()].join("\n"));
  writeFileSync(flows,selected.join("\n"));
  writeFileSync(rsp,options.join("\n")+"\n");
  run(compileCommand(source,obj));
  const linker=join(run(["rustc.exe","--print","sysroot"]),"lib/rustlib/x86_64-pc-windows-msvc/bin/rust-lld.exe");
  run([linker,"-flavor","link","/dll","/noentry","/noimplib","/nodefaultlib","/opt:noicf","/out:"+image,"@"+rsp,obj]);
  for (const line of run([...verify,obj,flows,image]).split(/\r?\n/)) {
    const [tag,status]=line.split(" ");
    if (!units.delete(tag) || status!==report.get(parseInt(tag,16))?.status) throw Error("Changed after linking "+line);
  }
  if (units.size) throw Error("Missing linked functions");
  return {source:hash(source),image:hash(image),object:hash(obj),flows:hash(flows),bindings:hash(rsp),exports:names.size};
}
function translate(args:string[]) {
  let scope="server",batch:string|undefined,memberOffsets:string|undefined;
  const names=new Set<string>();
  const replay=args.length===2 && args[0]==="--recheck"?resolve(args[1]):undefined;
  for (let i=0;i<args.length;i++) {
    if (replay) break;
    if (args[i]==="--batch" && args[i+1]) batch=args[++i];
    else if (args[i]==="--function" && args[i+1]) names.add(args[++i]);
    else if (args[i]==="--member-offsets" && args[i+1]) memberOffsets=args[++i];
    else if (args[i]==="--scope" && ["ark","server"].includes(args[i+1])) scope=args[++i];
    else throw Error("Expected [--batch <packet.json> | --function <symbol> ...] [--member-offsets <offsets.tsv>] [--scope ark|server] or --recheck <batch directory>");
  }
  if (batch && names.size) throw Error("Choose a planner packet or exact function names");
  const engine=resolve(engineRepo()),dir=join(engine,"decompile/server");
  const pdb=localPdb("server").pdb, exe=pdb && imageFor(pdb);
  if (!exe) throw Error("Requires a local Windows server PDB and executable");
  const build=hash(exe);
  const offsetsText=memberOffsets && readFileSync(memberOffsets,"utf8");
  const offsets=offsetsText?readMemberOffsets(offsetsText,build):undefined;
  const {winidx,sdkidx}=ensureServerIndices();
  const verify=["cargo.exe","run","-q","--offline","--profile","fast","-p","arkpdb","--example","verify_ports","--",exe,winidx];
  if (replay) return recheck(replay,verify,build,winidx);
  if (readFileSync(join(dir,"exe.sha256"),"utf8").trim()!==build) throw Error("Server and decompile builds differ");
  if (!readFileSync(winidx).subarray(28,44).equals(readFileSync(sdkidx).subarray(12,28)))
    throw Error("SDK and Windows indices come from different PDBs");
  const win=loadWinIndex(winidx,{loadVtables:true}),sdk=loadSdkIndex(sdkidx);
  const index=join(dir,"index.tsv");
  const map=sources(readFileSync(index,"utf8"),Number(win.imageBase));
  const virtual=virtualMethods(win,sdk,(rva,name)=>{
    const source=map.get(rva);
    return source?.name===name?source.signature:undefined;
  });
  const vtables=join(engine,"map/server/index/vtables.tsv");
  const table=slots(readFileSync(vtables,"utf8"));
  const signatures=new Map<string,string|null>();
  for (const s of map.values()) {
    if (s) signatures.set(s.name,signatures.has(s.name)?null:s.signature);
  }
  const packet=batch?JSON.parse(readFileSync(batch,"utf8")) as BatchPacket:undefined;
  if (packet && (packet.schema_version!==1 || !Array.isArray(packet.functions) || !packet.functions.length))
    throw Error("Expected a nonempty planner packet");
  const selected=packet && new Map(packet.functions.map(f=>[Number(f.win_rva),f]));
  const roots=selected?new Set(selected.keys()):names.size?new Set<number>():undefined;
  if (names.size) {
    for (const name of names) {
      const exact=win.funcs.filter(f=>f.mangled===name || f.pretty===name);
      if (exact.length!==1) throw Error(`Expected one indexed function for ${name}, found ${exact.length}. Use the mangled name for an overload.`);
      roots!.add(exact[0].rva);
    }
  }
  const out=join(engine,"target/port-factory");
  const rel=relative(root,out);
  if (!isAbsolute(rel) && !rel.startsWith(".."+sep)) throw Error("Generated sources require a separate private engine checkout");
  mkdirSync(out,{recursive:true});
  const dest=mkdtempSync(join(out,"batch-"));
  const files=new Map<string,typeof win.funcs>();
  const report=new Map<number,Row & {name:string;kind?:string;control?:string[];fields?:string[];source?:string;callers:number;unresolved?:number[]}>();
  const code=new Map<string,string>();
  const zeroGuards=new Map<string,NonNullable<ReturnType<typeof zeroFields>>>();
  const leafChecks=new Map<string,string>();
  const manifests:string[]=[], callers=new Set<number>();
  const virtuals:{caller:number;slot:number;destination:string;rust:string}[]=[];
  function enqueue(f:typeof win.funcs[number]) {
    if (report.has(f.rva)) return;
    const s=map.get(f.rva);
    const status=!s || !sameSourceName(f.pretty,s.name)?"unresolved source":f.calleesLen?"calls":"candidate";
    report.set(f.rva,{name:f.pretty,status,callers:f.callersLen});
    if (f.calleesLen) callers.add(f.rva);
    if (s && (status==="candidate" || status==="calls")) {
      const list=files.get(s.file)??[];
      list.push(f);
      files.set(s.file,list);
    }
  }
  for (const f of win.funcs) {
    if (!roots && (COMPILER_STUB_RE.test(f.pretty) || COMPILER_STUB_RE.test(f.mangled))) continue;
    const category=categorizeModule(classifyWinFuncModule(f.pretty,f.mangled));
    if (roots ? !roots.has(f.rva) : category!=="ark_game" && (scope==="ark" || category!=="engine_server")) continue;
    const plan=selected?.get(f.rva);
    if (plan && (plan.mangled!==f.mangled || plan.win_size!==f.size)) throw Error("Stale batch "+plan.demangled);
    enqueue(f);
  }
  if (selected && (selected.size!==packet!.functions.length || selected.size!==report.size)) throw Error("Unresolved batch members");
  const layouts=new Map<string,ReturnType<typeof resolveSdkClassFields>>();
  function layout(owner:string) {
    if (!layouts.has(owner)) layouts.set(owner,resolveSdkClassFields(sdk,owner,10000));
    return layouts.get(owner);
  }
  if (names.size) {
    // Measure the indexed dependency graph even when a selected root cannot
    // compile. A failed parent must not hide independently checkable callees.
    const pending=win.funcs.filter(f=>roots!.has(f.rva));
    const stamps=new Set(pending.map(f=>f.rva));
    for (const f of pending) {
      enqueue(f);
      for (const id of win.callees.subarray(f.calleesStart,f.calleesStart+f.calleesLen)) {
        const callee=win.funcs[id];
        if (!callee) throw Error(`Invalid callee index for ${f.pretty}`);
        if (!stamps.has(callee.rva)) {
          stamps.add(callee.rva);
          pending.push(callee);
        }
      }
    }
  }
  for (const [file,functions] of files) {
    // A later batch dependency can live in an already processed file.
    // Requeue that file with only the new methods. Each RVA is visited once.
    files.delete(file);
    const lines=readFileSync(join(dir,file),"utf8").split(/\r?\n/);
    for (const f of functions) {
      const row=report.get(f.rva)!, s=map.get(f.rva)!;
      const {body,blocker,convention}=inspectBody(lines,s,offsets?.get(s.va));
      row.blocker=blocker;
      row.source=file+":"+s.line;
      const tag=f.rva.toString(16)+"_"+f.size;
      if (!body || !convention) continue;
      const enumComparison=convention==="__thiscall" && !f.calleesLen &&
        lowerEnumByteComparison(s.name,s.signature,tag,body);
      if (enumComparison) {
        code.set(tag,enumComparison.rust);
        leafChecks.set(tag,enumComparison.symbol+"\tregisters:84_1");
        Object.assign(row,{status:"pending",kind:"structured body",control:["branch"]});
        continue;
      }
      const method={...s,rva:f.rva};
      const ids=win.callees.subarray(f.calleesStart,f.calleesStart+f.calleesLen);
      const targets=Array.from(ids,id=>{
        const target=win.funcs[id], source=map.get(target.rva);
        return {name:target.pretty,rva:target.rva,signature:source?.name===target.pretty?source.signature:undefined};
      });
      const known=targets.filter(t=>t.signature!==undefined) as {name:string;rva:number;signature:string}[];
      if (convention==="__thiscall" && !targets.length) {
        const fields=zeroFields(s.signature,body,layout);
        if (fields) zeroGuards.set(tag,fields);
      }
      const linear=known.length===targets.length && known.length && !/[{}]/.test(body)
        ?lowerCalls(method,tag,body,known,convention):undefined;
      if (linear) {
        code.set(tag,linear.rust);
        manifests.push(linear.symbol+"\t"+linear.symbols.join(" "));
        Object.assign(row,{status:"pending",kind:"direct calls",targets:linear.edges});
      } else {
        const owner=convention==="__thiscall" && !targets.length?layout(s.name.split("::")[0]):undefined;
        const leaf=owner && lower({...s,tag,body,fields:owner.fields,bytes:owner.size});
        if (leaf) {
          code.set(tag,leaf.rust);
          Object.assign(row,{status:"pending",kind:leaf.kind,fields:leaf.fields,control:leaf.kind==="branch"?["branch"]:[]});
          continue;
        }
        const translated=lowerStructured(method,tag,body,targets,convention,layout,virtual);
        if (translated.rust) {
          code.set(tag,translated.rust);
          Object.assign(row,{status:"pending",kind:translated.edges.length?"structured calls":"structured body",
            control:translated.control,fields:translated.fields});
          if (translated.virtualCalls.length) {
            row.virtualCalls=translated.virtualCalls;
            row.blocker="unverified virtual dispatch";
          }
          if (translated.edges.length) {
            row.targets=translated.edges;
            manifests.push(translated.symbol+"\t"+translated.symbols.join(" ")+"\treachable");
          } else if (translated.pointerArgs) {
            leafChecks.set(tag,translated.symbol+"\tpointers:"+translated.pointerArgs);
          } else if (translated.registerAbi) {
            leafChecks.set(tag,translated.symbol+"\tregisters:"+translated.registerAbi);
          }
        } else {
          row.status="unsupported body";
          row.blocker=translated.blocker;
          if (targets.length) continue;
          const route=forwarder(s.name,s.signature,body,tag,table,signatures);
          if (route) {
            virtuals.push({caller:f.rva,...route});
            row.status="requires virtual implementation";
          }
          continue;
        }
      }
      if (selected) for (const id of ids) enqueue(win.funcs[id]);
    }
  }
  if (zeroGuards.size) {
    const tags=join(dest,"float-zero-tags.txt");
    writeFileSync(tags,[...zeroGuards.keys()].join("\n"));
    const native=run([...verify,"--float-zero-guards",tags]);
    for (const line of native.split(/\r?\n/).filter(Boolean)) {
      const [tag,tests]=line.split("\t");
      const fields=zeroGuards.get(tag);
      if (!fields || !tests) throw Error("Unrequested floating guard "+line);
      if (!code.has(tag) || !tests.split(" ").some(test=>test.endsWith(":1"))) continue;
      const corrected=lowerZeroGuard(tag,fields,tests);
      if (corrected) code.set(tag,corrected);
    }
  }
  const header="#![allow(non_snake_case,non_camel_case_types)]\n";
  const source=join(dest,"candidates.rs"), obj=join(dest,"candidates.obj");
  compileCandidates(source,obj,header,code,(tag,reason)=>{
    const row=report.get(parseInt(tag,16))!;
    row.status="rejected Rust";
    row.blocker=reason;
  });
  const compiledManifests=manifests.filter(line=>code.has(line.split("_").slice(1,3).join("_")));
  const compiledLeaves=[...leafChecks].filter(([tag])=>code.has(tag)).map(([,line])=>line);
  const dispatch=join(dest,"dispatch.rs");
  writeFileSync(dispatch,header+virtuals.map(v=>v.rust).join("\n"));
  if (virtuals.length) run(["rustc.exe","--edition=2024","--crate-type=lib","--emit=metadata","-o",join(dest,"dispatch.rmeta"),dispatch]);
  const verified:string[]=[],conditional:string[]=[];
  const flows=join(dest,"flows.tsv");
  writeFileSync(flows,[...compiledManifests,...compiledLeaves].join("\n"));
  if (code.size) {
    const checks=run([...verify,obj,flows]);
    for (const line of checks.split(/\r?\n/)) {
      const [tag,status]=line.split(" ");
      const row=report.get(parseInt(tag.split("_")[0],16));
      const allowed=row?.targets?["different-flow","unsupported-flow","call-flow"]:
        ["different","different-float","identical","home-slots","pointer-flow","register-flow","float-flow","unsupported","relocation"];
      if (!row || !code.has(tag) || row.status!=="pending" || !allowed.includes(status))
        throw Error("Invalid comparison output "+line);
      row.status=status;
      if (matchedBody(status) && !row.virtualCalls?.length) verified.push(code.get(tag)!);
      if (status==="call-flow") conditional.push(code.get(tag)!);
    }
  }
  const closed=dependencyClosure(report);
  const blockers=frontier(report,closed,roots);
  writeFileSync(join(dest,"blockers.json"),JSON.stringify(blockers));
  const linked=closed.size?linkBatch(dest,header,code,compiledManifests,leafChecks,closed,verify,report):undefined;
  for (const row of report.values()) {
    if (row.status==="call-flow") row.unresolved=[...new Set(row.targets!.filter(id=>!closed.has(id)))];
  }
  const counts:Record<string,number>={},kinds:Record<string,number>={};
  const compiledIds=new Set([...code.keys()].map(tag=>parseInt(tag,16)));
  const classCoverage=new Map<string,{considered:number;compiled:number;verified:number}>();
  for (const [id,{name,status,kind}] of report) {
    if (status==="pending") throw Error("Missing compiled symbol");
    counts[status]=(counts[status]??0)+1;
    if (matchedBody(status) && kind) kinds[kind]=(kinds[kind]??0)+1;
    const owner=extractClassName(name);
    if (owner) {
      const coverage=classCoverage.get(owner)??{considered:0,compiled:0,verified:0};
      coverage.considered++;
      coverage.compiled+=Number(compiledIds.has(id));
      coverage.verified+=Number(closed.has(id));
      classCoverage.set(owner,coverage);
    }
  }
  // An unresolved call must never silently become a stub. Rank shared callees
  // by the number of distinct caller functions they could unblock.
  const dependents = new Map<number,Set<number>>();
  for (const f of win.funcs) {
    if (!callers.has(f.rva)) continue;
    for (const id of win.callees.subarray(f.calleesStart,f.calleesStart+f.calleesLen)) {
      const callee=win.funcs[id];
      if (!callee) throw Error("Invalid callee in symbol index");
      const callers=dependents.get(callee.rva)??new Set<number>();
      callers.add(f.rva);
      dependents.set(callee.rva,callers);
    }
  }
  const dependencies=win.funcs.filter(f=>dependents.has(f.rva)).map(f=>({
    rva:f.rva,name:f.pretty,status:report.get(f.rva)?.status??"outside selection",
    callers:[...dependents.get(f.rva)!],
  })).sort((a,b)=>b.callers.length-a.callers.length || a.rva-b.rva);
  writeFileSync(join(dest,"dependencies.json"),JSON.stringify(dependencies));
  const translatedControl={branch:{compiled:0,matched:0},loop:{compiled:0,matched:0}};
  for (const tag of code.keys()) {
    const row=report.get(parseInt(tag,16))!;
    for (const flow of ["branch","loop"] as const) {
      if (!row.control?.includes(flow)) continue;
      translatedControl[flow].compiled++;
      if (closed.has(parseInt(tag,16))) translatedControl[flow].matched++;
    }
  }
  const classes=[...classCoverage.values()];
  const indexedRoots=names.size?indexedRootCoverage(win,roots!,report,compiledIds,closed):undefined;
  const summary={considered:report.size,batchRoots:roots?.size,compiled:code.size,counts,staticMatchesByKind:kinds,translatedControl,
    classes:{considered:classes.length,compiled:classes.filter(c=>c.compiled>0).length,verified:classes.filter(c=>c.verified>0).length},
    compiledCallers:compiledManifests.length,conditionalCallers:conditional.length,
    compiledVirtualCallers:[...compiledIds].filter(id=>report.get(id)?.virtualCalls?.length).length,
    callersWithCheckedDependencies:closed.size-verified.length,linkedChainFunctions:linked?.exports??0};
  writeFileSync(join(dest,"matched.rs"),header+verified.join("\n"));
  writeFileSync(join(dest,"checked-callers.rs"),header+conditional.join("\n"));
  writeFileSync(join(dest,"report.json"),JSON.stringify({build,linked,flows:hash(flows),object:code.size?hash(obj):undefined,vtables:hash(vtables),dispatch:hash(dispatch),virtuals:virtuals.map(({caller,slot,destination})=>({caller,slot,destination})),winidx:hash(winidx),sdkidx:hash(sdkidx),index:hash(index),
    rustc:run(["rustc.exe","--version"]),candidates:hash(source),summary,classes:Object.fromEntries(classCoverage),
    indexedRoots,memberOffsets:offsetsText?createHash("sha256").update(offsetsText).digest("hex"):undefined,
    functions:Object.fromEntries(report)},null,2));
  console.log(summary,dest);
  console.log("Shared blockers by affected caller (overlap possible)",blockers.map(({reason,affected})=>[reason,affected]));
  console.log("Static Windows checks. Call flow assumes indexed signatures and callee behavior. No runtime or Linux proof.");
  const closedRoots=roots && [...roots].filter(id=>closed.has(id)).length;
  if (roots) console.log(`Selected functions verified ${closedRoots}/${roots.size}`);
  if (!verified.length || (selected && !closedRoots) || (names.size && closedRoots!==roots!.size)) process.exitCode=2;
}

function indexedRootCoverage(win:WinIndexData,roots:Set<number>,report:Map<number,Row>,
    compiled:Set<number>,closed:Set<number>) {
  return Object.fromEntries(win.funcs.filter(f=>roots.has(f.rva)).map(root=>{
    const queue=[root.id], seen=new Set(queue);
    const verifiedPaths:Record<number,number[]>={};
    const predecessor=new Map<number,number>();
    let compiledDependencies=0, verifiedDependencies=0;
    for (const id of queue) {
      const f=win.funcs[id];
      if (id!==root.id) {
        compiledDependencies+=Number(compiled.has(f.rva));
        if (closed.has(f.rva)) {
          verifiedDependencies++;
          const path=[f.rva];
          for (let step=id;step!==root.id;) {
            step=predecessor.get(step)!;
            path.push(win.funcs[step].rva);
          }
          verifiedPaths[f.rva]=path.reverse();
        }
      }
      for (const target of win.callees.subarray(f.calleesStart,f.calleesStart+f.calleesLen)) {
        if (seen.has(target)) continue;
        seen.add(target);
        predecessor.set(target,id);
        queue.push(target);
      }
    }
    const row=report.get(root.rva)!;
    return [root.rva,{name:root.pretty,status:row.status,blocker:row.blocker,verified:closed.has(root.rva),
      indexedDependencies:seen.size-1,compiledDependencies,verifiedDependencies,verifiedPaths}];
  }));
}
if (import.meta.main) translate(process.argv.slice(2));
