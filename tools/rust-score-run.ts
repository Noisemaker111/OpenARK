// One comparable set of independent, private Island replays. Never substitute
// the last successful run for a failed, interrupted or incomplete attempt.
import {mkdirSync,mkdtempSync,readFileSync,writeFileSync} from "node:fs";
import {join,resolve} from "node:path";
import {codeHash} from "./parity/ledger.ts";
import {survivorLoop} from "./survivor-loop.ts";

export const root=resolve(import.meta.dir,"..");
export const base=join(root,"target","rust-score");
export const cases=["island-clock","island-walk-volumes","island-config-volumes","island-crossbow-layout"] as const;
export const digest=(file:string)=>new Bun.CryptoHasher("sha256").update(readFileSync(file)).digest("hex");
export const sourceId=()=>codeHash(["games/evolved","helpers","Cargo.toml","Cargo.lock",".cargo",
  "tools/offline-*.ts","tools/survivor-loop.ts","tools/recording-evidence.ts","tools/rust-focus.ts","tools/rust-score-run.ts"],1,root);
export type Receipt={file:string;hash:string;decoded?:string};
export type Run={started:string;source:string;loop?:Receipt;transfer?:Receipt;errors:string[];finished?:string};
export async function refresh() {
  mkdirSync(base,{recursive:true});
  const dir=mkdtempSync(join(base,"run-"));
  const save=(run:Run)=>writeFileSync(join(dir,"index.json"),JSON.stringify(run,null,2));
  writeFileSync(join(base,"latest"),dir);
  const run:Run={started:new Date().toISOString(),source:sourceId(),errors:[]};
  save(run);
  for (const kind of ["loop","transfer"] as const) {
    try {
      const args=kind==="loop"?["loop",...cases]:["transfer",cases[3]];
      await survivorLoop(args,(file,decoded)=>{run[kind]={file,hash:digest(file),decoded};});
      if (!run[kind]) throw Error("No completed report");
    } catch(e) {run.errors.push(kind+" "+String(e));}
    save(run);
  }
  if (sourceId()!==run.source) run.errors.push("Server or replay sources changed during refresh");
  else run.finished=new Date().toISOString();
  save(run);
  return dir;
}
