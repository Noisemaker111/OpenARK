// Warm testmap + serving client lifecycle (`vps.ts warm`) and single-SSH end-to-end proofs (`vps.ts prove`).
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, openSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { BENCH_FILES, pingPcWarmClient, readPcWarmStatus, requestPcWarmQuit, waitPcWarmReady } from "../lib/bench-ipc.ts";
import { arkWin64Dir, resolveArkDir, resolveVpsIp, stageTestmapName, STAGING_ARKFIX_SO, WINCLIENT_TS } from "../lib/env.ts";
import { ARK_BIN, packDeltaFiles, REPO, shQuote, spawnPersistent, sshRun, winQuote } from "../lib/ssh.ts";
import { cargoEnv, collectFiles, defaultWorkspace, linuxMembers, syncPrelude, targetSpec } from "./build.ts";
import { syncWinclient } from "./stage.ts";

export const ARKFIX_HOTSWAP_SYMBOL = "arkfix_activate_v1";

/** Returns true when a compiled `libarkfix.so` binary exports the in-process hot-swap entry symbol. */
export function hasArkfixHotSwapSymbol(bytes: Uint8Array | string): boolean {
  if (typeof bytes === "string") return bytes.includes(ARKFIX_HOTSWAP_SYMBOL);
  return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).includes(ARKFIX_HOTSWAP_SYMBOL);
}

export interface WarmTestmapUpOptions {
  arkBin?: string;
  tmName: string;
  mapArg: string;
  arkfixSo?: string;
  livemodsSo?: string;
  stagingArkfixSo?: string;
}

/**
 * Builds the remote shell block that brings up `tmName` if not already online.
 * When `--arkfix` is not explicitly specified, automatically passes `--arkfix /srv/ark/gate/staging/libarkfix.so`
 * if that staged library exists and supports hot-swap (`arkfix_activate_v1`), so fresh staging testmaps
 * always boot on a hot-swap-capable host and `ark stage arkfix` swaps in ~1.4 s with zero restart.
 */
export function buildWarmTestmapUpSnippet(opts: WarmTestmapUpOptions): string {
  const arkBin = opts.arkBin ?? ARK_BIN;
  const stagingSo = opts.stagingArkfixSo ?? STAGING_ARKFIX_SO;
  const upFlags = ["--from-save", opts.mapArg, "--offpc-client", "--wait"];
  if (opts.arkfixSo) upFlags.push("--arkfix", opts.arkfixSo);
  if (opts.livemodsSo) upFlags.push("--livemods", opts.livemodsSo);

  const autoBlock = opts.arkfixSo
    ? ""
    : `  auto_arkfix=()
  if [ -r ${shQuote(stagingSo)} ] && { if command -v nm >/dev/null 2>&1; then nm -D ${shQuote(stagingSo)} 2>/dev/null | grep -qw ${ARKFIX_HOTSWAP_SYMBOL}; else grep -qa ${ARKFIX_HOTSWAP_SYMBOL} ${shQuote(stagingSo)} 2>/dev/null; fi; }; then
    echo "[warm] booting fresh testmap with hot-swap-capable ${stagingSo}"
    auto_arkfix=(--arkfix ${shQuote(stagingSo)})
  fi
`;
  const extraRef = opts.arkfixSo ? "" : ' ${auto_arkfix[@]+"${auto_arkfix[@]}"}';

  return `if ! ${shQuote(arkBin)} testmap status ${shQuote(opts.tmName)} --json 2>/dev/null | grep -q '"online"'; then
${autoBlock}  ${shQuote(arkBin)} testmap up ${shQuote(opts.tmName)} ${upFlags.map(shQuote).join(" ")}${extraRef}
fi`;
}

