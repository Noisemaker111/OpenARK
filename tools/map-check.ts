// `openark map check`: the server ABI's hand-written offsets and addresses
// (games/evolved/ark-server-abi/src, `pub const NAME: usize`) against the generated server map's
// `index/types.tsv` and `index/symbols.tsv` (tools/map.ts, games/evolved/arkpdb/src/map.rs). A constant is tied to the map by a
// `Class::Member` its doc comment names (a field, or a function with a Linux address), else by its
// name: a known prefix (`ACTOR_` is `AActor`) and the rest of the name against the class's fields,
// inherited ones too. A field compares against its Linux offset where the map proves one (the
// server's reflection data, `openark map linux`), else against the Windows server PDB's, which the
// verdict says. A value at or above the exe's base (0x400000) is an address and only ties to a
// function; a smaller one is an offset and only ties to a field, unless its name says it is a size,
// slot, stride or count. `_NUM` is a `TArray`'s count, 8 bytes into it. Whatever ties to nothing is
// listed as unlinked.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

/** One `pub const NAME: usize = VALUE;` with the `///` lines above it (or above its group). */
export type AbiConst = { file: string; line: number; name: string; value: number; doc: string; groupDoc: boolean };

/** The `usize` constants of Rust source; a constant without its own doc right below another one
 * shares that one's doc (`/// FFrame::Node, FFrame::Code` over three lines of constants). */
export function abiConsts(file: string, text: string): AbiConst[] {
  const out: AbiConst[] = [];
  let doc: string[] = [];
  let group: string | null = null;
  text.split("\n").forEach((raw, i) => {
    const t = raw.trim();
    if (t.startsWith("///")) {
      doc.push(t.slice(3).trim());
      return;
    }
    if (t.startsWith("#[")) return;
    const m = /^pub(?:\(crate\))? const ([A-Z0-9_]+): usize = (0x[0-9a-fA-F_]+|[0-9_]+);/.exec(t);
    if (m) {
      const own = doc.join(" ");
      out.push({ file, line: i + 1, name: m[1]!, value: Number(m[2]!.replace(/_/g, "")), doc: own || group || "", groupDoc: !own && !!group });
      group = own || group;
    } else group = null;
    doc = [];
  });
  return out;
}

type Field = { name: string; win: number; bit: number | null };
type LField = { byte: number; bit: number | null; how: string };
export type MapIndex = {
  bases: Map<string, [string, number][]>;
  fields: Map<string, Map<string, Field>>;
  linux: Map<string, Map<string, LField>>;
  fns: Map<string, number[]>;
};

/** The index rows the check needs: `S` (bases), `F`, `LF` and `L`. */
export function parseIndex(text: string): MapIndex {
  const ix: MapIndex = { bases: new Map(), fields: new Map(), linux: new Map(), fns: new Map() };
  const at = <V>(m: Map<string, Map<string, V>>, k: string) => m.get(k) ?? m.set(k, new Map()).get(k)!;
  for (const line of text.split("\n")) {
    const f = line.split("\t");
    if (f[0] === "S" && f[3] && f[3] !== "-") {
      ix.bases.set(f[1]!, f[3].split(",").map((b) => {
        const i = b.lastIndexOf("@");
        return [b.slice(0, i), Number(b.slice(i + 1))] as [string, number];
      }));
    } else if (f[0] === "F") at(ix.fields, f[1]!).set(f[2]!, { name: f[2]!, win: Number(f[3]), bit: f[4] === "-" ? null : Number(f[4]) });
    else if (f[0] === "LF") at(ix.linux, f[1]!).set(f[2]!, { byte: Number(f[3]), bit: f[4] === "-" ? null : Number(f[4]), how: f[5]! });
    else if (f[0] === "L") (ix.fns.get(f[1]!) ?? ix.fns.set(f[1]!, []).get(f[1]!)!).push(Number(f[2]));
  }
  return ix;
}

type Found = { owner: string; base: number; f: Field };

/** Every field of `cls` and its bases (nearest first), with the base's offset. */
function allFields(ix: MapIndex, cls: string, base = 0, depth = 0, out: Found[] = []): Found[] {
  for (const f of ix.fields.get(cls)?.values() ?? []) out.push({ owner: cls, base, f });
  if (depth < 32) for (const [b, off] of ix.bases.get(cls) ?? []) allFields(ix, b, base + off, depth + 1, out);
  return out;
}

