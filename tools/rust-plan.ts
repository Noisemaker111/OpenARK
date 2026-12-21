// One source for the durable work order and measurable player outcomes.
// Printing the plan never runs a test, game, acceptance scenario or host command.
import {experiments} from "./survivor-checklist.ts";
import {cases} from "./rust-score-run.ts";
import {maps,proposedSavings,readScore,repeats,scoreSummary,type SavedScore} from "./rust-score.ts";
import {fileOwners,ownershipLines,portHeadline,portLines,portWork,readPortTree,type PortLine} from "./stock-drift.ts";

const oa="bun.exe tools/openark.ts ";
const rust=oa+"rust-loop ";
const compare=oa+"stock-compare ";
const measures=[
  ["minute0_wire_parity","2/2 joins with the same survivor and tribe, zero unexplained spawn or stat differences"],
  ["wire_rpc_decode_e2e","100% of recorded requests decoded, zero missing methods, wrong responses or unauthorized successes"],
  ["survival_loop_craft_build_e2e","0 wrong move decisions, reply order errors or unexplained position resets on land and in water"],
  ["physics_cache_e2e","0 false contacts, missed blockers or water transitions before and after cache reload"],
  ["wire_item_parity_e2e","0 missing, extra, misowned or changed entries including quantities and spoil times"],
  ["foliage_harvest_live_e2e","0 yield, durability, depletion or regrowth differences with and without tools"],
  ["survival_loop_craft_build_e2e","0 duplicated or lost units, owner errors, cost, output or refund discrepancies after restart"],
  ["structure_restore","0 invalid placements accepted, lost links or mismatched power, decay and ownership states"],
  ["survival_parity_e2e","0 divergent stat, buff or level changes at equivalent world times"],
  ["survival_loop_craft_build_e2e","0 wrong shots, hits, ammo deltas, damage, deaths, loot or respawns, including cancellation"],
  ["live_world_sync_e2e","0 unexplained AI, population or timing differences across matched routes and stasis transitions"],
  ["dino_desired_rotation","2/2 views agree on mount, movement and dismount, zero owner or stamina differences"],
  ["contract_families_rpc_e2e","0 lineage, imprint, age, hatch or cooldown differences through restart"],
  ["tribe_social_obelisk_e2e","2/2 survivors see expected results, zero permission violations or missing tribe changes"],
  ["bp_live_tick_e2e","100% of declared mod and settings variants covered, zero unresolved assets or divergent events"],
  ["save_roundtrip_e2e","0 missing, duplicated or changed persistent objects across clean restart, disconnect and interrupted save"],
  ["multiplayer_soak_e2e","1 winner per exclusive operation, 0 duplicate rewards, 2/2 views converge after reconnect"],
  ["multimap_cluster_transfer_e2e","3/3 transfer types recovered exactly once, 0 replayed or expired downloads accepted"],
  ["handover_e2e_5s","0 lost sessions or state, measure interruption in ms against the roughly 1 second goal including rollback"],
  ["full_parity_20_clients","20/20 clients complete, 0 crashes, stalls or lost updates, record elapsed hours and tick p95/p99"],
] as const;

export function outcomes() {
  if (experiments.length!==measures.length) throw Error("Every player outcome needs a measure");
  return experiments.map(([test,action],i)=>{
    const [suite,goal]=measures[i];
    if (test!==suite) throw Error("Player outcome order changed at "+test);
    return {action,goal,command:rust+(test==="structure_restore"?'focus structures --save "<copy.ark>"':"check --test "+test)};
  });
}

function firstBatch(score:SavedScore, port:PortLine[]|undefined) {
  if (score.issues.length) return ["Resolve missing, changed or stale receipts before choosing a gameplay change."];
  const work:string[]=[];
  const input=score.movement.find(row=>row.inputDifferences>0);
  if (input) work.push(`First reconcile ${input.inputDifferences} differing decoded movement requests in ${input.id}.`);
  else if (port) {
    work.push("Movement: copy and check stock functions by subtree, biggest unfinished first. Replay differences do not pick the work.");
    for (const w of portWork(port,4)) work.push(`  ${w.name}  ${w.open} of ${w.total} unfinished | ${oa}rust-loop port --subtree ${w.name.replace(" (own body)","")}`);
    work.push("A replay that still differs under a fully checked subtree is a data gap (structures, cooked values, collision), never a reason to patch code.");
  } else work.push(`Movement: no stock call tree yet. ${oa}rust-loop port --refresh`);
  const projectile=score.rows.find(row=>row.key.endsWith("/projectile") && row.verdict!=="matched");
  if (projectile) work.push(`Crossbow (${projectile.verdict}): ${projectile.detail??"full shot and reload evidence missing"}. Compare reserve from equivalent inventory inputs.`);
  if (score.rows.some(row=>row.key.endsWith("/world") && row.verdict==="unknown"))
    work.push("Audit actor and asset coverage for the unverified opening worlds. Resolve any gaps that affect the shore inputs before attributing the movement difference.");
  if (score.gaps.length || score.unread)
    work.push("Inventory missing actions and undecoded events from the saved captures. Keep unexercised checks unverified.");
  return work.length?work:["Resolve any remaining baseline differences and evidence gaps before expanding player coverage."];
}

