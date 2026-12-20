// Exercise today's comparators against a sealed set of saved responses.
// This path launches no binaries and never updates the previous verdict.
import {readFileSync} from "node:fs";
import {dirname,join} from "node:path";
import {compareEffects,decodeReplay,extractEffects} from "./offline-effects.ts";
import {compareInventory,inventoryReference} from "./offline-inventory.ts";
import {compareMovement,movementEvidence,movementInputs,movementOutput,verifyMovementSchedule} from "./offline-movement.ts";
import {compareWorld,worldReference} from "./offline-world.ts";
import {worldWork} from "./world-work.ts";
import {compareProjectile,hasProjectile,projectileInputs} from "./offline-projectile.ts";
import {compareTransfer,transferPlan} from "./offline-transfer.ts";
import {checkpointSequence,compareRejoin,compareRestoredWeapons,weaponSequence} from "./offline-restored-weapons.ts";

function readChecked(file:string, expected:string) {
  const bytes=readFileSync(file);
  if (!expected || new Bun.CryptoHasher("sha256").update(bytes).digest("hex")!==expected)
    throw Error("Missing or changed evidence: "+file);
  return bytes.toString("utf8");
}

// A standalone replay can be regraded from the original decoded recording
// and immutable responses without even building the Rust adapter.
export function recheckAction(file:string, decoded:string) {
  const start=performance.now();
  const report=JSON.parse(readFileSync(file,"utf8"));
  const text=readChecked(decoded,report.capture);
  const output=readChecked(join(dirname(file),"rust.txt"),report.responseHash);
  const result=report.plan?.itemID ? compareTransfer(transferPlan(text),output)
    : report.actions && report.rejoinHash ? compareProjectile(projectileInputs(text),output,
      readChecked(join(dirname(file),"rejoin.txt"),report.rejoinHash)) : undefined;
  if (!result || !report.adapter || !report.save || !report.profile) throw Error("Incomplete action report");
  const changed=report.status!==result.status;
  return {scope:"Saved replies only. Current server unverified.",...result,changed,
    code:changed?2:result.status==="observed-match"?0:result.status==="different"?1:2,ms:Math.round(performance.now()-start)};
}

function measure(name:string, text:string, output:string, rejoin?:string, details=false) {
  if (name==="projectile") {
    if (!rejoin) throw Error("Missing saved projectile rejoin");
    return compareProjectile(projectileInputs(text),output,rejoin);
  }
  if (name==="inventory") {
    const r=compareInventory(inventoryReference(text),output);
    return {status:r.status,delivered:r.delivered,common:r.common,fields:r.byField,rawFields:r.rawByField,problems:r.problems,
      missing:r.missing.length,extra:r.extra.length,unreadable:r.unreadable};
  }
  if (name==="world") {
    const r=compareWorld(worldReference(text),output);
    return {status:r.status,pairs:r.byKind,openingLevelUpdates:r.openingLevelUpdates,structures:r.structureSites.slots,creatures:r.dinoObservations,
      idChanges:r.structureSites.idChanges,referenceTargets:r.referenceTargets,controllerReferences:r.controllerReferences,
      work:details?worldWork(r.pairs):undefined,unmatchedActors:details?r.unmatchedActors:undefined,
      structureSites:{stockOnly:r.structureSites.sites.stockOnly.length,rustOnly:r.structureSites.sites.rustOnly.length},
      stockOnly:r.stockOnly.length,rustOnly:r.rustOnly.length,ambiguous:r.ambiguous.length,
      undecoded:{stock:r.stock.undecoded.length,rust:r.rust.undecoded.length},fields:details?r.byField:undefined};
  }
  if (name==="movement") {
    const ref=movementInputs(text);
    const replay=movementOutput(output,ref.requests);
    if (replay.playerId && replay.playerId!==worldReference(text).survivor) throw Error("Restored movement owner changed");
    if (ref.schedule) verifyMovementSchedule(ref,replay.passes);
    const r=compareMovement(ref,replay);
    const evidence=movementEvidence(ref,replay,r);
    return {status:ref.schedule?.unmeasured?"incomplete":r.inputDifferences.length || !r.repliesMatch?"different":"observed-match",
      replyReceipts:evidence.counts,replicationPasses:replay.passes.filter(p=>p.replicate).length,
      timestampsMatch:r.timestampsMatch,byMode:r.byMode,motion:evidence.motion,survivor:replay.survivor,
      measuredBatches:ref.schedule?.batches,unmeasured:ref.schedule?.unmeasured,
      coverage:ref.coverage,requests:ref.requests.length,samples:ref.requests.reduce((n,q)=>n+q.samples.length,0),
      inputs:r.inputDifferences.length,replies:r.replyDifferences.length,orderedMatch:r.repliesMatch,
      originalReplies:ref.replies.length,rustReplies:replay.replies.length,first:r.replyDifferences[0]};
  }
  if (name==="effects") {
    const {steps}=extractEffects(text);
    const differences=compareEffects(steps,decodeReplay(output,steps));
    return {status:differences.length?"different":"observed-match",differences:differences.length};
  }
  const ref=checkpointSequence(weaponSequence(text),name==="restart-changed"?"changed":
    name==="restart-holstered"?"holstered":"final");
  const r=compareRestoredWeapons(ref,output);
  const cold=rejoin===undefined ? undefined : compareRejoin(ref,output,rejoin);
  const status=r.status==="different" || cold?.status==="different" ? "different"
    : cold?.status==="incomplete" ? "incomplete" : r.status;
  return {status,order:r.orderMatch,initial:r.initialMatch,ammoAndItemDifferences:r.differences.length,
    releases:ref.actions.filter(a=>a.command.startsWith("release ")).length,restart:cold?.status};
}

