#!/usr/bin/env bun
// offsite-backup.ts — copy every live ARK world off the server host to a private
// Google Cloud Storage bucket, and bring one back.
//
//   bun tools/offsite-backup.ts install          (from the PC) put this file and its 3-hour timer on the host
//   bun tools/offsite-backup.ts run              (on the host, the timer runs this) one snapshot -> bucket
//   bun tools/offsite-backup.ts list             (on the host) snapshots in the bucket, newest first
//   bun tools/offsite-backup.ts restore [name]   (on the host) download a snapshot (default newest) into backups/
//
// Why: the host's two drives are one stripe with no mirror (Dec 13 2026), so one dead
// drive loses every world. The snapshot is the panel's own `ark backup offsite` archive
// (the panel alone owns where each map's live world lives), uploaded as-is, about 22 MB
// gzipped. Paths are relative to /srv/ark, so after `restore` the panel's own
// `ark restore-map <map> <name>` puts a map back.
//
// The bucket key on the host (/srv/ark/offsite-backup.env, owner ark, mode 600) may add and
// read objects but never delete or overwrite them, so nothing on the host can wipe the
// copies; the bucket's lifecycle rule deletes them after 14 days.
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

export const ARK_DIR = "/srv/ark";
/** A running map autosaves about every 30 minutes; older than this means the snapshot missed its world. */
export const MAX_SAVE_AGE_MS = 3 * 3600_000;
const PREFIX = "ark/";
const REMOTE_SCRIPT = "/usr/local/lib/ark-offsite/offsite-backup.ts";

// ---------- pure core (tested) ----------

export interface FileStat {
  rel: string;
  mtimeMs: number;
}

/** The backup file name the panel printed (`backed up to saves-...-offsite.tar.gz`), last one wins. */
export function backupNameFromArkOutput(out: string): string | undefined {
  const hits = [...out.matchAll(/backed up to (saves-[A-Za-z0-9._-]+\.tar\.gz)/g)];
  return hits.at(-1)?.[1];
}

/**
 * A map's world entry in a panel backup archive: where the panel put it (`SavedArks`
 * since Dec 5, or the per-map folder for an older-layout world). The panel chose which
 * file is live when it made the archive; this only finds it there.
 */
export function worldEntry(entries: string[], map: string): string | undefined {
  const clean = entries.map((e) => (e.startsWith("./") ? e.slice(2) : e));
  const shared = `server/ShooterGame/Saved/SavedArks/${map}.ark`;
  const own = `server/ShooterGame/Saved/${map}/${map}.ark`;
  return clean.includes(shared) ? shared : clean.includes(own) ? own : undefined;
}

/** Online maps whose newest save is older than MAX_SAVE_AGE_MS, or that have no save at all. */
export function staleMaps(
  maps: { map: string; online: boolean; save?: FileStat }[],
  nowMs: number,
): string[] {
  return maps.filter((m) => m.online && (!m.save || nowMs - m.save.mtimeMs > MAX_SAVE_AGE_MS)).map((m) => m.map);
}

// ---------- host side ----------

function sh(cmd: string, args: string[], opts: { input?: string; cwd?: string } = {}): string {
  const r = spawnSync(cmd, args, { encoding: "utf8", input: opts.input, cwd: opts.cwd, maxBuffer: 64 << 20 });
  if (r.status !== 0) throw new Error(`${cmd} ${args.join(" ")} failed (${r.status}): ${(r.stderr || r.stdout).trim().slice(0, 500)}`);
  return r.stdout;
}

function client() {
  const need = (k: string) => {
    const v = process.env[k];
    if (!v) throw new Error(`${k} is not set (the timer reads ${ARK_DIR}/offsite-backup.env)`);
    return v;
  };
  return new Bun.S3Client({
    bucket: need("OFFSITE_BUCKET"),
    endpoint: need("OFFSITE_ENDPOINT"),
    accessKeyId: need("OFFSITE_ACCESS_KEY_ID"),
    secretAccessKey: need("OFFSITE_SECRET_ACCESS_KEY"),
    region: "auto",
  });
}

interface ClusterMap {
  map: string;
  state?: string;
  enabled?: boolean;
}

function clusterMaps(): ClusterMap[] {
  const out = JSON.parse(sh(`${ARK_DIR}/bin/ark`, ["status", "--json"])) as { maps?: ClusterMap[] };
  return out.maps ?? [];
}

function mtime(rel: string): number | undefined {
  try {
    return statSync(path.join(ARK_DIR, rel)).mtimeMs;
  } catch {
    return undefined;
  }
}

