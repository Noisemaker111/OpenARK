// manifest.test.ts — Offline unit tests for tools/manifest.ts parsers & SDK header verification.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  parseAsatoolIndexOutput,
  parseAsatoolLintJson,
  parseManifestArgs,
  verifySdkJsonHeader,
} from "./manifest";

describe("tools/manifest.ts", () => {
  test("parses asatool index stdout accurately", () => {
    const sample = [
      "INDEX CACHED: target\\asatool-index\\ArkAscended-8b49aecb.asaindex (38.24 MB, 1.4 ms)",
      "  fns=722575  strings=684210 (18.42 MB blob)  str_xrefs=1290441  call_edges=2884012  cvars=8109",
    ].join("\n");
    const parsed = parseAsatoolIndexOutput("client", sample);
    expect(parsed.ok).toBe(true);
    expect(parsed.status).toBe("CACHED");
    expect(parsed.indexMb).toBe(38.24);
    expect(parsed.ms).toBe(1.4);
    expect(parsed.fns).toBe(722575);
    expect(parsed.cvars).toBe(8109);
  });

  test("verifies valid and truncated sdk-server.json headers cleanly", () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "asa-manifest-test-"));
    try {
      const goodPath = path.join(tmp, "sdk-server.json");
      writeFileSync(
        goodPath,
        JSON.stringify({
          schema: 1,
          target: "server",
          exe_timestamp: "0x374BDDC8",
          exe_size: "0x0CD92000",
          ue_version: "5.8.3",
          types: [{ name: "UObject" }],
        }),
      );
      const good = verifySdkJsonHeader(goodPath);
      expect(good.ok).toBe(true);
      expect(good.schema).toBe(1);
      expect(good.ueVersion).toBe("5.8.3");
      expect(good.exeTimestamp).toBe("0x374BDDC8");

      const truncPath = path.join(tmp, "sdk-trunc.json");
      writeFileSync(
        truncPath,
        '{"schema":1,"target":"server","exe_timestamp":"0x374BDDC8","types":[{"name":"UOb',
      );
      const bad = verifySdkJsonHeader(truncPath);
      expect(bad.ok).toBe(false);
      expect(bad.error).toContain("truncated");

      const missing = verifySdkJsonHeader(path.join(tmp, "nope.json"));
      expect(missing.exists).toBe(false);
      expect(missing.ok).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  test("parses asatool lint --json output for pass and fail exit codes", () => {
    const okLine =
      '{"kind":"lint_stream","ok":true,"elapsed_ms":128.4,"pak99_blocks":1991003,"unmapped_holes":0,"errors":0,"diagnostics":[]}\n';
    const pass = parseAsatoolLintJson(okLine, 0);
    expect(pass.ok).toBe(true);
    expect(pass.errors).toBe(0);
    expect(pass.elapsedMs).toBe(128.4);

    const failLine =
      '{"kind":"lint_cvar","ok":false,"elapsed_ms":9.1,"checked":40,"errors":4,"diagnostics":[]}\n';
    const fail = parseAsatoolLintJson(failLine, 1);
    expect(fail.ok).toBe(false);
    expect(fail.errors).toBe(4);
  });

  test("parses manifest CLI flags", () => {
    const opts = parseManifestArgs(["--out", "custom.json", "--force-index", "--json"]);
    expect(opts.outPath.endsWith("custom.json")).toBe(true);
    expect(opts.forceIndex).toBe(true);
    expect(opts.json).toBe(true);
  });
});
