import { describe, expect, test } from "bun:test";
import { bootFacts, hookFailures, ids, lastBoot, payloadLabel } from "./scenarios.ts";
import { setIni } from "./rig.ts";
import { recordInReceipt } from "../dev.ts";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { tmpdir } from "node:os";

// Lines as the rig's ark-render.log wrote them on Dec 13 2026 (v1014).
const OLD = `[+    209ms] mode: both (src=ark-stream.json, perf_hooks=false, stream=on)
[+    218ms] chat: ShowChatBox/HideChatBox/ServerSendChatMessage symbols missing; ARK's chat stays
[+   1666ms] mod_panel: GetModDownloadStatus hook failed (prologue bytes differ); native text stays`;
const NEW = `[+    167ms] mode: both (src=ark-stream.json, perf_hooks=true, stream=on, origin=steam://depot/346111/6154025194991279746, l1=512 MiB)
[+    169ms] loader: hook_vtable(0x7ff7bb573dc0, 0x7ff7b7ba36d0) failed: orig_fn not found in vtable
[+    179ms] chat: OpenARK chat replaces ARK's chat box (typing=true receive=true start=true server=true)
[+    180ms] loadfix: Stristr folds ASCII itself instead of calling towupper per character
[+   1351ms] loadfix: FWindowsPlatformFile stream-only VFS installed (8 vtable slots)
[+   1351ms] loadfix: FString::EndsWith inline ASCII active (2/2 overloads)
[+   1351ms] loadfix: UMaterialFunction::GetDependentFunctions O(V+E) DAG fix active
[+   1352ms] mod_panel: hooked GetModDownloadStatus
[+   1680ms] loader: payload v1014 active (sha256 a9fd1a2443bc, 101 hooks, tag=standard)`;

describe("boot log checks", () => {
  test("only the last boot counts", () => {
    const boot = lastBoot(`${OLD}\n${NEW}`);
    expect(boot.startsWith("[+    167ms] mode: both")).toBe(true);
    expect(hookFailures(boot)).toEqual([]);
  });
  test("a wrong prologue or a missing engine symbol fails the boot", () => {
    expect(hookFailures(OLD)).toHaveLength(2);
  });
  test("facts: version, sha, hooks, fixes, mod panel, chat", () => {
    expect(bootFacts(NEW)).toEqual({ mode: "both", perfHooks: true, version: "v1014", sha12: "a9fd1a2443bc", hooks: 101, loadfix: 4, modPanel: true, chat: true });
    expect(bootFacts(NEW.replace("mod_panel: hooked", "join/native_hide: hooked")).modPanel).toBe(true);
    const old = bootFacts(OLD);
    expect([old.perfHooks, old.modPanel, old.chat, old.version]).toEqual([false, false, false, null]);
  });
  test("release tag to payload code", () => {
    expect(payloadLabel("v0.1.14")).toBe("v1014");
    expect(payloadLabel("v1.2.3")).toBe("v1002003");
    expect(() => payloadLabel("payload-v0.1.14")).toThrow();
  });
});

describe("rig settings", () => {
  test("setIni replaces keys in place and appends missing ones under their section", () => {
    const out = setIni("[/Script/ShooterGame.ShooterGameUserSettings]\r\nMasterAudioVolume=1.000000\r\n[ScalabilityGroups]\r\nsg.ShadowQuality=3", {
      MasterAudioVolume: "0.000000",
      FrameRateLimit: "30.000000",
      "sg.ShadowQuality": "0",
      "sg.TextureQuality": "0",
    });
    expect(out.split("\r\n")).toEqual([
      "[/Script/ShooterGame.ShooterGameUserSettings]",
      "FrameRateLimit=30.000000",
      "MasterAudioVolume=0.000000",
      "[ScalabilityGroups]",
      "sg.TextureQuality=0",
      "sg.ShadowQuality=0",
    ]);
  });
});

describe("dev records what it stages in the install receipt", () => {
  test("ark_symbols.bin gets its new hash so Join's integrity check accepts it", () => {
    const root = mkdtempSync(join(tmpdir(), "openark-receipt-"));
    const win64 = join(root, "ShooterGame", "Binaries", "Win64");
    mkdirSync(win64, { recursive: true });
    const receipt = { files: { "ShooterGame/Binaries/Win64/ark_symbols.bin": { sha256: "old", bytes: 1 }, "ShooterGame/Binaries/Win64/d3d11.dll": { sha256: "old", bytes: 1 } } };
    writeFileSync(join(root, ".ark-patcher-stream.json"), JSON.stringify(receipt));
    expect(recordInReceipt(win64, "ark_symbols.bin", Buffer.from("abc"))).toContain("updated");
    const after = JSON.parse(readFileSync(join(root, ".ark-patcher-stream.json"), "utf8"));
    expect(after.files["ShooterGame/Binaries/Win64/ark_symbols.bin"]).toEqual({ sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", bytes: 3 });
    expect(after.files["ShooterGame/Binaries/Win64/d3d11.dll"].sha256).toBe("old");
  });
});

describe("nothing in the release gate waits on Jon's game (Stage 82)", () => {
  const accept = JSON.parse(readFileSync(resolve(import.meta.dir, "../../accept.json"), "utf8")) as {
    scenarios: { id: string; run: string[] }[];
    retired: { id: string }[];
  };
  test("every gated scenario runs in a rig slot; none logs in with Jon's Steam account", () => {
    // tiny-keeps-what-it-loaded joins an --offpc-client testmap as the rig's Goldberg identity.
    expect(ids).toEqual(["hooks-match-shipping-exe", "tiny-runs-with-fixes", "tiny-keeps-what-it-loaded", "tiny-not-stale", "chat-and-click-real-exe", "update-button-offers-latest"]);
    for (const s of accept.scenarios) expect(ids).toContain(s.run.at(-1)!);
  });
  test("the Steam join scenarios are retired, not silently dropped", () => {
    const retired = accept.retired.map((r) => r.id);
    for (const id of ["join-uses-game-port", "modded-join-no-mismatch", "app-join-theisland-7-mods", "live-added-mod-reaches-tiny"]) {
      expect(retired).toContain(id);
      expect(accept.scenarios.map((s) => s.id)).not.toContain(id);
    }
  });
});
