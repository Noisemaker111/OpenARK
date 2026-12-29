import { expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { ANTI_GAMING_DERIVED_LIMIT, checkHygiene, findAntiGamingViolations } from "./openark-hygiene";

test("anti-gaming rejects __security_check_cookie outside functions/ and comparer", () => {
  const bad = findAntiGamingViolations("blood-ark-client/fake_runtime.blood", 'let x = "__security_check_cookie(@symbol __security_cookie;)"');
  expect(bad.some((h) => h.rule === "security-cookie")).toBe(true);

  expect(findAntiGamingViolations("blood-ark-client/functions/real.blood", 'let x = "__security_check_cookie(@symbol __security_cookie;)"')).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-server/functions/real.blood", 'let x = "__security_check_cookie(@symbol __security_cookie;)"')).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-client/compare/effects.blood", 'if part == ">__security_check_cookie(@symbol __security_cookie;)" { continue }')).toEqual([]);
});

test("anti-gaming rejects verbatim call-trace strings in production .blood files", () => {
  expect(findAntiGamingViolations("blood-ark-client/stub.blood", 'return .Some("-|>@obj;")').some((h) => h.rule === "call-trace")).toBe(true);
  expect(findAntiGamingViolations("blood-ark-client/stub.blood", 'return .Some("-|>Foo::Bar(@this;)")').some((h) => h.rule === "call-trace")).toBe(true);
  expect(findAntiGamingViolations("blood-ark-client/stub.blood", 'return .Some("-|>Foo::Bar(@symbol baz;)")').some((h) => h.rule === "call-trace")).toBe(true);

  // Allowed in generated functions/, unit tests, and the real global shader map emitter.
  expect(findAntiGamingViolations("blood-ark-client/functions/gen.blood", 'return .Some("-|>Foo::Bar(@this;)")')).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-client/foo_tests.blood", 'assert(x == "-|>Foo::Bar(@this;)")')).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-client/stock_answers_shaders.blood", 'native_words("$shader|>$search(@this;,@stack65528;,$sought)")')).toEqual([]);
});

test("anti-gaming rejects >50 @derived comment lines exceeding fn count in a new .blood file", () => {
  const okLines = Array.from({ length: ANTI_GAMING_DERIVED_LIMIT }, (_, i) => `/// @derived Sym${i}`).join("\n");
  expect(findAntiGamingViolations("blood-ark-client/new_file.blood", okLines)).toEqual([]);

  const realModule = Array.from({ length: 60 }, (_, i) => `/// @derived Sym${i}\npub fn f${i}() -> i32 { ${i} }`).join("\n");
  expect(findAntiGamingViolations("blood-ark-client/real_module.blood", realModule)).toEqual([]);

  const stuffedLines = Array.from({ length: ANTI_GAMING_DERIVED_LIMIT + 1 }, (_, i) => `// @derived Sym${i}`).join("\n");
  const hits = findAntiGamingViolations("blood-ark-client/new_file.blood", stuffedLines);
  expect(hits).toHaveLength(1);
  expect(hits[0]?.rule).toBe("derived-stuffing");
});

test("checkHygiene fails on anti-gaming violation in temp repo", () => {
  const root = mkdtempSync(path.join(tmpdir(), "openark-anti-gaming-"));
  try {
    writeFileSync(path.join(root, "README.md"), "# Test\n");
    writeFileSync(path.join(root, "AGENTS.md"), "# Agents\n");
    const clientDir = path.join(root, "blood-ark-client");
    mkdirSync(clientDir, { recursive: true });
    writeFileSync(
      path.join(clientDir, "bad_stub.blood"),
      'fn f() -> str { "-|>Foo::Bar(@this;)" }\n' + Array.from({ length: 55 }, (_, i) => `/// @derived Fake${i}`).join("\n"),
    );
    const report = checkHygiene(root, { addedLines: [] });
    expect(report.ok).toBe(false);
    expect(report.violations.some((v) => v.includes("anti-gaming:call-trace:blood-ark-client/bad_stub.blood"))).toBe(true);
    expect(report.violations.some((v) => v.includes("anti-gaming:derived-stuffing:blood-ark-client/bad_stub.blood"))).toBe(true);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