/** Where a field is on Linux (proven by the map) and on Windows. */
function places(ix: MapIndex, x: Found): { linux: number | null; win: number } {
  const l = x.base === 0 ? ix.linux.get(x.owner)?.get(x.f.name) : undefined;
  return { linux: l ? l.byte : null, win: x.f.win + x.base };
}

/** Name prefixes of field-offset constants and the classes they are offsets into. */
export const PREFIX: Record<string, string[]> = {
  OBJ: ["UObjectBase"], UOBJ: ["UObjectBase", "UObject"], UOBJECT: ["UObjectBase", "UObject"], FIELD: ["UField"],
  STRUCT: ["UStruct"], CLASS: ["UClass"], PROP: ["UProperty"], UFUNCTION: ["UFunction"], FUNCTION: ["UFunction"],
  FRAME: ["FFrame"], FFRAME: ["FFrame"], WORLD: ["UWorld"], LEVEL: ["ULevel"], ACTOR: ["AActor"], UACTOR: ["AActor"],
  AACTOR: ["AActor"], CHAR: ["ACharacter"], MOVE: ["UCharacterMovementComponent"], MOVEMENT: ["UCharacterMovementComponent"],
  SCENE_COMP: ["USceneComponent"], SCENE: ["USceneComponent"], COMP: ["UActorComponent"], PRIM: ["UPrimitiveComponent"],
  MESH: ["USkeletalMeshComponent"], DINO: ["APrimalDinoCharacter"], PRIMAL: ["APrimalCharacter", "APrimalDinoCharacter"],
  CONTROLLER: ["AController"], GAMEMODE: ["AShooterGameMode", "AGameMode"], AGAMEMODE: ["AGameMode"], GAMESTATE: ["AGameState"],
  DRIVER: ["UNetDriver"], NET_DRIVER: ["UNetDriver"], CONNECTION: ["UNetConnection"], ISM: ["UInstancedStaticMeshComponent"],
  HISM: ["UHierarchicalInstancedStaticMeshComponent"], FBODY: ["FBodyInstance"], BODY: ["FBodyInstance"],
  BTCOMP: ["UBehaviorTreeComponent"], ANIM: ["UAnimInstance"], SKEL: ["USkeletalMeshComponent"], VOL: ["AVolume"],
};
/** Name endings that say how the offset is used, not which field it is. */
const USE_WORDS = new Set(["OFF", "OFFSET", "BYTE", "BIT", "BITS", "PTR", "PTRS", "DATA", "NUM", "MASK", "FLAGS"]);
/** Name words of constants that are not field offsets. */
const NOT_OFFSET = new Set(["SIZE", "STRIDE", "COUNT", "LEN", "SLOT", "VSLOT", "VTABLE", "VOFF", "INDEX", "BYTES", "ELEM"]);
/** The Linux server is non-PIE at 0x400000: anything from here on is an address, not an offset. */
export const EXE_BASE = 0x400000;

export type Verdict = {
  c: AbiConst;
  status: "linux-equal" | "linux-differs" | "win-equal" | "win-differs" | "addr-equal" | "addr-differs" | "unlinked";
  via: string;
  want?: number;
};

function fieldVerdict(ix: MapIndex, c: AbiConst, x: Found, via: string, plus = 0): Verdict {
  const q = places(ix, x);
  const p = { linux: q.linux === null ? null : q.linux + plus, win: q.win + plus };
  const name = `${x.owner}::${x.f.name}${plus ? ` + ${plus}` : ""}`;
  if (p.linux !== null) return { c, via: `${via} ${name}`, status: p.linux === c.value ? "linux-equal" : "linux-differs", want: p.linux };
  return { c, via: `${via} ${name}`, status: p.win === c.value ? "win-equal" : "win-differs", want: p.win };
}

