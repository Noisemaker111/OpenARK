// Build a private work list from today's source scan and a verified past replay.
// A field can appear on several classes. Keep each binding and its owning task.
import {existsSync, readFileSync, readdirSync, statSync, writeFileSync} from "node:fs";
import {join} from "node:path";
import {isDeepStrictEqual} from "node:util";
import {buildLedger, type Ledger} from "./server-ledger.ts";
import type {recheckSuite} from "./offline-recheck.ts";
import type {capturePlan} from "./survivor-loop.ts";
import {workLines} from "./world-work.ts";

export function lastRun(base:string,id:string,hashes:unknown) {
  const files=readdirSync(base).filter(x=>x.startsWith("run-")).map(x=>join(base,x,"report.json"))
    .filter(existsSync).map(file=>({file,time:statSync(file).mtimeMs})).sort((a,b)=>b.time-a.time);
  for (const {file} of files) {
    const loop=JSON.parse(readFileSync(file,"utf8"));
    const row=loop.cases.find((c:{id:string})=>c.id===id);
    if (!row) continue;
    // Never fall back to an older passing sample after a failure.
    if (row.error || !row.path || !isDeepStrictEqual(row.hashes,hashes))
      throw Error("Latest run failed or its inputs changed. Run stock-compare loop "+id);
    return {path:String(row.path),file,headless:loop.rust?.ok===true,ms:Math.round(loop.ms)};
  }
  throw Error("No loop report. Run stock-compare loop "+id);
}

type Field = Ledger["replicated"]["fieldClassification"]["realMissing"][number];

export function groupFields(fields:Field[]) {
  const groups=new Map<string,Map<string,string[]>>();
  for (const {cls,owner,field} of fields) {
    const group=groups.get(owner)??new Map<string,string[]>();
    const classes=group.get(field)??[];
    classes.push(cls);
    group.set(field,classes);
    groups.set(owner,group);
  }
  return [...groups].map(([owner,group])=>({
    owner,bindings:[...group.values()].reduce((n,c)=>n+c.length,0),
    fields:[...group].sort(([a],[b])=>a.localeCompare(b)),
  })).sort((a,b)=>b.bindings-a.bindings || a.owner.localeCompare(b.owner));
}

// Each row specifies an original-server experiment and a focused Rust test.
// Passing the Rust test alone cannot clear the experiment.
export const experiments = [
  ["minute0_wire_parity","Join twice with the same profile and tribe. Check possession, spawn order, appearance, stats, inventory and nearby objects."],
  ["wire_rpc_decode_e2e","Decode every client request and verify server receipt, ownership, arguments, duplicate handling and the first visible response."],
  ["survival_loop_craft_build_e2e","Walk, sprint, jump, crouch, swim and stop. Compare positions, stamina, falls, corrections and reply order on a shared clock. Repeat with packet loss."],
  ["physics_cache_e2e","Compare terrain, blockers, water contact and dry controls. Check the same route before and after reloading the cache."],
  ["wire_item_parity_e2e","Compare inventory order, quantities, gear, custom data and timers. Verify which classes consume creation time. Drop, pick up and spoil items."],
  ["foliage_harvest_live_e2e","Harvest the same resource with and without tools. Match yield, depletion, durability and regrowth."],
  ["survival_loop_craft_build_e2e","Split a stack, deposit, withdraw, craft, cancel and craft again. Reconcile both inventories after each request and restart."],
  ["structure_restore","Place and snap structures, open or lock a door, check ownership, beds, power, fuel, damage and demolition. Compare every linked neighbor after reload."],
  ["survival_parity_e2e","Eat, drink, level and apply gear and buffs. Check progression, temperature, oxygen, health, torpor and expiry against elapsed time."],
  ["survival_loop_craft_build_e2e","Equip, fire, reload, interrupt and switch. Compare damage, ammunition, knock-out, death, corpse recovery and bed respawn, including failed requests."],
  ["live_world_sync_e2e","Track stable creature IDs from load through unstasis and AI ticks. Compare flight, swimming, targeting, regen, spawning and despawning."],
  ["dino_desired_rotation","Tame, saddle, ride, turn, attack and dismount. Check rider and observer positions, ownership, stamina and seat changes."],
  ["contract_families_rpc_e2e","Breed, incubate, feed and imprint. Advance through stasis and restart. Compare ancestry, age, gestation and cooldowns."],
  ["tribe_social_obelisk_e2e","Use two survivors to test invites, permissions, tribe logs, chat, voice, administration, allowed and denied access."],
  ["bp_live_tick_e2e","Repeat with actual mods and settings. Match Blueprint events, timers, loot, recipes, map events, missions and persisted mod state."],
  ["save_roundtrip_e2e","Save both servers at identical checkpoints. Restart in new processes, reconnect and verify gear, tribe, tames, structures and unrelated objects. Inject a failed save."],
  ["multiplayer_soak_e2e","Have two clients contend for the same stack, seat or door. Check both views. Disconnect mid-action and reconnect. No duplicate rewards."],
  ["multimap_cluster_transfer_e2e","Upload and download survivor, item and tame on isolated maps. Reject replayed downloads. Verify expiry and recovery from interruption."],
  ["handover_e2e_5s","Exercise a mod reload and server handover during play. Check possession, world continuity, rollback and interruption duration."],
  ["full_parity_20_clients","Repeat with concurrent users and a long-running world. Compare simulation progress, tick times, CPU, memory and storage on identical cloned saves."],
] as const;

