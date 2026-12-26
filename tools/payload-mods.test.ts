import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { modSection, packMods, PAYLOAD_MODS, withMods } from "./payload-mods.ts";
import { payloadCode, under } from "./ship-inputs.ts";

const root = resolve(import.meta.dir, "..");

/** A minimal library: one code section, then (maybe) the mod section, then a trailing one. */
function library(mods: Buffer | null): Buffer {
  const sections: [string, Buffer][] = [[".text", Buffer.alloc(512, 0xcc)], ...(mods ? [[".oamods", mods] as [string, Buffer]] : []), [".reloc", Buffer.alloc(512, 0xaa)]];
  const head = Buffer.alloc(1024);
  head.writeUInt32LE(0x80, 0x3c);
  head.write("PE\0\0", 0x80, "latin1");
  head.writeUInt16LE(sections.length, 0x86);
  head.writeUInt16LE(240, 0x94);
  let from = head.length;
  sections.forEach(([name, data], i) => {
    const at = 0x80 + 24 + 240 + i * 40;
    head.write(name, at, "latin1");
    head.writeUInt32LE(data.length, at + 8);
    head.writeUInt32LE(data.length, at + 16);
    head.writeUInt32LE(from, at + 20);
    from += data.length;
  });
  return Buffer.concat([head, ...sections.map(([, d]) => d)]);
}

test("a changed mod replaces only the mod section, and shrinking leaves nothing of the old one", () => {
  const dir = mkdtempSync(join(tmpdir(), "openark-mods-"));
  try {
    mkdirSync(join(dir, "9"));
    writeFileSync(join(dir, "9.mod"), "m");
    writeFileSync(join(dir, "9", "T.uasset"), "a long first picture");
    const old = packMods(dir);
    const dll = library(Buffer.concat([old, Buffer.alloc(1024 - old.length)]));
    writeFileSync(join(dir, "9", "T.uasset"), "new");
    const next = packMods(dir);
    const out = withMods(dll, next) as Buffer;
    expect(modSection(out)!.equals(Buffer.concat([next, Buffer.alloc(1024 - next.length)]))).toBe(true);
    const at = dll.indexOf(old);
    expect(out.subarray(0, at).equals(dll.subarray(0, at))).toBe(true);
    expect(out.subarray(at + 1024).equals(dll.subarray(at + 1024))).toBe(true);
    expect(modSection(dll)!.subarray(0, old.length).equals(old)).toBe(true); // the input is not edited
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a payload with no section, or too little room, says so and gets compiled", () => {
  const pack = packMods(join(root, PAYLOAD_MODS));
  expect(withMods(library(null), pack)).toContain("built before");
  expect(withMods(library(Buffer.concat([Buffer.from("OAMODS01"), Buffer.alloc(504)])), pack)).toContain("grew past");
});

test("a mod file is not payload code", () => {
  expect(payloadCode(root).some((p) => under(`${PAYLOAD_MODS}/999000095.mod`, p))).toBe(false);
});
