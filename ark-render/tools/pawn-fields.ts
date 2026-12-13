// Finds `AShooterCharacter_*` field reads on a value that came from `pawn_of(...)` or a
// raw `AController_Pawn`/`f.pawn` read.
//
// `AController::Pawn` is the DINO while the player rides (riding possesses the dino), so a
// survivor-only field read through it reads dino memory as a pointer. Mounting a Bronto
// crashed the client in `agent::ui::map_open` this way (Dec 13 2026: `pawn + CurrentWeapon`
// held two ints, 0x100000001); the same shape in `bench::combat` (raw `f.pawn` reads of
// CurrentWeapon) was fixed the same day. Use `ue::player_character(pc)` for survivor fields.
//
//   bun tools/pawn-fields.ts        prints findings, exit 1 when any
import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";

export const SRC = join(import.meta.dir, "..", "crates", "ark-render", "src");

export type Finding = { path: string; line: number; text: string };

const FN_START = /^\s*(pub(\([^)]*\))?\s+)?(const\s+)?(unsafe\s+)?(extern\s+"[^"]*"\s+)?fn\s+\w+/;
const PAWN_BIND = /\blet\s+(?:mut\s+)?(\w+)\s*(?::[^=]+)?=\s*[^;]*(?:\bpawn_of\s*\(|\bAController_Pawn\b|\.add\(\s*f\.pawn\s*\))/;
const SURVIVOR_FIELD = /\bAShooterCharacter_\w+/;

/** Findings in one file: survivor fields read through a pawn_of binding, or pawn_of(...) inline. */
export function scanText(path: string, text: string): Finding[] {
  const out: Finding[] = [];
  let bound: string[] = [];
  text.split(/\r?\n/).forEach((raw, i) => {
    const line = raw.replace(/\/\/.*$/, "");
    if (FN_START.test(line)) bound = [];
    const bind = PAWN_BIND.exec(line);
    if (SURVIVOR_FIELD.test(line)) {
      const viaBinding = bound.some((name) => new RegExp(`\\b${name}\\b`).test(line));
      if (viaBinding || /\bpawn_of\s*\(/.test(line)) out.push({ path, line: i + 1, text: raw.trim() });
    }
    if (bind) bound.push(bind[1]);
    else {
      // A re-binding of the same name to something else ends its pawn meaning.
      const rebind = /\blet\s+(?:mut\s+)?(\w+)\b/.exec(line);
      if (rebind) bound = bound.filter((n) => n !== rebind[1]);
    }
  });
  return out;
}

function rsFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = join(dir, e.name);
    return e.isDirectory() ? rsFiles(p) : e.name.endsWith(".rs") ? [p] : [];
  });
}

/** Every finding in the payload source. */
export function scanPayload(src = SRC): Finding[] {
  return rsFiles(src).flatMap((p) => scanText(relative(src, p).replace(/\\/g, "/"), readFileSync(p, "utf8")));
}

if (import.meta.main) {
  const found = scanPayload();
  for (const f of found) console.log(`${f.path}:${f.line}: survivor field read through pawn_of (the dino while riding); use ue::player_character: ${f.text}`);
  console.log(`${found.length} pawn_of survivor-field reads`);
  process.exit(found.length ? 1 : 0);
}
