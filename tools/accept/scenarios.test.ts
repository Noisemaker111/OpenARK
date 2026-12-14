import { describe, expect, test } from "bun:test";
import { bootFacts, hookFailures, joinTimings, joinVerdict, lastBoot, modCheck, payloadLabel, steamIds } from "./scenarios.ts";
import { setIni } from "./rig.ts";
import { parseStart, steamInUse } from "./jon.ts";
import { loop, waiting, type LoopIo } from "./watch.ts";
import { recordInReceipt } from "../dev.ts";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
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
    const old = bootFacts(OLD);
    expect([old.perfHooks, old.modPanel, old.chat, old.version]).toEqual([false, false, false, null]);
  });
  test("release tag to payload code", () => {
    expect(payloadLabel("v0.1.14")).toBe("v1014");
    expect(payloadLabel("v1.2.3")).toBe("v1002003");
    expect(() => payloadLabel("payload-v0.1.14")).toThrow();
  });
});

describe("join timings from events", () => {
  test("mods seconds, last MB and total come from the mod events (Dec 13 stuck run shape)", () => {
    const evs = [
      { kind: "mods", ready: 0, total: 7, text: "1404697612,1967741708" },
      { kind: "mods", ready: 6, total: 7, text: "6/7 ready, 0 MB" },
      { kind: "mods_ready", text: "all 7 server mods ready in 87.4 s" },
    ];
    expect(joinTimings(evs)).toEqual({ modsSeconds: 87.4, modMb: 0, modsTotal: 7 });
    expect(joinTimings([])).toEqual({ modsSeconds: null, modMb: null, modsTotal: null });
  });
});