/** One movement commit on main: when it was written, last re-committed (rebase/merge), and reached origin/main (push reflog; only on the PC that lands). */
export type Landed={authored:number;committed:number;landed?:number};

const median=(xs:number[])=>{ const s=xs.toSorted((a,b)=>a-b); return s.length?s[Math.floor((s.length-1)/2)]:0; };
const p90=(xs:number[])=>{ const s=xs.toSorted((a,b)=>a-b); return s.length?s[Math.floor(0.9*(s.length-1))]:0; };
const mins=(sec:number)=>Math.round(sec/60);

export function paceLine(rows:Landed[], hours=4) {
  if (!rows.length) return `Movement slices landed in the last ${hours} h: none`;
  // "Committed" is the slice's first commit (author date); rebases and cherry-picks keep it, so the gap to
  // the final commit is time spent re-merging and the gap from the final commit to main is the land itself.
  const rebase=rows.map(r=>r.committed-r.authored), toMain=rows.flatMap(r=>r.landed===undefined?[]:[r.landed-r.authored]);
  return `Movement slices landed in the last ${hours} h: ${rows.length}`
    +(toMain.length?` | committed to on main median ${mins(median(toMain))} min (p90 ${mins(p90(toMain))})`:" | committed to on main: no push reflog on this machine")
    +` | of which rebase/merge median ${mins(median(rebase))} min (p90 ${mins(p90(rebase))})`;
}

/** Commits on origin/main touching ark-movement or ark-server, committed in the last `hours`. */
export function landedSlices(hours=4):Landed[] {
  const git=(...a:string[])=>Bun.spawnSync(["git",...a],{cwd:import.meta.dir+"/..",stdout:"pipe",stderr:"pipe"}).stdout.toString();
  const pushes=git("reflog","show","--date=unix","refs/remotes/origin/main").split("\n").flatMap(l=>{
    const m=l.match(/^(\w+) \S+@\{(\d+)\}/); return m?[{sha:m[1],at:Number(m[2])}]:[];
  });
  // A commit committed in the window landed in a push inside it.
  const since=Date.now()/1000-hours*3600, recent=pushes.findIndex(p=>p.at<since);
  const landedAt=new Map<string,number>();
  for (let i=Math.min(recent<0?pushes.length-1:recent,pushes.length-1)-1;i>=0;i--)
    for (const h of git("rev-list",`${pushes[i+1].sha}..${pushes[i].sha}`).split("\n").filter(Boolean)) if (!landedAt.has(h)) landedAt.set(h,pushes[i].at);
  return git("log","--first-parent",`--since=${hours} hours ago`,"--format=%H %at %ct","origin/main","--","games/evolved/ark-movement","games/evolved/ark-server").split("\n").filter(Boolean).map(l=>{
    const [h,a,c]=l.split(" ");
    const landed=landedAt.get(h);
    return {authored:Number(a),committed:Number(c),...(landed===undefined?{}:{landed})};
  });
}

