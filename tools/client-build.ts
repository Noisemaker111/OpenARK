// The client's Windows libraries (ark_payload.dll, d3d11.dll and their symbols) built off this PC: compute cross-builds them on a
// Linux box with this PC's rustc and the pinned ShooterGame.pdb. `openark dev` and `app-release` both build through here.
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { sha256File } from "./kit/fs.ts";

/** Where the remote build leaves what it brings back. */
export const REMOTE_CLIENT_DIR = "target/remote-client";
export const REMOTE_CLIENT_FILES = ["ark_payload.dll", "d3d11.dll", "ark_payload.pdb", "d3d11.pdb"];
const WIN_TARGET = "x86_64-pc-windows-msvc";

/**
 * The client build as one compute command line, run from the repo root. It names the Windows target itself: compute
 * turns a plain `cargo build` into a Windows one only for jobs that may run anywhere, and `--inputs` pins a job to
 * Linux. `+<rustc>` keeps the PC's compiler; ARK_PDB_SHA256 points ark-render's build.rs at the PDB pinned by
 * `compute --inputs`; XWIN_ARCH leaves out the ARM libraries, whose unpacking kept a new machine from ever finishing. The .dll and .pdb files are copied into the workspace so `--out` returns them.
 */
export function remoteBuildCommand(rustc: string, pdbSha: string): string {
  if (!/^\d+\.\d+\.\d+$/.test(rustc)) throw new Error(`rustc release "${rustc}" is not x.y.z`);
  if (!/^[0-9a-f]{64}$/.test(pdbSha)) throw new Error(`ShooterGame.pdb sha256 "${pdbSha}" is not 64 hex chars`);
  return (
    `ARK_PDB_SHA256=${pdbSha} XWIN_ARCH=x86_64 cargo +${rustc} xwin build --target ${WIN_TARGET} --release --manifest-path ark-render/Cargo.toml -p ark-render -p ark-loader --color never` +
    ` && mkdir -p ${REMOTE_CLIENT_DIR} && cp ${REMOTE_CLIENT_FILES.map((f) => `"$CARGO_TARGET_DIR/${WIN_TARGET}/release/${f}"`).join(" ")} ${REMOTE_CLIENT_DIR}/`
  );
}

/** compute exit 69: no place could take the job (it prints why on a `compute: degraded:` line). */
export const COMPUTE_NO_PLACE = 69;

/** ShooterGame.pdb's SHA-256, cached by path + size + mtime in target/ (hashing 336 MB on every dev run costs the PC a second). */
function pdbSha256(root: string, pdb: string): string {
  const st = statSync(pdb);
  const cache = join(root, "target", "pdb-sha256.json");
  try {
    const c = JSON.parse(readFileSync(cache, "utf8")) as { path: string; size: number; mtimeMs: number; sha256: string };
    if (c.path === pdb && c.size === st.size && c.mtimeMs === st.mtimeMs) return c.sha256;
  } catch {}
  const sha = sha256File(pdb);
  mkdirSync(join(root, "target"), { recursive: true });
  writeFileSync(cache, JSON.stringify({ path: pdb, size: st.size, mtimeMs: st.mtimeMs, sha256: sha }));
  return sha;
}

/** Remote client build through compute. `fallback`: no remote place could take it, so building here is the only way. */
export async function remoteClientBuild(root: string): Promise<{ ok: true; where: string } | { ok: false; fallback: boolean; why: string }> {
  const compute = Bun.which("compute");
  if (!compute) return { ok: false, fallback: true, why: "`compute` is not on PATH" };
  const rustc = /^release:\s*(\S+)/m.exec(Bun.spawnSync(["rustc", "-vV"], { cwd: join(root, "ark-render") }).stdout.toString())?.[1] ?? "";
  const { arkWin64Dir } = await import("../ark-render/tools/lib/env.ts");
  const pdb = join(arkWin64Dir(), "ShooterGame.pdb");
  if (!existsSync(pdb)) return { ok: false, fallback: true, why: `no ShooterGame.pdb at ${pdb} to pin` };
  const sha = pdbSha256(root, pdb);
  const inputs = join(root, "target", "compute-inputs", "shootergame-pdb.json");
  mkdirSync(join(root, "target", "compute-inputs"), { recursive: true });
  writeFileSync(inputs, JSON.stringify([{ path: pdb, sha256: sha }]));
  // Gone first, so a file that did not come back can never be taken for this build.
  rmSync(join(root, REMOTE_CLIENT_DIR), { recursive: true, force: true });
  const p = Bun.spawn([compute, "--inputs", inputs, "--out", `${REMOTE_CLIENT_DIR}/*`, remoteBuildCommand(rustc, sha)], { cwd: root, stdout: "pipe", stderr: "pipe" });
  const [out, err] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
  const code = await p.exited;
  const text = out + err;
  if (code === COMPUTE_NO_PLACE) return { ok: false, fallback: true, why: /compute: degraded: (.*)/.exec(text)?.[1] ?? "no remote place could take it" };
  if (code !== 0) return { ok: false, fallback: false, why: `remote build failed (exit ${code}):\n${text.trim().split("\n").slice(-25).join("\n")}` };
  const missing = REMOTE_CLIENT_FILES.filter((name) => !existsSync(join(root, REMOTE_CLIENT_DIR, name)));
  if (missing.length) return { ok: false, fallback: false, why: `the remote build finished but did not bring back ${missing.join(", ")}` };
  mkdirSync(join(root, "target", "release"), { recursive: true });
  for (const name of REMOTE_CLIENT_FILES) {
    const to = join(root, "target", "release", name);
    rmSync(to, { force: true }); // cargo hard-links this to its own copy; writing through would change that too
    copyFileSync(join(root, REMOTE_CLIENT_DIR, name), to);
  }
  return { ok: true, where: /compute: ran on Linux \(([^)]+)\)/.exec(text)?.[1] ?? "a remote box" };
}
