// kit.test.ts — Unit tests for the shared tools/kit helpers (fs, args, paths).
import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { appendJsonl, JsonlLedger, readJsonl, sha256Buffer, sha256File, walkFilesSorted, writeJsonAtomic, writeTextAtomic } from "./fs.ts";
import { formatHelp, parseFlags } from "./args.ts";
import { asaExe, asaGameDir, aseGameDir, aseServerExe, engineDirs, humanSize, repoRoot, steamRoot } from "./paths.ts";
import { appendLedgerRecordsCore, loadLedgerCore, makeCellTargets, validateGrindRecord, type GrindRecord } from "./grind-core.ts";
import { decodePngRgbaCore } from "./parity-png.ts";
import { computeTileDiff } from "./parity.ts";
import { normalizeServerHostCore, parseSha256SumsCore, verifySha256SumsFileCore } from "./thin-core.ts";
import * as runKit from "./run.ts";
import { deflateSync } from "node:zlib";

const tmpDirs: string[] = [];
function tmpDir(): string {
  const d = mkdtempSync(path.join(tmpdir(), "openark-kit-test-"));
  tmpDirs.push(d);
  return d;
}
afterEach(() => {
  for (const d of tmpDirs.splice(0)) { try { rmSync(d, { recursive: true, force: true }); } catch { /* best effort */ } }
});