/** Runs `vps.ts warm <up|status|down>` in-process and returns its exit code. */
export async function runWarm(args: string[]): Promise<number> {
  const sub = args[0];
  if (!sub || !["up", "status", "down"].includes(sub)) {
    console.error("Usage: bun tools/vps.ts warm <up|status|down> --map <Map> [--pc] [--testmap <name>]");
    return 1;
  }
  const rest = args.slice(1);
  const opt = (n: string) => {
    const i = rest.indexOf(n);
    return i >= 0 && i + 1 < rest.length ? rest[i + 1] : undefined;
  };
  const usePc = rest.includes("--pc") || rest.includes("--pc-client");
  const mapArg = opt("--map") ?? "TheIsland";
  const tmName = opt("--testmap") ?? stageTestmapName(mapArg);
  const arkfixSo = opt("--arkfix");
  const livemodsSo = opt("--livemods");
  const dllPath = opt("--dll");
  const extra = (opt("--extra") ?? "").split(/\s+/).filter(Boolean);
  const pcBin = arkWin64Dir();

  if (sub === "status") {
    const script = `set -euo pipefail
echo "=== testmap ==="
${shQuote(ARK_BIN)} testmap status ${shQuote(tmName)} --json || echo '{"state":"down"}'
echo "=== vps warm client ==="
bun ${shQuote(WINCLIENT_TS)} warm-status ${shQuote(tmName)} 2>/dev/null || echo '{"active":false}'
`;
    const r = await sshRun(`bash -c ${shQuote(script)}`);
    const pcStatus = join(pcBin, BENCH_FILES.status);
    if (existsSync(pcStatus)) {
      console.log("=== pc warm client ===");
      console.log(readFileSync(pcStatus, "utf8").trim());
    }
    return r.status ?? 1;
  }

  if (sub === "down") {
    const pcStatus = join(pcBin, BENCH_FILES.status);
    if (usePc || existsSync(pcStatus)) {
      if (requestPcWarmQuit(pcBin)) {
        console.log("[warm] requested PC warm client quit (run.ts will clean up d3d11.dll)");
      }
    }
    const sc = await syncWinclient();
    if (sc) return sc;
    const script = `set -euo pipefail
bun ${shQuote(WINCLIENT_TS)} warm-down ${shQuote(tmName)} || true
${shQuote(ARK_BIN)} testmap down ${shQuote(tmName)} --force || true
`;
    const r = await sshRun(`bash -c ${shQuote(script)}`);
    return r.status ?? 1;
  }

  const t0 = performance.now();
  const testmapUpSnippet = buildWarmTestmapUpSnippet({
    tmName,
    mapArg,
    arkfixSo,
    livemodsSo,
  });

  if (usePc) {
    const tmScript = `set -euo pipefail
${testmapUpSnippet}
echo "___TESTMAP_JSON___"
${shQuote(ARK_BIN)} testmap status ${shQuote(tmName)} --json
`;
    const tr = await sshRun(`bash -c ${shQuote(tmScript)}`, { capture: true });
    if (tr.status !== 0) {
      console.error(String(tr.stderr || tr.stdout || "failed to start testmap"));
      return tr.status ?? 1;
    }
    const marker = "___TESTMAP_JSON___";
    const outStr = String(tr.stdout);
    const idx = outStr.lastIndexOf(marker);
    if (idx < 0) {
      console.error("Could not find testmap status JSON:\n", outStr);
      return 1;
    }
    const st = JSON.parse(outStr.slice(idx + marker.length).trim());
    const vpsHost = resolveVpsIp();
    const connectStr = `${vpsHost}:${st.game_port}?Password=${st.server_password}`;
    const runArgs = [
      join(REPO, "tools", "bench", "run.ts"),
      join(REPO, "tools", "bench", "serve.txt"),
      "--renderer",
      "headless",
      "--while-gaming",
      "--wait",
      "--connect",
      connectStr,
      "--query-port",
      String(st.query_port),
      "--admin-password",
      String(st.admin_password),
    ];
    if (dllPath) runArgs.push("--dll", resolve(dllPath));
    else {
      const vpsDll = join(REPO, "target", "vps", "d3d11.dll");
      const localDll = join(REPO, "target", "release", "d3d11.dll");
      if (existsSync(vpsDll) && (!existsSync(localDll) || statSync(vpsDll).mtimeMs > statSync(localDll).mtimeMs)) {
        runArgs.push("--dll", vpsDll);
      }
    }
    if (extra.length) runArgs.push("--extra", extra.join(" "));
    console.log(`[warm] launching PC headless warm client -> ${vpsHost}:${st.game_port} (testmap ${tmName})`);
    mkdirSync(join(REPO, "target", "bench"), { recursive: true });
    const logPath = join(REPO, "target", "bench", `warm-pc-${tmName}.log`);
    writeFileSync(logPath, "");
    if (process.platform === "win32") {
      const batPath = join(REPO, "target", "bench", `warm-pc-${tmName}.cmd`);
      const batBody = `@echo off\r\n${[process.execPath, ...runArgs].map(winQuote).join(" ")} > ${winQuote(logPath)} 2>&1\r\n`;
      writeFileSync(batPath, batBody);
      spawnPersistent("cmd.exe", ["/c", batPath], REPO);
    } else {
      const logFd = openSync(logPath, "w");
      const child = spawn(process.execPath, runArgs, { cwd: REPO, detached: true, stdio: ["ignore", logFd, logFd] });
      child.unref();
    }
    const ready = await waitPcWarmReady(pcBin, {
      timeoutMs: 900_000,
      logPath,
      onLog: (chunk) => process.stdout.write(chunk),
    });
    if (ready) {
      console.log(`[warm] PC warm client ready on ${ready.map} (tick ${ready.ticks}) in ${((performance.now() - t0) / 1000).toFixed(1)}s`);
      return 0;
    }
    return 1;
  }

  const sc = await syncWinclient();
  if (sc) return sc;
  const dllEnv = dllPath || process.env.WINCLIENT_DLL ? `WINCLIENT_DLL=${shQuote(dllPath || process.env.WINCLIENT_DLL!)} ` : "";
  const script = `set -euo pipefail
t_pf0=$(date +%s%3N)
${dllEnv}bun ${shQuote(WINCLIENT_TS)} preflight ${shQuote(mapArg)} ${shQuote(tmName)}
t_pf1=$(date +%s%3N)
echo "[warm] preflight passed ($((t_pf1 - t_pf0)) ms)"
t_tm0=$(date +%s%3N)
${testmapUpSnippet}
t_tm1=$(date +%s%3N)
echo "[warm] testmap ${tmName} online ($((t_tm1 - t_tm0)) ms)"
t_cl0=$(date +%s%3N)
${dllEnv}bun ${shQuote(WINCLIENT_TS)} warm-up ${shQuote(tmName)} ${extra.map(shQuote).join(" ")}
t_cl1=$(date +%s%3N)
echo "[warm] client ready ($((t_cl1 - t_cl0)) ms)"
`;
  const r = await sshRun(`bash -c ${shQuote(script)}`);
  const ms = Math.round(performance.now() - t0);
  console.log(`[vps.ts] warm up (${tmName}) finished in ${(ms / 1000).toFixed(2)}s (exit ${r.status})`);
  return r.status ?? 1;
}