export function recheckSuite(file:string, details=false) {
  const start=performance.now();
  const suite=JSON.parse(readFileSync(file,"utf8"));
  const text=readChecked(join(dirname(file),"stock.decoded.jsonl"),suite.capture);
  const names=["inventory","world","movement","effects","restoredWeapons",
    ...(hasProjectile(text)?["projectile"]:[]),
    ...(suite.restarts?["restart-changed","restart-holstered"]:[])];
  const errors:string[]=[];
  if (suite.runs.length!==names.length) errors.push("Unexpected suite size");
  const checks=names.map(name=>{
    try {
      const rows=suite.runs.filter((row:{name:string})=>row.name===name);
      if (rows.length!==1) throw Error("Missing or ambiguous response");
      const row=rows[0];
      if (row.error) throw Error("Saved run failed: "+row.error);
      const r=JSON.parse(readChecked(row.report,row.reportHash));
      const restored=name==="restoredWeapons" || name.startsWith("restart-");
      if (!suite.adapter || r.adapter!==suite.adapter || r.capture!==suite.capture ||
          ((restored || name==="projectile" || name==="inventory" || name==="world" || (name==="movement" && (r.save || r.timeline))) &&
            (!suite.save || !suite.profile || r.save!==suite.save || r.profile!==suite.profile || r.gameIni!==suite.gameIni || r.actorDefaults!==suite.actorDefaults)))
        throw Error("Incompatible recording, build or survivor");
      const dir=dirname(row.report);
      const output=readChecked(join(dir,"rust.txt"),r.responseHash);
      const rejoin=name==="projectile" || (restored && suite.restarts) ? readChecked(join(dir,"rejoin.txt"),r.rejoinHash) : undefined;
      const result=measure(name,text,output,rejoin,details);
      const code=result.status==="observed-match"?0:result.status==="different"?1:2;
      if (code!==row.code) errors.push(name+" verdict changed from "+row.code+" to "+code);
      return {name,code,...result};
    } catch(e) {
      errors.push(name+" "+String(e));
      return {name,code:2};
    }
  });
  const code=errors.length || checks.some(c=>c.code===2)?2:checks.some(c=>c.code===1)?1:0;
  return {scope:"Saved responses only. No current server build or new gameplay.",code,checks,errors,ms:Math.round(performance.now()-start)};
}