/** Ties one constant to the map and compares. */
export function judge(ix: MapIndex, c: AbiConst): Verdict {
  const address = c.value >= EXE_BASE;
  const words = c.name.split("_");
  if (!address && words.some((w) => NOT_OFFSET.has(w))) return { c, via: "", status: "unlinked" };
  const plus = words.at(-1) === "NUM" ? 8 : 0;
  const tied: Verdict[] = [];
  for (const m of c.doc.matchAll(/`[^`]*?([A-Za-z_]\w*)::(~?[A-Za-z_]\w*)/g)) {
    const [cls, member] = [m[1]!, m[2]!];
    const x = address ? undefined : allFields(ix, cls).find((f) => f.f.name === member);
    if (x) tied.push(fieldVerdict(ix, c, x, "doc", plus));
    // A doc often names the function a constant is used in: a different address only counts when
    // the constant is named after the class and the function (`NET_DRIVER_TICK_FLUSH`,
    // `UNetDriver::TickFlush`), not when a word like `Tick` merely appears in it.
    const fns = address ? ix.fns.get(`${cls}::${member}`) : undefined;
    const flat = c.name.replace(/_/g, "").toLowerCase();
    const named = flat.includes(member.toLowerCase()) && flat.includes(cls.replace(/^[AUFS](?=[A-Z])/, "").toLowerCase());
    if (fns && (fns.includes(c.value) || named)) tied.push({ c, via: `doc ${cls}::${member}()`, status: fns.includes(c.value) ? "addr-equal" : "addr-differs", want: fns[0] });
  }
  const hit = tied.find((v) => v.status.endsWith("-equal"));
  if (hit) return hit;
  if (tied.length && !c.groupDoc) return tied[0]!;
  if (address) return { c, via: "", status: "unlinked" };
  const tokens = words;
  for (const k of [2, 1]) {
    const classes = PREFIX[tokens.slice(0, k).join("_")];
    if (!classes) continue;
    const rest = tokens.slice(k);
    while (rest.length > 1 && USE_WORDS.has(rest.at(-1)!)) rest.pop();
    const want = rest.join("").toLowerCase();
    if (!want) continue;
    const norm = (n: string) => [n.toLowerCase(), /^b[A-Z]/.test(n) ? n.slice(1).toLowerCase() : null];
    const all = classes.flatMap((cls) => allFields(ix, cls));
    const exact = all.filter((x) => norm(x.f.name).includes(want));
    if (exact.length === 1) return fieldVerdict(ix, c, exact[0]!, "name", plus);
    const near = (exact.length ? exact : all.filter((x) => norm(x.f.name).some((n) => n?.startsWith(want))))
      .filter((x) => { const p = places(ix, x); return (p.linux ?? p.win) + plus === c.value; });
    if (near.length === 1) return fieldVerdict(ix, c, near[0]!, "name+value", plus);
  }
  return { c, via: "", status: "unlinked" };
}

/** The server ABI's constants, from every `.rs` file under `dir`. */
export function readAbi(dir: string): AbiConst[] {
  return readdirSync(dir).filter((f) => f.endsWith(".rs")).sort().flatMap((f) => abiConsts(f, readFileSync(join(dir, f), "utf8")));
}

const hex = (n: number | undefined) => (n === undefined ? "?" : `0x${n.toString(16)}`);

/** The report: counts, then every constant that disagrees; `all` lists the agreeing ones too. */
export function report(verdicts: Verdict[], all: boolean): { text: string; bad: number } {
  const by = (s: Verdict["status"]) => verdicts.filter((v) => v.status === s);
  const bad = by("linux-differs").length + by("addr-differs").length;
  const lines = [
    `${verdicts.length} usize constants in the server ABI; tied to the map: ${verdicts.length - by("unlinked").length}`,
    `  fields, Linux offset proven by the map: ${by("linux-equal").length} equal, ${by("linux-differs").length} differ`,
    `  fields, Windows server PDB only (no proven Linux offset): ${by("win-equal").length} equal, ${by("win-differs").length} differ`,
    `  functions, Linux address: ${by("addr-equal").length} equal, ${by("addr-differs").length} differ`,
    `  unlinked (addresses of globals, vtable offsets, constants no doc or name ties to a field): ${by("unlinked").length}`,
  ];
  const show = verdicts.filter((v) => v.status !== "unlinked" && (all || v.status.endsWith("differs")));
  for (const v of show) lines.push(`  ${v.status.padEnd(13)} ${v.c.file}:${v.c.line} ${v.c.name} = ${hex(v.c.value)}; map ${hex(v.want)} (${v.via})`);
  if (all) for (const v of by("unlinked")) lines.push(`  unlinked      ${v.c.file}:${v.c.line} ${v.c.name} = ${hex(v.c.value)}`);
  return { text: lines.join("\n"), bad };
}