export async function cmdWarm(args: string[]) {
  process.exit(await runWarm(args));
}

export async function cmdProve(args: string[]) {
  const kind = args[0];
  if (!kind || !["livemods", "arkfix", "mod"].includes(kind)) {
    console.error("Usage: bun tools/vps.ts prove <livemods|arkfix|mod> [artifact-or-dir] --map <Map> [--testmap <name>] [--fast|--release] [--soak <secs>]");
    process.exit(1);
  }
  let artifactArg = "";
  let mapArg = "TheIsland";
  let testmapName = "";
  let profile: "fast" | "release" = "fast";
  let soakSecs = "1";
  let workspace = "";

  for (let i = 1; i < args.length; i++) {
    const a = args[i];
    if (a === "--map" && i + 1 < args.length) mapArg = args[++i];
    else if (a === "--testmap" && i + 1 < args.length) testmapName = args[++i];
    else if (a === "--fast") profile = "fast";
    else if (a === "--release") profile = "release";
    else if (a === "--soak" && i + 1 < args.length) soakSecs = args[++i];
    else if (a === "--workspace" && i + 1 < args.length) workspace = args[++i];
    else if (!a.startsWith("-") && !artifactArg) artifactArg = a;
    else {
      console.error(`Unknown option for prove: ${a}`);
      process.exit(1);
    }
  }
  const tmName = testmapName || stageTestmapName(mapArg);
  workspace ||= defaultWorkspace();
  const pcBin = arkWin64Dir();
  const tStart = performance.now();

  if (kind === "livemods" || kind === "arkfix") {
    const spec = targetSpec(kind);
    const files: string[] = [];
    for (const p of new Set(spec.paths)) collectFiles(p, files);
    const { buf, rawBytes, wireBytes } = packDeltaFiles(REPO, files);
    const packMs = Math.round(performance.now() - tStart);

    const pkgFlags = spec.packages.map((p) => `-p ${shQuote(p)}`).join(" ");
    const profileDir = profile === "release" ? "release" : "fast";
    const profileFlag = profile === "release" ? "--release" : "--profile fast";
    const env = cargoEnv(spec, profile);
    const builtSo = `${workspace}/target/${profileDir}/${spec.artifacts[0].file}`;

    const remoteScript = `${syncPrelude(workspace, linuxMembers(), "prove")}t0=$(date +%s%3N)
t1=$(date +%s%3N)
${env} nice -n 0 cargo build ${profileFlag} ${pkgFlags}
t2=$(date +%s%3N)
${shQuote(ARK_BIN)} stage ${shQuote(kind)} ${shQuote(builtSo)} --map ${shQuote(mapArg)} --testmap ${shQuote(tmName)} --soak ${shQuote(soakSecs)}
t3=$(date +%s%3N)
echo "[prove] remote timing: unpack=\${t_sync}ms build=$((t2-t1))ms stage=$((t3-t2))ms remote_total=$((t3-t0+t_sync))ms"
`;
    const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, { input: buf });
    let exitCode = r.status ?? 1;
    if (exitCode === 0) {
      const pc = await pingPcWarmClient(pcBin);
      if (pc) {
        console.log(`[prove] ${pc.note}`);
        if (!pc.ok) exitCode = 1;
      }
    }
    const totalMs = Math.round(performance.now() - tStart);
    console.log(
      `[prove] ${kind} (${profile}) pack=${packMs}ms wire=${(wireBytes / 1024).toFixed(1)}KB (raw ${(rawBytes / 1024).toFixed(1)}KB) wall=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)`,
    );
    process.exit(exitCode);
  }

  if (!artifactArg) {
    console.error("prove mod requires <mod-dir-or-workshop-id>");
    process.exit(1);
  }
  const maybeDir = resolve(artifactArg);
  if (existsSync(join(maybeDir, "mod.json"))) {
    const manifest = JSON.parse(readFileSync(join(maybeDir, "mod.json"), "utf8"));
    const modId = String(manifest.id || "");
    if (!/^\d+$/.test(modId)) {
      console.error(`invalid mod id '${modId}' in ${join(maybeDir, "mod.json")}`);
      process.exit(1);
    }
    const tBuild0 = performance.now();
    const b = spawnSync("bun", [join(REPO, "tools", "mod", "mod.ts"), "build", maybeDir], { cwd: REPO, stdio: "inherit" });
    if (b.status !== 0) process.exit(b.status ?? 1);
    const modBuildMs = Math.round(performance.now() - tBuild0);

    const distDir = join(maybeDir, "dist");
    const modFiles: string[] = [];
    const walkDist = (abs: string, rel: string) => {
      for (const e of readdirSync(abs, { withFileTypes: true })) {
        const p = join(abs, e.name);
        const r = rel ? `${rel}/${e.name}` : e.name;
        if (e.isDirectory()) walkDist(p, r);
        else if (e.isFile()) modFiles.push(r);
      }
    };
    const dotMod = `${modId}.mod`;
    if (existsSync(join(distDir, dotMod))) modFiles.push(dotMod);
    if (existsSync(join(distDir, modId))) walkDist(join(distDir, modId), modId);

    // Mirror dev mod into a serving PC warm client's Content/Mods so livemods skips Workshop download.
    const pcGame = resolveArkDir();
    if (readPcWarmStatus(pcBin)) {
      const pcModsRoot = join(pcGame, "ShooterGame", "Content", "Mods");
      for (const rel of modFiles) {
        const dst = join(pcModsRoot, rel);
        mkdirSync(resolve(dst, ".."), { recursive: true });
        writeFileSync(dst, readFileSync(join(distDir, rel)));
      }
    }

    const { buf: wire, rawBytes } = packDeltaFiles(distDir, modFiles);
    const packMs = Math.round(performance.now() - tBuild0);

    const pyModUnpack = [
      "import hashlib, io, json, os, struct, sys, zlib",
      "root, mod_id, tm_name = sys.argv[1], sys.argv[2], sys.argv[3]",
      "raw = zlib.decompress(sys.stdin.buffer.read())",
      "inp = io.BytesIO(raw)",
      "keep = set()",
      "written = skipped = 0",
      "def rx(n):",
      "  b = inp.read(n)",
      "  if len(b) != n: raise EOFError('eof')",
      "  return b",
      "files = []",
      "while True:",
      "  plen = struct.unpack('<I', rx(4))[0]",
      "  if plen == 0: break",
      "  rel = rx(plen).decode('utf-8')",
      "  dig = rx(32)",
      "  dlen = struct.unpack('<I', rx(4))[0]",
      "  data = rx(dlen)",
      "  keep.add(rel)",
      "  files.append((rel, dig, data))",
      "roots = [root]",
      "meta = f'/srv/ark/winclient/warm/{tm_name}.json'",
      "if os.path.isfile(meta):",
      "  try:",
      "    w64 = json.load(open(meta)).get('win64', '')",
      "    cmods = os.path.normpath(os.path.join(w64, '..', '..', 'Content', 'Mods'))",
      "    if os.path.isdir(cmods) and os.path.realpath(cmods) != os.path.realpath(root):",
      "      roots.append(cmods)",
      "  except Exception: pass",
      "for target_root in roots:",
      "  for rel, dig, data in files:",
      "    dst = os.path.join(target_root, rel)",
      "    if os.path.isfile(dst):",
      "      with open(dst, 'rb') as f:",
      "        if hashlib.sha256(f.read()).digest() == dig:",
      "          if target_root == root: skipped += 1",
      "          continue",
      "    os.makedirs(os.path.dirname(dst), exist_ok=True)",
      "    tmp = dst + '.tmp'",
      "    with open(tmp, 'wb') as f: f.write(data)",
      "    os.replace(tmp, dst)",
      "    if target_root == root: written += 1",
      "  mdir = os.path.join(target_root, mod_id)",
      "  if os.path.isdir(mdir):",
      "    for dp, _, fns in os.walk(mdir):",
      "      for fn in fns:",
      "        full = os.path.join(dp, fn)",
      "        rel = os.path.relpath(full, target_root).replace('\\\\', '/')",
      "        if rel not in keep: os.remove(full)",
      "print(f'[prove] mod {mod_id} sync: {written} changed, {skipped} unchanged (roots={len(roots)})', flush=True)",
    ].join("\n");

    const modsRoot = "/srv/ark/server/ShooterGame/Content/Mods";
    const remoteScript = `set -euo pipefail
t0=$(date +%s%3N)
python3 -c ${shQuote(pyModUnpack)} ${shQuote(modsRoot)} ${shQuote(modId)} ${shQuote(tmName)}
t1=$(date +%s%3N)
${shQuote(ARK_BIN)} stage mod ${shQuote(modId)} --map ${shQuote(mapArg)} --testmap ${shQuote(tmName)} --soak ${shQuote(soakSecs)}
t2=$(date +%s%3N)
echo "[prove] remote timing: unpack=$((t1-t0))ms stage=$((t2-t1))ms remote_total=$((t2-t0))ms"
`;
    const r = await sshRun(`bash -c ${shQuote(remoteScript)}`, { input: wire });
    let exitCode = r.status ?? 1;
    if (exitCode === 0) {
      const pc = await pingPcWarmClient(pcBin);
      if (pc) {
        console.log(`[prove] ${pc.note}`);
        if (!pc.ok) exitCode = 1;
      }
    }
    const totalMs = Math.round(performance.now() - tStart);
    console.log(
      `[prove] mod ${modId} build=${modBuildMs}ms pack=${packMs}ms wire=${(wire.length / 1024).toFixed(1)}KB (raw ${(rawBytes / 1024).toFixed(1)}KB) wall=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)`,
    );
    process.exit(exitCode);
  }

  const r = await sshRun(
    [ARK_BIN, "stage", "mod", artifactArg, "--map", mapArg, "--testmap", tmName, "--soak", soakSecs].map(shQuote).join(" "),
  );
  let exitCode = r.status ?? 1;
  if (exitCode === 0) {
    const pc = await pingPcWarmClient(pcBin);
    if (pc) {
      console.log(`[prove] ${pc.note}`);
      if (!pc.ok) exitCode = 1;
    }
  }
  const totalMs = Math.round(performance.now() - tStart);
  console.log(`[prove] mod ${artifactArg} wall=${totalMs}ms (${(totalMs / 1000).toFixed(2)}s)`);
  process.exit(exitCode);
}
