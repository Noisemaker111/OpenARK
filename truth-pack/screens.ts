// Every screen ARK has, read from its own files: which elements each is made of, and every value ARK gives them. The scorer
// has its own reader, so that a mistake in the client's cannot hide.

/** One element of a screen. `values` holds only what ARK wrote: a value left out is the default of ARK's code. */
export type Element = { name: string; kind: string; parent: string; values: Record<string, Value> };
export type Value = string | number | boolean;

type Ref = { ref: string; at: number };
type Tree = { [name: string]: Prop };
type Prop = Value | Ref | Tree | Prop[] | null;
const isRef = (p: Prop | undefined): p is Ref => typeof p === "object" && p !== null && "at" in p && "ref" in p;

/** How the element is held together, which `elements` itself says, and a note for the editor alone. */
const NOT_A_VALUE = new Set(["Slot", "Slots", "Parent", "Content", "bIsVariable"]);

class Package {
  private readonly names: string[] = [];
  private readonly imports: { outer: number; name: string }[] = [];
  readonly exports: { kind: number; name: string; at: number }[] = [];
  private at = 0;

  constructor(private readonly b: Buffer) {
    if (this.u32() !== 0x9e2a83c1) throw new Error("not a package of ARK's");
    const old = this.i32();
    this.at += 12;
    for (let n = this.i32(); n > 0; n--) {
      this.at += 20;
      if (old === -3) this.text();
    }
    this.at += 4;
    this.text();
    this.at += 4;
    const [names, namesAt, exports, exportsAt, imports, importsAt, dependsAt] = Array.from({ length: 7 }, () => this.i32()) as [number, number, number, number, number, number, number];
    this.at = namesAt;
    for (let i = 0; i < names; i++) this.names.push(this.text());
    for (let i = 0; i < imports; i++) {
      this.at = importsAt + i * 28 + 16;
      this.imports.push({ outer: this.i32(), name: this.name() });
    }
    const size = (dependsAt - exportsAt) / (exports || 1);
    if (size !== 68 && size !== 76) throw new Error(`an export of ${size} bytes`);
    for (let i = 0; i < exports; i++) {
      this.at = exportsAt + i * size;
      const kind = this.i32();
      this.at += 8;
      const name = this.name();
      this.at += 4 + (size === 76 ? 8 : 4);
      this.exports.push({ kind, name, at: size === 76 ? Number(b.readBigInt64LE(this.at)) : this.i32() });
    }
  }

  private i32() { return this.b.readInt32LE((this.at += 4) - 4); }
  private u32() { return this.b.readUInt32LE((this.at += 4) - 4); }
  private f32() { return this.b.readFloatLE((this.at += 4) - 4); }
  private byte() { return this.b.readUInt8(this.at++); }
  private text(): string {
    const n = this.i32();
    const from = this.at;
    this.at += n < 0 ? -2 * n : n;
    return n < 0 ? this.b.toString("utf16le", from, this.at - 2) : n ? this.b.toString("latin1", from, this.at - 1) : "";
  }
  private name(): string {
    const [i, n] = [this.i32(), this.i32()];
    const name = this.names[i];
    if (name === undefined) throw new Error(`no name ${i} at ${this.at - 8}`);
    return n > 0 ? `${name}_${n - 1}` : name;
  }
  private object(): Ref | null {
    const i = this.i32();
    if (i === 0) return null;
    if (i > 0) return { ref: this.exports[i - 1]!.name, at: i };
    const path: string[] = [];
    for (let o = i; o < 0; o = this.imports[-o - 1]!.outer) path.unshift(this.imports[-o - 1]!.name);
    return { ref: path.join("."), at: i };
  }
  kindOf(at: number): string {
    const k = this.exports[at - 1]!.kind;
    return k < 0 ? this.imports[-k - 1]!.name : k > 0 ? this.exports[k - 1]!.name : "Class";
  }

