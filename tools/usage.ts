#!/usr/bin/env bun
// usage.ts — thin shim: canonical analyzer lives in asa-render/tools/usage.ts
// (registered as `openark usage`). Usage identical: `openark usage [--since …] [--all] [--top N] [--json]`
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const canonical = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../asa-render/tools/usage.ts");
if (!existsSync(canonical)) {
  console.log(`canonical usage.ts not found at ${canonical} (expected sibling asa-render checkout)`);
  process.exit(2);
}
const mod = (await import(pathToFileURL(canonical).href)) as { main: (argv: string[]) => Promise<number> };
process.exit(await mod.main(process.argv.slice(2)));
