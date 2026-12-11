#!/usr/bin/env bun
// openark.ts — thin shim: canonical OpenARK CLI lives in asa-render/tools/openark.ts
// (shared renderer/tooling home). Sibling layout: <Projects>/{ark-render,asa-render}
// or <worktree>/{ark-render,asa-render}. Usage identical: `openark <command> ...`
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const canonical = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../asa-render/tools/openark.ts");
if (!existsSync(canonical)) {
  console.log(`canonical openark.ts not found at ${canonical} (expected sibling asa-render checkout)`);
  process.exit(2);
}
const mod = (await import(pathToFileURL(canonical).href)) as { main: (argv: string[]) => Promise<number> };
process.exit(await mod.main(process.argv.slice(2)));
