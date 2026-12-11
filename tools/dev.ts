#!/usr/bin/env bun
// dev.ts — thin shim: canonical implementation lives in asa-render/tools/dev.ts
// (shared renderer/tooling home). Sibling layout: <Projects>/{ark-render,asa-render}
// or <worktree>/{ark-render,asa-render}. Usage identical:
//   bun tools/dev.ts ctx|sym|files|art|verify ...
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const canonical = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../asa-render/tools/dev.ts");
if (!existsSync(canonical)) {
  console.log(`canonical dev.ts not found at ${canonical} (expected sibling asa-render checkout)`);
  process.exit(2);
}
const mod = (await import(pathToFileURL(canonical).href)) as { main: (argv: string[]) => Promise<number> };
process.exit(await mod.main(process.argv.slice(2)));
