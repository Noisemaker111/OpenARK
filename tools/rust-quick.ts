// Local, read-only comparison against independent stock evidence. Only --api
// may spawn processes, and Cargo checks freshness before we use the helper.
import {existsSync,readdirSync} from "node:fs";
import {join,resolve} from "node:path";
import {compareIndices} from "./wire-indices.ts";

export const quickUsage="quick [--api] [net-layout.txt ...]";

function layouts(root:string, args:string[]) {
  if (args.some(s=>s.startsWith("-"))) throw Error("Usage: openark rust-loop "+quickUsage);
  if (args.length) return args.map(s=>resolve(root,s));
  const base=join(root,"target/net");
  const files=existsSync(base) ? readdirSync(base).filter(s=>s.startsWith("netrec-"))
    .map(s=>join(base,s,"net-layout.txt")).filter(existsSync).sort() : [];
  if (!files.length) throw Error("Unverified. No saved layouts under target/net. Supply an existing net-layout.txt.");
  return files;
}

// Report declaring methods once across inherited tables and repeated dumps.
// A class without a direct registration is unresolved, not a missing method.
export function apiSummary(maps:string[]) {
  const missing=new Set<string>(), unresolved=new Set<string>(), drift=new Set<string>();
  const unchecked=new Set<string>();
  let matched=0,spawned=0,inherited=0;
  for (const map of maps) {
    const [header,...rows]=map.trimEnd().split(/\r?\n/);
    if (!header.startsWith("class\tdeclared_by\trpc\t") || !rows.length) throw Error("Invalid or empty wire_api output");
    for (const row of rows) {
      const [cls,owner,method,id,,,,,status]=row.split("\t");
      if (!cls || !owner || !method || !/^\d+$/.test(id)) throw Error("Incomplete wire_api row");
      switch (status) {
        case "same-index": matched++; break;
        case "spawn-table": spawned++; break;
        case "inherited-table": inherited++; break;
        case "no-direct-table":
          unresolved.add(cls);
          if (owner===cls) unchecked.add(owner+"."+method);
          break;
        case "missing": missing.add(owner+"."+method); break;
        case "collision": case "renumbered": case "encoding":
          drift.add(status+" "+cls+"."+method+" at "+id); break;
        default: throw Error("Unknown wire_api verdict "+status);
      }
    }
  }
  if (!maps.length) throw Error("No API comparisons");
  return {matched,spawned,inherited,missing:[...missing].sort(),unresolved:unresolved.size,
    unresolvedClasses:[...unresolved].sort(),unchecked:[...unchecked].sort(),drift:[...drift].sort(),
    code:drift.size || missing.size ? 1 : unresolved.size ? 2 : 0};
}

export function quick(root:string,cargo:string,args:string[]) {
  const start=performance.now();
  const api=args[0]==="--api";
  const files=layouts(root,api?args.slice(1):args);
  const {next,changed}=compareIndices(root,files);
  console.log("Source RPC indices only |",files.length,"layouts |",next.observed,"recorded extra classes |",
    changed?"drift found":"indices current","|",Math.round(performance.now()-start),"ms");
  if (!api) {
    console.log("Use quick --api for missing registrations and encoding. Handler behavior is unverified.");
    return changed?1:0;
  }
  const build=Bun.spawnSync([cargo,"build","--offline","--locked","--manifest-path","games/evolved/ark-server/Cargo.toml",
    "--profile","fast","--target-dir","target","--example","wire_api"],{cwd:root,stdout:"inherit",stderr:"inherit"});
  if (build.exitCode!==0) throw Error("Offline wire_api build failed. Startup tables unverified.");
  const exe=join(root,"target/fast/examples",process.platform==="win32"?"wire_api.exe":"wire_api");
  const report=apiSummary(files.map(file=>{
    const p=Bun.spawnSync([exe,file],{cwd:root,stdout:"pipe",stderr:"pipe"});
    if (p.exitCode!==0 && p.exitCode!==1) throw Error(file+" "+p.stderr.toString());
    return p.stdout.toString();
  }));
  console.log("RPC rows including repeats |",report.matched,"direct matches |",report.spawned,"spawn table matches |",
    report.inherited,"inherited table matches |",report.unresolved,"unresolved classes |",report.unchecked.length,
    "unchecked declarations |",report.missing.length,"missing methods |",report.drift.length,"index or encoding differences");
  for (const cls of report.unresolvedClasses) console.log("Unresolved",cls);
  for (const method of report.unchecked) console.log("Unchecked",method);
  for (const method of report.missing) console.log("Missing",method);
  for (const issue of report.drift) console.log(issue);
  console.log("Handler behavior is unverified.");
  return changed?1:report.code;
}
