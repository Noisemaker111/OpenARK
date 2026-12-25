// A rig slot is a thin overlay of the player's Tiny folder: game content is hardlinked (same volume) or junctioned
// (other volume), only small mutable files are real copies, and `assertThinSlot` fails a slot that holds more.
//
// Safety: hardlinks and junctions share the player's bytes. Every OpenARK writer replaces content by rename, nothing
// here ever removes through a junction (`removeTree`), and `.exe`/`.dll`/`.ini`/`.json` are always real copies.
import {
  copyFileSync, existsSync, linkSync, lstatSync, mkdirSync, readFileSync, readdirSync, rmdirSync, statSync,
  symlinkSync, unlinkSync, utimesSync, type Stats,
} from "node:fs";
import { dirname, extname, join, relative, resolve, sep } from "node:path";

const GiB = 1024 ** 3;
const MiB = 1024 ** 2;
/** Real (unshared) bytes one slot may hold. A thin slot is a few hundred MiB; a content copy is tens of GiB. */
export const SLOT_MAX_REAL_BYTES = 2 * GiB;
/** The rigs' shared stream cache is refilled on demand; past this it is dropped at the next idle prepare. */
export const STREAM_CACHE_MAX_BYTES = 8 * GiB;
const STALE_MS = 24 * 3600_000;

const SKIP_DIRS = new Set(["logs", "savedarkslocal", "ark-stream-cache", "crashes", "webcache", "screenshots"]);
const SKIP_FILES = /^(ark-render\.log|ark-render-diag\.jsonl|crash-breadcrumb\.txt|swap-now\.txt|ark-join-now\.txt|run-v.*\.dll)$|\.(dmp|mdmp|crashstack|dev-tmp|stage-tmp|bak)$/i;
/** Cooked assets and symbols: only ever read by the game, whatever their size. */
const ASSET = /\.(uasset|umap|uexp|ubulk|uptnl|upk|pak|ucas|utoc|sig|tfc|z|bk2|mp4|ogg|wem|pdb)$/i;
/** Files the rig or the game rewrites in place: a shared link would write into the player's install. */
const MUTABLE = /\.(exe|dll|ini|json|log|txt|cmd|ark|arkprofile|arktribe|mod|info|db)$/i;
/** Directories whose children are read-only game content (junction targets when links cannot cross volumes). */
const CONTENT_ROOTS = new Set(["shootergame/content", "shootergame/content/mods", "shootergame/seekfreecontent", "engine/content", "engine/seekfreecontent"]);

export const isShared = (name: string, size: number) => ASSET.test(name) || (size >= 16 * MiB && !MUTABLE.test(name) && !/^ark_symbols/i.test(name));

const lst = (p: string): Stats | null => {
  try {
    return lstatSync(p);
  } catch {
    return null;
  }
};

/** Delete a file or tree without ever following a junction or symlink. */
export function removeTree(path: string): void {
  const st = lst(path);
  if (!st) return;
  if (st.isDirectory()) {
    for (const n of readdirSync(path)) removeTree(join(path, n));
    rmdirSync(path);
  } else if (st.isSymbolicLink()) {
    try {
      unlinkSync(path);
    } catch {
      rmdirSync(path); // a Windows junction
    }
  } else unlinkSync(path);
}

/** Payload versions the loader can still pick, from a Win64 folder's ark-payload/state.json (else the newest). */
function livePayloads(dir: string, names: string[]): Set<number> {
  try {
    const s = JSON.parse(readFileSync(join(dir, "state.json"), "utf8")) as { active_version?: number; highest_version?: number };
    const live = [s.active_version, s.highest_version].filter((v): v is number => typeof v === "number");
    if (live.length) return new Set(live);
  } catch {}
  const all = names.flatMap((n) => payloadVersion(n) ?? []);
  return new Set(all.length ? [Math.max(...all)] : []);
}
const payloadVersion = (name: string): number | null => {
  const m = /^payload-v(\d+)\./.exec(name);
  return m ? Number(m[1]) : null;
};

class LinksRefused extends Error {}

