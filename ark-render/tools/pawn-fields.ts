// Finds `AShooterCharacter_*` field reads on a value that came from `pawn_of(...)` or a
// raw `AController_Pawn`/`f.pawn` read.
//
// `AController::Pawn` is the DINO while the player rides (riding possesses the dino), so a
// survivor-only field read through it reads dino memory as a pointer. Mounting a Bronto
// crashed the client in `agent::ui::map_open` this way (Dec 13 2026: `pawn + CurrentWeapon`
// held two ints, 0x100000001); the same shape in `bench::combat` (raw `f.pawn` reads of
// CurrentWeapon) was fixed the same day. Use `ue::player_character(pc)` for survivor fields.
//
// Stage 61.1 (Block 1, `ark_modkit::survivor`): survivor fields take the
// `Survivor` handle that `ue::player_character` mints, so the wrong read is
// unrepresentable in typed code. This scan stays as the blocker for the
// untyped shapes it can still see: bindings named like a pawn (`pawn`,
// `pawn_ptr`, `local_pawn`, `*pawn*`/`LOCAL_PAWN`, `f.pawn`) and the tick
// shape `let pawn = rd(pc, AController_Pawn)` feeding `sample(pawn)`-style
// reads in another function (a `fn sample(v)` whose body reads an
// `AShooterCharacter_*` field on its parameter is flagged when a caller in
// this file passes it a pawn-bound value).
//
//   bun tools/pawn-fields.ts        prints findings, exit 1 when any
import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";

export const SRC = join(import.meta.dir, "..", "crates", "ark-render", "src");

export type Finding = { path: string; line: number; text: string };

const FN_START = /^\s*(pub(\([^)]*\))?\s+)?(const\s+)?(unsafe\s+)?(extern\s+"[^"]*"\s+)?fn\s+\w+/;
const PAWN_BIND = /\blet\s+(?:mut\s+)?(\w+)\s*(?::[^=]+)?=\s*[^;]*(?:\bpawn_of\s*\(|\bAController_Pawn\b|\.add\(\s*f\.pawn\s*\))/;
const SURVIVOR_FIELD = /\bAShooterCharacter_\w+/;
// A name that says "pawn" (pawn, pawn_ptr, local_pawn, LOCAL_PAWN, ...) must
// never carry a survivor-field read: the Dec 13 shapes all did. Survivor
// values are named `survivor`/`ch` and come from `player_character`.
const PAWN_NAME = /pawn/i;

/** Did any `let <..pawn..> = ...player_character...|...survivor...` run since the last fn start? */
function pawnReboundToSurvivor(lines: string[], upto: number): boolean {
  for (let j = upto; j >= 0; j--) {
    if (FN_START.test(lines[j])) break;
    if (/\blet\s+(?:mut\s+)?\w*pawn\w*\s*(?::[^=]+)?=/.test(lines[j])) {
      return /(?:player_character|\bsurvivor\b)/i.test(lines[j]);
    }
  }
  return false;
}

// Cross-function shape: `fn sample(pawn: usize)` reads a survivor field on
// its parameter while a caller passes a pawn-bound value. Track, per file,
// parameters of functions that read a survivor field on them.
const FN_SIG = /fn\s+(\w+)\s*\(([^)]*)\)/;
const PARAM_NAME = /(?:mut\s+)?(\w+)\s*:/;

/** Findings in one file: survivor fields read through a pawn_of binding, or pawn_of(...) inline. */
export function scanText(path: string, text: string): Finding[] {
  const out: Finding[] = [];
  let bound: string[] = [];
  const rawLines = text.split(/\r?\n/);
  const lines = rawLines.map((raw) => raw.replace(/\/\/.*$/, ""));
  // Pass 1: functions that read a survivor field on a parameter.
  const survivorParamFns = new Map<string, string[]>();
  lines.forEach((line) => {
    const sig = FN_SIG.exec(line);
    if (!sig) return;
    const params = [...sig[2].matchAll(new RegExp(PARAM_NAME, "g"))].map((m) => m[1]).filter((p) => p !== "self" && p !== "_");
    if (params.length) survivorParamFns.set(sig[1], params);
  });
  const survivorReaders = new Set<string>();
  let currentFn = "";
  lines.forEach((line) => {
    const sig = FN_SIG.exec(line);
    if (sig) currentFn = sig[1];
    if (!SURVIVOR_FIELD.test(line)) return;
    const params = survivorParamFns.get(currentFn);
    if (params?.some((p) => new RegExp(`\\b${p}\\b`).test(line))) survivorReaders.add(currentFn);
  });
  lines.forEach((line, i) => {
    if (FN_START.test(line)) bound = [];
    const bind = PAWN_BIND.exec(line);
    if (SURVIVOR_FIELD.test(line)) {
      const viaBinding = bound.some((name) => new RegExp(`\\b${name}\\b`).test(line));
      // A pawn-named value used as the base: `rd(pawn, AShooterCharacter_*)`,
      // `pawn.add(AShooterCharacter_*)`. Exception: the name was rebound this
      // fn from the survivor (`let pawn = player_character(...)` ends the
      // pawn meaning, exactly like the binding pass above) — name it
      // `survivor` anyway; the scan cannot prove the rebind is safe.
      const reboundToSurvivor = pawnReboundToSurvivor(lines, i);
      const viaPawnName = PAWN_NAME.test(line) && !reboundToSurvivor;
      if (viaBinding || viaPawnName || /\bpawn_of\s*\(/.test(line)) {
        out.push({ path, line: i + 1, text: rawLines[i].trim() });
      }
    }
    // Cross-function: passing a pawn-bound value to a survivor-field reader.
    for (const fn of survivorReaders) {
      const call = new RegExp(`\\b${fn}\\s*\\(([^)]*)\\)`).exec(line);
      if (call && bound.some((name) => new RegExp(`\\b${name}\\b`).test(call[1]))) {
        out.push({ path, line: i + 1, text: rawLines[i].trim() });
      }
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
