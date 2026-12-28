#!/usr/bin/env bun
// Writes blood-ark-server/native_defaults.blood: what the constructors of ARK's own C++ classes start each setting at, for
// every actor, component and item class, and which class each comes from.
//   bun tools/gen-native-defaults.ts
// The values were read by following the constructors (openark-mod-check/game_defaults.txt, docs/mod-check.md); the parents
// are the program's own (ark-server-list/classes.tsv).
import { readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const repo = resolve(import.meta.dir, "..");
const bases = new Map(readFileSync(join(repo, "ark-server-list/classes.tsv"), "utf8").split("\n").filter(Boolean).map((l) => l.split("\t") as [string, string]));
// The defaults name a class as a cooked file does, without its letter.
const plain = new Map<string, string>();
for (const [own, base] of bases) for (const c of [own, base]) if (/^[AU][A-Z]/.test(c)) plain.set(c.slice(1), c);
const roots = ["AActor", "UActorComponent", "UPrimalItem"];
const isOurs = (c: string | undefined): boolean => c !== undefined && (roots.includes(c) || isOurs(bases.get(c)));

const own = new Map<string, string[]>();
let at: string[] | undefined;
for (const line of readFileSync(join(repo, "openark-mod-check/game_defaults.txt"), "utf8").split("\n")) {
  if (line.startsWith("#")) continue;
  if (line.startsWith("class ")) { own.set(line.slice(6).trim(), (at = [])); continue; }
  if (line.trim() && at) at.push(line.trim());
}
const names = [...plain.keys()].filter((n) => isOurs(plain.get(n))).sort();
const out = [
  "/// What the constructors of ARK's own C++ classes start each setting at, and which class each comes from.",
  "/// Written by `bun tools/gen-native-defaults.ts` from what following those constructors gave: change that, not this.",
  "namespace blood_ark_server",
  "",
  "/// The parent of a native class, and the settings its own constructor sets, one `name[index] type value` a line.",
  "/// @derived ShooterGameServer.pdb each class's constructor; openark-mod-check/game_defaults.txt",
  "pub fn native_class(name: str) -> Option<(str, str)> {",
  "    match name {",
];
for (const n of names) {
  const base = bases.get(plain.get(n)!)?.slice(1) ?? "";
  const text = (own.get(n) ?? []).join("\n").replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\$/g, "\\$").replace(/\n/g, "\\n");
  out.push(`        "${n}" => .Some(("${isOurs(plain.get(n)!) && !roots.includes(plain.get(n)!) ? base : ""}", "${text}"))`);
}
out.push("        _ => .None", "    }", "}", "");
writeFileSync(join(repo, "blood-ark-server/native_defaults.blood"), out.join("\n"));
console.log(`${names.length} classes, ${names.filter((n) => own.has(n)).length} with settings of their own`);
