import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fastArgs } from "./pdb-fast.ts";

const ROOT = resolve(import.meta.dir, "..");

/** A stand-in binary-decompile that records its argv and answers like the real one, plus an ARK folder. */
function rig() {
  const dir = mkdtempSync(join(tmpdir(), "pdb-fast-"));
  const win64 = join(dir, "ShooterGame", "Binaries", "Win64");
  mkdirSync(win64, { recursive: true });
  for (const f of ["ShooterGameServer.exe", "ShooterGameServer.pdb"]) writeFileSync(join(win64, f), "");
  const bin = join(dir, "binary-decompile");
  writeFileSync(bin, `#!/bin/sh
echo "$@" >> "${dir}/calls"
case "$*" in
  *" Tickle") printf 'binary-decompile: no symbol named \`Tickle\`; close matches:\\n  0x00000010  A::Tickle\\n' >&2; exit 1;;
  *" Nothing") printf 'binary-decompile: no symbol named \`Nothing\`\\n' >&2; exit 1;;
  *" Broken") echo 'binary-decompile: run binary-decompile setup' >&2; exit 1;;
  *) echo 'void Stock::Answer(void) {}';;
esac
`);
  chmodSync(bin, 0o755);
  const pdb = (args: string[], env: Record<string, string> = {}) => {
    const p = Bun.spawnSync([process.execPath, join(ROOT, "tools", "pdb-fast.ts"), ...args], {
      env: { ...process.env, ARK_DIR: dir, OPENARK_ENGINE: join(dir, "no-engine"), OPENARK_BINARY_DECOMPILE: bin, ...env },
      stdout: "pipe", stderr: "pipe", timeout: 20_000,
    });
    return { code: p.exitCode, out: String(p.stdout), err: String(p.stderr) };
  };
  return { dir, win64, pdb, calls: () => readFileSync(join(dir, "calls"), "utf8").trim().split("\n") };
}

describe.skipIf(process.platform === "win32")("binary-decompile fast path", () => {
  test("src, symbols, struct and disasm go to binary-decompile with the exe and PDB", () => {
    const r = rig(), exe = join(r.win64, "ShooterGameServer.exe"), pdbFile = join(r.win64, "ShooterGameServer.pdb");
    for (const args of [["src", "A::B"], ["symbols", "Own", "--limit", "5"], ["struct", "FVector"], ["disasm", "A::B", "--lines", "20"]]) {
      const got = r.pdb(["server", ...args]);
      expect(got.out).toContain("Stock::Answer");
      expect(got.code).toBe(0);
    }
    expect(r.calls()).toEqual([
      `decompile ${exe} --pdb ${pdbFile} A::B`,
      `symbols ${pdbFile} --filter Own --limit 5`,
      `struct ${pdbFile} FVector`,
      `disasm ${exe} --pdb ${pdbFile} A::B --count 20`,
    ]);
  });

  test("a part of a name resolves, an unknown one fails without starting Ghidra", () => {
    const r = rig();
    expect(r.pdb(["server", "src", "Tickle"]).code).toBe(0);
    expect(r.calls().at(-1)).toEndWith(" 0x00000010");
    const none = r.pdb(["server", "src", "Nothing"]);
    expect(none.err).toContain("no function matches");
    expect(none.err).not.toContain("Ghidra");
    expect(none.code).toBe(1);
  });

  test("a broken install or no binary-decompile at all falls back to the Ghidra path", () => {
    const r = rig();
    for (const [query, env] of [["Broken", {}], ["A::B", { OPENARK_BINARY_DECOMPILE: "", PATH: "/nonexistent" }]] as const) {
      const got = r.pdb(["server", "src", query], env);
      expect(got.err).toContain("no engine repo at");
      expect(got.code).toBe(1);
    }
  });
});

test("options only pdbscan understands stay with pdbscan while fields/search route to binary-decompile", () => {
  const image = { exe: "e", pdb: "p" };
  expect(fastArgs("disasm", ["0xa860", "1", "--lines"], image)).toBeUndefined();
  expect(fastArgs("struct", ["FVector", "--match", "X"], image)).toBeUndefined();
  expect(fastArgs("fields", ["FVector"], image)).toEqual(["struct", "p", "FVector"]);
  expect(fastArgs("search", ["SetOwner", "--limit", "5"], image)).toEqual(["symbols", "p", "--filter", "SetOwner", "--limit", "5"]);
});
