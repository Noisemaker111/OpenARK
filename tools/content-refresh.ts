#!/usr/bin/env bun
// `bun tools/content-refresh.ts <server> <file list> [<mod id>...]`: brings a folder runner-content.sh made up to another list
// of files. What is there and right by Steam's own checksums stays, and so does a mod nobody changed since it was unpacked.
// The rest is fetched beside the folder, checked there and only then moved in, so a fetch that is cut off or finds the disk
// full leaves a folder that works; the next one goes on where it stopped.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statfsSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

export type SteamFile = { name: string; size: number; sha1: string };
const MODS = "ShooterGame/Content/Mods";
const FOLDER = 0x40;

/** The files of a depot, from what `DepotDownloader -manifest-only` writes: size, chunks, SHA-1, flags in hex, name. */
export function filesOf(manifest: string): SteamFile[] {
  return manifest.split(/\r?\n/).flatMap((line) => {
    const m = /^\s*(\d+)\s+\d+\s+([0-9a-f]{40})\s+([0-9a-f]+)\s(.+)$/.exec(line);
    return m && !(parseInt(m[3]!, 16) & FOLDER) ? [{ size: Number(m[1]), sha1: m[2]!, name: m[4]!.replaceAll("\\", "/") }] : [];
  });
}

/** Whether a file list (DepotDownloader's `-filelist`: names, and `regex:` lines) asks for a file. */
export function asksFor(list: string): (name: string) => boolean {
  const lines = list.split(/\r?\n/).filter(Boolean);
  const names = new Set(lines.filter((l) => !l.startsWith("regex:")).map((l) => l.replaceAll("\\", "/")));
  const patterns = lines.filter((l) => l.startsWith("regex:")).map((l) => new RegExp(l.slice("regex:".length)));
  return (name) => names.has(name) || patterns.some((p) => p.test(name));
}

const isRight = (dir: string, f: SteamFile): boolean => {
  const at = statSync(join(dir, f.name), { throwIfNoEntry: false });
  if (!at || at.size !== f.size) return false;
  return f.size === 0 || createHash("sha1").update(readFileSync(join(dir, f.name))).digest("hex") === f.sha1;
};
export const wrongIn = (dir: string, files: SteamFile[]): SteamFile[] => files.filter((f) => !isRight(dir, f));

/** `<id>.mod` is written last, so it says that the mod is whole and since when. */
export function modIsCurrent(server: string, id: string, changed: number): boolean {
  const made = statSync(join(server, MODS, `${id}.mod`), { throwIfNoEntry: false });
  return made !== undefined && existsSync(join(server, MODS, id)) && made.mtimeMs / 1000 > changed;
}

type Mod = { id: string; changed: number; size: number };
async function modsNow(ids: string[]): Promise<Mod[]> {
  if (!ids.length) return [];
  const body = new URLSearchParams({ itemcount: String(ids.length) });
  ids.forEach((id, i) => body.set(`publishedfileids[${i}]`, id));
  const said = await fetch("https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/", { method: "POST", body, signal: AbortSignal.timeout(20_000) });
  if (!said.ok) throw new Error(`Steam did not say when the mods last changed (${said.status})`);
  const { response } = (await said.json()) as { response: { publishedfiledetails: { publishedfileid: string; time_updated?: number; file_size?: number | string }[] } };
  return ids.map((id) => {
    const mod = response.publishedfiledetails.find((d) => d.publishedfileid === id);
    if (!mod?.time_updated) throw new Error(`Steam knows no mod ${id}`);
    return { id, changed: mod.time_updated, size: Number(mod.file_size ?? 0) };
  });
}

function steam(...args: string[]): void {
  const home = process.env.ARK_DOWNLOADER ?? "/opt/depotdownloader";
  for (let left = 3; ; left--) {
    const r = Bun.spawnSync([join(home, "DepotDownloader"), ...args], { cwd: home, stdout: "pipe", stderr: "pipe" });
    if (r.exitCode === 0) return;
    if (left === 1) throw new Error(`Steam's list of files did not come: ${`${r.stdout}${r.stderr}`.trim().split("\n").slice(-3).join("\n")}`);
  }
}

function sizeUnder(dir: string): number {
  if (!existsSync(dir)) return 0;
  return readdirSync(dir, { recursive: true, withFileTypes: true }).reduce((n, e) => n + (e.isFile() ? statSync(join(e.parentPath, e.name)).blocks * 512 : 0), 0);
}

