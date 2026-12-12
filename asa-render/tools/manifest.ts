// manifest.ts — One-command (<1 s warm) ASA build manifest generator.
// Runs `asatool index` (server + client), verifies `sdk-server.json`, runs `asatool lint stream` + `asatool lint cvar`,
// and emits one compact `target/asatool-index/manifest.json` so agents read ONE file instead of running 15 discovery commands.
// Usage: bun tools/manifest.ts [--out target/asatool-index/manifest.json] [--force-index] [--json]

import { closeSync, existsSync, mkdirSync, openSync, readSync, renameSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { resolveGcpServerIp } from "./rcon";

export const REPO_ROOT = path.resolve(import.meta.dir, "..");
export const DEFAULT_ASATOOL_EXE = path.join(REPO_ROOT, "..", "target", "release", "asatool.exe");
export const DEFAULT_INDEX_DIR = path.join(REPO_ROOT, "target", "asatool-index");
export const DEFAULT_MANIFEST_OUT = path.join(DEFAULT_INDEX_DIR, "manifest.json");
export const DEFAULT_SDK_SERVER_JSON = path.join(DEFAULT_INDEX_DIR, "sdk-server.json");

export interface BinaryIndexSummary {
  target: "server" | "client";
  ok: boolean;
  status: "CACHED" | "BUILT" | "MISSING" | "ERROR";
  indexPath: string | null;
  indexMb: number | null;
  ms: number | null;
  fns: number | null;
  strings: number | null;
  strXrefs: number | null;
  callEdges: number | null;
  cvars: number | null;
  error?: string;
}

export interface SdkSummary {
  path: string;
  exists: boolean;
  ok: boolean;
  sizeMb: number | null;
  schema: number | null;
  target: string | null;
  exeTimestamp: string | null;
  exeSize: string | null;
  ueVersion: string | null;
  error?: string;
}

export interface LintSummary {
  ok: boolean;
  elapsedMs: number | null;
  errors: number;
  raw: Record<string, unknown> | null;
  error?: string;
}

export interface BuildManifest {
  schema: number;
  generatedAt: string;
  elapsedMs: number;
  gitHead: string | null;
  indexes: {
    server: BinaryIndexSummary;
    client: BinaryIndexSummary;
  };
  sdkServer: SdkSummary;
  lintStream: LintSummary;
  lintCvar: LintSummary;
  gcpServer: {
    vmName: string;
    ip: string | null;
    status: string | null;
    source: string;
  };
}

/** Parse `asatool index <target>` stdout into a structured BinaryIndexSummary. */
export function parseAsatoolIndexOutput(
  target: "server" | "client",
  stdout: string,
): BinaryIndexSummary {
  const m1 = /INDEX\s+(CACHED|BUILT):\s+(.+?)\s+\(([0-9.]+)\s+MB,\s+([0-9.]+)\s+ms\)/.exec(stdout);
  const m2 =
    /fns=(\d+)\s+strings=(\d+)\s+\([0-9.]+\s+MB blob\)\s+str_xrefs=(\d+)\s+call_edges=(\d+)\s+cvars=(\d+)/.exec(
      stdout,
    );
  if (!m1) {
    return {
      target,
      ok: false,
      status: "ERROR",
      indexPath: null,
      indexMb: null,
      ms: null,
      fns: null,
      strings: null,
      strXrefs: null,
      callEdges: null,
      cvars: null,
      error: stdout.trim().slice(0, 240) || "unparseable asatool index output",
    };
  }
  return {
    target,
    ok: true,
    status: m1[1] as "CACHED" | "BUILT",
    indexPath: m1[2].trim(),
    indexMb: Number(m1[3]),
    ms: Number(m1[4]),
    fns: m2 ? Number(m2[1]) : null,
    strings: m2 ? Number(m2[2]) : null,
    strXrefs: m2 ? Number(m2[3]) : null,
    callEdges: m2 ? Number(m2[4]) : null,
    cvars: m2 ? Number(m2[5]) : null,
  };
}

/** Fast (<1 ms) header + tail integrity check for `target/asatool-index/sdk-server.json` (30 MB). */
export function verifySdkJsonHeader(sdkPath: string): SdkSummary {
  if (!existsSync(sdkPath)) {
    return {
      path: sdkPath,
      exists: false,
      ok: false,
      sizeMb: null,
      schema: null,
      target: null,
      exeTimestamp: null,
      exeSize: null,
      ueVersion: null,
      error: `SDK file missing at ${sdkPath}`,
    };
  }
  try {
    const st = statSync(sdkPath);
    const sizeMb = Number((st.size / (1024 * 1024)).toFixed(2));
    if (st.size < 64) {
      return {
        path: sdkPath,
        exists: true,
        ok: false,
        sizeMb,
        schema: null,
        target: null,
        exeTimestamp: null,
        exeSize: null,
        ueVersion: null,
        error: `SDK file unexpectedly small (${st.size} B)`,
      };
    }
    const fd = openSync(sdkPath, "r");
    try {
      const headBuf = Buffer.alloc(Math.min(512, st.size));
      readSync(fd, headBuf, 0, headBuf.length, 0);
      const tailLen = Math.min(64, st.size);
      const tailBuf = Buffer.alloc(tailLen);
      readSync(fd, tailBuf, 0, tailLen, st.size - tailLen);

      const head = headBuf.toString("utf8");
      const tail = tailBuf.toString("utf8").trimEnd();
      const getStr = (k: string): string | null => {
        const m = new RegExp(`"${k}"\\s*:\\s*"([^"]*)"`).exec(head);
        return m ? m[1] : null;
      };
      const schemaMatch = /"schema"\s*:\s*(\d+)/.exec(head);
      const schema = schemaMatch ? Number(schemaMatch[1]) : null;
      const target = getStr("target");
      const exeTimestamp = getStr("exe_timestamp");
      const exeSize = getStr("exe_size");
      const ueVersion = getStr("ue_version");
      const hasTypesArray = /"types"\s*:\s*\[/.test(head);
      const endsCleanly = tail.endsWith("}");
      const ok = Boolean(schema && target && hasTypesArray && endsCleanly);

      return {
        path: sdkPath,
        exists: true,
        ok,
        sizeMb,
        schema,
        target,
        exeTimestamp,
        exeSize,
        ueVersion,
        ...(ok ? {} : { error: "SDK JSON missing expected header fields or truncated closing brace" }),
      };
    } finally {
      closeSync(fd);
    }
  } catch (err) {
    return {
      path: sdkPath,
      exists: true,
      ok: false,
      sizeMb: null,
      schema: null,
      target: null,
      exeTimestamp: null,
      exeSize: null,
      ueVersion: null,
      error: err instanceof Error ? err.message : String(err),
    };
  }
}

/** Parse a JSON line emitted by `asatool lint <stream|cvar> --json`. */
export function parseAsatoolLintJson(stdout: string, exitCode: number, stderr = ""): LintSummary {
  const jsonLine = stdout
    .split(/\r?\n/)
    .map((l) => l.trim())
    .find((l) => l.startsWith("{") && l.endsWith("}"));
  if (!jsonLine) {
    return {
      ok: false,
      elapsedMs: null,
      errors: exitCode === 0 ? 0 : 1,
      raw: null,
      error: (stderr || stdout || `exit ${exitCode}`).trim().slice(0, 240),
    };
  }
  try {
    const parsed = JSON.parse(jsonLine) as Record<string, unknown>;
    const ok = Boolean(parsed.ok) && exitCode === 0;
    const elapsedMs = typeof parsed.elapsed_ms === "number" ? parsed.elapsed_ms : null;
    const errors = typeof parsed.errors === "number" ? parsed.errors : ok ? 0 : 1;
    return {
      ok,
      elapsedMs,
      errors,
      raw: parsed,
    };
  } catch (err) {
    return {
      ok: false,
      elapsedMs: null,
      errors: 1,
      raw: null,
      error: err instanceof Error ? err.message : String(err),
    };
  }
}

async function runProcess(argv: string[], cwd = REPO_ROOT): Promise<{ code: number; out: string; err: string }> {
  const p = Bun.spawn(argv, { cwd, stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([
    new Response(p.stdout).text(),
    new Response(p.stderr).text(),
    p.exited,
  ]);
  return { code, out, err };
}

export interface ManifestOptions {
  outPath: string;
  asatoolExe: string;
  sdkServerPath: string;
  forceIndex: boolean;
  json: boolean;
  gcpCachePath?: string;
}

export function parseManifestArgs(argv: string[]): ManifestOptions {
  let outPath = DEFAULT_MANIFEST_OUT;
  let asatoolExe = DEFAULT_ASATOOL_EXE;
  let sdkServerPath = DEFAULT_SDK_SERVER_JSON;
  let forceIndex = false;
  let json = false;

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Error(`Missing value for ${a}`);
      return v;
    };
    if (a === "--out") outPath = path.resolve(next());
    else if (a === "--asatool") asatoolExe = path.resolve(next());
    else if (a === "--sdk-server") sdkServerPath = path.resolve(next());
    else if (a === "--force-index") forceIndex = true;
    else if (a === "--json") json = true;
    else if (a === "--help" || a === "-h") {
      throw new Error(
        "Usage: bun tools/manifest.ts [--out target/asatool-index/manifest.json] [--force-index] [--json]",
      );
    } else {
      throw new Error(`Unknown argument '${a}'`);
    }
  }
  return { outPath, asatoolExe, sdkServerPath, forceIndex, json };
}

export async function generateBuildManifest(opts: ManifestOptions): Promise<BuildManifest> {
  const t0 = performance.now();
  if (!existsSync(opts.asatoolExe)) {
    throw new Error(`asatool.exe not found at ${opts.asatoolExe}; run \`cargo build --release -p asatool\``);
  }

  const idxFlags = opts.forceIndex ? ["--force"] : [];
  const [srvIdxRes, cliIdxRes, streamRes, cvarRes, gitRes] = await Promise.all([
    runProcess([opts.asatoolExe, "index", "server", ...idxFlags]),
    runProcess([opts.asatoolExe, "index", "client", ...idxFlags]),
    runProcess([opts.asatoolExe, "lint", "stream", "--json"]),
    runProcess([opts.asatoolExe, "lint", "cvar", "--json"]),
    runProcess(["git", "rev-parse", "--short", "HEAD"]),
  ]);

  const serverIndex =
    srvIdxRes.code === 0
      ? parseAsatoolIndexOutput("server", srvIdxRes.out)
      : {
          ...parseAsatoolIndexOutput("server", srvIdxRes.out),
          ok: false,
          status: "ERROR" as const,
          error: (srvIdxRes.err || srvIdxRes.out).trim().slice(0, 240),
        };

  const clientIndex =
    cliIdxRes.code === 0
      ? parseAsatoolIndexOutput("client", cliIdxRes.out)
      : {
          ...parseAsatoolIndexOutput("client", cliIdxRes.out),
          ok: false,
          status: "ERROR" as const,
          error: (cliIdxRes.err || cliIdxRes.out).trim().slice(0, 240),
        };

  const sdkServer = verifySdkJsonHeader(opts.sdkServerPath);
  const lintStream = parseAsatoolLintJson(streamRes.out, streamRes.code, streamRes.err);
  const lintCvar = parseAsatoolLintJson(cvarRes.out, cvarRes.code, cvarRes.err);
  const gcp = resolveGcpServerIp(opts.gcpCachePath);

  const manifest: BuildManifest = {
    schema: 1,
    generatedAt: new Date().toISOString(),
    elapsedMs: Number((performance.now() - t0).toFixed(1)),
    gitHead: gitRes.code === 0 ? gitRes.out.trim() || null : null,
    indexes: {
      server: serverIndex,
      client: clientIndex,
    },
    sdkServer,
    lintStream,
    lintCvar,
    gcpServer: {
      vmName: gcp.vmName,
      ip: gcp.ip,
      status: gcp.status,
      source: gcp.source,
    },
  };

  mkdirSync(path.dirname(opts.outPath), { recursive: true });
  const tmpPath = `${opts.outPath}.tmp.${process.pid}`;
  writeFileSync(tmpPath, JSON.stringify(manifest, null, 2) + "\n", "utf8");
  renameSync(tmpPath, opts.outPath);

  return manifest;
}

if (import.meta.main) {
  try {
    const opts = parseManifestArgs(process.argv.slice(2));
    const manifest = await generateBuildManifest(opts);

    if (opts.json) {
      console.log(JSON.stringify(manifest, null, 2));
    } else {
      console.log(`=== ASA BUILD MANIFEST -> ${opts.outPath} (${manifest.elapsedMs} ms) ===`);
      console.log(
        `  server idx: ${manifest.indexes.server.status} (fns=${manifest.indexes.server.fns}, cvars=${manifest.indexes.server.cvars}, ${manifest.indexes.server.ms} ms)`,
      );
      console.log(
        `  client idx: ${manifest.indexes.client.status} (fns=${manifest.indexes.client.fns}, cvars=${manifest.indexes.client.cvars}, ${manifest.indexes.client.ms} ms)`,
      );
      console.log(
        `  sdk-server: ${manifest.sdkServer.ok ? "OK" : "FAIL"} (${manifest.sdkServer.sizeMb ?? 0} MB, UE ${manifest.sdkServer.ueVersion ?? "?"}, TS=${manifest.sdkServer.exeTimestamp ?? "?"})`,
      );
      console.log(
        `  lint stream: ${manifest.lintStream.ok ? "PASS" : "FAIL"} (errors=${manifest.lintStream.errors}, ${manifest.lintStream.elapsedMs ?? "?"} ms)`,
      );
      console.log(
        `  lint cvar:   ${manifest.lintCvar.ok ? "PASS" : "FAIL"} (errors=${manifest.lintCvar.errors}, ${manifest.lintCvar.elapsedMs ?? "?"} ms)`,
      );
      console.log(
        `  gcp server:  ${manifest.gcpServer.vmName} = ${manifest.gcpServer.ip ?? "none"} (${manifest.gcpServer.status ?? "unknown"})`,
      );
    }

    const allOk =
      manifest.indexes.server.ok &&
      manifest.indexes.client.ok &&
      manifest.sdkServer.ok &&
      manifest.lintStream.ok &&
      manifest.lintCvar.ok;
    process.exit(allOk ? 0 : 1);
  } catch (err) {
    console.error(`ERROR: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}
