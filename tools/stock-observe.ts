// Observe individual ASE actors during the stock parity route. One private
// save, no player profiles, no client, no changes to an existing map.
import {mkdirSync, mkdtempSync, readFileSync, writeFileSync} from "node:fs";
import {join, resolve} from "node:path";
import {buildServerLibs, type ServerBuild} from "../ark-render/tools/vps/live.ts";
import {testmapLineScript} from "../ark-render/tools/vps/testmap.ts";
import {sshPullFile,sshRun} from "../ark-render/tools/lib/ssh.ts";
import {placeScript,remote} from "./net.ts";
import {bootScript,bootVerdict} from "./parity/steps.ts";
import {summarize} from "./stock-observations.ts";
import {hex} from "./parity/cases.ts";
import {CLASS_DEFAULTS_REQ,CLASS_DEFAULTS_TXT,DUMP_LINE} from "./pkg.ts";

const root=resolve(import.meta.dir,"..");
const digest=(bytes:Buffer)=>new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
export type Observation = {
  saveHash:string; mods:string[]; viewers:number[][]; dinos:number[][]; sites:number[][];
  // [source site, compacted slot, target site], all zero-based.
  links?:number[][];
  defaults?:boolean;
  viewerTeam?:number;
};

export function request(name:string, spec:Observation) {
  const xyz=(a:number[])=>Array.isArray(a)&&a.length===3&&a.every(n=>Number.isFinite(n)&&Math.abs(n)<1e7);
  if (!/^obs-[a-f0-9]{12}$/.test(name) || !/^[a-f0-9]{64}$/.test(spec.saveHash)
    || (spec.defaults!==undefined && typeof spec.defaults!=="boolean")
    || (spec.viewerTeam!==undefined && (!Number.isSafeInteger(spec.viewerTeam) ||
      spec.viewerTeam<50000 || spec.viewerTeam===50001 || spec.viewerTeam>2147483647))
    || !spec.mods.every(m=>typeof m==="string" && /^[1-9]\d{0,18}$/.test(m))
    || !spec.viewers.length || spec.viewers.length>5 || !spec.viewers.every(xyz)
    || !spec.sites.every(xyz) || spec.sites.length>32 || spec.dinos.length>16
    || (spec.links!==undefined && !spec.links.every(a=>Array.isArray(a)&&a.length===3
      && a.every(n=>Number.isSafeInteger(n)&&n>=0)&&a[0]<spec.sites.length&&a[2]<spec.sites.length))
    || spec.dinos.length+spec.sites.length===0 || !spec.dinos.every(a=>Array.isArray(a)&&a.length===2
      && a.some(n=>n!==0)&&a.every(n=>Number.isInteger(n)&&n>=0&&n<=0xffffffff)))
    throw Error("Invalid observation request");
  // stand_at offsets by (+400, 0, +300). The request specifies the pawn's position.
  return ["run "+name,"empty_secs 3","route_secs "+30*spec.viewers.length,"mask keep","idle keep",
    ...(spec.viewerTeam===undefined?[]:["watch_team "+spec.viewerTeam]),
    ...spec.viewers.map(([x,y,z])=>"waypoint "+[x-400,y,z-300].join(" ")),
    ...spec.dinos.map(a=>"watch_dino "+a.join(" ")),...spec.sites.map(a=>"watch_site "+a.join(" "))].join("\n");
}

function testmap(...args:string[]) {
  const call=Bun.spawnSync([process.execPath,"tools/openark.ts","vps","testmap",...args],
    {cwd:root,stdout:"pipe",stderr:"pipe",timeout:180000});
  if (call.exitCode!==0) throw Error("testmap "+args[0]+" failed: "+call.stderr.toString().slice(-900));
}

async function checked(cmd:string) {
  const r=await remote(cmd,false);
  if(r.status) throw Error("Stock testmap operation failed: "+r.out.slice(-500));
  return r.out;
}

// First enumerate actual loaded paths, including mod classes. Then request
// inherited fields explicitly: the normal dump only shows child overrides.
const baselineFields=["Role","RemoteRole","bCanBeDamaged","bReplicateMovement","bIsFoundation",
  "bIsLocked","bIsPinLocked","bHasFuel","bAdminOnlyAccess","DoorOpenState","OwningPlayerName",
  "BedName","LinkedPlayerName","LinkedPlayerID","NextAllowedUseTime","bIsActive","bReplicates",
  "bPreventUploading","bCanBeTamed","RequiredTameAffinity","RequiredTameAffinityPerBaseLevel",
  "NetDormancy","bUseNetworkSpatialization","OverrideStasisComponentRadius",
  "bActiveRequiresPower","bAllowAutoActivateWhenNoPower","NumSeats","bReplicateGlobalStatusValues",
  "MaxStatusValues","BaseLevelMaxStatusValues","BaseCharacterLevel",
  "bReplicateRotationHighQuality","bReplicateVelocityHighQuality","bReplicatePitchWhileSwimming"];
