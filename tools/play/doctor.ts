// doctor.ts — `openark doctor`: nine cold-start checks, one line each with the
// exact fix command on failure. Exit 0 only when every line is ok.
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import * as rig from "../accept/rig.ts";
import { errOut, extractJson, gameState, isHelp, outOk, parseFlags, root, runCaptureSync, sha256File12, stageTestmapName, usageError } from "./test-session.ts";
import { DOCTOR_HELP, USAGES } from "./help.ts";

export interface DoctorCheck {
  name: string;
  ok: boolean;
  detail: string;
  fix: string;
}

const check = (name: string, ok: boolean, detail: string, fix: string): DoctorCheck => ({ name, ok, detail, fix });

/** Steam signed in (a Steam process exists); the rig needs Jon's account for joins. */
export function checkSteam(): Promise<DoctorCheck> {
  const r = runCaptureSync(["powershell", "-NoProfile", "-Command", "(Get-Process steam -ErrorAction SilentlyContinue).Count"], { timeoutMs: 15_000 });
  const count = Number(r.out.trim());
  return Promise.resolve(check("steam", count > 0, count > 0 ? "Steam is running" : "Steam is not running", "start Steam and sign in"));
}

/** Tiny runnable (exe + stream manifest in the remembered Tiny folder). */
export function checkTiny(): Promise<DoctorCheck> {
  let dir = "";
  try {
    dir = JSON.parse(readFileSync(join(process.env.LOCALAPPDATA ?? "", "OpenARK", "tiny-folder.json"), "utf8")) as string;
  } catch {}
  const exe = join(dir, "ShooterGame", "Binaries", "Win64", "ShooterGame.exe");
  const ok = Boolean(dir) && existsSync(exe);
  return Promise.resolve(check("tiny", ok, ok ? `Tiny ready at ${dir}` : "no runnable Tiny", "OpenARK.exe tiny install"));
}

/** Rig payload version/sha vs this checkout's built payload. */
export function checkPayloadVersions(): Promise<DoctorCheck> {
  const payloadDir = join(rig.rigWin64, "ark-payload");
  let rigPayload = "";
  let newest = 0;
  try {
    for (const n of readdirSync(payloadDir)) {
      if (!/^payload-v\d+\.dll$/.test(n)) continue;
      const p = join(payloadDir, n);
      const m = statSync(p).mtimeMs;
      if (m > newest) {
        newest = m;
        rigPayload = p;
      }
    }
  } catch {}
  if (!rigPayload) {
    return Promise.resolve(check("payload", false, "no rig payload (ark-payload/payload-v*.dll)", "bun tools/accept/rig.ts install"));
  }
  const name = rigPayload.split(/[\\/]/).pop()!;
  const candidates = [
    join(root, "target", "fast", "ark_payload.dll"),
    join(root, "target", "release", "ark_payload.dll"),
  ];
  const built = candidates.find((p) => existsSync(p));
  const rigSha = sha256File12(rigPayload);
  let detail = `rig ${name.replace(".dll", "")} ${rigSha}`;
  let ok = true;
  let fix = "";
  if (built) {
    const builtSha = sha256File12(built);
    ok = builtSha === rigSha;
    detail += ok ? ` matches this checkout (${builtSha})` : ` differs from this checkout (${builtSha})`;
    fix = "bun tools/accept/rig.ts install";
  } else {
    detail += "; no local build to compare";
  }
  return Promise.resolve(check("payload", ok, detail, fix));
}

/** Mod cache present (downloaded mods survive restarts; empty means first join downloads). */
export function checkModCache(): Promise<DoctorCheck> {
  const modsDir = join(rig.rigDir, "ShooterGame", "Content", "Mods");
  let mods = 0;
  try {
    mods = readdirSync(modsDir).filter((n) => n.endsWith(".mod")).length;
  } catch {}
  const ok = mods > 0;
  return Promise.resolve(check("mod-cache", ok, ok ? `${mods} mod(s) cached in the rig Tiny` : "no mods cached in the rig Tiny", "join a modded server once: openark launch client --test"));
}