export interface OverlayStats { linked: number; junctioned: number; copied: number; reclaimed: number }

/**
 * Make `dst` mirror `src` without duplicating content. Idempotent, and converts a slot that holds full copies:
 * a real copy no newer than the source becomes a link again. Small mutable files are copied only when missing
 * (or `refresh`), so a staged loader, payload, receipt or Goldberg DLL survives.
 */
export function syncOverlay(src: string, dst: string, opts: { refresh?: boolean; hardlinks?: boolean } = {}): OverlayStats {
  const from = resolve(src), to = resolve(dst);
  const lower = (p: string) => p.toLowerCase() + sep;
  if (lower(from).startsWith(lower(to)) || lower(to).startsWith(lower(from))) throw new Error(`refusing to overlay ${from} onto ${to}: one is inside the other`);
  mkdirSync(to, { recursive: true });
  let hardlinks = opts.hardlinks ?? statSync(from).dev === statSync(to).dev;
  const out: OverlayStats = { linked: 0, junctioned: 0, copied: 0, reclaimed: 0 };

  const walk = (rel: string) => {
    const sdir = join(from, rel), ddir = join(to, rel);
    const entries = readdirSync(sdir, { withFileTypes: true });
    const payloads = rel.toLowerCase().endsWith("ark-payload") ? livePayloads(sdir, entries.map((e) => e.name)) : null;
    for (const e of entries) {
      const name = e.name;
      const childRel = rel ? `${rel}/${name}` : name;
      const s = join(sdir, name), d = join(ddir, name);
      const info = statSync(s, { throwIfNoEntry: false });
      if (!info) continue;
      if (info.isDirectory()) {
        if (SKIP_DIRS.has(name.toLowerCase())) continue;
        const junction = !hardlinks && CONTENT_ROOTS.has(rel.toLowerCase()) && !CONTENT_ROOTS.has(childRel.toLowerCase());
        const have = lst(d);
        // A link left by another mode or source goes first: writing "into" it would write into the source.
        if (have?.isSymbolicLink()) removeTree(d);
        if (junction) {
          if (have?.isDirectory()) removeTree(d);
          symlinkSync(s, d, "junction");
          out.junctioned++;
          continue;
        }
        mkdirSync(d, { recursive: true });
        walk(childRel);
        continue;
      }
      if (SKIP_FILES.test(name)) continue;
      const v = payloads ? payloadVersion(name) : null;
      if (v !== null && !payloads!.has(v)) continue;
      const have = lst(d);
      if (hardlinks && isShared(name, info.size)) {
        if (have) {
          if (have.ino === info.ino && have.dev === info.dev) continue;
          if (!opts.refresh && have.mtimeMs > info.mtimeMs + 2000) continue; // the rig's own newer file
          if (have.nlink === 1) out.reclaimed += have.size;
          removeTree(d);
        }
        try {
          linkSync(s, d);
        } catch (e) {
          if (!["EPERM", "EACCES", "EXDEV", "ENOTSUP"].includes((e as { code?: string }).code ?? "")) throw e;
          throw new LinksRefused();
        }
        out.linked++;
      } else if (!have || opts.refresh) {
        if (have) removeTree(d);
        copyFileSync(s, d);
        utimesSync(d, info.atime, info.mtime);
        out.copied++;
      }
    }
  };
  try {
    walk("");
  } catch (e) {
    if (!(e instanceof LinksRefused)) throw e;
    hardlinks = false; // this volume or ACL takes no hardlinks: junction the content instead
    walk("");
  }
  return out;
}

export interface Usage { bytes: number; files: { path: string; bytes: number }[] }

/** Bytes that exist only under `dir`: junctions are not followed and hardlinked files cost nothing here. */
export function realUsage(dir: string): Usage {
  const files: Usage["files"] = [];
  let bytes = 0;
  const walk = (p: string) => {
    const st = lst(p);
    if (!st || st.isSymbolicLink()) return;
    if (st.isDirectory()) {
      for (const n of readdirSync(p)) walk(join(p, n));
    } else if (st.nlink <= 1) {
      bytes += st.size;
      files.push({ path: p, bytes: st.size });
    }
  };
  walk(dir);
  return { bytes, files };
}

