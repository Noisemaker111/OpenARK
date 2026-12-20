// Optional private fixture route. Only the isolated recorder can run this.
// Keep the route outside Git. Never choose a different container or item.
import {parseGameState} from "./accept/rig-play.ts";

export type TransferRoute = {
  stop:[number,number]; aim:[number,number,number]; eyeHeight:number;
  speed:number; actor:string; item:string;
};
export function transferRoute(text:string):TransferRoute {
  const p=JSON.parse(text);
  const point=(v:unknown,n:number)=>Array.isArray(v) && v.length===n && v.every(Number.isFinite);
  if (!p || !point(p.aim,3) || !point(p.stop,2) || !Number.isFinite(p.eyeHeight) ||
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

export function roundTrip(plan:TransferRoute, game:(...args:string[])=>string) {
  const position=()=>{
    const pos=parseGameState(game("state","--json")).pos;
    if (!pos || !pos.every(Number.isFinite)) throw Error("Missing player location");
    return pos;
  };
  const look=(x:number,y:number,pitch:number)=>game("look","--yaw",String(Math.atan2(y,x)*180/Math.PI),"--pitch",String(pitch));
  let pos=position();
  for (let i=0;i<6;i++) {
    const dx=plan.stop[0]-pos[0],dy=plan.stop[1]-pos[1],d=Math.hypot(dx,dy);
    if (d<=45) break;
    look(dx,dy,0);
    game("move","--forward","1","--ms",String(Math.min(3000,Math.max(50,Math.round(d/plan.speed*1000)))));
    const next=position();
    if (Math.hypot(next[0]-pos[0],next[1]-pos[1])<2) throw Error("Route blocked at "+next.join(","));
    pos=next;
  }
  const [x,y,z]=plan.aim.map((n,i)=>n-pos[i]);
  if (Math.hypot(x,y,z)>300) throw Error("Outside interaction range at "+pos.join(","));
  look(x,y,Math.atan2(z-plan.eyeHeight,Math.hypot(x,y))*180/Math.PI);
  game("action","access-inventory");
  game("wait","screen:inventory","--timeout","10");
  const read=()=>stackOwner(game("action","transfer:list"),plan.actor,plan.item);
  const first=read();
  if (first.owner!=="own") throw Error("Stack does not belong to the survivor");
  for (const [verb,owner] of [["deposit","remote"],["withdraw","own"]]) {
    const spec=":id="+plan.item+",target="+first.actor+",qty="+first.quantity;
    game("action",verb+spec);
    game("wait","stack:"+owner+spec,"--timeout","10");
    const after=read();
    if (after.actor!==first.actor || after.owner!==owner || after.quantity!==first.quantity)
      throw Error("Client did not see the complete stack after "+verb);
  }
}
