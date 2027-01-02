import { expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  ANTI_GAMING_DERIVED_LIMIT,
  ANTI_GAMING_UNCALLED_DERIVED_MIN,
  checkHygiene,
  findAntiGamingViolations,
  findUncalledDerivedModules,
} from "./openark-hygiene";

test("anti-gaming Pattern A rejects __security_check_cookie outside functions/ and comparer", () => {
  const bad = findAntiGamingViolations("blood-ark-client/fake_runtime.blood", 'let x = "__security_check_cookie(@symbol __security_cookie;)"');
  expect(bad.some((h) => h.rule === "security-cookie")).toBe(true);

  expect(findAntiGamingViolations("blood-ark-client/functions/real.blood", 'let x = "__security_check_cookie(@symbol __security_cookie;)"')).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-server/functions/real.blood", 'let x = "__security_check_cookie(@symbol __security_cookie;)"')).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-client/compare/effects.blood", 'if part == ">__security_check_cookie(@symbol __security_cookie;)" { continue }')).toEqual([]);
});

test("anti-gaming Pattern A rejects verbatim call-trace strings in production .blood files", () => {
  expect(findAntiGamingViolations("blood-ark-client/stub.blood", 'return .Some("-|>@obj;")').some((h) => h.rule === "call-trace")).toBe(true);
  expect(findAntiGamingViolations("blood-ark-client/stub.blood", 'return .Some("-|>Foo::Bar(@this;)")').some((h) => h.rule === "call-trace")).toBe(true);
  expect(findAntiGamingViolations("blood-ark-client/stub.blood", 'return .Some("-|>Foo::Bar(@symbol baz;)")').some((h) => h.rule === "call-trace")).toBe(true);

  // Allowed in generated functions/, unit tests, and the real global shader map emitter.
  expect(findAntiGamingViolations("blood-ark-client/functions/gen.blood", 'return .Some("-|>Foo::Bar(@this;)")')).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-client/foo_tests.blood", 'assert(x == "-|>Foo::Bar(@this;)")')).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-client/stock_answers_shaders.blood", 'native_words("$shader|>$search(@this;,@stack65528;,$sought)")')).toEqual([]);
});

test("anti-gaming Pattern B counts individual @derived symbols and rejects 0-fn stuffing", () => {
  // 50 single-symbol @derived lines with 50 real functions passes.
  const okWithFns = Array.from({ length: ANTI_GAMING_DERIVED_LIMIT }, (_, i) => `/// @derived Sym${i}\npub fn f${i}() -> i32 { ${i} }`).join("\n");
  expect(findAntiGamingViolations("blood-ark-client/new_file.blood", okWithFns)).toEqual([]);

  // 0-fn loophole removed: even 3 @derived annotations in a 0-function file fail.
  const zeroFnStuffing = Array.from({ length: 3 }, (_, i) => `/// @derived UFoo::Bar${i}`).join("\n");
  expect(findAntiGamingViolations("blood-ark-client/zero_fn.blood", zeroFnStuffing).some((h) => h.rule === "derived-stuffing")).toBe(true);

  // Multi-symbol @derived stuffing (20 lines x 3 symbols = 60 > 50, with only 5 fns) fails.
  const multiSym = Array.from({ length: 20 }, (_, i) => `/// @derived UA::F${i} UB::G${i} UC::H${i}`).join("\n")
    + "\n" + Array.from({ length: 5 }, (_, i) => `pub fn h${i}() -> i32 { ${i} }`).join("\n");
  const hits = findAntiGamingViolations("blood-ark-client/camera_stub.blood", multiSym);
  expect(hits).toHaveLength(1);
  expect(hits[0]?.rule).toBe("derived-stuffing");
});

test("anti-gaming Pattern C rejects uncalled modules with >=3 @derived or Class::Fn citations", () => {
  const stub = Array.from(
    { length: ANTI_GAMING_UNCALLED_DERIVED_MIN },
    (_, i) => `/// @derived UFoo::FakeMethod${i}\npub fn FakeRuntime.fake_method_${i}(mut t: FakeRuntime) { t.started = true }`,
  ).join("\n");
  const files = new Map<string, string>([
    ["blood-ark-client/fake_toy_runtime.blood", stub],
    ["blood-ark-client/fake_toy_runtime_tests.blood", "pub fn use_it() { FakeRuntime.fake_method_0(x) }"],
    ["blood-ark-client/other.blood", "pub fn unrelated() -> i32 { 1 }"],
  ]);
  const bad = findUncalledDerivedModules(files);
  expect(bad).toHaveLength(1);
  expect(bad[0]?.file).toBe("blood-ark-client/fake_toy_runtime.blood");
  expect(bad[0]?.rule).toBe("uncalled-module");

  // Uncalled file with >=3 plain Class::Fn citations and 0 functions (e.g. shader catalog) is also rejected.
  const catalog = "// FShaderA::Bind FShaderB::Bind FShaderC::Bind\npub struct UnusedCatalog { x: i32 }\n";
  expect(findUncalledDerivedModules(new Map([["blood-ark-client/global_shaders.blood", catalog]]))).toHaveLength(1);

  // Wired module referenced by another non-test .blood file passes.
  const wiredFiles = new Map<string, string>([
    ["blood-ark-client/real_decoder.blood", stub],
    ["blood-ark-client/engine.blood", "pub fn run(mut r: FakeRuntime) { r.fake_method_0() }"],
  ]);
  expect(findUncalledDerivedModules(wiredFiles)).toEqual([]);

  // Cross-package name collisions in blood-ark-server/ do not excuse an uncalled blood-ark-client/ module.
  const collisionFiles = new Map<string, string>([
    ["blood-ark-client/fake_toy_runtime.blood", stub],
    ["blood-ark-server/unrelated.blood", "struct FakeRuntime { x: i32 }"],
  ]);
  expect(findUncalledDerivedModules(collisionFiles)).toHaveLength(1);
});

