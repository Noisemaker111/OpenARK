// 4thwall check: this PC
// Recover member offsets from the local analyzed project for a selected sweep.
import {createHash} from "node:crypto";
import {existsSync,mkdtempSync,readFileSync,renameSync,writeFileSync} from "node:fs";
import {join,resolve} from "node:path";
import {GHIDRA} from "../decompile.ts";
import {engineRepo} from "../map.ts";
import {ensureServerIndices,loadWinIndex} from "./winidx.ts";

const alias="_padding_";
const sha=(text:string)=>createHash("sha256").update(text).digest("hex");
export type MemberOffsets={source:string;members:{at:number;offset:number}[]};

export function readMemberOffsets(text:string,build:string) {
  const [actual,...lines]=text.trimEnd().split(/\r?\n/);
  if (actual.toLowerCase()!==build) throw Error("Member offsets belong to a different executable");
  const entries=new Map<string,MemberOffsets>();
  for (const line of lines) {
    const [va,source,encoded,extra]=line.split("\t");
    if (!/^[\da-f]+$/.test(va) || !/^[\da-f]{64}$/.test(source) || !/^\d+:\d+(?: \d+:\d+)*$/.test(encoded) ||
        extra!==undefined || entries.has(va)) throw Error("Invalid member offset row");
    const members=encoded.split(" ").map(pair=>{
      const [at,offset]=pair.split(":").map(Number);
      return {at,offset};
    });
    entries.set(va,{source,members});
  }
  return entries;
}

export function restoreMemberOffsets(text:string,entry?:MemberOffsets) {
  if (!entry || sha(text.trimEnd())!==entry.source) return text;
  let result="",end=0;
  for (const {at,offset} of entry.members) {
    if (!Number.isSafeInteger(at) || !Number.isSafeInteger(offset) || at<end ||
        text.slice(at,at+alias.length)!==alias || !/[.>]/.test(text[at-1]??"") ||
        /\w/.test(text[at+alias.length]??"")) throw Error("Member offset does not name a field token");
    result+=text.slice(end,at)+"field_0x"+offset.toString(16);
    end=at+alias.length;
  }
  return result+text.slice(end);
}

function recover(batch:string) {
  const engine=engineRepo(), dir=join(engine,"decompile/server");
  const report=JSON.parse(readFileSync(join(batch,"report.json"),"utf8"));
  const build=readFileSync(join(dir,"exe.sha256"),"utf8").trim();
  if (!report.summary?.batchRoots || build!==report.build) throw Error("Expected a selected batch from the current stock executable");
  const {winidx}=ensureServerIndices();
  if (createHash("sha256").update(readFileSync(winidx)).digest("hex")!==report.winidx) throw Error("Windows symbol index changed");
  const {imageBase}=loadWinIndex(winidx);
  const frontier=JSON.parse(readFileSync(join(batch,"blockers.json"),"utf8")) as {targets:{callers:number[]}[]}[];
  const roots=new Set(Object.keys(report.indexedRoots??{}).map(Number));
  if (!roots.size) for (const group of frontier) for (const target of group.targets)
    for (const root of target.callers) roots.add(root);
  const functions=Object.entries(report.functions as Record<string,{blocker?:string}>)
    .filter(([id,row])=>/::(?:_padding_|field_0x[\da-f]+)$/.test(row.blocker??"") || roots.has(Number(id)));
  if (!functions.length) throw Error("No selected member offsets to recover");
  const project=join(dir,"project"), headless=join(GHIDRA,"support","analyzeHeadless.bat");
  if (!existsSync(join(project,"job.gpr")) || !existsSync(headless)) throw Error("Requires the local analyzed Ghidra project");
  const output=mkdtempSync(join(engine,"target/port-factory/members-"));
  const input=join(output,"functions.txt"), partial=join(output,"offsets.tmp"), dest=join(output,"offsets.tsv");
  writeFileSync(input,functions.map(([id])=>(BigInt(id)+imageBase).toString(16)).join("\n"));
  const result=Bun.spawnSync([headless,project,"job","-process","ShooterGameServer.exe","-noanalysis","-readOnly",
    "-scriptPath",resolve(import.meta.dir,"../decompile"),"-postScript","RecoverMemberOffsets.java",input,partial,build],
    {stdout:"pipe",stderr:"pipe",stdin:"ignore"});
  if (result.exitCode || !existsSync(partial)) throw Error(result.stdout.toString().split(/\r?\n/).slice(-16).join("\n")+result.stderr);
  const entries=readMemberOffsets(readFileSync(partial,"utf8"),build);
  if (!entries.size) throw Error("No member offsets recovered");
  renameSync(partial,dest);
  console.log(`Recovered member offsets in ${entries.size}/${functions.length} selected functions. ${dest}`);
}

if (import.meta.main) {
  const [batch,extra]=process.argv.slice(2);
  if (!batch || extra) throw Error("Expected one selected translation batch directory");
  recover(resolve(batch));
}