describe("fs.ts", () => {
  test("sha256Buffer/sha256File match the known empty-string digest", () => {
    const empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    expect(sha256Buffer(new Uint8Array(0))).toBe(empty);
    expect(sha256Buffer(Buffer.from("abc", "utf8"))).toBe("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    const f = path.join(tmpDir(), "abc.txt");
    writeFileSync(f, "abc", "utf8");
    expect(sha256File(f)).toBe(sha256Buffer(Buffer.from("abc", "utf8")));
  });

  test("writeJsonAtomic writes pretty JSON + newline, creates dirs, leaves no temp, overwrites", () => {
    const out = path.join(tmpDir(), "nested", "report.json");
    writeJsonAtomic(out, { a: 1, b: [true] });
    expect(readFileSync(out, "utf8")).toBe(`${JSON.stringify({ a: 1, b: [true] }, null, 2)}\n`);
    expect(readdirSync(path.dirname(out)).filter((n) => n.includes(".tmp-"))).toEqual([]);
    writeJsonAtomic(out, { a: 2 });
    expect(JSON.parse(readFileSync(out, "utf8"))).toEqual({ a: 2 });
    expect(readdirSync(path.dirname(out))).toEqual(["report.json"]);
  });

  test("writeJsonAtomic honors a custom indent", () => {
    const out = path.join(tmpDir(), "compact.json");
    writeJsonAtomic(out, { a: 1 }, 0);
    expect(readFileSync(out, "utf8")).toBe(`{"a":1}\n`);
  });

  test("writeTextAtomic round-trips exact text", () => {
    const out = path.join(tmpDir(), "note.txt");
    writeTextAtomic(out, "line1\r\nline2\n");
    expect(readFileSync(out, "utf8")).toBe("line1\r\nline2\n");
  });

  test("walkFilesSorted returns sorted POSIX relative paths; missing dir -> []", () => {
    const root = tmpDir();
    expect(walkFilesSorted(path.join(root, "missing"))).toEqual([]);
    mkdirSync(path.join(root, "sub", "deep"), { recursive: true });
    writeFileSync(path.join(root, "b.txt"), "b");
    writeFileSync(path.join(root, "a.txt"), "a");
    writeFileSync(path.join(root, "sub", "c.txt"), "c");
    writeFileSync(path.join(root, "sub", "deep", "d.txt"), "d");
    expect(walkFilesSorted(root)).toEqual(["a.txt", "b.txt", "sub/c.txt", "sub/deep/d.txt"]);
  });

  test("JsonlLedger: tolerant read, append, dedup (appendOnce/deduped/has)", () => {
    const dir = tmpDir();
    const file = path.join(dir, "ledger.jsonl");
    const ledger = new JsonlLedger<{ id: string; v: number }>(file);
    expect(ledger.readAll()).toEqual([]);
    expect(readJsonl(file)).toEqual([]);

    ledger.append({ id: "a", v: 1 });
    expect(ledger.appendOnce({ id: "b", v: 2 }, (e) => e.id)).toBe(true);
    expect(ledger.appendOnce({ id: "b", v: 99 }, (e) => e.id)).toBe(false);
    expect(ledger.has("a", (e) => e.id)).toBe(true);
    expect(ledger.has("zzz", (e) => e.id)).toBe(false);

    // Tolerate blank + malformed lines written behind the ledger's back.
    writeFileSync(file, `${readFileSync(file, "utf8")}\nnot json\n{"id":"a","v":3}\n`, "utf8");
    expect(ledger.readAll()).toEqual([{ id: "a", v: 1 }, { id: "b", v: 2 }, { id: "a", v: 3 }]);
    expect(ledger.deduped((e) => e.id)).toEqual([{ id: "a", v: 1 }, { id: "b", v: 2 }]);

    appendJsonl(file, { id: "c", v: 4 });
    expect(readJsonl<{ id: string }>(file).map((e) => e.id)).toEqual(["a", "b", "a", "c"]);
    expect(existsSync(file)).toBe(true);
  });
});

describe("args.ts", () => {
  const spec = {
    out: { type: "string", default: "report.json", help: "Output path" },
    verbose: { type: "boolean", default: false, help: "Verbose logs" },
    retries: { type: "number", default: 3 },
    tag: { type: "string[]", default: [] as string[] },
    name: { type: "string" },
  } as const;

  test("defaults applied; --flag=v and --flag v forms; repeatable accumulates", () => {
    const { values, positional, help } = parseFlags(["--out=dist/x.json", "--retries", "5", "--verbose", "--tag", "a", "--tag=b", "pos1"], spec);
    expect(values.out).toBe("dist/x.json");
    expect(values.retries).toBe(5);
    expect(values.verbose).toBe(true);
    expect(values.tag).toEqual(["a", "b"]);
    expect(values.name).toBeUndefined();
    expect(positional).toEqual(["pos1"]);
    expect(help).toBe(false);
  });

  test("boolean =false form, -- terminator, and --help detection", () => {
    const r = parseFlags(["--verbose=false", "--", "--not-a-flag", "-x"], spec);
    expect(r.values.verbose).toBe(false);
    expect(r.values.out).toBe("report.json");
    expect(r.positional).toEqual(["--not-a-flag", "-x"]);
    expect(parseFlags(["--help"], spec).help).toBe(true);
    expect(parseFlags(["-h"], spec).help).toBe(true);
    expect(parseFlags(["--", "--help"], spec).help).toBe(false);
  });

  test("unknown flag, missing value, bad number, bad boolean all throw", () => {
    expect(() => parseFlags(["--nope"], spec)).toThrow(/unknown flag --nope/);
    expect(() => parseFlags(["--out"], spec)).toThrow(/missing value for --out/);
    expect(() => parseFlags(["--retries=abc"], spec)).toThrow(/invalid number for --retries/);
    expect(() => parseFlags(["--verbose=maybe"], spec)).toThrow(/invalid boolean for --verbose/);
  });

  test("formatHelp lists flags, types, and defaults", () => {
    const text = formatHelp(spec, { title: "My Tool", usage: "bun tool.ts [flags]" });
    expect(text).toContain("My Tool");
    expect(text).toContain("Usage: bun tool.ts [flags]");
    expect(text).toContain("--out");
    expect(text).toContain("Output path");
    expect(text).toContain("default: report.json");
    expect(text).toContain("--retries <number>");
    expect(text).toContain("--tag <string>...");
    expect(text).toContain("--help");
  });
});

describe("paths.ts", () => {
  test("repoRoot resolves to the checkout root from this file and from a file URL", () => {
    const root = repoRoot();
    expect(existsSync(path.join(root, "tools", "kit", "paths.ts"))).toBe(true);
    expect(existsSync(path.join(root, "asa-render"))).toBe(true);
    expect(repoRoot(import.meta.url)).toBe(root);
    expect(path.basename(root)).not.toBe("kit");
  });

  test("humanSize matches openark-shared units", () => {
    expect(humanSize(0)).toBe("0 B");
    expect(humanSize(512)).toBe("512 B");
    expect(humanSize(1024)).toBe("1.0 KiB");
    expect(humanSize(1536)).toBe("1.5 KiB");
    expect(humanSize(1024 * 1024)).toBe("1.00 MiB");
    expect(humanSize(1024 * 1024 * 1024)).toBe("1.00 GiB");
  });

  test("engineDirs points at in-repo product dirs", () => {
    const d = engineDirs("/repo");
    expect(d.games).toBe(path.join("/repo", "games"));
    expect(d.helpers).toBe(path.join("/repo", "helpers"));
    expect(d.asaRender).toBe(path.join("/repo", "asa-render"));
    expect(d.arkRender).toBe(path.join("/repo", "ark-render"));
    expect(engineDirs().asaRender).toBe(path.join(repoRoot(), "asa-render"));
  });

  test("steam/game dirs honor env overrides and default under the Steam root", () => {
    const env = { STEAM_ROOT: "D:\\Steam", ARK_DIR: "E:\\Games\\ARK" };
    expect(steamRoot(env)).toBe("D:\\Steam");
    expect(steamRoot({ OPENARK_STEAM_ROOT: "F:\\Steam" })).toBe("F:\\Steam");
    expect(aseGameDir(env)).toBe("E:\\Games\\ARK");
    expect(asaGameDir(env)).toBe(path.join("D:\\Steam", "steamapps", "common", "ARK Survival Ascended"));
    expect(asaGameDir({ ASA_DIR: "G:\\ASA" })).toBe("G:\\ASA");
    expect(aseServerExe(env)).toBe(path.join("E:\\Games\\ARK", "ShooterGame", "Binaries", "Win64", "ShooterGameServer.exe"));
    expect(asaExe({ ARK_ASA_DIR: "H:\\ASA" })).toBe(path.join("H:\\ASA", "ShooterGame", "Binaries", "Win64", "ArkAscended.exe"));
  });
});

function grindRecord(tag = "t1"): GrindRecord {
  return {
    ts: "2026-12-11T00:00:00.000Z",
    commit: "abc1234",
    side: "client",
    tier: "idle",
    tag,
    source: "test\\seed",
    gpu: { ms: 1, vramMb: 1024, vramBudgetMb: 8192, spillMb: 0, passes: null },
    ram: { wsMb: 2048, privMb: 1024, peakWsMb: 2048 },
    cpu: { pct: null, cores: 8, gtMs: 2, rtMs: 1, rhiMs: null, gtCpuPct: null },
    fps: { mean: 120, p50Ms: 8, p95Ms: 10, low1Pct: 100, maxMs: 12, hitches25: 0, stalls: 0 },
    latency: { frameP50Ms: 8, streamP50Us: null, streamMbS: null, wanRttMs: null, saveWorldMs: null, rconMs: null },
  };
}

describe("grind-core.ts", () => {
  test("validateGrindRecord accepts a full record and rejects bad side/tier/sections", () => {
    expect(validateGrindRecord(grindRecord()).ok).toBe(true);
    expect(validateGrindRecord({ ...grindRecord(), side: "both" })).toEqual({ ok: false, error: "invalid side 'both'" });
    expect(validateGrindRecord({ ...grindRecord(), tier: "turbo" })).toEqual({ ok: false, error: "invalid tier 'turbo'" });
    expect(validateGrindRecord({ ...grindRecord(), gpu: null })).toEqual({ ok: false, error: "missing section 'gpu'" });
    expect(validateGrindRecord(null)).toEqual({ ok: false, error: "record must be an object" });
  });

  test("ledger append dedups by recordDedupKey and normalizes source paths", () => {
    const ledger = path.join(tmpDir(), "grind-ledger.jsonl");
    const rec = grindRecord("seed-a");
    expect(appendLedgerRecordsCore(ledger, [rec], { dedup: true })).toEqual({ added: 1, skipped: 0, total: 1 });
    expect(appendLedgerRecordsCore(ledger, [rec], { dedup: true })).toEqual({ added: 0, skipped: 1, total: 1 });
    expect(appendLedgerRecordsCore(ledger, [grindRecord("seed-b")], { dedup: true })).toEqual({ added: 1, skipped: 0, total: 2 });
    // Without dedup the same record appends again.
    expect(appendLedgerRecordsCore(ledger, [rec])).toEqual({ added: 1, skipped: 0, total: 3 });
    const loaded = loadLedgerCore(ledger);
    expect(loaded).toHaveLength(3);
    expect(loaded[0].source).toBe("test/seed");
    expect(loadLedgerCore(path.join(tmpDir(), "missing.jsonl"))).toEqual([]);
  });

  test("invalid record invokes the engine onInvalid error factory", () => {
    const ledger = path.join(tmpDir(), "grind-ledger.jsonl");
    const bad = { ...grindRecord("bad"), fps: { ...grindRecord().fps, mean: "fast" } } as unknown as GrindRecord;
    expect(() =>
      appendLedgerRecordsCore(ledger, [bad], {
        onInvalid: (m) => {
          throw new Error(`custom:${m}`);
        },
      }),
    ).toThrow(/custom:refusing to write invalid GrindRecord \(client:idle:bad\): invalid numeric value at fps\.mean: fast/);
    expect(loadLedgerCore(ledger)).toEqual([]);
  });

  test("makeCellTargets parameterizes only the engine-varying values", () => {
    const asa = makeCellTargets({ clientStreamP50Us: 100, serverStretchFps: 30 });
    const ase = makeCellTargets({ clientStreamP50Us: 500, serverStretchFps: 120 });
    expect(asa["client:load"].maxStreamP50Us).toBe(100);
    expect(ase["client:heavy"].maxStreamP50Us).toBe(500);
    expect(asa["server:load"].stretchFps).toBe(30);
    expect(ase["server:heavy"].stretchFps).toBe(120);
    expect(asa["server:idle"].stretchFps).toBe(30);
    expect(ase["client:idle"]).toEqual(asa["client:idle"]);
  });
});

function crc32(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (const b of bytes) {
    crc ^= b;
    for (let k = 0; k < 8; k++) crc = (crc & 1) !== 0 ? (crc >>> 1) ^ 0xedb88320 : crc >>> 1;
  }
  return (crc ^ 0xffffffff) >>> 0;
}
function pngChunk(type: string, data: Uint8Array): Uint8Array {
  const out = new Uint8Array(12 + data.length);
  const view = new DataView(out.buffer);
  view.setUint32(0, data.length);
  out.set(Buffer.from(type, "ascii"), 4);
  out.set(data, 8);
  view.setUint32(8 + data.length, crc32(out.subarray(4, 8 + data.length)));
  return out;
}
function tinyRgbPng(w: number, h: number, rgb: Uint8Array): Uint8Array {
  const ihdr = new Uint8Array(13);
  const iv = new DataView(ihdr.buffer);
  iv.setUint32(0, w);
  iv.setUint32(4, h);
  ihdr[8] = 8; // bitDepth
  ihdr[9] = 2; // colorType RGB
  const raw = new Uint8Array(h * (1 + w * 3));
  for (let y = 0; y < h; y++) {
    raw[y * (1 + w * 3)] = 0; // filter: none
    raw.set(rgb.subarray(y * w * 3, (y + 1) * w * 3), y * (1 + w * 3) + 1);
  }
  const sig = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const parts = [sig, pngChunk("IHDR", ihdr), pngChunk("IDAT", deflateSync(raw)), pngChunk("IEND", new Uint8Array(0))];
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let off = 0;
  for (const p of parts) {
    out.set(p, off);
    off += p.length;
  }
  return out;
}

describe("parity core (parity-png.ts + parity.ts)", () => {
  test("decodes a tiny synthetic RGB PNG to RGBA (both error dialects)", () => {
    const rgb = new Uint8Array([255, 0, 0, 0, 255, 0, 0, 0, 255, 10, 20, 30]);
    const png = tinyRgbPng(2, 2, rgb);
    for (const verboseErrors of [true, false]) {
      const img = decodePngRgbaCore(png, { verboseErrors });
      expect(img.width).toBe(2);
      expect(img.height).toBe(2);
      expect([...img.rgba]).toEqual([255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 10, 20, 30, 255]);
    }
    expect(() => decodePngRgbaCore(new Uint8Array([1, 2, 3]))).toThrow("Invalid PNG signature");
  });

  test("tile diff is clean for identical tiny frames and fails on a changed pixel", () => {
    const a = decodePngRgbaCore(tinyRgbPng(2, 2, new Uint8Array([200, 100, 50, 200, 100, 50, 200, 100, 50, 200, 100, 50])));
    const same = computeTileDiff(a.rgba, a.rgba, 2, 2);
    expect(same.pass).toBe(true);
    expect(same.worstTileError).toBe(0);
    const changed = Uint8Array.from(a.rgba);
    changed[0] = 0;
    changed[1] = 0;
    changed[2] = 255;
    const diff = computeTileDiff(a.rgba, changed, 2, 2, { threshold: 0.01 });
    expect(diff.pass).toBe(false);
    expect(diff.worstTileError).toBeGreaterThan(0.01);
    expect(diff.reason).toContain("FAIL:");
  });
});

describe("thin-core.ts", () => {
  test("parseSha256SumsCore preserves per-engine unsafe-path rules", () => {
    const sha = "a".repeat(64);
    const dotdot = `${sha}  ../evil.dll\n`;
    const drive = `${sha}  C:/evil.dll\n`;
    const dotdotName = `${sha}  a..b.dll\n`;
    const good = `${sha}  VERSION.dll\n`;
    for (const variant of ["asa", "ase"] as const) {
      expect(parseSha256SumsCore(good, variant).errors).toEqual([]);
      expect(parseSha256SumsCore(dotdot, variant).errors).toEqual([`Unsafe path in SHA256SUMS: '../evil.dll'`]);
    }
    expect(parseSha256SumsCore(drive, "ase").errors).toEqual([`Unsafe path in SHA256SUMS: 'C:/evil.dll'`]);
    expect(parseSha256SumsCore(drive, "asa").errors).toEqual([]);
    expect(parseSha256SumsCore(dotdotName, "asa").errors).toEqual([`Unsafe path in SHA256SUMS: 'a..b.dll'`]);
    expect(parseSha256SumsCore(dotdotName, "ase").errors).toEqual([]);
  });

  test("verifySha256SumsFileCore passes good sums and fails closed on tamper/missing", () => {
    const root = tmpDir();
    mkdirSync(path.join(root, "sub"), { recursive: true });
    writeFileSync(path.join(root, "VERSION.dll"), "payload-v1", "utf8");
    writeFileSync(path.join(root, "sub", "note.txt"), "hello", "utf8");
    const sums = [
      `${sha256Buffer(Buffer.from("payload-v1", "utf8"))}  VERSION.dll`,
      `${sha256Buffer(Buffer.from("hello", "utf8"))}  sub/note.txt`,
    ].join("\n") + "\n";
    writeFileSync(path.join(root, "SHA256SUMS.txt"), sums, "utf8");
    for (const variant of ["asa", "ase"] as const) {
      const ok = verifySha256SumsFileCore(root, path.join(root, "SHA256SUMS.txt"), ["VERSION.dll", "sub/note.txt"], variant);
      expect(ok).toEqual({ ok: true, checked: 2, errors: [] });
    }
    // Tamper: fail closed with a mismatch error naming the file.
    writeFileSync(path.join(root, "VERSION.dll"), "payload-v2", "utf8");
    const bad = verifySha256SumsFileCore(root, path.join(root, "SHA256SUMS.txt"), [], "ase");
    expect(bad.ok).toBe(false);
    expect(bad.errors.some((e) => e.startsWith("SHA-256 mismatch for VERSION.dll:"))).toBe(true);
    // Missing sums file / missing required entry / missing payload all fail closed.
    expect(verifySha256SumsFileCore(root, path.join(root, "NOPE.txt"), [], "asa").ok).toBe(false);
    const missingReq = verifySha256SumsFileCore(root, path.join(root, "SHA256SUMS.txt"), ["ghost.dll"], "asa");
    expect(missingReq.ok).toBe(false);
    expect(missingReq.errors).toContain("Required file missing from SHA256SUMS.txt: ghost.dll");
    rmSync(path.join(root, "sub", "note.txt"));
    const missingFile = verifySha256SumsFileCore(root, path.join(root, "SHA256SUMS.txt"), [], "ase");
    expect(missingFile.errors).toContain("Missing checksummed file: sub/note.txt");
  });

  test("normalizeServerHostCore defaults and validates via the engine error factory", () => {
    const makeError = (m: string, code: number) => Object.assign(new Error(m), { code });
    const opts = { defaultPort: 7777, emptyHint: "expected <ip:7777>", invalidExample: "147.135.6.166:7777", makeError };
    expect(normalizeServerHostCore("example.com", opts)).toBe("example.com:7777");
    expect(normalizeServerHostCore("example.com:7877", opts)).toBe("example.com:7877");
    expect(() => normalizeServerHostCore("  ", opts)).toThrow("--server cannot be empty (expected <ip:7777>)");
    expect(() => normalizeServerHostCore("bad host:99999", opts)).toThrow(/Invalid --server 'bad host:99999'/);
  });
});

describe("run.ts (kit re-export)", () => {
  test("re-exports the ASA lib/run API surface", () => {
    for (const name of ["exec", "step", "need", "verify", "waitFor", "spawn", "main", "parallel", "fresh", "watchRun", "onCleanup"] as const) {
      expect(typeof runKit[name]).toBe("function");
    }
    expect(typeof runKit.Failure).toBe("function");
    expect(new runKit.Failure("x", 2).code).toBe(2);
  });
});
