// Private route for the stock recorder and the isolated Rust restart check.
// Keep the route outside Git. Never choose a different container or item.
import {parseGameState} from "./accept/rig-play.ts";

export type TransferRoute = {
  stop:[number,number]; aim:[number,number,number]; eyeHeight:number;
  speed:number; actor:string; item:string; shootBeforeTravel?:string;
};
export function transferRoute(text:string):TransferRoute {
  const p=JSON.parse(text);
  const point=(v:unknown,n:number)=>Array.isArray(v) && v.length===n && v.every(Number.isFinite);
  if (!p || (p.shootBeforeTravel!==undefined && (typeof p.shootBeforeTravel!=="string" ||
      !/^Weap[A-Za-z0-9_]+_C$/.test(p.shootBeforeTravel))) || !point(p.aim,3) || !point(p.stop,2) || !Number.isFinite(p.eyeHeight) ||
      !Number.isFinite(p.speed) || p.speed<=0 || typeof p.actor!=="string" || !/^[A-Za-z0-9_]+_C$/.test(p.actor) ||
      typeof p.item!=="string" || !/^\d+:\d+$/.test(p.item) || p.item==="0:0") throw Error("Invalid transfer route");
  return p;
}

export function stackOwner(list:string, target:string, id:string) {
  const lines=list.split(/\r?\n/).map(s=>s.trim());
  const remote=lines.filter(s=>s.startsWith("remote: "));
  if (remote.length!==1 || !remote[0].startsWith("remote: "+target+" actor=")) throw Error("Wrong or unopened container");
  const actor=/ actor=(\w+) comp=/.exec(remote[0])?.[1];
  const matches=lines.map(s=>/^(own|remote) id=(\d+:\d+) qty=(\d+) /.exec(s)).filter(m=>m && m[2]===id);
  if (!actor || matches.length!==1 || !matches[0] || +matches[0][3]<1) throw Error("Missing or ambiguous stack");
  return {actor,owner:matches[0][1],quantity:+matches[0][3]};
}

type Game = (...args:string[])=>string;
export type Stack = ReturnType<typeof stackOwner>;

// The actor instance name is local to this client world. For a cold
// rejoin, require one saved actor across snapshots after the access RPC.
// Initial replication can also send unrelated nearby tame inventories.
export function openedStructure(trace:string, actorClass:string) {
  const ids=new Set<string>();
  let accessed=false;
  for (const line of trace.split("\n")) {
    if (!line.includes('"remote_inventory"') && !line.includes("::ServerMultiUse")) continue;
    const row=JSON.parse(line);
    if (row.kind==="rpc" && row.dir==="in" && row.name==="ShooterPlayerController::ServerMultiUse") accessed=true;
    if (!accessed || row.kind!=="remote_inventory" || row.dir!=="event") continue;
    const id=/^structure=((?!0{32}-)[a-f0-9]{32}-(?:[a-f0-9]{2})+) inventory=[1-9]\d*$/.exec(row.detail)?.[1];
    if (!id || !id.slice(33).startsWith(Buffer.from(actorClass+"\0").toString("hex")))
      throw Error("Invalid structure identity");
    ids.add(id);
  }
  if (ids.size!==1) throw Error("Missing or ambiguous remote structure");
  return [...ids][0];
}

export function visitContainer(plan:TransferRoute, game:Game, trace?:(pos:number[])=>void) {
  const position=()=>{
    const pos=parseGameState(game("state","--json")).pos;
    if (!pos || !pos.every(Number.isFinite)) throw Error("Missing player location");
    trace?.(pos);
    return pos;
  };
  const look=(x:number,y:number,pitch:number)=>game("look","--yaw",String(Math.atan2(y,x)*180/Math.PI),"--pitch",String(pitch));
  let pos=position();
  let speed=plan.speed;
  for (let i=0;i<10;i++) {
    const dx=plan.stop[0]-pos[0],dy=plan.stop[1]-pos[1],d=Math.hypot(dx,dy);
    if (d<=45) break;
    look(dx,dy,0);
    // Re-estimate after each leg. A different encumbrance can otherwise
    // carry the survivor across the foundation and off the far edge.
    const ms=Math.min(1500,Math.max(50,Math.round(d/speed*900)));
    game("move","--forward","1","--ms",String(ms));
    const next=position();
    const distance=Math.hypot(next[0]-pos[0],next[1]-pos[1]);
    if (distance<2) throw Error("Route blocked at "+next.join(","));
    speed=Math.max(plan.speed,distance*1000/ms);
    pos=next;
  }
  const [x,y,z]=plan.aim.map((n,i)=>n-pos[i]);
  if (Math.hypot(x,y,z)>300) throw Error("Outside interaction range at "+pos.join(","));
  look(x,y,Math.atan2(z-plan.eyeHeight,Math.hypot(x,y))*180/Math.PI);
  game("action","access-inventory");
  game("wait","screen:inventory","--timeout","10");
  return stackOwner(game("action","transfer:list"),plan.actor,plan.item);
}

export function requireStack(actual:Stack, expected:Stack, phase:string) {
  if (actual.actor!==expected.actor || actual.owner!==expected.owner || actual.quantity!==expected.quantity)
    throw Error("Client did not see the complete stack "+phase);
}

export function transferStack(plan:TransferRoute, game:Game, before:Stack, verb:"deposit"|"withdraw") {
  const owner=verb==="deposit" ? "remote" : "own";
  if (before.owner!==(verb==="deposit" ? "own" : "remote")) throw Error("Wrong stack owner before "+verb);
  const spec=":id="+plan.item+",target="+before.actor+",qty="+before.quantity;
  game("action",verb+spec);
  game("wait","stack:"+owner+spec,"--timeout","10");
  const after=stackOwner(game("action","transfer:list"),plan.actor,plan.item);
  requireStack(after,{...before,owner},"after "+verb);
  return after;
}

export function roundTrip(plan:TransferRoute, game:Game) {
  if (plan.shootBeforeTravel) {
    // Only called by the isolated fixture recorder. Aim into the ground
    // before leaving spawn. Requests alone do not prove ammo changed.
    const check=()=>{
      const raw=JSON.parse(game("state","--json"));
      const state=raw.state??raw;
      if (state.phase!=="in_world" || state.equipped_weapon!==plan.shootBeforeTravel)
        throw Error("Unexpected starting weapon or player state: "+state.equipped_weapon);
    };
    game("look","--yaw","0","--pitch","-65");
    game("move","--forward","0","--ms","2000");
    check();
    game("action","fire");
    game("move","--forward","0","--ms","500");
    check();
    game("action","reload");
    game("move","--forward","0","--ms","4500");
    check();
  }
  const first=visitContainer(plan,game);
  const deposited=transferStack(plan,game,first,"deposit");
  transferStack(plan,game,deposited,"withdraw");
}
