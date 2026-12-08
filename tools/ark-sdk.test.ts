// Unit tests for tools/ark-sdk.ts: Win/Linux offset diffing (+0x0e50 vs +0x0e30), class view, fn prologue lookup, missing-layer safety, and dump-linux script generation.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  buildDumpLinuxRemoteScript,
  canonicalClassKey,
  formatClassView,
  formatFieldRow,
  formatFuncHit,
  inspectUnifiedClass,
  LAYER_FILES,
  loadSdkLayers,
  resolveRemoteStateDir,
  searchLinuxFunctions,
  searchUnifiedFields,
  stripUePrefix,
  writeFileAtomic,
  type LinuxBinIndexFile,
  type LinuxReflectSdkFile,
  type UnifiedSdkLayers,
  type WinSdkFile,
} from "./ark-sdk.ts";

function sampleLayers(): UnifiedSdkLayers {
  const winClient: WinSdkFile = {
    pdb: "ShooterGame.pdb",
    class_count: 2,
    classes: [
      {
        name: "AWorldSettings",
        size: 0x0c20,
        inheritance: ["AWorldSettings", "AInfo", "AActor", "UObject"],
        bases: [{ offset: 0, name: "AInfo" }],
        fields: [
          { name: "WorldToMeters", owner: "AWorldSettings", offset: 0x04b0, size: 4, type: "F32" },
        ],
        virtuals: [{ slot: 12, owner: "AActor", name: "Tick", signature: "Void Tick(F32)" }],
      },
      {
        name: "APrimalWorldSettings",
        size: 0x1120,
        inheritance: ["APrimalWorldSettings", "AWorldSettings", "AInfo", "AActor", "UObject"],
        bases: [{ offset: 0, name: "AWorldSettings" }],
        fields: [
          { name: "WorldToMeters", owner: "AWorldSettings", offset: 0x04b0, size: 4, type: "F32" },
          { name: "bUseSingleplayerSettings", owner: "APrimalWorldSettings", offset: 0x0e48, size: 4, type: "U32", bit_pos: 2, bit_len: 1, bit_mask: "0x4" },
          { name: "DinosLerpToMaxRandomBaseLevel", owner: "APrimalWorldSettings", offset: 0x0e50, size: 4, type: "F32" },
          { name: "ClientOnlyFogScale", owner: "APrimalWorldSettings", offset: 0x1010, size: 4, type: "F32" },
        ],
        virtuals: [
          { slot: 12, owner: "AActor", name: "Tick", signature: "Void Tick(F32)" },
          { slot: 140, owner: "APrimalWorldSettings", name: "GetMaxWildLevel", signature: "I32 GetMaxWildLevel()" },
        ],
      },
    ],
  };

  const winServer: WinSdkFile = {
    pdb: "ShooterGameServer.pdb",
    class_count: 2,
    classes: [
      {
        name: "AWorldSettings",
        size: 0x0c20,
        inheritance: ["AWorldSettings", "AInfo", "AActor", "UObject"],
        bases: [{ offset: 0, name: "AInfo" }],
        fields: [
          { name: "WorldToMeters", owner: "AWorldSettings", offset: 0x04b0, size: 4, type: "F32" },
        ],
        virtuals: [{ slot: 12, owner: "AActor", name: "Tick", signature: "Void Tick(F32)" }],
      },
      {
        name: "APrimalWorldSettings",
        size: 0x1110,
        inheritance: ["APrimalWorldSettings", "AWorldSettings", "AInfo", "AActor", "UObject"],
        bases: [{ offset: 0, name: "AWorldSettings" }],
        fields: [
          { name: "WorldToMeters", owner: "AWorldSettings", offset: 0x04b0, size: 4, type: "F32" },
          { name: "bUseSingleplayerSettings", owner: "APrimalWorldSettings", offset: 0x0e48, size: 4, type: "U32", bit_pos: 2, bit_len: 1, bit_mask: "0x4" },
          { name: "DinosLerpToMaxRandomBaseLevel", owner: "APrimalWorldSettings", offset: 0x0e50, size: 4, type: "F32" },
        ],
        virtuals: [
          { slot: 12, owner: "AActor", name: "Tick", signature: "Void Tick(F32)" },
          { slot: 140, owner: "APrimalWorldSettings", name: "GetMaxWildLevel", signature: "I32 GetMaxWildLevel()" },
        ],
      },
    ],
  };

  const linuxReflect: LinuxReflectSdkFile = {
    version: 1,
    generated_at: 1733630000,
    dump_ms: 145.2,
    stats: { classes: 2, structs: 0, properties: 3, functions: 1, enums: 0 },
    classes: [
      {
        name: "WorldSettings",
        cpp_name: "AWorldSettings",
        kind: "class",
        super_name: "Info",
        size: 0x0c10,
        properties: [
          { name: "WorldToMeters", prop_class: "FloatProperty", offset: 0x04b0, elem_size: 4, array_dim: 1 },
        ],
        functions: [],
      },
      {
        name: "PrimalWorldSettings",
        cpp_name: "APrimalWorldSettings",
        kind: "class",
        super_name: "WorldSettings",
        size: 0x10f0,
        properties: [
          {
            name: "bUseSingleplayerSettings",
            prop_class: "BoolProperty",
            offset: 0x0e28,
            elem_size: 1,
            array_dim: 1,
            bool_byte_offset: 0,
            bool_byte_mask: 4,
            bool_field_mask: 4,
          },
          {
            name: "DinosLerpToMaxRandomBaseLevel",
            prop_class: "FloatProperty",
            offset: 0x0e30,
            elem_size: 4,
            array_dim: 1,
          },
        ],
        functions: [
          { name: "GetMaxWildLevel", func_ptr: 0xa12340, func_hex: "0xa12340", flags: 0x402, num_parms: 1, parms_size: 4 },
        ],
      },
    ],
    enums: [],
  };

  const linuxBin: LinuxBinIndexFile = {
    version: 1,
    elf_hash: "1234567890abcdef",
    map_entries: 2,
    indexed: 2,
    with_win_rva: 2,
    build_ms: 400,
    functions: [
      {
        name: "ANPCZoneManager::UpdateZone",
        addr: 0x970e30,
        addr_hex: "0x970e30",
        size: 0x120,
        prologue_hex: "554889e5415741564155415453504889",
        win_rva: 0x00412340,
        win_rva_hex: "0x00412340",
        win_sig: "public: void __cdecl ANPCZoneManager::UpdateZone(float)",
        strings: ["ZoneUpdate", "NPCZone"],
      },
      {
        name: "APrimalDinoCharacter::RescaleAllStats",
        addr: 0xa5df10,
        addr_hex: "0xa5df10",
        size: 0x90,
        prologue_hex: "554889e553504889fb4883ec10488b07",
        win_rva: 0x00520100,
        win_rva_hex: "0x00520100",
        win_sig: "public: void __cdecl APrimalDinoCharacter::RescaleAllStats(void)",
      },
    ],
  };

  return { winClient, winServer, linuxReflect, linuxBin };
}