async function run(): Promise<number> {
  const t0 = Date.now();
  const maps = clusterMaps();
  // The panel saves running maps, then archives every live world itself; we upload that file.
  const out = sh(`${ARK_DIR}/bin/ark`, ["backup", "offsite"]);
  const name = backupNameFromArkOutput(out);
  if (!name) throw new Error(`ark backup offsite did not name its archive: ${out.trim().slice(-500)}`);
  const archive = path.join(ARK_DIR, "backups", name);
  if (!existsSync(archive)) throw new Error(`ark backup offsite archive is missing: ${archive}`);
  const entries = sh("tar", ["-tzf", archive]).split("\n").filter(Boolean);
  const bytes = statSync(archive).size;

  const s3 = client();
  await s3.write(PREFIX + name, Bun.file(archive), { type: "application/gzip" });
  const remote = await s3.stat(PREFIX + name);
  if (remote.size !== bytes) throw new Error(`uploaded ${remote.size} bytes, archive is ${bytes}`);

  const picked = maps.map((m) => {
    const rel = worldEntry(entries, m.map);
    const at = rel ? mtime(rel) : undefined;
    return { map: m.map, online: m.state === "online", save: rel && at !== undefined ? { rel, mtimeMs: at } : undefined };
  });
  const worlds = picked.filter((m) => m.save).length;
  console.log(`offsite: ${name} ${(bytes / 1e6).toFixed(1)} MB, ${worlds} worlds, ${entries.length} files, uploaded in ${((Date.now() - t0) / 1000).toFixed(1)} s`);
  const stale = staleMaps(picked, Date.now());
  if (stale.length) {
    console.error(`offsite: STALE: online maps with no save newer than 3 h: ${stale.join(", ")} (uploaded anyway)`);
    return 1;
  }
  return 0;
}

async function listRemote(): Promise<{ key: string; size: number; when?: Date }[]> {
  const s3 = client();
  const out: { key: string; size: number; when?: Date }[] = [];
  let token: string | undefined;
  do {
    const page = await s3.list({ prefix: PREFIX, maxKeys: 1000, continuationToken: token });
    for (const o of page.contents ?? []) out.push({ key: o.key, size: o.size ?? 0, when: o.lastModified ? new Date(o.lastModified) : undefined });
    token = page.isTruncated ? page.nextContinuationToken : undefined;
  } while (token);
  return out.sort((a, b) => (a.key < b.key ? 1 : -1));
}

async function list(): Promise<number> {
  const all = await listRemote();
  for (const o of all) console.log(`${o.key.slice(PREFIX.length)}  ${(o.size / 1e6).toFixed(1)} MB`);
  console.log(`${all.length} snapshots, ${(all.reduce((s, o) => s + o.size, 0) / 1e9).toFixed(2)} GB`);
  return 0;
}

async function restore(which?: string): Promise<number> {
  const all = await listRemote();
  const pick = which ? all.find((o) => o.key === PREFIX + which) : all[0];
  if (!pick) {
    console.error(which ? `no snapshot named ${which}` : "the bucket has no snapshots");
    return 1;
  }
  const name = pick.key.slice(PREFIX.length);
  const dest = path.join(ARK_DIR, "backups", name);
  mkdirSync(path.dirname(dest), { recursive: true });
  await Bun.write(dest, client().file(pick.key));
  if (statSync(dest).size !== pick.size) throw new Error(`downloaded ${statSync(dest).size} bytes, expected ${pick.size}`);
  console.log(`restored ${name} to ${dest}`);
  console.log(`put a map back with: ark restore-map <map> ${name}`);
  return 0;
}

// ---------- PC side ----------

const SERVICE = `[Unit]
Description=Copy every ARK world to the offsite bucket
After=network-online.target

[Service]
Type=oneshot
User=ark
EnvironmentFile=${ARK_DIR}/offsite-backup.env
ExecStart=/usr/local/bin/bun ${REMOTE_SCRIPT} run
Nice=10
IOSchedulingClass=idle
`;

const TIMER = `[Unit]
Description=ARK offsite backup every 3 hours

[Timer]
OnCalendar=*-*-* 00/3:20:00
Persistent=true

[Install]
WantedBy=timers.target
`;

function install(host: string): number {
  const tmp = mkdtempSync(path.join(os.tmpdir(), "ark-offsite-install-"));
  try {
    writeFileSync(path.join(tmp, "ark-offsite.service"), SERVICE);
    writeFileSync(path.join(tmp, "ark-offsite.timer"), TIMER);
    copyFileSync(import.meta.path, path.join(tmp, "offsite-backup.ts"));
    sh("scp", ["-q", "-o", "BatchMode=yes", "-o", "ConnectTimeout=6", path.join(tmp, "offsite-backup.ts"), path.join(tmp, "ark-offsite.service"), path.join(tmp, "ark-offsite.timer"), `${host}:/tmp/`]);
    const script = [
      "set -e",
      "sudo -n install -D -m 644 /tmp/offsite-backup.ts " + REMOTE_SCRIPT,
      "sudo -n install -m 644 /tmp/ark-offsite.service /etc/systemd/system/ark-offsite.service",
      "sudo -n install -m 644 /tmp/ark-offsite.timer /etc/systemd/system/ark-offsite.timer",
      "rm -f /tmp/offsite-backup.ts /tmp/ark-offsite.service /tmp/ark-offsite.timer",
      "sudo -n systemctl daemon-reload",
      "sudo -n systemctl enable --now ark-offsite.timer",
      "systemctl list-timers ark-offsite.timer --no-pager | head -2",
    ].join("\n");
    process.stdout.write(sh("ssh", ["-o", "BatchMode=yes", "-o", "ConnectTimeout=6", host, "bash -s"], { input: script }));
    console.log(`installed; run one now with: ssh ${host} sudo systemctl start ark-offsite.service`);
    return 0;
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const [cmd, arg] = process.argv.slice(2);
  const code =
    cmd === "run" ? await run()
    : cmd === "list" ? await list()
    : cmd === "restore" ? await restore(arg)
    : cmd === "install" ? install(arg ?? "vps")
    : (console.error("usage: bun tools/offsite-backup.ts install [host] | run | list | restore [name]"), 2);
  process.exit(code);
}
