// Separate fields absent on a known counterpart from actors never observed.
// Never key by the data under test, by arrival order, or by a cross-session GUID.
type Event = {kind:string; name?:string; guid?:number; class?:string; detail?:string; props?:Record<string,unknown>};
type Actor = {guid:number; cls:string; key?:string; fields:Set<string>; visibility?:Map<string,unknown>};

export function exportedLevelPath(detail?:string) {
  const path = detail?.split(";").find(part=>part.startsWith("object_path="))?.slice(12).toLowerCase();
  return path?.startsWith("/game/") && path.includes(".persistentlevel.") ? path : undefined;
}

export class ReplicationCoverage {
  private open = new Map<number,Actor>();
  private keyed = new Map<string,Actor | null>();
  private errors = new Map<string,number>();
  private unrooted = new Map<string,number>();

  observe(e:Event) {
    const cls = e.class ?? "unknown";
    if (e.kind === "raw_undecoded") {
      this.errors.set(cls, (this.errors.get(cls) ?? 0)+1);
      return;
    }
    if (e.guid === undefined || e.guid <= 1) return;
    if (e.kind === "subobject" && e.name === "deleted") {
      this.open.delete(e.guid);
      return;
    }
    if (e.kind === "spawn" || e.kind === "subobject") {
      const actor:Actor = {guid:e.guid, cls, fields:new Set()};
      this.open.set(e.guid,actor);
      const path = exportedLevelPath(e.detail);
      if (path) this.bind(actor,"static:"+path);
      else if (e.kind === "subobject") this.unrooted.set(cls,(this.unrooted.get(cls) ?? 0)+1);
      return;
    }
    const actor = this.open.get(e.guid);
    if (!actor || e.kind !== "props" || !e.props) return;
    for (const [field,value] of Object.entries(e.props)) {
      actor.fields.add(field);
      if (/^InstancesVisibility(?:\[\d+\])?$/.test(field))
        (actor.visibility ??= new Map()).set(field,value);
    }
    const {DinoID1:a,DinoID2:b} = e.props;
    if (typeof a === "number" && typeof b === "number" && Number.isSafeInteger(a) && Number.isSafeInteger(b) && a>0 && b>0)
      this.bind(actor,actor.cls+"#dino("+a+","+b+")");
  }

  private bind(actor:Actor,key:string) {
    if (actor.key && actor.key !== key) {
      this.keyed.set(actor.key,null);
      this.keyed.set(key,null);
      return;
    }
    actor.key = key;
    const prior = this.keyed.get(key);
    if (prior === null || (prior && prior.guid !== actor.guid)) {
      this.keyed.set(key,null);
      return;
    }
    if (prior) for (const field of prior.fields) actor.fields.add(field);
    this.keyed.set(key,actor);
  }

  actors() { return this.keyed; }
  diagnostics() { return {undecodedByClass:Object.fromEntries(this.errors), componentsWithoutLevelPath:Object.fromEntries(this.unrooted)}; }
}

export function pairedCoverage(stock:ReplicationCoverage,rust:ReplicationCoverage) {
  const left=stock.actors(), right=rust.actors();
  const fields=new Map<string,{expected:number;missing:number;classes:Set<string>;sample:string}>();
  let ambiguous=0, stockOnly=0, rustOnly=0, matched=0;
  const staticObjects = {paired:0, stockOnly:0, rustOnly:0, ambiguous:0, masksEqual:0, masksDifferent:0, masksMissing:0, examples:[] as string[]};
  for (const key of new Set([...left.keys(),...right.keys()])) {
    const a=left.get(key), b=right.get(key);
    if (key.startsWith("static:")) {
      if (a===null || b===null) staticObjects.ambiguous++;
      else if (!a) staticObjects.rustOnly++;
      else if (!b) staticObjects.stockOnly++;
      else {
        staticObjects.paired++;
        if (a.visibility || b.visibility) {
          const x = a.visibility, y = b.visibility;
          const equal = x && y && x.size === y.size &&
            [...x].every(([k,v])=>y.has(k) && JSON.stringify(v)===JSON.stringify(y.get(k)));
          if (equal) staticObjects.masksEqual++;
          else {
            if (!x || !y) staticObjects.masksMissing++;
            else staticObjects.masksDifferent++;
            if (staticObjects.examples.length < 5) staticObjects.examples.push(key);
          }
        }
      }
    }
    if (a===null || b===null) { ambiguous++; continue; }
    if (!a) { rustOnly++; continue; }
    if (!b) { stockOnly++; continue; }
    matched++;
    for (const field of a.fields) {
      const row=fields.get(field) ?? {expected:0,missing:0,classes:new Set<string>(),sample:""};
      row.expected++;
      if (!b.fields.has(field)) {
        row.missing++;
        row.classes.add(a.cls);
        row.sample ||= key;
      }
      fields.set(field,row);
    }
  }
  return {matched,ambiguous,stockOnly,rustOnly,staticObjects,stock:stock.diagnostics(),rust:rust.diagnostics(),
    fields:[...fields].map(([field,row])=>({field,...row,classes:row.classes.size}))
      .filter(row=>row.missing).sort((a,b)=>b.missing-a.missing || a.field.localeCompare(b.field))};
}
