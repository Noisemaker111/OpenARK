import { describe, expect, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildScript, extractModule, mapFacts, nameOffset, parseResults, portMeta, recordingPath, replayScript, slimMap, summarize } from "./difftest.ts";

const TYPES = [
  "S\tAShooterGameState\t0xb90\tAGameState@0x0,IHUDInterface@0x540",
  "S\tAGameState\t0x540\tAInfo@0x0",
  "LS\tAShooterGameState\t0xb88\t/Script/ShooterGame.ShooterGameState",
  "LF\tAShooterGameState\tNetworkTime\t0x598\t-\tr",
  "LF\tAShooterGameState\tNumNPC\t0x540\t-\tr",
  "LF\tAGameState\tElapsedTime\t0x3f0\t-\tr",
].join("\n");
const SYMBOLS = "R\tAShooterGameState::GetNetworkTimeDelta\t0xd8e610\nL\tAShooterGameState::GetNetworkTimeDelta\t0xedd620\n";

describe("difftest", () => {
  test("the port's metadata and the map's facts", () => {
    const m = portMeta('[package]\nname = "port-x"\n[package.metadata.difftest]\nfunction = "AShooterGameState::GetNetworkTimeDelta"\nret = "f64"\nclasses = ["AShooterGameState"]\n');
    expect(m).toEqual({ crate: "port-x", fn: "AShooterGameState::GetNetworkTimeDelta", ret: "f64", classes: ["AShooterGameState"] });
    expect(() => portMeta('[package]\nname = "p"\n')).toThrow("metadata.difftest");
    const f = mapFacts(TYPES, SYMBOLS, m.fn);
    expect(f.addr).toBe(0xedd620);
    expect(f.thisSize).toBe(0xb88);
    expect(f.fields.map((x) => x.name)).toEqual(["ElapsedTime", "NumNPC", "NetworkTime"]);
    expect(nameOffset(f.fields, 0x598)).toBe("NetworkTime");
    expect(nameOffset(f.fields, 0x59c)).toBe("NetworkTime+0x4");
    expect(nameOffset(f.fields, 0x10)).toBe("+0x10");
    expect(() => mapFacts(TYPES, SYMBOLS, "AShooterGameState::Nope")).toThrow("no Linux address");
  });

  test("slim map keeps the full crate's module paths", () => {
    const src = "//! x\npub mod AShooterGameState {\n    pub const SIZE: usize = 0xb90;\n    pub mod linux {\n        pub const NetworkTime: usize = 0x598;\n    }\n}\npub mod AShooterGameStateB {\n}\n";
    expect(extractModule(src, "AShooterGameState")).toBe("pub mod AShooterGameState {\n    pub const SIZE: usize = 0xb90;\n    pub mod linux {\n        pub const NetworkTime: usize = 0x598;\n    }\n}\n");
    expect(extractModule(src, "AShooter")).toBeUndefined();
    const dir = mkdtempSync(join(tmpdir(), "difftest-").replace(/\\/g, "/"));
    writeFileSync(join(dir, "a.rs"), src);
    const lib = slimMap(dir, ["AShooterGameState"]);
    expect(lib).toContain("pub mod types {\npub mod AShooterGameState {");
    expect(lib).not.toContain("AShooterGameStateB");
    expect(() => slimMap(dir, ["UNope"])).toThrow("no type UNope");
  });

  test("build script writes every file and names the .so", () => {
    const s = buildScript("/w/ports/port-x", { "port/src/lib.rs": "fn main() {}\n" }, "port-x");
    expect(s).toContain(Buffer.from("fn main() {}\n").toString("base64"));
    expect(s).toContain("'/w/ports/port-x/port/src/lib.rs'");
    expect(s).toContain("echo \"PORT_SO /w/ports/port-x/target/release/libport_x.so\"");
  });

  test("results parse and name the differing fields", () => {
    const text = [
      "# difftest addr=0xedd620 symbol=port ret=F64 this=0xb88 seen=40 compared=3 secs=2.0",
      "call 1 same 0000000000000040 fork_us=900 port_us=3 stock_us=1",
      "call 2 diff ret=0000000000000040/0000000000000000 this= fork_us=1100 port_us=2 stock_us=1",
      "call 3 diff ret=same this=0x598:00/01,0x5a0:0000/ffff fork_us=1000 port_us=2 stock_us=1",
    ].join("\n");
    const { header, calls } = parseResults(text);
    expect(header).toContain("seen=40");
    expect(calls.map((c) => c.kind)).toEqual(["same", "diff", "diff"]);
    expect(calls[1]!.ret).toEqual(["0000000000000040", "0000000000000000"]);
    expect(calls[2]!.ranges).toEqual([
      { off: 0x598, stock: "00", port: "01" },
      { off: 0x5a0, stock: "0000", port: "ffff" },
    ]);
    const lines = summarize(calls, mapFacts(TYPES, SYMBOLS, "AShooterGameState::GetNetworkTimeDelta").fields);
    expect(lines[0]).toBe("3 calls compared: 1 same, 2 differ, 0 crashed, 0 hung, 0 lost");
    expect(lines[1]).toBe("median per compared call: fork 1000 µs, stock 1 µs, port 2 µs");
    expect(lines[2]).toBe("fields that differ: NetworkTime (1 calls), NetworkTime+0x8 (1 calls)");
    expect(lines[3]).toContain("returned 2 stock vs 0 port");
  });

  test("replay script checks runner, recording, optional build, and runs difftest_replay", () => {
    expect(recordingPath("port-x", "/repo").replace(/\\/g, "/")).toBe("/repo/target/difftest/recordings/port-x.bin");
    const withBuild = replayScript({
      dir: "/w/ports/port-x",
      files: { "port/src/lib.rs": "fn x() {}\n" },
      crate: "port-x",
      runner: "/w/target/release/difftest_replay",
      remoteRec: "/w/ports/recordings/port-x-abc.bin",
      symbol: "port",
      timeoutMs: 1500,
    });
    expect(withBuild).toContain("[ -x '/w/target/release/difftest_replay' ] || exit 42");
    expect(withBuild).toContain("[ -f '/w/ports/recordings/port-x-abc.bin' ] || exit 43");
    expect(withBuild).toContain("cargo build --release -q");
    expect(withBuild).toContain("'/w/target/release/difftest_replay' '/w/ports/recordings/port-x-abc.bin' '/w/ports/port-x/target/release/libport_x.so' 'port' --timeout-ms 1500");

    const noBuildWithUpload = replayScript({
      dir: "/w/ports/port-x",
      crate: "port-x",
      runner: "/w/target/release/difftest_replay",
      remoteRec: "/w/ports/recordings/port-x-abc.bin",
      recBase64: "T0FESUZGMDE=",
      symbol: "port_windows_offset",
      timeoutMs: 2000,
    });
    expect(noBuildWithUpload).not.toContain("cargo build");
    expect(noBuildWithUpload).toContain("T0FESUZGMDE=");
    expect(noBuildWithUpload).toContain("'port_windows_offset'");
  });
});
