import { describe, expect, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { codeHash } from "./ledger.ts";
import { normalizeSource, stripCLike, stripToml } from "./normalize.ts";

describe("code hash reads code, not comments or layout", () => {
  test("rust: comments, doc comments and nested blocks go; strings, raw strings, chars and lifetimes stay", () => {
    const a = `/// Doc.\nfn f<'a>(x: &'a str) -> char { /* a /* nested */ note */ let u = "http://x"; // trailing\n  let r = r#"a // not a comment"#; '"' }\n`;
    const b = `// a new comment\nfn f<'a>(x: &'a str) -> char {\n    let u = "http://x";\n    let r = r#"a // not a comment"#;\n    '"'\n}`;
    expect(stripCLike(a, true)).toBe(stripCLike(b, true));
    expect(stripCLike(a, true)).toContain(`"http://x"`);
    expect(stripCLike(a, true)).toContain(`r#"a // not a comment"#`);
    // A changed string is a changed program.
    expect(stripCLike(a.replace("http://x", "http://y"), true)).not.toBe(stripCLike(a, true));
    // Only whitespace between two word characters survives.
    expect(stripCLike("let  x =\n  a + b ;", true)).toBe("let x=a+b;");
  });
  test("ts: a regex holding // or /* is code, not a comment", () => {
    const src = `const u = s.replace(/^https?:\\/\\//, ""); // strip scheme\nconst k = /a\\/*/;`;
    const out = stripCLike(src, false);
    expect(out).toContain(`/^https?:\\/\\//,""`);
    expect(out).toContain(`/a\\/*/`);
    expect(out).not.toContain("strip scheme");
    expect(stripCLike("const t = `a // b`; // c", false)).toBe("const t=`a // b`;");
  });
  test("toml: [lints] and metadata tables and # comments go; dependencies stay", () => {
    const a = `[package]\nname = "x" # the name\n\n[lints.rust]\nwarnings = "deny"\n\n[package.metadata.openark]\ntest-os = ["linux"]\n\n[dependencies]\nlibc = "0.2"\n`;
    const b = `[package]\nname = "x"\n[dependencies]\nlibc = "0.2"`;
    expect(stripToml(a)).toBe(stripToml(b));
    expect(stripToml(a.replace(`libc = "0.2"`, `libc = "0.3"`))).not.toBe(stripToml(a));
    expect(stripToml(`k = "a # not a comment"`)).toBe(`k = "a # not a comment"`);
  });
  test("codeHash: a comment edit keeps the hash, a code edit changes it; version 1 still reads every byte", () => {
    const dir = mkdtempSync(join(tmpdir(), "parity-hash-"));
    const git = (...a: string[]) => Bun.spawnSync(["git", ...a], { cwd: dir });
    git("init", "-q");
    const file = join(dir, "lib.rs");
    writeFileSync(file, "pub fn f() -> u32 {\n    1 // one\n}\n");
    writeFileSync(join(dir, "Cargo.toml"), `[package]\nname = "x"\n[lints.rust]\nwarnings = "deny"\n`);
    git("add", ".");
    const h = codeHash(["lib.rs", "Cargo.toml"], 2, dir);
    const v1 = codeHash(["lib.rs", "Cargo.toml"], 1, dir);
    writeFileSync(file, "/// Returns one.\npub fn f() -> u32 {\n    1\n}\n");
    writeFileSync(join(dir, "Cargo.toml"), `[package]\nname = "x"\n[lints.rust]\nwarnings = "allow"\n`);
    expect(codeHash(["lib.rs", "Cargo.toml"], 2, dir)).toBe(h);
    expect(codeHash(["lib.rs", "Cargo.toml"], 1, dir)).not.toBe(v1);
    writeFileSync(file, "/// Returns one.\npub fn f() -> u32 {\n    2\n}\n");
    expect(codeHash(["lib.rs", "Cargo.toml"], 2, dir)).not.toBe(h);
  });
  test("other files: CRLF and indentation only", () => {
    expect(normalizeSource("run.sh", "a  b\r\n\tc\r\n")).toBe(normalizeSource("run.sh", "a b\nc"));
  });
});