describe("join verdict comes from the game's own events", () => {
  test("in the world passes; dialogs and disconnects fail; progress waits", () => {
    expect(joinVerdict({ kind: "connected", value: "Ragnarok" })).toEqual({ ok: true, why: "in the world (Ragnarok)" });
    expect(joinVerdict({ kind: "dialog", dialog: { kind: "mod_mismatch", title: "Mod Mismatch" } })?.ok).toBe(false);
    expect(joinVerdict({ kind: "disconnected", text: "Invalid Server Password(Empty Password Field)." })?.ok).toBe(false);
    expect(joinVerdict({ kind: "mods", ready: 0, total: 4 })).toBeNull();
    expect(joinVerdict({ kind: "dialog", dialog: { kind: "notice" } })).toBeNull();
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

describe("join scenarios wait for Jon's ARK to close (they share his Steam account)", () => {
  test("the join scenarios are the Steam ones", () => {
    expect(steamIds).toEqual(["join-uses-game-port", "modded-join-no-mismatch", "app-join-theisland-7-mods", "live-added-mod-reaches-tiny", "goto-from-main-menu", "inworld-wheel-tames-craft"]);
  });
  test("deferral reason names his pid and map; free account gives none", () => {
    expect(steamInUse(null)).toBeNull();
    expect(steamInUse({ pids: [6872], map: "TheIsland" })).toStartWith("deferred: Steam account in use (Jon's ARK open but not foreground (pid 6872) on TheIsland)");
    expect(steamInUse({ pids: [1, 2], map: null })).toContain("pid 1, 2)");
  });
  test("presence says whether Jon is at his ARK or it is merely open (Dec 13: the open pid was the rig's own)", () => {
    expect(steamInUse({ pids: [6872], map: "TheIsland", presence: "active" })).toContain("Jon is at it (pid 6872) on TheIsland");
    expect(steamInUse({ pids: [6872], map: null, presence: "idle-open" })).toContain("open but not foreground (pid 6872)");
  });
  test("a ShooterGame start from the rig is ignored; any other start (or an unreadable path) is Jon's", () => {
    const rigExe = "C:\\Rig\\ShooterGame\\Binaries\\Win64\\ShooterGame.exe";
    expect(parseStart("41|c:\\rig\\shootergame\\binaries\\win64\\shootergame.exe\r", rigExe)).toEqual({ pid: 41, jon: false });
    expect(parseStart("43|<exited>", rigExe)).toEqual({ pid: 43, jon: false });
    expect(parseStart("42|D:\\Tiny\\ShooterGame\\Binaries\\Win64\\ShooterGame.exe", rigExe)).toEqual({ pid: 42, jon: true });
    expect(parseStart("43|", rigExe)).toEqual({ pid: 43, jon: true });
    expect(parseStart("ready", rigExe)).toBeNull();
  });
  test("join scenarios neither PROVEN nor FAILED on these files wait for a window", () => {
    const rows = [
      { id: "join-uses-game-port", state: "PROVEN" },
      { id: "modded-join-no-mismatch", state: "FAILED" },
      { id: "tiny-not-stale", state: "STALE" },
    ];
    expect(waiting(rows)).toEqual(steamIds.filter((id) => id !== "join-uses-game-port" && id !== "modded-join-no-mismatch"));
  });
});

/** A scripted PC: Jon's pids over time, launches, and what each `accept run` returns. */
function model(script: { jon: number[][]; runs: (number | "jon-launches")[]; rows: { id: string; state: string }[][] }) {
  const seen: string[] = [];
  let jonAt = 0;
  let launch: ((pid: number) => void)[] = [];
  const io: LoopIo = {
    nextJon: () => new Promise<number>((r) => launch.push(r)),
    jonPids: () => script.jon[Math.min(jonAt, script.jon.length - 1)]!,
    waitExit: async (pids) => {
      seen.push(`wait-exit ${pids.join(",")}`);
      jonAt++;
    },
    rows: () => script.rows.shift() ?? [],
    runWindow: async (ids, nextJon) => {
      const r = script.runs.shift();
      seen.push(`run ${ids.join(",")}`);
      if (r === "jon-launches") {
        jonAt++;
        const w = launch;
        launch = [];
        w.forEach((f) => f(99));
        await nextJon;
        seen.push("killed run, rig down");
        return null;
      }
      return r ?? 0;
    },
    log: () => {},
  };
  return { io, seen };
}

describe("watch loop (event model)", () => {
  const allJoins = `run ${steamIds.join(",")}`;
  const notProven = [{ id: "join-uses-game-port", state: "STALE" }];
  test("Jon open -> wait for exit -> run the waiting joins once", async () => {
    const { io, seen } = model({ jon: [[6872], []], runs: [0], rows: [notProven] });
    expect(await loop(true, io)).toBe(0);
    expect(seen).toEqual(["wait-exit 6872", allJoins]);
  });
  test("Jon launches mid-run -> run killed, wait for his exit, run again", async () => {
    const { io, seen } = model({ jon: [[], [99], []], runs: ["jon-launches", 1], rows: [notProven, notProven] });
    expect(await loop(true, io)).toBe(1);
    expect(seen).toEqual([allJoins, "killed run, rig down", "wait-exit 99", allJoins]);
  });
  test("nothing waits -> no run", async () => {
    const proven = steamIds.map((id) => ({ id, state: "PROVEN" }));
    const { io, seen } = model({ jon: [[]], runs: [], rows: [proven] });
    expect(await loop(true, io)).toBe(0);
    expect(seen).toEqual([]);
  });
});

// Jon's Tiny log, Dec 13 2026: v1013 (crash rollback) logged no lookups and hit ModMisMatch; v1014 filled all 7.
const SEVEN = "1404697612,1967741708,1428596566,569786012,761535755,562231559,731604991";
const V1013 = `[+  12662ms] modsync: 147.135.6.166:7777 runs 7 mods [${SEVEN}]; making sure they are installed
[+  17883ms] diag: NET_FAILURE ModMisMatch: Title: `;
const V1014 = `[+  10085ms] modsync: 147.135.6.166:7777 runs 7 mods [${SEVEN}]; making sure they are installed
${SEVEN.split(",")
  .map((id) => `[+  10097ms] modsync: ConvertIdToModInfo(${id}) stock=true stock v0 00000000000000000000000000000000 local_fill=true -> v1 E3E2E41644CFFFCC8E42AA8B8D748948 [local .mod, payload v1014]`)
  .join("\n")}`;

describe("join mod check", () => {
  test("an old payload that never answers the lookup fails every mod", () => {
    const c = modCheck(V1013);
    expect(c.required.length).toBe(7);
    expect(c.unasked).toEqual(SEVEN.split(","));
  });
  test("v1014 answers all 7 with a GUID", () => {
    expect(modCheck(V1014)).toEqual({ required: SEVEN.split(","), unasked: [], mismatched: [] });
  });
  test("a zero client GUID counts as a mismatch, and only the last join counts", () => {
    const zero = `${V1014}\n[+  99999ms] modsync: 1.2.3.4:7777 runs 1 mods [731604991]; x\n[+  99999ms] modsync: ConvertIdToModInfo(731604991) stock=true stock v0 00000000000000000000000000000000 local_fill=false -> v0 00000000000000000000000000000000 [MISMATCH (client GUID zero), payload v1013]`;
    expect(modCheck(zero)).toEqual({ required: ["731604991"], unasked: [], mismatched: ["731604991"] });
  });
});
