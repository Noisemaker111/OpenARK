// usage.test.ts — pure-core tests for tools/usage.ts (no transcript access).
import { describe, expect, test } from "bun:test";
import { aggregateEvents, classifyCommand, ranked } from "./usage.ts";

describe("classifyCommand", () => {
  const cases: Array<[string, string]> = [
    ['compute run --no-paid --need cross=x86_64-pc-windows-msvc -- env RUSTFLAGS="-D warnings" cargo xwin check --manifest-path x/Cargo.toml', "compute → cargo xwin check"],
    ['compute --cloud "cargo test --manifest-path crates/ark-vk-pipeline/Cargo.toml"', "compute → cargo test"],
    ["compute status --fast", "compute status"],
    ["compute --help", "compute --help"],
    ["cargo test -p foo", "cargo test"],
    ["cargo xwin check --target x86_64-pc-windows-msvc", "cargo xwin check"],
    ["git status -sb; git log -n 5 --oneline", "git status"],
    ["bun tools/check.ts", "bun tools/check.ts"],
    ["bun tools/vps.ts test ark-vk-pipeline", "bun tools/vps.ts"],
    ["ssh build-box \"hostname; which cargo cargo-xwin\"", "ssh build-box probe"],
    ['ssh build-box "cargo test --manifest-path x"', "ssh build-box run"],
    ["python -c \"import glob; print(1)\"", "python -c probe"],
    ["Get-ChildItem crates/ark-swapchain-interop/src/*.rs", "ps Get-ChildItem"],
    ["(Get-Content crates/x/src/lib.rs).Count", "ps Get-Content"],
    ["Set-Location C:\\Users\\USERNAME\\Projects\\asa-render; git status", "git status"],
    ["cd C:\\Users\\USERNAME\\Projects\\asa-render; cargo test -p x", "cargo test"],
    ["$asatool = 'C:\\x\\asatool.exe'; & $asatool lint cvar", "$asatool lint"],
    ["watch-run ssh build-box \"hostname; which cargo\"", "ssh build-box probe"],
    ['"C:\\pwsh.exe" -Command "rg -n fallback crates/"', "grep/rg"],
    ['nvidia-smi --query-gpu=name --format=csv', "gpu probe"],
    ['$env:RUSTFLAGS="-D warnings"; cargo check -p foo', "cargo check"],
  ];
  for (const [input, expected] of cases) {
    test(expected, () => expect(classifyCommand(input)).toBe(expected));
  }
});

describe("aggregateEvents", () => {
  test("ranks by calls, tracks failures and duplicates", () => {
    const stats = aggregateEvents([
      { tool: "shell", command: "git status", failed: false },
      { tool: "shell", command: "git status", failed: false },
      { tool: "shell", command: "cargo test -p x", failed: true, failSample: "cargo test -p x" },
      { tool: "read", file: "lib.rs", failed: false },
      { tool: "read", file: "lib.rs", failed: false },
    ]);
    expect(stats.events).toBe(5);
    expect(ranked(stats.patternStats)[0]?.key).toBe("git status");
    expect(stats.patternStats.get("cargo test")?.fails).toBe(1);
    expect(stats.exactDupes.get("git status")).toBe(2);
    expect(stats.readFiles.get("lib.rs")).toBe(2);
  });
});