describe("ark-sdk unified queries", () => {
  test("UE prefix stripping and canonical class keys", () => {
    expect(stripUePrefix("APrimalWorldSettings")).toBe("PrimalWorldSettings");
    expect(stripUePrefix("UPrimalItem")).toBe("PrimalItem");
    expect(stripUePrefix("FDinoBaseLevelWeightEntry")).toBe("DinoBaseLevelWeightEntry");
    expect(stripUePrefix("Rex_Character_BP_C")).toBe("Rex_Character_BP_C");
    expect(canonicalClassKey("APrimalWorldSettings")).toBe(canonicalClassKey("PrimalWorldSettings"));
  });

  test("side-by-side field diffing matches exact +0x0e50 Win vs +0x0e30 Linux fixture", () => {
    const layers = sampleLayers();
    const hits = searchUnifiedFields(layers, "DinosLerpToMaxRandomBaseLevel");
    expect(hits.length).toBe(1);
    const hit = hits[0];
    expect(hit.className).toBe("APrimalWorldSettings");
    expect(hit.winClientOffset).toBe(0x0e50);
    expect(hit.winServerOffset).toBe(0x0e50);
    expect(hit.linuxOffset).toBe(0x0e30);
    expect(hit.delta).toBe(-0x20);
    expect(hit.typeName).toBe("FloatProperty");
    expect(hit.size).toBe(4);

    const line = formatFieldRow(hit);
    expect(line).toBe(
      "APrimalWorldSettings::DinosLerpToMaxRandomBaseLevel  Win:+0x0e50  Linux:+0x0e30  delta:-0x20  FloatProperty (4B)",
    );
  });

  test("Class::Field syntax and --diff-only filtering", () => {
    const layers = sampleLayers();
    const hits = searchUnifiedFields(layers, "PrimalWorldSettings::WorldToMeters");
    expect(hits.length).toBe(1);
    expect(hits[0].delta).toBe(0);

    const diffHits = searchUnifiedFields(layers, "PrimalWorldSettings::WorldToMeters", { diffOnly: true });
    expect(diffHits.length).toBe(0);

    const shifted = searchUnifiedFields(layers, "APrimalWorldSettings::bUseSingleplayer", { diffOnly: true });
    expect(shifted.length).toBe(1);
    expect(shifted[0].delta).toBe(-0x20);
    expect(shifted[0].bitInfo).toContain("mask=0x4");
  });

  test("inspectUnifiedClass merges Win/Linux fields, supports --diff-only and raw UE class names", () => {
    const layers = sampleLayers();
    const full = inspectUnifiedClass(layers, "PrimalWorldSettings");
    expect(full).not.toBeNull();
    expect(full!.className).toBe("APrimalWorldSettings");
    expect(full!.winServerSize).toBe(0x1110);
    expect(full!.linuxSize).toBe(0x10f0);
    expect(full!.sizeDelta).toBe(-0x20);
    expect(full!.fields.length).toBe(4);
    expect(full!.virtuals.length).toBe(2);
    expect(full!.linuxFunctions.length).toBe(1);

    const diffOnly = inspectUnifiedClass(layers, "APrimalWorldSettings", { diffOnly: true });
    expect(diffOnly!.fields.map((f) => f.fieldName)).toEqual([
      "bUseSingleplayerSettings",
      "DinosLerpToMaxRandomBaseLevel",
      "ClientOnlyFogScale",
    ]);

    const rendered = formatClassView(diffOnly!);
    expect(rendered).toContain("APrimalWorldSettings");
    expect(rendered).toContain("DinosLerpToMaxRandomBaseLevel");
    expect(rendered).toContain("Win:+0x0e50  Linux:+0x0e30  d:  -0x20");
    expect(rendered).toContain("Linux UFunctions (1");
  });

  test("fn lookup resolves by name and hex address with 16B prologue hex and Win RVA", () => {
    const layers = sampleLayers();
    const byName = searchLinuxFunctions(layers.linuxBin, "UpdateZone");
    expect(byName.length).toBe(1);
    expect(byName[0].addr).toBe(0x970e30);
    expect(byName[0].prologueHex).toBe("554889e5415741564155415453504889");
    expect(byName[0].winRva).toBe(0x00412340);

    const formatted = formatFuncHit(byName[0]);
    expect(formatted).toContain("0x0970e30");
    expect(formatted).toContain("pro=554889e5415741564155415453504889");
    expect(formatted).toContain("Win:0x00412340");
    expect(formatted).toContain("ANPCZoneManager::UpdateZone(float)");

    // Enclosing interior address lookup
    const byAddr = searchLinuxFunctions(layers.linuxBin, "0x970e44");
    expect(byAddr.length).toBe(1);
    expect(byAddr[0].name).toBe("ANPCZoneManager::UpdateZone");
  });

  test("graceful handling when layers are partially or completely missing", () => {
    const sample = sampleLayers();
    // Only Win Server present (Linux not dumped yet)
    const winOnly: UnifiedSdkLayers = {
      winClient: null,
      winServer: sample.winServer,
      linuxReflect: null,
      linuxBin: null,
    };
    const hits = searchUnifiedFields(winOnly, "DinosLerpToMaxRandomBaseLevel");
    expect(hits.length).toBe(1);
    expect(hits[0].winServerOffset).toBe(0x0e50);
    expect(hits[0].linuxOffset).toBeNull();
    expect(hits[0].delta).toBeNull();
    expect(formatFieldRow(hits[0])).toContain("Win:+0x0e50  Linux:N/A  delta:N/A");

    // Only Linux reflection present
    const linuxOnly: UnifiedSdkLayers = {
      winClient: null,
      winServer: null,
      linuxReflect: sample.linuxReflect,
      linuxBin: null,
    };
    const lHits = searchUnifiedFields(linuxOnly, "DinosLerpToMaxRandomBaseLevel");
    expect(lHits.length).toBe(1);
    expect(formatFieldRow(lHits[0])).toContain("Win:N/A  Linux:+0x0e30  delta:N/A");
    expect(searchLinuxFunctions(null, "UpdateZone")).toEqual([]);
  });

  test("loadSdkLayers disk round-trip and dump-linux event-driven script", () => {
    const tmp = mkdtempSync(join(tmpdir(), "ark-sdk-test-"));
    try {
      const sample = sampleLayers();
      writeFileAtomic(join(tmp, LAYER_FILES.winServer), JSON.stringify(sample.winServer));
      writeFileAtomic(join(tmp, LAYER_FILES.linuxReflect), JSON.stringify(sample.linuxReflect));
      writeFileAtomic(join(tmp, LAYER_FILES.linuxBin), JSON.stringify(sample.linuxBin));

      const loaded = loadSdkLayers(tmp);
      expect(loaded.winClient).toBeNull();
      expect(loaded.winServer?.classes.length).toBe(2);
      expect(loaded.linuxReflect?.classes.length).toBe(2);
      expect(loaded.linuxBin?.functions.length).toBe(2);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }

    expect(resolveRemoteStateDir({ map: "TheIsland" })).toBe("/srv/ark/maps/TheIsland");
    expect(resolveRemoteStateDir({ testmap: "stage-theisland" })).toBe("/srv/ark/testmaps/stage-theisland");

    const script = buildDumpLinuxRemoteScript("/srv/ark/testmaps/stage-theisland");
    expect(script).toContain("sdk-dump.req");
    expect(script).toContain("watch-run wait --timeout 30s --until '/srv/ark/testmaps/stage-theisland/sdk-dump.done'");
    expect(script).toContain("/srv/ark/sdk/linux-reflect-sdk.json");
    expect(script).not.toContain("sleep ");
  });
});
