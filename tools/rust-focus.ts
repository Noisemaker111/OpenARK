// Edit feedback only. Each scenario names the exact tests required for a pass.
// The original-server comparison and integration gate still run separately.
import {watch} from "node:fs";
import {join,resolve} from "node:path";

export const survivorTests = {
  movement:"routed_moves_match_the_movement_implementations_with_distinct_pending_input",
  replies:"movement_replies_use_the_latest_checked_move_per_replication_pass",
  scheduling:"identical_movement_packets_can_follow_different_replication_passes",
  survival:"survival_loop_craft_eat_split_place_and_save_persist",
  transfer:"hydrated_container_transfer_remote_craft_and_door_toggle_e2e",
  ammo:"restored_crossbow_uses_its_own_clip_then_saves_empty_and_reloads_once",
  switching:"a_pending_switch_uses_the_latest_slot_without_extending_or_reviving_a_dropped_item",
  riding:"tranq_crossbow_knockout_feed_tame_saddle_mount_ride_dismount_e2e",
  death:"queued_bed_respawn_keeps_gear_in_one_cache_across_repeated_saves",
  restart:"continuity::cold_rejoin",
  multiplayer:"full_gameplay_udp_loop_and_20_client_stress_under_5s",
};

export function rustChecks(output:string, exit:number, tests:Record<string,string>=survivorTests) {
  const passed = new Set(Array.from(output.matchAll(/^test (\S+) \.\.\. ok\r?$/gm),m=>m[1]));
  const missing=Object.entries(tests).filter(([,name])=>!passed.has(name)).map(([id])=>id);
  return {ok:exit===0 && !missing.length,exit,missing,passed:[...passed]};
}

const t=survivorTests;
const play="survival_loop_craft_build_e2e";
type Focus={target:string, tests:Record<string,string>, suite:string};
export const scenarios = {
  movement:{target:play, tests:{movement:t.movement,replies:t.replies,scheduling:t.scheduling}, suite:"offline-movement"},
  inventory:{target:play, tests:{transfer:t.transfer,survival:t.survival}, suite:"offline-inventory"},
  weapons:{target:play, tests:{ammo:t.ammo,switching:t.switching}, suite:"offline-effects"},
  riding:{target:play, tests:{riding:t.riding}, suite:"offline-world"},
  world:{target:"live_world_sync_e2e", tests:{sync:"stage8852_p0_live_world_sync_regressions"}, suite:"offline-world"},
  structures:{target:"structure_restore", tests:{structures:"stock_structures"}, suite:"structure-evidence"},
  restart:{target:"save_roundtrip_e2e", tests:{restart:t.restart}, suite:"survivor-loop"},
  death:{target:play, tests:{death:t.death}, suite:"survivor-loop"},
  multiplayer:{target:"full_parity_20_clients", tests:{multiplayer:t.multiplayer}, suite:"offline-suite"},
} satisfies Record<string,Focus>;

export const focusUsage="focus "+Object.keys(scenarios).join("|")+" [--watch]\n      structures requires --save <copy.ark> with linked structures and bed cooldowns";

export function focusArgs(args:string[]) {
  const [name,...flags]=args;
  const watching=flags.includes("--watch");
  if (watching) flags.splice(flags.indexOf("--watch"),1);
  const save=flags[1];
  if (!Object.hasOwn(scenarios,name) || (name==="structures"
    ? flags.length!==2 || flags[0]!=="--save" || !save || save.startsWith("--")
    : flags.length!==0))
    throw Error("Usage: openark rust-loop "+focusUsage);
  return {name, item:scenarios[name as keyof typeof scenarios] as Focus, watching,save};
}