  private value(type: string, size: number, inner: string): Prop {
    const end = this.at + size;
    switch (type) {
      case "FloatProperty": return this.f32();
      case "DoubleProperty": return this.b.readDoubleLE((this.at += 8) - 8);
      case "IntProperty": return this.i32();
      case "UInt32Property": return this.u32();
      case "Int16Property": return this.b.readInt16LE((this.at += 2) - 2);
      case "NameProperty": return this.name();
      case "StrProperty": return this.text();
      case "ObjectProperty": return this.object();
      case "ByteProperty": return size === 8 ? this.name().replace(/^.*::/, "") : this.byte();
      case "TextProperty": {
        this.at += 4;
        const kind = this.byte();
        if (kind === 255) return "";
        if (kind !== 0) throw new Error(`a text of kind ${kind}`);
        this.text();
        this.text();
        return this.text();
      }
      case "StructProperty":
        switch (inner) {
          case "Vector": return { X: this.f32(), Y: this.f32(), Z: this.f32() };
          case "Rotator": return { Pitch: this.f32(), Yaw: this.f32(), Roll: this.f32() };
          case "Guid": return this.b.toString("hex", (this.at += 16) - 16, this.at);
          case "Vector2D": return { X: this.f32(), Y: this.f32() };
          case "LinearColor": return { R: this.f32(), G: this.f32(), B: this.f32(), A: this.f32() };
          case "Color": { const [B, G, R, A] = [this.byte(), this.byte(), this.byte(), this.byte()]; return { R, G, B, A }; }
          default: return this.props(end);
        }
      case "ArrayProperty": {
        const n = this.i32();
        // An array does not say what it is made of. Colours alone are written bare, and their size tells which kind.
        const each = (end - this.at) / (n || 1);
        const bare = inner !== "StructProperty" ? "" : each === 4 ? "Color" : each === 16 ? "LinearColor" : "";
        return Array.from({ length: n }, () => this.value(inner, inner === "ByteProperty" ? 1 : end - this.at, bare));
      }
      default: throw new Error(`a value of type ${type}`);
    }
  }
  private props(end: number): Tree {
    const all: Tree = {};
    while (this.at < end) {
      const name = this.name();
      if (name === "None") break;
      const type = this.name();
      const [size, index] = [this.i32(), this.i32()];
      if (type === "BoolProperty") {
        all[name] = this.byte() !== 0;
        continue;
      }
      const inner = type === "StructProperty" || type === "ByteProperty" || type === "ArrayProperty" ? this.name() : "";
      const from = this.at;
      all[index ? `${name}[${index}]` : name] = this.value(type, size, inner);
      this.at = from + size;
    }
    return all;
  }
  of(at: number): Tree {
    this.at = this.exports[at - 1]!.at;
    return this.props(this.b.length);
  }
}

function flat(prop: Prop, path: string, into: Record<string, Value>): void {
  if (prop === null) into[path] = "None";
  else if (isRef(prop)) into[path] = prop.ref;
  else if (Array.isArray(prop)) prop.forEach((p, i) => flat(p, `${path}[${i}]`, into));
  else if (typeof prop === "object") for (const [k, p] of Object.entries(prop)) flat(p, path ? `${path}.${k}` : k, into);
  else into[path] = prop;
}