const baselineFile="actor-defaults.tsv";
export function evidenceFiles(spec:Observation,hashes:Record<string,string>) {
  const files=["parity.jsonl","parity-actors.jsonl",...(spec.defaults?[baselineFile]:[])];
  if (files.length!==Object.keys(hashes).length || files.some(f=>!Object.hasOwn(hashes,f)))
    throw Error("Native evidence files disagree with observation request");
  return files;
}

async function actorDefaults(name:string,out:string) {
  const dir="/srv/ark/testmaps/"+name+"/state";
  console.log(name,"enumerating loaded class defaults before route");
  await checked(placeScript(name,CLASS_DEFAULTS_REQ,""));
  await checked(testmapLineScript(name,DUMP_LINE,120));
  await checked(`set -eu
cd ${dir}
awk -F '\\t' '$1=="C"{print "W\\t"$2"\\t${baselineFields.join("\\t")}"}' ${CLASS_DEFAULTS_TXT} > .request
test -s .request
mv ${CLASS_DEFAULTS_TXT} enumerated.txt
mv .request ${CLASS_DEFAULTS_REQ}`);
  await checked(testmapLineScript(name,DUMP_LINE,120,2));
  await checked(`set -eu
cd ${dir}
awk -F '\\t' '$1=="C"{path=$2} $1=="V" && $2~/^(${baselineFields.join("|")})$/{print path"\\t"$2"\\t"$3"\\t"$5}' ${CLASS_DEFAULTS_TXT} > ${baselineFile}
test -s ${baselineFile}`);
  const dest=join(out,baselineFile);
  await sshPullFile(dir+"/"+baselineFile,dest);
  const data=readFileSync(dest);
  console.log(name,"actor class defaults",data.length,"bytes",digest(data));
  return digest(data);
}

async function observe(save:string, plan:string, built?:string) {
  const name="obs-"+crypto.randomUUID().replaceAll("-","").slice(0,12);
  const spec:Observation=JSON.parse(readFileSync(plan,"utf8"));
  const text=request(name,spec);
  const bytes=readFileSync(save);
  if (digest(bytes)!==spec.saveHash) throw Error("Starting world hash mismatch");
  const base=join(root,"target","stock-observe");
  mkdirSync(base,{recursive:true});
  const out=mkdtempSync(join(base,name+"-"));
  const build:ServerBuild=built?JSON.parse(readFileSync(built,"utf8")):await buildServerLibs();
  const state="/srv/ark/testmaps/"+name+"/state";
  const dest="/srv/ark/server/ShooterGame/Saved/TestMap_"+name;
  const mask=hex(0n);
  const owner="stock-observe";
  writeFileSync(join(out,"input.json"),JSON.stringify({name,spec,build,text},null,2));
  console.log(name,"evidence",out);
  // mkdir is exclusive. Never replace a file in an existing save directory.
  await checked("umask 077; test ! -e /srv/ark/testmaps/"+name+" && mkdir "+dest);
  let started=false;
  try {
    const put=await sshRun("umask 077; cat > "+dest+"/TheIsland.ark && sha256sum "+dest+"/TheIsland.ark",{input:bytes,capture:true});
    if(put.status!==0 || String(put.stdout).trim().split(/\s/)[0]!==spec.saveHash) throw Error("Clone verification failed");
    console.log(name,"verified starting world",spec.saveHash);
    testmap("up",name,"--owner",owner,"--ttl","1800","--holder-pid",String(process.pid),
      "--map","TheIsland",...(spec.mods.length?["--mods",spec.mods.join(",")]:[]),
      "--no-offpc-client","--arkfix-mask",mask,"--arkfix",build.arkfix,"--livemods",build.livemods);
    started=true;
    console.log(name,"waiting for original server");
    await checked("ark wait "+name+" ready");
    const boot=bootVerdict(await checked(bootScript([name])),[{name,label:"stock",mask}],build.hashes);
    if(boot.errors.length) throw Error(boot.errors.join("\n"));
    writeFileSync(join(out,"boot.json"),JSON.stringify(boot,null,2));
    const hashes:Record<string,string>={};
    if(spec.defaults) hashes[baselineFile]=await actorDefaults(name,out);
    console.log(name,"verified stock mask and libraries, starting route");
    await checked(placeScript(name,"parity.req",text));
    await checked(testmapLineScript(name,"parity: run "+name+" ended (done)",120+30*spec.viewers.length));
    for(const file of ["parity.jsonl","parity-actors.jsonl"]) {
      const path=join(out,file);
      await sshPullFile(state+"/"+file,path);
      const data=readFileSync(path);
      const first=JSON.parse(data.toString().split("\n",1)[0]);
      if(first.run!==name) throw Error("Wrong observation run "+file);
      hashes[file]=digest(data);
      console.log(file,data.length,"bytes",hashes[file]);
    }
    writeFileSync(join(out,"hashes.json"),JSON.stringify(hashes,null,2));
    summarize(out);
  } finally {
    if(started || (await checked("if test -d /srv/ark/testmaps/"+name+"; then echo yes; fi")).trim()==="yes")
      testmap("down",name,"--owner",owner,"--purge");
    else await checked("rm -f "+dest+"/TheIsland.ark && rmdir "+dest);
    console.log(name,"testmap removed");
  }
}

