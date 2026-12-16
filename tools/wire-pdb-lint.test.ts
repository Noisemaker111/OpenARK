import { describe, expect, test } from "bun:test";
import {
  checkRepLayoutStructs,
  checkStructSchemas,
  classifyGenParam,
  classifyPdbFieldType,
  classifyPdbType,
  demangleMsvcRpc,
  diffRpcsAgainstPdb,
  type EffectiveRpc,
  type RepCmd,
} from "./wire-pdb-lint.ts";

describe("wire-pdb-lint", () => {
  test("demangles MSVC x64 RPC symbols including structs, arrays, enums, and backrefs", () => {
    const dino = demangleMsvcRpc(
      "?ClientRefreshDinoOrderGroup_Implementation@AShooterPlayerState@@UEAAXHUFDinoOrderGroup@@H@Z",
    );
    expect(dino).toEqual({
      fn: "ClientRefreshDinoOrderGroup",
      cls: "AShooterPlayerState",
      params: ["int32", "FDinoOrderGroup", "int32"],
    });

    const transfer = demangleMsvcRpc(
      "?ServerTransferAllFromRemoteInventory_Implementation@AShooterPlayerController@@UEAAXPEAVUPrimalInventoryComponent@@AEBVFString@@11_N@Z",
    );
    expect(transfer).toEqual({
      fn: "ServerTransferAllFromRemoteInventory",
      cls: "AShooterPlayerController",
      params: ["Ptr(UPrimalInventoryComponent)", "FString", "FString", "FString", "bool"],
    });

    const voidFn = demangleMsvcRpc("?ClientPlayHarvestAnim_Implementation@AShooterCharacter@@UEAAXXZ");
    expect(voidFn).toEqual({ fn: "ClientPlayHarvestAnim", cls: "AShooterCharacter", params: [] });

    const arrFn = demangleMsvcRpc(
      "?ClientReceiveSpawnPoints_Implementation@AShooterPlayerState@@UEAAXAEBV?$TArray@UFSpawnPointInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z",
    );
    expect(arrFn?.params).toEqual(["TArray<FSpawnPointInfo,TSizedDefaultAllocator<INT>>"]);
  });

  test("catches flattened struct params (StrProperty vs FDinoOrderGroup) and param count mismatches", () => {
    const rpcs: EffectiveRpc[] = [
      {
        cls: "ShooterPlayerState",
        name: "ClientRefreshDinoOrderGroup",
        idx: 49,
        flags: 0x01020cc0,
        src: "gen",
        params: [
          { name: "groupIndex", prop_class: "IntProperty", detail: "-" },
          { name: "groupData", prop_class: "StrProperty", detail: "-" },
          { name: "UseCurrentlySelectedGroup", prop_class: "IntProperty", detail: "-" },
        ],
      },
      {
        cls: "ShooterPlayerController",
        name: "ServerTransferAllFromRemoteInventory",
        idx: 350,
        flags: 0x00220cc0,
        src: "stock",
        params: [
          { name: "inventoryComp", prop_class: "ObjectProperty", detail: "-" },
          { name: "bIsFromQuickMove", prop_class: "BoolProperty", detail: "-" },
        ],
      },
    ];
    const pdbByKey = new Map<string, string[]>([
      ["ShooterPlayerState::ClientRefreshDinoOrderGroup", ["int32", "FDinoOrderGroup", "int32"]],
      [
        "ShooterPlayerController::ServerTransferAllFromRemoteInventory",
        ["Ptr(UPrimalInventoryComponent)", "FString", "FString", "FString", "bool"],
      ],
    ]);
    const res = diffRpcsAgainstPdb(rpcs, pdbByKey, new Map());
    expect(res.matched).toBe(2);
    expect(res.errors.length).toBe(2);
    expect(res.errors[0]).toContain("FDinoOrderGroup");
    expect(res.errors[1]).toContain("eff=2 vs PDB=5");
  });

  test("catches unresolved structs in both direct and array RPC parameters", () => {
    const rpcs: EffectiveRpc[] = [
      {
        cls: "ShooterPlayerState",
        name: "SendTribeInviteData",
        idx: 67,
        flags: 0x01020cc0,
        src: "gen",
        params: [{ name: "TribeInviteData", prop_class: "StructProperty", detail: "MissingStruct" }],
      },
    ];
    const errs = checkStructSchemas(rpcs, new Set(["TribeData"]));
    expect(errs.length).toBe(1);
    expect(errs[0]).toContain("MissingStruct");
  });

  test("classifies PDB and gen_layouts types consistently", () => {
    expect(classifyPdbType("FDinoOrderGroup")).toEqual({ kind: "Struct", structName: "DinoOrderGroup" });
    expect(classifyGenParam({ name: "g", prop_class: "StructProperty", detail: "DinoOrderGroup" })).toEqual({
      kind: "Struct",
      structName: "DinoOrderGroup",
    });
    expect(classifyPdbFieldType("U32:1@bit0")).toBe("Bool");
    expect(classifyPdbFieldType("TEnumAsByte<enum ENetRole>")).toBe("Byte");
    expect(classifyPdbFieldType("TWeakObjectPtr<APrimalDinoCharacter,FWeakObjectPtr,FIndexToObject>")).toBe("Object");
    expect(classifyPdbFieldType("TArray<FString,TSizedDefaultAllocator<32> >")).toBe("Array");
  });

  test("catches unresolved RepLayout structs while allowing UE4 FlattenedStruct sub-handles", () => {
    const cmds: RepCmd[] = [
      { cls: "ShooterPlayerState", handle: 83, name: "MyTribeData_5", prop_class: "ArrayProperty", detail: "-", array_inner_class: "StructProperty", array_inner_detail: "FlattenedStruct(11)" },
      { cls: "PrimalStructure", handle: 99, name: "BrokenStruct", prop_class: "StructProperty", detail: "NoSuchStruct", array_inner_class: "-", array_inner_detail: "-" },
    ];
    const errs = checkRepLayoutStructs(cmds, new Set(["RepMovement"]));
    expect(errs.length).toBe(1);
    expect(errs[0]).toContain("NoSuchStruct");
  });
});