/** VPS reachable over SSH (`ark` alias answers). */
export function checkVps(): Promise<DoctorCheck> {
  const r = runCaptureSync(["bun", join(root, "tools", "openark.ts"), "vps", "sh", "--cmd", "hostname"], { timeoutMs: 30_000 });
  const ok = r.code === 0;
  return Promise.resolve(check("vps", ok, ok ? `VPS answers (${r.out.trim().split(/\r?\n/)[0] ?? "ok"})` : "VPS unreachable", "check `ssh ark hostname` and the network"));
}

/** The stage-theisland testmap is up (bringing it up is --test's job; doctor only reports). */
export function checkTestmap(): Promise<DoctorCheck> {
  const name = stageTestmapName("TheIsland");
  const r = runCaptureSync(["bun", join(root, "tools", "openark.ts"), "vps", "testmap", "status", name, "--json"], { timeoutMs: 60_000 });
  const j = extractJson<{ state?: string }>(r.out);
  const ok = j?.state === "online";
  return Promise.resolve(check("testmap", ok, ok ? `${name} online` : `${name} is ${j?.state ?? "down"}`, `openark launch server --test --map TheIsland`));
}

/** Free disk on the rig's drive (Tiny + cache need room; 1 GiB floor like the app). */
export function checkDisk(): Promise<DoctorCheck> {
  const drive = rig.rigHome.slice(0, 2) || "C:";
  const r = runCaptureSync(["powershell", "-NoProfile", "-Command", `(Get-PSDrive ${drive[0]}).Free`], { timeoutMs: 15_000 });
  const free = Number(r.out.trim());
  const gib = free / 1024 / 1024 / 1024;
  const ok = Number.isFinite(free) && gib >= 1;
  return Promise.resolve(check("disk", ok, `${gib.toFixed(1)} GiB free on ${drive}`, "free disk space (Tiny keeps downloaded assets)"));
}

/** Rig copy present (ShooterGame.exe in the rig folder). */
export function checkRig(): Promise<DoctorCheck> {
  const exe = join(rig.rigWin64, "ShooterGame.exe");
  const ok = existsSync(exe);
  let size = 0;
  try {
    size = statSync(exe).size;
  } catch {}
  return Promise.resolve(check("rig", ok, ok ? `rig copy present (${(size / 1024 / 1024).toFixed(0)} MiB exe)` : "rig copy missing", "bun tools/accept/rig.ts prepare"));
}

/** Pipe answers: the running rig game (if any) answers `game hello`. */
export function checkPipe(): Promise<DoctorCheck> {
  const pid = rig.rigPid();
  if (!pid) return Promise.resolve(check("pipe", true, "no test game running (pipe check skipped)", "openark launch client --test"));
  const st = gameState(pid);
  const ok = Boolean(st);
  return Promise.resolve(check("pipe", ok, ok ? `pid ${pid} answers (phase ${st?.phase ?? "?"})` : `pid ${pid} does not answer`, "openark ps; check the rig ark-render.log tail"));
}

export async function cmdDoctor(argv: string[]): Promise<number> {
  const json = argv.includes("--json");
  try {
    const f = parseFlags(argv.filter((a) => a !== "--json"), { bools: ["json"] }, USAGES.doctor!);
    if (f.positional.length) throw usageError(`doctor takes no arguments, got '${f.positional.join(" ")}'`, USAGES.doctor!);
    const checks = await Promise.all([
      checkSteam(), checkTiny(), checkPayloadVersions(), checkModCache(), checkVps(), checkTestmap(), checkDisk(), checkRig(), checkPipe(),
    ]);
    const ok = checks.every((c) => c.ok);
    if (json) {
      outOk(true, { ok, checks }, "");
      return ok ? 0 : 1;
    }
    for (const c of checks) console.log(`${c.ok ? "ok  " : "FAIL"} ${c.name.padEnd(12)} ${c.detail}${c.ok ? "" : ` — fix: ${c.fix}`}`);
    console.log(`${ok ? "all ok" : "some checks failed"} (${checks.filter((c) => c.ok).length}/${checks.length})`);
    return ok ? 0 : 1;
  } catch (e) {
    return errOut(e, json);
  }
}

export async function main(argv: string[]): Promise<number> {
  const rest = argv[0] === "doctor" ? argv.slice(1) : argv;
  if (isHelp(rest)) {
    console.log(DOCTOR_HELP);
    return 0;
  }
  return cmdDoctor(rest);
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)));
}
