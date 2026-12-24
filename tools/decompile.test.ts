import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { auditRows, checkpointRows, collectParts, decompileFromProject, find, jobArgs, NEED, oneArgs, parseIndex, printSource, sectionCoverage, sha256File } from "./decompile.ts";

const ROOT = resolve(import.meta.dir, "..");
const INDEX = [
  "UNetDriver::TickFlush\t1402733500\tsrc/u/UNetDriver.c\t1\t4\tvoid TickFlush(UNetDriver * this, float DeltaSeconds)",
  "UNetDriver::TickDispatch\t1402733000\tsrc/u/UNetDriver.c\t5\t3\tvoid TickDispatch(UNetDriver * this, float DeltaTime)",
  "UWorld::Tick\t1402700000\tsrc/u/UWorld.c\t1\t3\tvoid Tick(UWorld * this, ELevelTick TickType, float DeltaSeconds)",
].join("\n");

describe("openark decompile", () => {
  test("counts data entries separately even when the decompiler emitted a body", () => {
    const pe = Buffer.alloc(512);
    pe.writeUInt16LE(0x5a4d);
    pe.writeUInt32LE(64,60);
    pe.writeUInt32LE(0x4550,64);
    pe.writeUInt16LE(2,70);
    pe.writeUInt16LE(240,84);
    pe.writeUInt16LE(0x20b,88);
    pe.writeBigUInt64LE(0x140000000n,112);
    for (const offset of [328,368]) {
      pe.writeUInt32LE(16,offset+8);
      pe.writeUInt32LE(offset === 328 ? 0x1000 : 0x2000,offset+12);
    }
    pe.writeUInt32LE(0x20000000,328+36);
    const rows = ["140001000","14000100f","140001010","140002000"].map(address => ({
      address,name:"fn",file:"test.c",line:1,lines:3,signature:"sig",
    }));
    expect(sectionCoverage(pe,rows,[{address:"0x14000100f"}])).toEqual({
      executable:{indexed:2,readable:1},nonExecutable:{indexed:1,readable:1},unmapped:{indexed:1,readable:1},
    });
    expect(() => sectionCoverage(Buffer.alloc(512),rows,[])).toThrow("PE32+");
  });
  test("imports a short final batch once and rejects unsafe or incomplete shipments", () => {
    const src = mkdtempSync(join(tmpdir(),"stream-")), dest = join(src,"local");
    const hash = "a".repeat(64), folder = "parts-"+hash;
    const file = folder+"/1-100";
    mkdirSync(join(src,folder));
    const collect = () => collectParts(src,dest,hash,1,2,3);
    const table = [100,101].map((addr,i) => "fn\t"+addr+"\t"+file+".c\t"+(1+3*i)+"\t3\tsig\n").join("");
    const source = "// fn @ 100\n// sig\none\n// fn @ 101\n// sig\ntwo\n";
    writeFileSync(join(src,file+".c"),source);
    for (const bad of [table.replace(file,"../escape"),table.replace("101","100"),table.split("\n")[0]!]) {
      writeFileSync(join(src,file+".tsv"),bad);
      expect(collect).toThrow();
      expect(checkpointRows(dest,hash)).toHaveLength(0);
    }
    writeFileSync(join(src,file+".tsv"),table);
    expect(collect()).toEqual({added:2,batches:1});
    writeFileSync(join(src,file+".c"),source.replace("two","other"));
    expect(collect().added).toBe(0);
    expect(readFileSync(join(dest,file+".c"),"utf8")).toBe(source);
    expect(auditRows(dest,checkpointRows(dest,hash)).readable).toBe(2);
  });
  test("only published batches count, and recovery must match the failed function", () => {
    const dir = mkdtempSync(join(tmpdir(),"parts-")), hash = "a".repeat(64);
    const part = "parts-"+hash, base = join(dir,part);
    mkdirSync(join(base,"recovered"),{recursive:true});
    const row = "f\tabc\t"+part+"/0-abc.c\t1\t4\tvoid f()\n";
    writeFileSync(join(base,"batch.tmp"),row);
    expect(checkpointRows(dir,hash)).toHaveLength(0);
    writeFileSync(join(base,"0-abc.c"),"// f @ abc\n// void f()\n// not decompiled: timeout\n\n");
    writeFileSync(join(base,"0-abc.tsv"),row);
    const rows = checkpointRows(dir,hash);
    expect(find(rows,"0xABC")).toHaveLength(1);
    expect(auditRows(dir,rows).readable).toBe(0);
    const recovery = join(base,"recovered","abc.c");
    writeFileSync(recovery,"// other @ abc\n// void f()\nvoid f(){}\n");
    expect(auditRows(dir,rows).readable).toBe(0);
    writeFileSync(recovery,"// f @ abc\n// void f()\n\nvoid f(){}\n");
    expect(auditRows(dir,rows).readable).toBe(1);
    expect(() => auditRows(dir,rows.concat(rows))).toThrow("Duplicate address");
  });
  test("a name finds its function, a part of a name finds every match", () => {
    const rows = parseIndex(INDEX);
    expect(rows[0]).toEqual({ name: "UNetDriver::TickFlush", address: "1402733500", file: "src/u/UNetDriver.c", line: 1, lines: 4, signature: "void TickFlush(UNetDriver * this, float DeltaSeconds)" });
    expect(find(rows, "UNetDriver::TickFlush").map((r) => r.name)).toEqual(["UNetDriver::TickFlush"]);
    expect(find(rows, "tick").length).toBe(3);
    expect(find(rows, "unetdriver::tick").map((r) => r.name)).toEqual(["UNetDriver::TickFlush", "UNetDriver::TickDispatch"]);
    expect(find(rows, "Nothing")).toEqual([]);
  });

  test("src prints the function's lines from the engine repo's decompile", () => {
    const engine = mkdtempSync(join(tmpdir(), "engine-"));
    mkdirSync(join(engine, "decompile", "server", "src", "u"), { recursive: true });
    writeFileSync(join(engine, "decompile", "server", "index.tsv"), INDEX);
    writeFileSync(join(engine, "decompile", "server", "src", "u", "UNetDriver.c"), "// flush\nvoid TickFlush() {\n  x();\n}\n// dispatch\nvoid TickDispatch() {\n}\n");
    const out: string[] = [];
    const log = console.log;
    console.log = (s: string) => out.push(s);
    try {
      expect(printSource("server", "UNetDriver::TickFlush", engine)).toBe(0);
    } finally {
      console.log = log;
    }
    expect(out[1]).toBe("// flush\nvoid TickFlush() {\n  x();\n}");
    expect(printSource("client", "UNetDriver::TickFlush", engine)).toBe(1);
  });

  test("rejects absent target inputs before starting Ghidra", () => {
    const cwd = mkdtempSync(join(tmpdir(), "decompile-inputs-"));
    writeFileSync(join(cwd, "run.sh"), readFileSync(join(ROOT, "tools/decompile/run.sh"), "utf8").replaceAll("\r\n", "\n"));
    mkdirSync(join(cwd, "in"));
    writeFileSync(join(cwd, "in", "ShooterGame.exe"), "client");
    for (const [target, expected] of [["client", "ShooterGame.pdb"], ["server", "ShooterGameServer.exe"], ["other", "invalid target"]] as const) {
      const bash = process.platform === "win32" ? "C:/Program Files/Git/bin/bash.exe" : "bash";
      const p = Bun.spawnSync([bash, "run.sh", target], { cwd });
      expect(p.exitCode).toBe(target === "other" ? 2 : 1);
      expect(p.stderr.toString()).toContain(expected);
    }
  });

  test("the job asks compute for its RAM and brings back only its target's decompile", () => {
    expect(jobArgs("server")).toEqual(["--need", NEED, "--out", "decompile/server/**", "bash", "job/run.sh", "server"]);
    // No exe name in the args: compute's OS guess pins any line naming ShooterGame.exe to Windows.
    expect(jobArgs("client").some((a) => /\.exe$/i.test(a))).toBe(false);
    const run = readFileSync(join(ROOT, "tools", "decompile", "run.sh"), "utf8");
    // Ghidra 12.2 needs Java 25; the script fetches one when the machine has none.
    expect(run).toContain("temurin25-binaries");
    expect(run).toContain("-import ");
    expect(run).toContain("-noanalysis -readOnly");
    expect(run).toContain("-postScript ExportDecompiled.java");
    expect(run).toContain('out="$repo/decompile/$target"');
    expect(run).toContain('mv "$proj" "$out/project"');
    const one = oneArgs("/p", "ShooterGameServer.exe", "UNetDriver::TickFlush", "/tmp/out.c");
    expect(one).toContain("-noanalysis");
    expect(one).toContain("-readOnly");
    expect(one).toContain("DecompileOne.java");
    const tmp = mkdtempSync(join(tmpdir(), "sha-"));
    const f = join(tmp, "x.bin");
    writeFileSync(f, "hello");
    expect(sha256File(f)).toBe("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
    expect(decompileFromProject(tmp, "ShooterGameServer.exe", "foo", "server")).toBeUndefined();
  });
});

test("the `src` verb openark-cli hands off to answers by itself, even with no decompile at all", () => {
  const engine = mkdtempSync(join(tmpdir(), "no-engine-"));
  const p = Bun.spawnSync([process.execPath, join(ROOT, "tools", "decompile.ts"), "src", "server", "UWorld::Tick"], {
    env: { ...process.env, OPENARK_ENGINE: engine, OPENARK_BINARY_DECOMPILE: "off" }, stdout: "pipe", stderr: "pipe", timeout: 20_000,
  });
  expect(String(p.stderr)).toContain("no server decompile at");
  expect(p.exitCode).toBe(1);
});