export function plan(score=readScore(), tree=readPortTree(), landed=landedSlices()) {
  const rows=outcomes();
  const port=tree&&portLines(tree);
  return [
    "RUST SERVER   /   The Island first, then all six isolated copies. Production stays on stock.",
    ...(port?portHeadline(port):["Movement functions copied and verified: no stock call tree yet ("+rust+"port --refresh)"]),
    ...(tree?ownershipLines(fileOwners(tree)).slice(0,1):[]),
    paceLine(landed),
    "  "+rust+"port shows the tree and what to copy next. Replay movement differences are the final gate below, not the target.",
    "",
    "A. Match the original ASE server on The Island with default settings and no Workshop mods.",
    "Establish stock daylight, movement, opening world, and survivor continuity on equivalent starting inputs.",
    "Use the existing Island captures as regression evidence. A stock-default milestone needs verified build, settings and mod provenance.",
    ...scoreSummary(score),
    `Full player outcomes unverified by these receipts | goal ${rows.length}/${rows.length}`,
    "",
    "First offline batch",
    ...firstBatch(score,port),
    rust+"score --json",
    "",
    rust+"score",
    "Refresh after server, decoder, replay or fixture changes.",
    rust+"score --refresh",
    "The baseline counts specific comparisons, never percent of the game. Save a new run for each revision.",
    `Reach ${score.total}/${score.total} matches with zero differences and zero unverified checks. Keep extra and failed observations visible.`,
    "First fix stale or wrong inputs. Compare the same save, profile, mods, settings, build, world time and route.",
    "To replace an input use a new case name and review the baseline change separately.",
    compare+'pin <new-name> "<raw.jsonl>" --save "<copy.ark>" --physics "<cache.bin>" --profile "<copy.arkprofile>" --content "<Content>"',
    "Include --game-ini, --supplement and --actor-defaults when present. Keep all recordings private.",
    "",
    "B. Generate one-to-one translations of native functions and verify them against the original executable.",
    rust+"quick",rust+"quick --api",oa+"server-ledger --json","bun.exe tools/wire-pdb-lint.ts",
    "Goal of zero missing methods, unresolved classes, encoding conflicts and unexplained fields. Verify behavior separately.",
    "bun.exe tools/port-factory/translate.ts",
    'bun.exe tools/port-factory/translate.ts --function "UCharacterMovementComponent::PhysWalking" --function "UCharacterMovementComponent::ServerMoveHandleClientError" --function "AShooterWeapon::StartReload" --function "AShooterWeapon::RefreshAmmoItemQuantity"',
    "bun.exe tools/port-factory/translate.ts --recheck <private-batch-directory>",
    "The translator lowers branches and loops from native bodies. Use blockers.json to prioritize shared ABI, layout and control-flow gaps.",
    "Verify the translated control flow, data layout and dependencies one-to-one. Integrate completed functions and replay the original inputs for gameplay evidence.",
    "If two fixes leave the same failure, check the measurement and isolate the first divergent input. Never tune to packet arrival times.",
    "",
    "C. Prove player outcomes on stock defaults first. Then exercise menu-set multipliers and the real mod set through the same rules.",
    "Parallelize independent outcomes once inputs agree. Each command below is a related Rust check only.",
    "Close a row only with matched original outputs for every listed action and a negative control. Record checks passed / required, mismatches and missing evidence.",
    "Keep unsupported actions open. Add a reusable offline comparison when one is missing. Never count an unexercised action as passing.",
    ...rows.flatMap(({action,goal,command},i)=>[(i+1)+". "+action,"   "+goal,"   "+command]),
    "",
    "D. Reproduce failures cheaply, then rerun all affected paths on one build.",
    rust+"focus movement --watch",compare+"snapshot island-walk-volumes",
    compare+"transfer island-crossbow-layout",compare+"projectile island-crossbow-layout",
    compare+"bench island-clock 1000",rust+'audit --save "<copy.ark>"',
    compare+"loop "+cases.join(" "),compare+"checklist island-walk-volumes",
    compare+'recheck "<suite-report.json>"',rust+"score --refresh",
    "Run remaining applicable pins at integration. Keep different captures and unsupported checks separate.",
    compare+"loop","bun.exe tools/check.ts","accept status --repo . --json","accept gate --repo .",
    "Require all applicable suites and current acceptance receipts. An app receipt never closes a Rust gameplay row.",
    "",
    "E. Later, only with authorized isolated host testing. Never run as part of the offline score.",
    oa+"parity run --engine-b rust --host <off-box-host> --map TheIsland",
    oa+'parity explain "<absolute-report.json>" --plan',
    "Resolve invalid evidence first. Require matched simulation, actual moving AI, identical work and no weakened comparisons.",
    oa+"parity run --engine-b rust --host <off-box-host> --maps "+maps.join(","),
    "Proposed target on each map, "+repeats+" comparable runs, median CPU seconds and RSS savings each at least "+proposedSavings+"%.",
    "Savings = 100 × (stock − Rust) / stock. Report boot seconds, peak memory, save MB and tick p95/p99 separately.",
    "Proposed soak of 24 hours with 20 clients, 0 crashes, stalls, state loss or sustained memory growth. A short load test cannot close this.",
    "",
    "F. Final validation only when authorized. Use cloned saves, dedicated isolated ports and rig identities. Never use a personal client.",
    "presence ark --exclude-path openark-accept","bun.exe tools/accept/rig.ts status",
    rust+'serve --map TheIsland --from-save "<copy.ark>" --mods <ids>',
    "bun.exe tools/accept/rig.ts session any --owner rust-final",
    "bun.exe tools/play-proof.ts <isolated-host:query-port> --map TheIsland --scenario full-play --move --rig rust-final",
    "bun.exe tools/accept/rig.ts down --owner rust-final",rust+"stop",
    "Always clean up. Reconnect to the newly saved copy, never the original seed. Verify two real player views and continuity separately.",
    "Require all listed outcomes, 6/6 maps, 0 unexplained differences or missing proofs, measured gains and clean acceptance.",
    "After authorization for integration, run bun.exe tools/check.ts and accept gate --repo . again, then openark ready and openark land --queue <verified-sha>.",
    "No deployment or production engine switch.",
  ].join("\n");
}
