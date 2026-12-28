import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { appFilesFor, appVersion, stampedVersion } from "./app-files.ts";

const root = resolve(import.meta.dir, "..");
const sha = (s: string) => createHash("sha256").update(s).digest("hex");

test("the app is told the build's one version", () => {
  const source = readFileSync(join(root, "openark-blood-ui/backend.blood"), "utf8");
  expect(stampedVersion(source, "v0.9.1")).toBe(source.replace(`"${appVersion(root)}"`, '"v0.9.1"'));
  expect(() => stampedVersion(source, "latest")).toThrow();
  expect(() => stampedVersion("no version here", "v0.9.1")).toThrow("no APP_VERSION");
});

test("an app that is not this build's is refused", () => {
  const dir = mkdtempSync(join(tmpdir(), "app-files-"));
  try {
    const build = { version: "v0.9.1", commit: "c".repeat(40) };
    const files: Record<string, string> = {
      "OpenARK.exe": `MZ app${"bundle"}${"x".repeat(24)}`,
      "blood-ark-client.exe": "client",
      "wgpu_native.dll": "gpu",
      "CLIENT-SHA256SUMS.txt": `${sha("client")}  blood-ark-client.exe\n${sha("gpu")}  wgpu_native.dll\n`,
      "version.txt": "OpenARK v0.9.1\n",
      "source-commit.txt": `${build.commit}\n`,
      "openark-bundle-v9001.zip": "bundle",
    };
    const put = (over: Record<string, string> = {}) => Object.entries({ ...files, ...over }).forEach(([n, t]) => writeFileSync(join(dir, n), t));
    put();
    const names = appFilesFor(dir, dir, build).map((f) => f.slice(dir.length + 1));
    expect(names).toEqual(expect.arrayContaining(["OpenARK.exe", "OpenARK-v0.9.1.exe", "version.json", "ark-payload.dll", "ark-payload.manifest.json"]));
    expect(JSON.parse(readFileSync(join(dir, "version.json"), "utf8"))).toEqual({ tag: "v0.9.1", asset: "OpenARK-v0.9.1.exe", sha256: sha(files["OpenARK.exe"]!), size: files["OpenARK.exe"]!.length });
    for (const [over, why] of [
      [{ "version.txt": "OpenARK v0.4.6" }, "says it is"],
      [{ "source-commit.txt": "d".repeat(40) }, "was built from"],
      [{ "wgpu_native.dll": "other" }, "native client"],
      [{ "openark-bundle-v9001.zip": "another" }, "other players' files"],
    ] as [Record<string, string>, string][]) {
      put(over);
      expect(() => appFilesFor(dir, dir, build)).toThrow(why);
      put();
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