function verify(dir:string, save:string, service?:string, task?:string) {
  const {spec,name,build,text} = JSON.parse(readFileSync(join(dir,"input.json"),"utf8"));
  if (digest(readFileSync(save))!==spec.saveHash || text!==request(name,spec))
    throw Error("Starting save or observation request changed");
  const boot = JSON.parse(readFileSync(join(dir,"boot.json"),"utf8"));
  const expected="stock "+name+": arkfix "+build.hashes.arkfix.slice(0,12)+" livemods "+build.hashes.livemods.slice(0,12)+" mask 0";
  if (boot.errors.length || boot.lines[0]!==expected)
    throw Error("Missing native server boot evidence");
  const hashes=JSON.parse(readFileSync(join(dir,"hashes.json"),"utf8"));
  for(const file of evidenceFiles(spec,hashes))
    if (digest(readFileSync(join(dir,file)))!==hashes[file]) throw Error("Changed native evidence "+file);
  const report=summarize(dir);
  if (report.issues.length || !report.checks.length) throw Error("Incomplete observation");
  const file=join(dir,"checks.txt");
  writeFileSync(file,report.checks.join("\n")+"\n");
  const draws=join(dir,"draws.txt");
  if (service) {
    if (!report.flightDraws.length) throw Error("No grounded flight service observations");
    writeFileSync(draws,report.flightDraws.join("\n")+"\n");
    console.log("Replaying",report.flightDraws.length,"observed draws against service",digest(readFileSync(service)));
  }
  if (task) {
    if (!report.takeoffs.length) throw Error("No fresh seek task at a native walking-to-flying transition");
    console.log(report.takeoffs.length,"observed takeoff(s). Checking both seek task keys against",digest(readFileSync(task)));
  }
  const run=Bun.spawnSync([process.platform==="win32"?"cargo.exe":"cargo","test","--offline","--profile","fast",
    "--target-dir","target","--manifest-path","games/evolved/ark-server/Cargo.toml",
    "--test","native_observations","--","--ignored","--nocapture",...(service?[]:["--exact","native_actor_observations"])], {
    cwd:root,stdout:"inherit",stderr:"inherit",env:{...process.env,OPENARK_OBS_SAVE:save,OPENARK_OBS_CASES:file,
      OPENARK_OBS_SERVICE:service,OPENARK_OBS_DRAWS:draws,OPENARK_OBS_TASK:task}
  });
  if (run.exitCode!==0) throw Error("Rust did not verify native observations");
}

if(import.meta.main) {
  const [flag,save,plan,built,...extra]=process.argv.slice(2);
  if (flag==="review" && save && !plan) summarize(resolve(root,save));
  else if (flag==="verify" && save && plan && extra.length<=1)
    verify(resolve(root,save),resolve(root,plan),built && resolve(root,built),extra[0] && resolve(root,extra[0]));
  else if(flag!=="--from-save"||!save||!plan||extra.length)
    throw Error("openark stock-observe --from-save <TheIsland.ark> <plan.json> [server-build.json]\n"+
      "openark stock-observe review <run-dir> | verify <run-dir> <starting.ark> [DinoShouldFly_SRV.uasset [BeginFly_TK.uasset]]");
  else await observe(resolve(root,save),resolve(root,plan),built && resolve(root,built));
}
