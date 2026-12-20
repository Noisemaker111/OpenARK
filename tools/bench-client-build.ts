// Skip installer compilation, signing and PDB export only for a verified development
// bundle in a leased, stopped slot. The loader still authenticates the payload at boot.
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import * as rig from "./accept/rig.ts";
import { clearStaleProbe, recordInReceipt } from "./dev.ts";
import { versionCode } from "./release-version.ts";

function hash(file: string) {
  return createHash("sha256").update(readFileSync(file)).digest("hex");
}
type Receipt = { revision: string; installer: string; stamp: rig.BuildStamp; hashes: string[] };

export function installedFiles(win64: string, launcher: string, stamp: rig.BuildStamp) {
  const version = versionCode(stamp.version);
  const payload = join(win64, "ark-payload");
  const base = join(payload, "payload-v" + version);
  const state = JSON.parse(readFileSync(join(payload, "state.json"), "utf8"));
  if (state.active_version !== version || state.pending_probe || state.failed_versions?.includes(version))
    throw Error("Loader must be staged again");
  const files = [
    join(win64, "d3d11.dll"),
    base + ".dll",
    join(win64, "ark_symbols.bin"),
    base + ".manifest.json",
    join(win64, "ShooterGame.exe"),
    launcher,
  ];
  const hashes = files.map(hash);
  if (
    hashes[0].slice(0, 12) !== stamp.loaderSha12 ||
    hashes[1].slice(0, 12) !== stamp.payloadSha12 ||
    hashes[2].slice(0, 12) !== stamp.symbolsSha12
  )
    throw Error("Staged build changed");
  return hashes;
}

export function prepare(lease: rig.RigLease, revision: string, dir: string) {
  lease.assertValid();
  const cache = join(dir, "builds", lease.slot, revision);
  const receipt = join(cache, "installed.json");
  const files = ["d3d11.dll", "ark_payload.dll", "ark_symbols.bin", "manifest.json"].map((x) => join(cache, x));
  const launcher = rig.slotExe(lease.slot);
  // The driving installer comes from this checkout, independent of the measured ref.
  const inputs = ["installer", "helpers", "games", "ark-render", ".cargo", "Cargo.lock", "Cargo.toml"];
  const clean = !rig.sh(["git", "status", "--porcelain", "--", ...inputs]).trim();
  const installer = rig.sh(["git", "ls-tree", "HEAD", "--", ...inputs]).trim();
  const hashes = (stamp: rig.BuildStamp) => installedFiles(lease.paths.win64, launcher, stamp);
  if (clean && existsSync(receipt)) {
    let match: Receipt | undefined;
    let inPlace = false;
    try {
      const r: Receipt = JSON.parse(readFileSync(receipt, "utf8"));
      if (r.revision === revision && r.installer === installer) {
        try {
          inPlace = JSON.stringify(r.hashes) === JSON.stringify(hashes(r.stamp));
        } catch {
          /* another build in slot */
        }
        if (
          inPlace ||
          JSON.stringify(r.hashes) ===
            JSON.stringify([...files, join(lease.paths.win64, "ShooterGame.exe"), launcher].map(hash))
        )
          match = r;
      }
    } catch {
      /* incomplete or changed bundle: use the standard signed install */
    }
    if (match) {
      const { stamp } = match;
      if (inPlace) lease.stampBuild(stamp);
      else {
        const code = versionCode(stamp.version);
        const pdir = join(lease.paths.win64, "ark-payload");
        const state = JSON.parse(readFileSync(join(pdir, "state.json"), "utf8"));
        if (state.highest_version > code || state.pending_probe || state.failed_versions?.includes(code)) match = undefined;
        else {
          const manifest = readFileSync(files[3], "utf8");
          rig.stageRigPair(lease, {
            loaderPath: files[0],
            payloadPath: files[1],
            symbols: files[2],
            manifest,
            versionLabel: stamp.version,
            arkRunning: rig.rigPid(lease.slot) !== null,
          });
          clearStaleProbe(pdir, code);
          recordInReceipt(lease.paths.win64, `ark-payload/payload-v${code}.dll`, readFileSync(files[1]));
          recordInReceipt(lease.paths.win64, `ark-payload/payload-v${code}.manifest.json`, Buffer.from(manifest));
        }
      }
      if (match) return { sha12: stamp.payloadSha12, reused: true };
    }
  }
  // Reuse this checkout's Cargo dependency tree between client edits. A pinned
  // historical build must stay detached, as must a dirty working copy.
  const useHead =
    clean &&
    rig.sh(["git", "rev-parse", "HEAD"]).trim() === revision &&
    !existsSync(join(rig.root, "target", "accept", "ref", revision.slice(0, 12), ".git"));
  const built = rig.install(lease, useHead ? {} : { ref: revision });
  if (
    useHead &&
    (rig.sh(["git", "rev-parse", "HEAD"]).trim() !== revision ||
      rig.sh(["git", "status", "--porcelain", "--", ...inputs]).trim())
  )
    throw Error("Source changed during build");
  const stamp = rig.readLease(lease.slot)?.build;
  if (!stamp || stamp.payloadSha12 !== built.sha12) throw Error("Install did not stamp the requested payload");
  if (clean) {
    const r: Receipt = { revision, installer, stamp, hashes: hashes(stamp) };
    mkdirSync(cache, { recursive: true });
    const base = join(lease.paths.win64, "ark-payload", "payload-v" + versionCode(stamp.version));
    [
      join(lease.paths.win64, "d3d11.dll"),
      base + ".dll",
      join(lease.paths.win64, "ark_symbols.bin"),
      base + ".manifest.json",
    ].forEach((src, i) => copyFileSync(src, files[i]));
    writeFileSync(receipt, JSON.stringify(r));
  }
  return { sha12: built.sha12, reused: false };
}
