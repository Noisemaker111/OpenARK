// kit.test.ts — Unit tests for the shared tools/kit helpers (fs, args, paths).
import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { appendJsonl, JsonlLedger, readJsonl, sha256Buffer, sha256File, walkFilesSorted, writeJsonAtomic, writeTextAtomic } from "./fs.ts";
import { formatHelp, parseFlags } from "./args.ts";
import { asaExe, asaGameDir, aseGameDir, aseServerExe, engineDirs, humanSize, repoRoot, steamRoot } from "./paths.ts";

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