const gib = (n: number) => `${(n / GiB).toFixed(2)} GiB`;

/**
 * Throws, naming the largest offenders, when a slot really holds more than a thin overlay. With `overlay`, what the
 * slot's own ARK unpacked from the stream into its content folders (the materializer: absent from the player's folder,
 * or newer than theirs, as in `syncOverlay`) is not a copy of their content and does not count: a play session writes
 * over ten GiB of it, and refusing it cost a `--refresh` and a cold join every time.
 */
export function assertThinSlot(slotHome: string, limit: number = SLOT_MAX_REAL_BYTES, overlay?: { dir: string; src: string }): number {
  const unpacked = (path: string): boolean => {
    if (!overlay) return false;
    const rel = relative(overlay.dir, path).replaceAll("\\", "/");
    if (!/^(shootergame|engine)\/(content|seekfreecontent)\//i.test(rel)) return false;
    const theirs = statSync(join(overlay.src, rel), { throwIfNoEntry: false });
    return !theirs || statSync(path).mtimeMs > theirs.mtimeMs + 2000;
  };
  const files = realUsage(slotHome).files.filter((f) => !unpacked(f.path));
  const bytes = files.reduce((sum, f) => sum + f.bytes, 0);
  if (bytes <= limit) return bytes;
  const top = files.sort((a, b) => b.bytes - a.bytes).slice(0, 8).map((f) => `  ${gib(f.bytes)}  ${f.path}`);
  throw new Error(
    `rig slot ${slotHome} is not thin: ${gib(bytes)} of real files (limit ${gib(limit)}); game content must be linked, not copied. rig.ts prepare --refresh rebuilds the content. Largest:\n${top.join("\n")}`,
  );
}

function pruneOlder(dir: string, cutoffMs: number, match: (name: string) => boolean = () => true): void {
  const st = lst(dir);
  if (!st?.isDirectory()) return;
  for (const n of readdirSync(dir)) {
    const p = join(dir, n);
    const c = lst(p);
    if (!c) continue;
    if (c.isDirectory()) pruneOlder(p, cutoffMs, match);
    else if (match(n) && c.mtimeMs < cutoffMs) removeTree(p);
  }
}

/** Day-old crash dumps, logs, local world saves and superseded payloads of a slot whose ARK is closed. */
export function pruneSlot(arkDir: string, appData: string, now: number = Date.now()): void {
  const cutoff = now - STALE_MS;
  const saved = join(arkDir, "ShooterGame", "Saved");
  for (const d of ["Logs", "Crashes", "SavedArksLocal"]) pruneOlder(join(saved, d), cutoff);
  pruneOlder(appData, cutoff, (n) => /\.(log|dmp|mdmp)$/i.test(n));
  const win64 = join(arkDir, "ShooterGame", "Binaries", "Win64");
  for (const n of ["ark-render.log", "ark-render-diag.jsonl"]) {
    const p = join(win64, n);
    const st = lst(p);
    if (st && (st.mtimeMs < cutoff || st.size > 64 * MiB)) removeTree(p);
  }
  const pdir = join(win64, "ark-payload");
  if (existsSync(pdir)) {
    const names = readdirSync(pdir);
    const live = livePayloads(pdir, names);
    const newest = Math.max(...live);
    for (const n of names) {
      const v = payloadVersion(n);
      if (v !== null && v < newest && !live.has(v)) removeTree(join(pdir, n));
    }
  }
}

/** Rig-home leftovers: the pre-slot full game copy, old testmap lease files, and an oversized stream cache. */
export function pruneRigHome(home: string, now: number = Date.now(), cacheMax: number = STREAM_CACHE_MAX_BYTES): void {
  for (const legacy of [join(home, "ARK (Stream)")]) removeTree(legacy);
  pruneOlder(join(home, "testmaps"), now - 7 * STALE_MS, (n) => n.endsWith(".json"));
  const cache = join(home, "stream-cache");
  if (existsSync(cache) && realUsage(cache).bytes > cacheMax) removeTree(cache);
}