type Lane="rust"|"tools";
export function editLane(path:string):Lane|undefined {
  const p=path.replaceAll("\\","/");
  if (/(^|\/)(target|node_modules|\.git)\//.test(p)) return;
  if (/^(games\/evolved|helpers|\.cargo)\/.*(\.rs|\.toml|Cargo\.lock)$/.test(p)) return "rust";
  if (/^(tools\/.*\.tsx?|tsconfig\.json|package\.json|bun\.lock)$/.test(p)) return "tools";
}

// Coalesce saves while a build is running. Preserve failures on the other
// side until its own next run. Never let an older pass overwrite a newer edit.
export function editQueue(run:(lane:Lane)=>Promise<boolean>, report:(ok:boolean)=>void) {
  const pending=new Set<Lane>();
  const passed=new Set<Lane>();
  let active:Promise<void>|undefined;
  async function drain() {
    try {
      while (pending.size) {
        const lanes=[...pending];
        pending.clear();
        await Promise.all(lanes.map(async lane=>{
          passed.delete(lane);
          try { if (await run(lane)) passed.add(lane); }
          catch (e) { console.error(e); }
        }));
      }
      report(passed.size===2);
    } finally { active=undefined; }
  }
  return (...lanes:Lane[])=>{
    for (const lane of lanes) pending.add(lane);
    return active ??= drain();
  };
}

export function bunPassed(text:string,exit:number) {
  return exit===0 && /^\s*[1-9]\d* pass\s*$/m.test(text) && !/^\s*[1-9]\d* (skip|todo|fail)\s*$/m.test(text);
}

export async function focus(root:string,cargo:string,args:string[]) {
  const {name,item,watching,save}=focusArgs(args);
  const command=async (label:string, argv:string[], check:(text:string,exit:number)=>boolean,env?:Record<string,string>)=>{
    const start=performance.now();
    const child=Bun.spawn(argv,{cwd:root,stdout:"pipe",stderr:"pipe",env:{...process.env,NO_COLOR:"1",...env}});
    const [out,err,exit]=await Promise.all([new Response(child.stdout).text(),new Response(child.stderr).text(),child.exited]);
    const ok=check(out+"\n"+err,exit);
    console.log(name,label,Math.round(performance.now()-start)+"ms",ok?"ok":"FAIL");
    if (!ok) console.error(out,err);
    else if (env?.OPENARK_STRUCTURE_SAVE) console.log(err.trim());
    return ok;
  };
  const run=async (lane:Lane)=>{
    if (lane==="rust") return command(item.target,[cargo,"test","--offline","--profile","fast",
      "--manifest-path","games/evolved/ark-server/Cargo.toml","--target-dir","target","--test",item.target,
      "--","--exact","--format","pretty",...(save?["--ignored","--nocapture"]:[]),...Object.values(item.tests)],
      (text,exit)=>rustChecks(text,exit,item.tests).ok, save?{OPENARK_STRUCTURE_SAVE:resolve(root,save)}:undefined);
    const results=await Promise.all([
      command(item.suite,[process.execPath,"test","./tools/"+item.suite+".test.ts"],bunPassed),
      command("types",[process.execPath,"x","tsc","--noEmit","-p",".","--incremental","--tsBuildInfoFile",
        "target/rust-loop-"+name+".tsbuildinfo"],(_,exit)=>exit===0),
    ]);
    return results.every(Boolean);
  };
  let code=1;
  const enqueue=editQueue(run,ok=>{
    code=ok?0:1;
    console.log("rust-loop focus",name,ok?"PASS":"FAIL",watching?"(watching)":"");
  });
  if (!watching) {
    await enqueue("rust","tools");
    return code;
  }
  const dirty=new Set<Lane>();
  let timer:ReturnType<typeof setTimeout>;
  for (const dir of ["games/evolved","helpers",".cargo","tools","."]) {
    watch(join(root,dir),{recursive:dir!=="."},(_,file)=>{
      const lane=file ? editLane(dir==="."?file:dir+"/"+file) : undefined;
      if (file && !lane) return;
      if (lane) dirty.add(lane);
      else { dirty.add("rust"); dirty.add("tools"); }
      clearTimeout(timer);
      timer=setTimeout(()=>{void enqueue(...dirty); dirty.clear();},60);
    });
  }
  await enqueue("rust","tools");
  return new Promise<number>(()=>{}); // Ctrl+C stops the foreground watcher.
}
