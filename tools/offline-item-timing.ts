// The adapter records each CDO from the exact mounted package, leaf first.
// A dash means the tagged property was absent. Explicit false/zero override.
type Flags = {usesCreation?:boolean; spoiling?:number; bpGet?:boolean; customRecipe?:boolean};
type Layer = {path:string; flags:Flags};
type Evidence = {
  path:string; saved?:number; next?:number; last?:number; instance:Flags;
  chain:Layer[]; unresolved?:string;
};

function scalar(s:string) {
  if (s === "-") return undefined;
  if (!/^-?\d+(?:\.\d+)?(?:e[+-]?\d+)?$/i.test(s) || !Number.isFinite(Number(s)))
    throw Error("Invalid inventory time");
  return Number(s);
}

function bool(s:string) {
  if (s === "-") return undefined;
  if (s !== "true" && s !== "false") throw Error("Invalid inventory timing flag");
  return s === "true";
}

function flags(s:string):Flags {
  const fields = s.split(",");
  if (fields.length !== 4) throw Error("Invalid inventory timing evidence");
  return {usesCreation:bool(fields[0]), spoiling:scalar(fields[1]), bpGet:bool(fields[2]), customRecipe:bool(fields[3])};
}

export function itemTiming(output:string) {
  const result = new Map<string,Evidence>();
  for (const line of output.split(/\r?\n/)) {
    if (!line.startsWith("item-time ")) continue;
    const [id,path,saved,next,last,instance,...layers] = line.slice(10).split("\t");
    if (!/^\d+ \d+$/.test(id) || !path || result.has(id)) throw Error("Invalid or duplicate timing identity");
    if (path === "unknown") {
      result.set(id,{path,unresolved:saved,instance:{},chain:[]});
      continue;
    }
    const evidence:Evidence = {path:path.toLowerCase(),saved:scalar(saved),next:scalar(next),last:scalar(last),
      instance:flags(instance),chain:[]};
    for (const layer of layers) {
      const [name,values,...extra] = layer.split("|");
      if (!name || !values || extra.length) throw Error("Invalid timing layer");
      if (name === "unknown") evidence.unresolved = values;
      else evidence.chain.push({path:name.toLowerCase(),flags:flags(values)});
    }
    result.set(id,evidence);
  }
  return result;
}

function inherit(parent:Flags, own:Flags):Flags {
  return {usesCreation:own.usesCreation ?? parent.usesCreation, spoiling:own.spoiling ?? parent.spoiling,
    bpGet:own.bpGet ?? parent.bpGet, customRecipe:own.customRecipe ?? parent.customRecipe};
}

type Item = {id:string; fields:Record<string,string>; partial?:boolean};

export function creationEvidence(expected:Item, actual:Item, evidence?:Evidence) {
  const {id,fields:{path,creation_time:stock}} = expected;
  const rust = actual.fields.creation_time;
  const row = {id,path,stock,rust,evidence};
  if (!evidence || expected.partial || !stock || !rust || path !== actual.fields.path || path !== evidence.path
      || evidence.unresolved || evidence.chain[0]?.path !== path || evidence.chain.length < 2
      || evidence.chain.at(-1)?.path !== "/script/shootergame.primalitem"
      || new Set(evidence.chain.map(l=>l.path)).size !== evidence.chain.length)
    return {...row,rule:"unknown"};

  // Server GetItemNetInfo (1407a6c00) reads the instance after the optional BP
  // callback. ClientAddActorItem -> AddItem -> CreateItemFromNetInfo constructs
  // from the transmitted archetype. InitFromNetInfo (1408af3c0) tests the new
  // item's flags, independent of saved overrides on the producer.
  const client = evidence.chain.reduceRight<Flags>((base,l)=>inherit(base,l.flags),{});
  const server = inherit(client,evidence.instance);
  const resolved = {...row,client,server};
  if (server.bpGet !== false || server.customRecipe !== false ||
      server.usesCreation === undefined || server.spoiling === undefined ||
      client.usesCreation === undefined || client.spoiling === undefined)
    return {...resolved,rule:"unknown"};
  if (server.usesCreation || client.usesCreation) return {...resolved,rule:"uses-creation"};
  // NetSerialize (1407a3760) also uses CreationTime as the base for packed
  // spoilage deadlines. Preserve evidence of active timers even on a zero CDO.
  if (server.spoiling > 0 || client.spoiling > 0 || evidence.next || evidence.last)
    return {...resolved,rule:"spoiling"};
  // An unused stock slot never excuses a Rust regression in the saved value.
  // PackTime encodes the fractional magnitude in truncated 1/32 second units.
  if (!Number.isFinite(Number(stock)) || !Number.isFinite(Number(rust)) ||
      Number(rust) !== Math.trunc((evidence.saved ?? 0)*32)/32)
    return {...resolved,rule:"unverified-save"};
  return {...resolved,rule:"unused"};
}