/** The elements of one screen as ARK puts it up, from the outermost in and in the order it draws them. Nothing if the file holds no screen. */
export function elementsOf(file: Buffer): Element[] {
  const pkg = new Package(file);
  const screen = pkg.exports.findIndex((_, i) => pkg.kindOf(i + 1) === "WidgetBlueprintGeneratedClass");
  const tree = screen < 0 ? undefined : pkg.of(screen + 1).WidgetTree;
  const root = isRef(tree) && tree.at > 0 ? pkg.of(tree.at).RootWidget : undefined;
  const all: Element[] = [];
  const seen = new Set<number>();
  const add = (at: number, parent: string, slot: Tree) => {
    if (seen.has(at)) return;
    seen.add(at);
    const own = pkg.of(at);
    const values: Record<string, Value> = {};
    const kept = (t: Tree) => Object.fromEntries(Object.entries(t).filter(([k]) => !NOT_A_VALUE.has(k)));
    flat(kept(own), "", values);
    // An element's place belongs to what holds it, and is told apart from its own values.
    flat(kept(slot), "Slot", values);
    const { name } = pkg.exports[at - 1]!;
    all.push({ name, kind: pkg.kindOf(at), parent, values });
    for (const s of Array.isArray(own.Slots) ? own.Slots : []) {
      if (!isRef(s) || s.at <= 0) continue;
      const place = pkg.of(s.at);
      if (isRef(place.Content) && place.Content.at > 0) add(place.Content.at, name, place);
    }
  };
  if (isRef(root) && root.at > 0) add(root.at, "", {});
  return all;
}

type Feature = { id: string; family: string; pass: boolean; ours: string; stock: string };

/** `LayoutData.Offsets.Left` of a slot is part of `Slot.LayoutData.Offsets`; every value inside one of ARK's own widgets that is itself a screen is one thing. */
function groupOf(kind: string, value: string): string {
  if (kind.endsWith("_C") && !value.startsWith("Slot.")) return kind;
  const slot = value.startsWith("Slot.");
  const path = value.replace(/\[\d+\]/g, "").replace(/^Slot\./, "").split(".");
  while (path.length > 1 && /^([RGBAXYZ]|Left|Top|Right|Bottom|Pitch|Yaw|Roll|Minimum|Maximum)$/.test(path.at(-1)!)) path.pop();
  return `${slot ? "placed" : kind}.${path.slice(0, 2).join(".")}`;
}

function same(ours: unknown, stock: Value): boolean {
  if (typeof stock === "number") return typeof ours === "number" && Math.abs(ours - stock) <= Math.max(1e-4, Math.abs(stock) * 1e-5);
  // ARK looks its files up whatever the case.
  if (typeof stock === "string" && typeof ours === "string" && stock.startsWith("/")) return ours.toLowerCase() === stock.toLowerCase();
  return ours === stock;
}

