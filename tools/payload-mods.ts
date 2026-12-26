// Puts the built-in mods into an already built client payload, so a finished mod reaches players without compiling Rust.
// `ark_payload.dll` keeps them in a section of its own with room to grow (ark-render/build.rs `pack_mods` writes the same layout).
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

/** The folder the payload carries: `<id>.mod` and `<id>/*`. */
export const PAYLOAD_MODS = "ark-render/tools/mod/spell-book/dist";
const SECTION = ".oamods";

/** `OAMODS01`, file count, then per file: name length, byte length, name, bytes. Sorted by name; all u32 little-endian. */
export function packMods(dist: string): Buffer {
  const files = (readdirSync(dist, { recursive: true, withFileTypes: true }))
    .filter((e) => e.isFile())
    .map((e) => join(e.parentPath, e.name).slice(join(dist).length + 1).replaceAll("\\", "/"));
  files.sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
  const u32 = (n: number) => { const b = Buffer.alloc(4); b.writeUInt32LE(n); return b; };
  const parts: Buffer[] = [Buffer.from("OAMODS01"), u32(files.length)];
  for (const name of files) {
    const bytes = readFileSync(join(dist, name));
    parts.push(u32(Buffer.byteLength(name)), u32(bytes.length), Buffer.from(name), bytes);
  }
  return Buffer.concat(parts);
}

/** The mod section's bytes inside `dll` (a view, not a copy), or null for a payload built before there was one. */
export function modSection(dll: Buffer): Buffer | null {
  const pe = dll.readUInt32LE(0x3c);
  if (dll.toString("latin1", pe, pe + 4) !== "PE\0\0") throw new Error("not a Windows library");
  const table = pe + 24 + dll.readUInt16LE(pe + 20);
  for (let i = 0; i < dll.readUInt16LE(pe + 6); i++) {
    const at = table + i * 40;
    if (dll.toString("latin1", at, at + 8).replace(/\0+$/, "") !== SECTION) continue;
    const from = dll.readUInt32LE(at + 20);
    const section = dll.subarray(from, from + Math.min(dll.readUInt32LE(at + 8), dll.readUInt32LE(at + 16)));
    if (section.toString("latin1", 0, 8) !== "OAMODS01") throw new Error(`${SECTION} does not start with a mod pack`);
    return section;
  }
  return null;
}

/** `dll` carrying `pack` instead of its own mods, or why it cannot. */
export function withMods(dll: Buffer, pack: Buffer): Buffer | string {
  const out = Buffer.from(dll);
  const section = modSection(out);
  if (!section) return "the released payload was built before mods had their own section";
  if (pack.length > section.length) return `the mods grew past the ${section.length} bytes the released payload has for them`;
  section.fill(0);
  pack.copy(section);
  return out;
}

/** Throws unless `dll` carries exactly the mods in this checkout. */
export function requireMods(dllPath: string, root: string): void {
  const pack = packMods(join(root, PAYLOAD_MODS));
  const section = existsSync(dllPath) ? modSection(readFileSync(dllPath)) : null;
  if (!section?.subarray(0, pack.length).equals(pack)) throw new Error(`${dllPath} does not carry this checkout's built-in mods`);
}