export function checklist(base:string,id:string,save:string,run:ReturnType<typeof lastRun>,
    result:ReturnType<typeof recheckSuite>,plan:ReturnType<typeof capturePlan>) {
  if (result.errors.length) throw Error("Cannot verify saved responses: "+result.errors.join(", "));
  const ledger=buildLedger();
  const fc=ledger.replicated.fieldClassification;
  const groups=groupFields(fc.realMissing);
  const cmd="bun.exe tools/openark.ts ";
  const compare=cmd+"stock-compare ";
  const world=result.checks.find(c=>c.name==="world");
  if (!world || !("work" in world) || !world.work) throw Error("Missing detailed world recheck");
  const slots=world.structures;
  const ids=world.idChanges, floors=world.referenceTargets.PlacedOnFloorStructure;
  const controllers=world.controllerReferences;
  const movement=result.checks.find(c=>c.name==="movement");
  if (!movement || !("requests" in movement)) throw Error("Missing movement recheck");
  const experimentsByCount=workLines(world.work);
  const coverage=[
    "Outside the pairs   stock only "+world.stockOnly+"   Rust only "+world.rustOnly+"   ambiguous "+world.ambiguous,
    "Changed structure IDs   "+ids.total+" raw   verified sites "+ids.matchedSites+"   verified links "+ids.sameNeighbor+
      "   different "+ids.differentNeighbor+"   unresolved "+(ids.unresolvedSites+ids.unresolvedNeighbor),
    "Paired floor references   same "+(floors?.same??0)+"   different "+(floors?.different??0)+"   unknown "+(floors?.unknown??0),
    "Creature controllers   unique references without a decoded channel on both sides "+
      controllers.bothPrivate+"/"+controllers.pairedDinos+"   stock only "+controllers.stockOnlyPrivate+
      "   Rust only "+controllers.rustOnlyPrivate+"   identity and AI behavior unverified",
    "Ordered structure links   same "+slots.sameNeighbor+"   different "+slots.differentNeighbor+
      "   unresolved "+slots.unresolved+"   missing "+slots.missing+"   extra "+slots.extra,
    "Movement   "+movement.requests+" requests   "+movement.samples+" samples   "+movement.inputs+
      " input differences   replies "+movement.originalReplies+" stock / "+movement.rustReplies+" Rust   "+
      movement.replies+" differing timestamps   ordered match "+movement.orderedMatch,
  ];
  const overview=[
    "OpenARK ASE   /   "+id+"   /   "+new Date().toISOString(),
    "Current source scan and last completed offline loop. No full-session verdict.",
    "Saved evidence   "+run.path,
    "Last loop   "+run.ms+" ms   Rust scenarios "+(run.headless?"passed":"failed or absent"),
    "Rechecked saved replies   "+result.ms+" ms",
    ...result.checks.map(r=>"  "+r.name+"   "+("status" in r?r.status:"unverified")),
    "Undecoded client events   "+plan.unknown,
    "Original recording   joined "+plan.evidence.joined+"   possession "+plan.evidence.possessed+
      "   good moves "+plan.evidence.travel.goodMoves+" at "+plan.evidence.travel.locations+" reported locations",
    "Whole-stack receipts   deposit "+plan.evidence.deposit.receipts.length+"/"+plan.evidence.deposit.inputs+
      "   withdrawal "+plan.evidence.withdraw.receipts.length+"/"+plan.evidence.withdraw.inputs,
    "Missing original receipts   "+(plan.evidence.missingReceipts.join(", ")||"none detected"),
    "Outside receipt proof   "+plan.evidence.unverified.join(", "),
    "Missing original inputs   "+(plan.missing.join(", ")||"none detected"),
    "Still unverified   "+plan.unverified.join(", "),
    "Current command scan   "+ledger.counts.LIVE_WIRED+"/"+ledger.totalServerRpcs+" connected ("+ledger.denominatorSource+")",
    "Field review   "+fc.realMissing.length+" class/field entries, "+new Set(fc.realMissing.map(x=>x.field)).size+" distinct names",
    "One name can represent different behavior across classes. Verify actual messages before closing an entry.",
  ];
  const lines=[
    ...overview, "", ...coverage, ...experimentsByCount,
    "", "RUN ORDER   /   keep the same starting files and check both successful and denied actions",
    "1. Replay the saved join first. Verify class defaults, ownership and access before attributing packet volume to scheduling.",
    "2. Match save age and world time. Compare timers, stats and creature state before wake, at wake and on later ticks.",
    "3. Record a joined player on a private original clone. Capture pending movement timestamps, replication passes, queued bytes and buffered bits at each reply decision.",
    "4. Repeat one route with travel, deposit and withdrawal, crafting, placement, firing, reloading and riding. Require server receipts and resulting state after each step.",
    "5. Repeat with two players, reconnect and restart. Check both inventories, tribe access, structures and tames before broader map and load runs.",
    "", "REPEATED CHECKS   /   run from the project root",
    "During edits, run targeted tests and strict tool type checks on save",
    cmd+"rust-loop focus movement --watch",
    "Also available   inventory, weapons, riding, world, restart, death, multiplayer",
    "After a comparator edit, recalculate the sealed responses",
    compare+'recheck "'+run.path+'"',
    "After a handler edit, reproduce the failure and add a negative control. Run the focused test below.",
    "After a save change, check the actual clone",
    cmd+'rust-loop audit --save "'+save+'"',
    "After a weapon change, repeat the recorded sequence on one connection",
    compare+"bench "+id+" 1000",
    "During spawn and replication edits, rebuild and replay just the pinned opening world",
    compare+"snapshot "+id,
    "After a server or decoder change, rebuild and replay the pinned case including cold rejoins",
    compare+"loop "+id,
    "After integration, repeat all pinned cases, inspect fields and run the full gate",
    compare+"loop",cmd+"server-ledger --json","bun.exe tools/check.ts",
    "Refresh this report",compare+"checklist "+id,
    "", "NEW EVIDENCE   /   isolated clones only",
    "Preserve the untouched world, profiles, tribes, settings, mod versions, builds and action script.",
    "Record the same action twice on original servers. Verify the starting bundle and stable outputs.",
    compare+"fixture <raw> <save> <config> <build> <scenario> <manifest>",
    compare+"--stock <raw-a> --repeat <raw-b> --fixture-a <manifest-a> --fixture-b <manifest-b>",
    "Compare a fresh Rust clone and check server receipts. New actions may need a replay adapter.",
    compare+"--stock <raw-a> --clone <save> --fixture-a <manifest-a>",
    compare+"review <run-dir> --against <baseline-dir>",
    'For native actor defaults, set "defaults" to true in a private observation plan with matching save hash and mods.',
    cmd+"stock-observe --from-save <save> <plan.json>",
    cmd+"stock-observe verify <observation-dir> <save>",
    "Pin the resulting table only with the matching server and mod versions. Keep the original case for comparison.",
    compare+"pin <new-name> <raw> --save <save> --profile <profile> --physics <cache> --content <content> --game-ini <Game.ini> [--actor-defaults <observation-dir>/actor-defaults.tsv]",
    "Match the original supplements if needed. The local survivor loop currently targets TheIsland.",
    "Require the same ordered inputs, intermediate effects, final state, and a control that fails.",
    "Keep missing inputs, non-repeatable stock behavior and unresolved identities open.",
    "", "ISOLATED GAME CHECKS   /   reserve a test rig before client work",
    "Check presence before launching or closing a client. Require idle-open and may-close=true.",
    "presence ark --exclude-path openark-accept",
    "The stock testmap capture walks and looks. Preserve a separate starting bundle before recording.",
    cmd+"net record --map TheIsland --from-save --slot rig-1 --secs 60 --keep",
    cmd+"net pull <kept-recording>",
    cmd+"net convert target/net/<recording.bin> target/net/<new.jsonl> [--peer <ip:port>]",
    "For multiple peers, select the rig client explicitly. Keep the original binary and layouts.",
    "Use the converted JSONL as <raw> above. Confirm the intended actions were recorded and received.",
    "Use an isolated clone with matching map, save, settings and mod order. Check both views and server receipts.",
    cmd+"rust-loop serve --from-save <save> --map TheIsland --content <content> --mods <ordered-ids> --trace <server-log>",
    cmd+"rust-loop status",
    "bun.exe tools/play-proof.ts 127.0.0.1:<clone-query-port> --rig <owner> --scenario full-play",
    cmd+"rust-loop stop",
    "Repeat on separate testmaps for TheIsland, Ragnarok, Aberration, Extinction, Genesis and Gen2.",
    cmd+"parity run --engine-b rust --host <isolated-test-host> --map <map> --report-out <report>",
    cmd+"parity explain <absolute-report> --plan",
    "Only accept performance results alongside equivalent world behavior. Never switch live maps.",
    "", "OUTCOMES TO VERIFY   /   each command exercises a related Rust test only",
    ...experiments.flatMap(([test,action],i)=>["",String(i+1)+". "+action,test==="structure_restore"
      ? cmd+'rust-loop focus structures --save "'+save+'"'
      : cmd+"rust-loop check --test "+test]),
    "", "COMMANDS REQUIRING A TRACE",
    ...ledger.rpcs.filter(r=>r.classification!=="LIVE_WIRED").map(r=>r.classification+"   "+r.cls+"."+r.name),
    "", "REPLAY DETAILS   /   includes fields only one side sent and unresolved references",
    JSON.stringify(result.checks,null,2),
    "", "FIELD REVIEW   /   grouped by owner, field and class",
    ...groups.flatMap(g=>["",g.owner+"   "+g.bindings+" entries",...g.fields.map(([f,classes])=>"  "+f+"   "+classes.join(", "))]),
    ...fc.unclassified.map(x=>"UNCLASSIFIED   "+x.cls+"."+x.field),
  ];
  const file=join(base,"checklist-"+id+".txt");
  writeFileSync(file,lines.join("\n")+"\n");
  console.log(overview.join("\n"));
  console.log([...coverage,...experimentsByCount.filter(line=>!line.startsWith("  "))].join("\n"));
  console.log("Checklist",file);
  return !run.headless || !ledger.pdbAvailable || fc.unclassified.length ? 2 : result.code;
}