test("anti-gaming Pattern D rejects dummy discarded property reads in blood-ark-server/", () => {
  for (const fnName of ["text", "whole", "number", "property"]) {
    const hits = findAntiGamingViolations("blood-ark-server/fake_reads.blood", `let _ = s.${fnName}("bAlwaysRelevant")`);
    expect(hits).toHaveLength(1);
    expect(hits[0]?.rule).toBe("dummy-read");
  }
  // Comments, tests, and non-server files are allowed.
  expect(findAntiGamingViolations("blood-ark-server/fake_reads.blood", `// let _ = s.text("foo")`)).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-server/fake_reads_tests.blood", `let _ = s.text("foo")`)).toEqual([]);
  expect(findAntiGamingViolations("blood-ark-client/other.blood", `let _ = s.text("foo")`)).toEqual([]);
});

test("checkHygiene rejects ALL 4 anti-gaming patterns (A, B, C, D) and passes wired real modules", () => {
  const root = mkdtempSync(path.join(tmpdir(), "openark-anti-gaming-"));
  try {
    writeFileSync(path.join(root, "README.md"), "# Test\n");
    writeFileSync(path.join(root, "AGENTS.md"), "# Agents\n");
    const clientDir = path.join(root, "blood-ark-client");
    const serverDir = path.join(root, "blood-ark-server");
    mkdirSync(clientDir, { recursive: true });
    mkdirSync(serverDir, { recursive: true });

    // Pattern A (call-trace + security cookie) + Pattern B (@derived stuffing)
    writeFileSync(
      path.join(clientDir, "bad_stub_ab.blood"),
      'fn f() -> str { "-|>Foo::Bar(@this;)" }\n' +
        'fn g() -> str { "__security_check_cookie(@symbol __security_cookie;)" }\n' +
        Array.from({ length: 55 }, (_, i) => `/// @derived Fake${i}`).join("\n"),
    );
    // Pattern C (uncalled toy-stub module with 1:1 stub functions)
    writeFileSync(
      path.join(clientDir, "bad_uncalled_c.blood"),
      Array.from(
        { length: 15 },
        (_, i) => `/// @derived UStub::Do${i}\npub fn ToyStubState.do_${i}(mut t: ToyStubState) { t.started = true }`,
      ).join("\n"),
    );
    // Pattern D (dummy discarded property reads in blood-ark-server/)
    writeFileSync(
      path.join(serverDir, "bad_dummy_d.blood"),
      'pub fn actor_tick(s: State) { let _ = s.whole("TickInterval") }\n',
    );
    // Pattern E (discarded empty-ctor call + noop if/else) and Pattern F (dead-code return guard)
    writeFileSync(
      path.join(clientDir, "bad_noop_e.blood"),
      "pub fn f(x: i32) -> i32 {\n" +
        "    let _ = blood_ark_functions.FGeometry {}.foo()\n" +
        "    if x > 0 { x } else { x }\n" +
        "}\n",
    );
    writeFileSync(
      path.join(clientDir, "bad_noop_f.blood"),
      "pub fn g(y: i32) -> i32 {\n" +
        "    if y > 0 {\n" +
        "        return y\n" +
        "    }\n" +
        "    y\n" +
        "}\n",
    );
    // Real wired decoder module (should NOT be flagged)
    writeFileSync(
      path.join(clientDir, "real_decoder.blood"),
      Array.from(
        { length: 12 },
        (_, i) => `/// @derived FRealDecoder::Step${i}\npub fn RealDecoder.step_${i}(d: RealDecoder) -> i32 { ${i} }`,
      ).join("\n"),
    );
    writeFileSync(
      path.join(clientDir, "caller.blood"),
      "pub fn use_decoder(d: RealDecoder) -> i32 { d.step_0() }\n",
    );

    const report = checkHygiene(root, { addedLines: [] });
    expect(report.ok).toBe(false);
    expect(report.violations.some((v) => v.includes("anti-gaming:security-cookie:blood-ark-client/bad_stub_ab.blood"))).toBe(true);
    expect(report.violations.some((v) => v.includes("anti-gaming:call-trace:blood-ark-client/bad_stub_ab.blood"))).toBe(true);
    expect(report.violations.some((v) => v.includes("anti-gaming:derived-stuffing:blood-ark-client/bad_stub_ab.blood"))).toBe(true);
    expect(report.violations.some((v) => v.includes("anti-gaming:uncalled-module:blood-ark-client/bad_uncalled_c.blood"))).toBe(true);
    expect(report.violations.some((v) => v.includes("anti-gaming:dummy-read:blood-ark-server/bad_dummy_d.blood"))).toBe(true);
    expect(report.violations.some((v) => v.includes("anti-gaming:discard-empty-ctor:blood-ark-client/bad_noop_e.blood"))).toBe(true);
    expect(report.violations.some((v) => v.includes("anti-gaming:noop-branch:blood-ark-client/bad_noop_e.blood:3:"))).toBe(true);
    expect(report.violations.some((v) => v.includes("anti-gaming:noop-branch:blood-ark-client/bad_noop_f.blood:2:"))).toBe(true);
    expect(report.violations.some((v) => v.includes("real_decoder.blood"))).toBe(false);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