async function refresh(folder: string, listFile: string, ids: string[]): Promise<void> {
  // Beside the real folder, which a box may keep on another disk: moving in must be a rename.
  const server = realpathSync(folder);
  const more = `${server}.more`;
  const t0 = performance.now();
  const notes = mkdtempSync(join(tmpdir(), "ark-files-"));
  try {
    steam("-app", "376030", "-os", process.env.ARK_OS ?? "linux", "-dir", notes, "-manifest-only");
    const asked = asksFor(readFileSync(listFile, "utf8"));
    const listed = readdirSync(notes).filter((f) => f.startsWith("manifest_")).flatMap((f) => filesOf(readFileSync(join(notes, f), "utf8"))).filter((f) => asked(f.name));
    if (!listed.length) throw new Error(`Steam has none of the files ${listFile} asks for`);
    const files = wrongIn(server, listed);
    const mods = (await modsNow(ids)).filter((m) => !modIsCurrent(server, m.id, m.changed));
    console.log(`${listed.length - files.length} of ${listed.length} files and ${ids.length - mods.length} of ${ids.length} mods here are right (${((performance.now() - t0) / 1000).toFixed(1)} s)`);
    if (files.length || mods.length) {
      // A mod is there twice for a moment, packed and unpacked, and unpacks to several times its size.
      const need = files.reduce((n, f) => n + Math.ceil(f.size / 4096) * 4096, 0) + mods.reduce((n, m) => n + m.size * 5, 0);
      const disk = statfsSync(server);
      const free = disk.bavail * disk.bsize + sizeUnder(more) + sizeUnder(`${more}.part`);
      const mb = (n: number) => `${Math.ceil(n / 1e6)} MB`;
      if (need > free) throw new Error(`no room: ${files.length} files and ${mods.length} mods need ${mb(need)} and ${mb(free)} are free. What was here is untouched`);
      console.log(`fetching ${files.length} files and ${mods.length} mods, ${mb(need)} at most`);
      const list = join(notes, "files");
      // With no list at all it would fetch the whole server.
      writeFileSync(list, files.length ? files.map((f) => f.name).join("\n") : "none of them");
      // One finished but never moved in was for another list.
      rmSync(more, { recursive: true, force: true });
      const r = Bun.spawnSync(["bash", join(import.meta.dir, "runner-content.sh")], {
        env: { ...process.env, ARK_REFRESH: "", ARK_SERVER_DIR: more, ARK_FILES: list, ARK_MODS: mods.map((m) => m.id).join(" ") || " " }, stdout: "inherit", stderr: "inherit",
      });
      if (r.exitCode !== 0) throw new Error("the fetch did not finish. What was here is untouched, and the next try goes on from there");
      const bad = wrongIn(more, files);
      if (bad.length) {
        rmSync(more, { recursive: true, force: true });
        throw new Error(`${bad.length} fetched files are not what Steam lists, such as ${bad[0]!.name}. What was here is untouched`);
      }
      for (const f of files) {
        mkdirSync(dirname(join(server, f.name)), { recursive: true });
        renameSync(join(more, f.name), join(server, f.name));
      }
      for (const { id } of mods) {
        const old = join(more, `old-${id}`);
        mkdirSync(join(server, MODS), { recursive: true });
        // Until the new `.mod` is in place the mod counts as not here.
        rmSync(join(server, MODS, `${id}.mod`), { force: true });
        if (existsSync(join(server, MODS, id))) renameSync(join(server, MODS, id), old);
        renameSync(join(more, MODS, id), join(server, MODS, id));
        renameSync(join(more, MODS, `${id}.mod`), join(server, MODS, `${id}.mod`));
      }
      rmSync(more, { recursive: true, force: true });
    }
    console.log(`${folder} holds what is asked for (${((performance.now() - t0) / 1000).toFixed(1)} s)`);
  } finally {
    rmSync(notes, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const [server, list, ...mods] = process.argv.slice(2);
  if (!server || !list) throw new Error("usage: bun tools/content-refresh.ts <server> <file list> [<mod id>...]");
  await refresh(resolve(server), list, mods).catch((e: Error) => {
    console.error(e.message);
    process.exit(1);
  });
}