/** Whether the client makes each screen of the same elements, and gives each kind of element every value ARK does, on every screen at once. */
export function screenFeatures(said: Record<string, Element[]>, screens: Record<string, Element[]>): Feature[] {
  const all: Feature[] = [];
  const groups = new Map<string, { of: number; off: string[] }>();
  for (const [file, stock] of Object.entries(screens)) {
    const screen = file.replace(/^.*\//, "").replace(/\.uasset$/, "");
    const ours = said[file] ?? [];
    const shape = (e: Element | undefined) => (e ? `${e.kind} ${e.name} in ${e.parent || "the screen"}` : "nothing");
    const first = Array.from({ length: Math.max(ours.length, stock.length) }, (_, i) => i).find((i) => shape(ours[i]) !== shape(stock[i]));
    all.push({ id: `screens.${screen}`, family: "screens", pass: first === undefined, ours: `${ours.length} elements${first === undefined ? "" : `, number ${first + 1} is ${shape(ours[first])}`}`, stock: `${stock.length} elements${first === undefined ? "" : `, number ${first + 1} is ${shape(stock[first])}`}` });
    const mine = new Map(ours.map((e) => [e.name, e]));
    for (const e of stock) {
      for (const [name, value] of Object.entries(e.values)) {
        const id = groupOf(e.kind, name);
        const group = groups.get(id) ?? groups.set(id, { of: 0, off: [] }).get(id)!;
        group.of++;
        const have = mine.get(e.name)?.values[name];
        if (!same(have, value)) group.off.push(`${screen} ${e.name} ${name} ${JSON.stringify(have) ?? "nothing"}, not ${JSON.stringify(value)}`);
      }
    }
  }
  for (const [id, { of, off }] of [...groups].sort(([a], [b]) => (a < b ? -1 : 1))) {
    all.push({ id: `elements.${id}`, family: "elements", pass: off.length === 0, ours: off.length ? `${of - off.length} of ${of} values: ${off.slice(0, 3).join("; ")}`.slice(0, 600) : `all ${of} values`, stock: `${of} values` });
  }
  return all;
}

/** Left, top, width and height on a glass of 1920 by 1080; `null` for what is not laid out. */
export type Places = Record<string, number[] | null>;

/** Whether each kind of panel puts what it holds where ARK's own does, screen by screen: from the panel's own corner, so that a
 * panel in the wrong place is one miss and not one for everything in it. Every text is 100 by 20 on both sides. */
export function placeFeatures(said: Record<string, Places>, stock: Record<string, Places>, screens: Record<string, Element[]>): Feature[] {
  const all: Feature[] = [];
  const say = (p: number[] | null | undefined) => (p ? `[${p.map((v) => +v.toFixed(3)).join(", ")}]` : "nowhere");
  for (const [file, places] of Object.entries(stock)) {
    const screen = file.replace(/^.*\//, "").replace(/\.uasset$/, "");
    const ours = said[file] ?? {};
    const kinds = new Map(screens[file]!.map((e) => [e.name, e.kind]));
    for (const [kind, held] of Object.entries(Object.groupBy(screens[file]!, (e) => kinds.get(e.parent) ?? "the glass"))) {
      // A panel ARK lays nothing out of says nothing a silent client would not.
      if (!held!.some((e) => places[e.name])) continue;
      const from = (all: Places, e: Element) => {
        const p = all[e.name];
        const corner = e.parent ? all[e.parent] : [0, 0];
        return p && corner ? [p[0]! - corner[0]!, p[1]! - corner[1]!, p[2]!, p[3]!] : null;
      };
      const off = held!.filter((e) => {
        const [have, want] = [from(ours, e), from(places, e)];
        return !have || !want ? have !== want : !want.every((w, i) => Math.abs(have[i]! - w) <= 0.01);
      });
      all.push({
        id: `placed.${screen}.${kind}`, family: "placed", pass: off.length === 0,
        ours: off.length ? `${held!.length - off.length} of ${held!.length} in place: ${off.slice(0, 3).map((e) => `${e.name} ${say(from(ours, e))}, not ${say(from(places, e))}`).join("; ")}`.slice(0, 600) : `all ${held!.length} in place`,
        stock: `${held!.length} elements`,
      });
    }
  }
  return all;
}

/** Every element of one screen and every place it is put in, as ARK wrote them, for `placed/ask.py` to make ARK's own objects of. */
export function objectsOf(file: Buffer): { root: number; objects: Record<number, { name: string; kind: string; values: Tree }> } | undefined {
  const pkg = new Package(file);
  const screen = pkg.exports.findIndex((_, i) => pkg.kindOf(i + 1) === "WidgetBlueprintGeneratedClass");
  const tree = screen < 0 ? undefined : pkg.of(screen + 1).WidgetTree;
  const root = isRef(tree) && tree.at > 0 ? pkg.of(tree.at).RootWidget : undefined;
  if (!isRef(root) || root.at <= 0) return undefined;
  const objects: Record<number, { name: string; kind: string; values: Tree }> = {};
  const add = (at: number) => {
    if (objects[at]) return;
    const values = pkg.of(at);
    objects[at] = { name: pkg.exports[at - 1]!.name, kind: pkg.kindOf(at), values };
    for (const s of Array.isArray(values.Slots) ? values.Slots : []) if (isRef(s) && s.at > 0) add(s.at);
    if (isRef(values.Content) && values.Content.at > 0) add(values.Content.at);
  };
  add(root.at);
  return { root: root.at, objects };
}
