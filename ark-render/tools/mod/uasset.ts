// Cooked UE4.5-ARK (ver 404, lic 10) data-only Blueprint .uasset writer/reader and .mod / mod.info / modmeta.info packager.
/**
 * Generates engine-native cooked ARK: Survival Evolved mod files without the ARK Dev Kit editor:
 * - 5-export data-only Blueprint `.uasset` files (PrimalGameData, PrimalItem, PrimalEngramEntry,
 *   PrimalDinoCharacter, NPCSpawnEntriesContainer, or any subclass whose changes are CDO properties)
 * - `mod.info`, `modmeta.info`, and `<id>.mod` matching the exact byte layout read by
 *   `FSteamWorkshop::LoadInstalledMods` and `UShooterEngine::LoadGameMods`.
 */
import { createHash } from "node:crypto";

export const PACKAGE_FILE_TAG = 0x9e2a83c1;
const LEGACY_FILE_VERSION = -3;
const LEGACY_UE3_VERSION = 864;
const FILE_VERSION_UE4: 404 = 404;
const FILE_VERSION_LICENSEE_UE4 = 10;
const PKG_FILTER_EDITOR_ONLY = 0x80000000;

export type AssetRef = {
  /** Package path, e.g. `/Game/Mods/MyMod/MyItem` or `/Script/ShooterGame`. */
  packagePath: string;
  /** Object name inside that package, e.g. `MyItem_C` or `PrimalEngramEntry`. */
  objectName: string;
  /** Class package of the referenced object (default `/Script/Engine` for `_C` Blueprints, `/Script/CoreUObject` for native classes). */
  classPackage?: string;
  /** Class name of the referenced object (default `BlueprintGeneratedClass` for `_C` Blueprints, `Class` for native classes). */
  className?: string;
};

export type PropValue =
  | { type: "str"; value: string }
  | { type: "int"; value: number }
  | { type: "float"; value: number }
  | { type: "bool"; value: boolean }
  | { type: "name"; value: string }
  | { type: "object"; ref: AssetRef }
  | { type: "object_array"; refs: AssetRef[] }
  | { type: "class_additions"; entries: Array<{ forClass: AssetRef; additions: AssetRef[] }> }
  | { type: "remap_array"; entries: Array<{ from: AssetRef; to: AssetRef }> }
  | { type: "resource_array"; entries: Array<{ resource: AssetRef; quantity: number; exact?: boolean }> };

export interface BlueprintAssetSpec {
  /** Full long package name, e.g. `/Game/Mods/MyMod/PrimalGameData_BP_MyMod`. */
  packagePath: string;
  /** Asset object name, e.g. `PrimalGameData_BP_MyMod` (generated class becomes `<name>_C`). */
  assetName: string;
  /** Parent class (Blueprint `_C` or native `/Script/...` class). */
  parent: AssetRef;
  /** Config category for `UClass::ClassConfigName` (default `"Game"`). */
  classConfigName?: string;
  /** CDO property overrides written into `Default__<assetName>_C`. */
  properties: Record<string, PropValue>;
  /** Optional deterministic 16-byte GUID seed (defaults to SHA-256 of `packagePath`). */
  guidSeed?: string;
}

export class Writer {
  private chunks: Buffer[] = [];
  private len = 0;

  get offset(): number {
    return this.len;
  }

  u8(v: number) {
    const b = Buffer.alloc(1);
    b.writeUInt8(v & 0xff, 0);
    this.push(b);
  }
  u16(v: number) {
    const b = Buffer.alloc(2);
    b.writeUInt16LE(v & 0xffff, 0);
    this.push(b);
  }
  i32(v: number) {
    const b = Buffer.alloc(4);
    b.writeInt32LE(v | 0, 0);
    this.push(b);
  }
  u32(v: number) {
    const b = Buffer.alloc(4);
    b.writeUInt32LE(v >>> 0, 0);
    this.push(b);
  }
  i64(v: bigint) {
    const b = Buffer.alloc(8);
    b.writeBigInt64LE(v, 0);
    this.push(b);
  }
  u64(v: bigint) {
    const b = Buffer.alloc(8);
    b.writeBigUInt64LE(v, 0);
    this.push(b);
  }
  f32(v: number) {
    const b = Buffer.alloc(4);
    b.writeFloatLE(v, 0);
    this.push(b);
  }
  bytes(b: Buffer | Uint8Array) {
    this.push(Buffer.from(b));
  }
  fstring(s: string) {
    if (s.length === 0) {
      this.i32(0);
      return;
    }
    const raw = Buffer.from(s, "utf8");
    this.i32(raw.length + 1);
    this.push(raw);
    this.u8(0);
  }
  fname(idx: number, num = 0) {
    this.i32(idx);
    this.i32(num);
  }
  private push(b: Buffer) {
    this.chunks.push(b);
    this.len += b.length;
  }
  finish(): Buffer {
    return Buffer.concat(this.chunks, this.len);
  }
}

/** Parse a UE4 class reference string like `/Game/Path/Asset.Asset_C` or `/Script/ShooterGame.PrimalEngramEntry`. */
export function parseAssetRef(spec: string): AssetRef {
  const cleaned = spec.trim().replace(/^BlueprintGeneratedClass'|'$/g, "").replace(/^Class'|'$/g, "");
  const dot = cleaned.lastIndexOf(".");
  if (dot < 0) {
    const seg = cleaned.split("/").pop() || cleaned;
    const isNative = cleaned.startsWith("/Script/");
    return {
      packagePath: cleaned,
      objectName: isNative ? seg : `${seg}_C`,
      classPackage: isNative ? "/Script/CoreUObject" : "/Script/Engine",
      className: isNative ? "Class" : "BlueprintGeneratedClass",
    };
  }
  const packagePath = cleaned.slice(0, dot);
  const objectName = cleaned.slice(dot + 1);
  const isNative = packagePath.startsWith("/Script/");
  return {
    packagePath,
    objectName,
    classPackage: isNative ? "/Script/CoreUObject" : "/Script/Engine",
    className: isNative ? "Class" : "BlueprintGeneratedClass",
  };
}

function deterministicGuid(seed: string): Buffer {
  return createHash("sha256").update(seed).digest().subarray(0, 16);
}

export function guidHexUpper(seed: string): string {
  return deterministicGuid(seed).toString("hex").toUpperCase();
}

interface ImportEntry {
  classPackage: string;
  className: string;
  outerIndex: number; // 0 for package, negative (-1..-N) for parent import
  objectName: string;
}

/**
 * Writes a 100% cooked UE4.5-ARK 5-export data-only Blueprint `.uasset`:
 *   Export 1: EntryPoint (IntProperty, outer=Export 2)
 *   Export 2: ExecuteUbergraph_<AssetName> (Function, outer=Export 3)
 *   Export 3: <AssetName>_C (BlueprintGeneratedClass)
 *   Export 4: Default__<AssetName>_C (CDO, class=Export 3)
 *   Export 5: <AssetName> (Blueprint)
 */
export function buildBlueprintUasset(spec: BlueprintAssetSpec): Buffer {
  const className = `${spec.assetName}_C`;
  const cdoName = `Default__${className}`;
  const uberName = `ExecuteUbergraph_${spec.assetName}`;
  const configName = spec.classConfigName ?? "Game";
  const parentPkg = spec.parent.packagePath;
  const parentObj = spec.parent.objectName;
  const parentClsPkg = spec.parent.classPackage ?? (parentPkg.startsWith("/Script/") ? "/Script/CoreUObject" : "/Script/Engine");
  const parentClsName = spec.parent.className ?? (parentPkg.startsWith("/Script/") ? "Class" : "BlueprintGeneratedClass");
  const parentCdoName = `Default__${parentObj}`;

  // Collect Imports (1-based negative indices: -1, -2, ...).
  const imports: ImportEntry[] = [];
  const importKeyToIdx = new Map<string, number>();

  const ensurePackageImport = (pkgPath: string): number => {
    const key = `PKG|${pkgPath}`;
    const existing = importKeyToIdx.get(key);
    if (existing !== undefined) return existing;
    const idx = -(imports.length + 1);
    imports.push({ classPackage: "/Script/CoreUObject", className: "Package", outerIndex: 0, objectName: pkgPath });
    importKeyToIdx.set(key, idx);
    return idx;
  };

  const ensureObjectImport = (ref: AssetRef): number => {
    const cPkg = ref.classPackage ?? (ref.packagePath.startsWith("/Script/") ? "/Script/CoreUObject" : "/Script/Engine");
    const cName = ref.className ?? (ref.packagePath.startsWith("/Script/") ? "Class" : "BlueprintGeneratedClass");
    const key = `OBJ|${ref.packagePath}|${ref.objectName}|${cPkg}|${cName}`;
    const existing = importKeyToIdx.get(key);
    if (existing !== undefined) return existing;
    const outerIdx = ensurePackageImport(ref.packagePath);
    const idx = -(imports.length + 1);
    imports.push({ classPackage: cPkg, className: cName, outerIndex: outerIdx, objectName: ref.objectName });
    importKeyToIdx.set(key, idx);
    return idx;
  };

  // Core UE4 imports needed by every 5-export Blueprint asset.
  const impParent = ensureObjectImport({
    packagePath: parentPkg,
    objectName: parentObj,
    classPackage: parentClsPkg,
    className: parentClsName,
  });
  const impFunction = ensureObjectImport({
    packagePath: "/Script/CoreUObject",
    objectName: "Function",
    classPackage: "/Script/CoreUObject",
    className: "Class",
  });
  const impIntProperty = ensureObjectImport({
    packagePath: "/Script/CoreUObject",
    objectName: "IntProperty",
    classPackage: "/Script/CoreUObject",
    className: "Class",
  });
  const impObject = ensureObjectImport({
    packagePath: "/Script/CoreUObject",
    objectName: "Object",
    classPackage: "/Script/CoreUObject",
    className: "Class",
  });
  const impBlueprint = ensureObjectImport({
    packagePath: "/Script/Engine",
    objectName: "Blueprint",
    classPackage: "/Script/CoreUObject",
    className: "Class",
  });
  const impBpGenClass = ensureObjectImport({
    packagePath: "/Script/Engine",
    objectName: "BlueprintGeneratedClass",
    classPackage: "/Script/CoreUObject",
    className: "Class",
  });
  const impParentCdo = ensureObjectImport({
    packagePath: parentPkg,
    objectName: parentCdoName,
    classPackage: parentPkg,
    className: parentObj,
  });

  // Pre-register all object imports referenced by CDO properties so they get import indices.
  const cdoDepImports = new Set<number>();
  for (const prop of Object.values(spec.properties)) {
    if (prop.type === "object") {
      cdoDepImports.add(ensureObjectImport(prop.ref));
    } else if (prop.type === "object_array") {
      for (const r of prop.refs) cdoDepImports.add(ensureObjectImport(r));
    } else if (prop.type === "class_additions") {
      for (const row of prop.entries) {
        cdoDepImports.add(ensureObjectImport(row.forClass));
        for (const addition of row.additions) cdoDepImports.add(ensureObjectImport(addition));
      }
    } else if (prop.type === "remap_array") {
      for (const e of prop.entries) {
        cdoDepImports.add(ensureObjectImport(e.from));
        cdoDepImports.add(ensureObjectImport(e.to));
      }
    } else if (prop.type === "resource_array") {
      for (const e of prop.entries) {
        cdoDepImports.add(ensureObjectImport(e.resource));
      }
    }
  }

  // Collect Name Table (deduplicated, sorted ASCII like UE4 cooker).
  const nameSet = new Set<string>([
    spec.packagePath,
    spec.assetName,
    className,
    cdoName,
    uberName,
    "None",
    "EntryPoint",
    configName,
    "ParentClass",
    "BlueprintSystemVersion",
    "GeneratedClass",
    "bLegacyNeedToPurgeSkelRefs",
    "bLegacyGeneratedClassIsAuthoritative",
    "BlueprintGuid",
    "Guid",
    "ObjectProperty",
    "IntProperty",
    "BoolProperty",
    "StructProperty",
  ]);
  for (const im of imports) {
    nameSet.add(im.classPackage);
    nameSet.add(im.className);
    nameSet.add(im.objectName);
  }
  for (const [k, v] of Object.entries(spec.properties)) {
    nameSet.add(k);
    switch (v.type) {
      case "str":
        nameSet.add("StrProperty");
        break;
      case "int":
        nameSet.add("IntProperty");
        break;
      case "float":
        nameSet.add("FloatProperty");
        break;
      case "bool":
        nameSet.add("BoolProperty");
        break;
      case "name":
        nameSet.add("NameProperty");
        nameSet.add(v.value);
        break;
      case "object":
        nameSet.add("ObjectProperty");
        break;
      case "object_array":
        nameSet.add("ArrayProperty");
        nameSet.add("ObjectProperty");
        break;
      case "class_additions":
        for (const name of ["ArrayProperty", "StructProperty", "ObjectProperty", "ForClass", "ClassAdditions"]) nameSet.add(name);
        break;
      case "remap_array":
        nameSet.add("ArrayProperty");
        nameSet.add("StructProperty");
        nameSet.add("FromClass");
        nameSet.add("ToClass");
        nameSet.add("ObjectProperty");
        break;
      case "resource_array":
        nameSet.add("ArrayProperty");
        nameSet.add("StructProperty");
        nameSet.add("BaseResourceRequirement");
        nameSet.add("ResourceItemType");
        nameSet.add("bCraftingRequireExactResourceType");
        nameSet.add("FloatProperty");
        nameSet.add("ObjectProperty");
        nameSet.add("BoolProperty");
        break;
    }
  }
  const names = Array.from(nameSet).sort((a, b) => (a.toLowerCase() < b.toLowerCase() ? -1 : a.toLowerCase() > b.toLowerCase() ? 1 : a < b ? -1 : 1));
  const nameIdx = (s: string): number => {
    const i = names.indexOf(s);
    if (i < 0) throw new Error(`missing name '${s}'`);
    return i;
  };
  const NONE = nameIdx("None");

  // Helper to serialize one UE4 tagged property into a Writer.
  const writeTag = (w: Writer, propName: string, propType: string, size: number, arrayIdx = 0) => {
    w.fname(nameIdx(propName));
    w.fname(nameIdx(propType));
    w.i32(size);
    w.i32(arrayIdx);
  };

  // --- Export 1: EntryPoint (UIntProperty, 36 bytes) ---
  const exp1 = (() => {
    const w = new Writer();
    w.fname(NONE); // empty tagged properties
    w.i32(0); // UField::Next = 0
    w.i32(0); // padding/flags
    w.i32(1); // ArrayDim = 1
    w.i32(0x80); // PropertyFlags = CPF_Parm (0x80)
    w.i32(0); // PropertyFlags high
    w.fname(NONE); // RepNotifyFunc = None
    return w.finish();
  })();

  // --- Export 2: ExecuteUbergraph_<AssetName> (UFunction, 36 bytes) ---
  const exp2 = (() => {
    const w = new Writer();
    w.fname(NONE); // empty tagged properties
    w.i32(0); // UField::Next
    w.i32(0); // SuperStruct
    w.i32(0); // Children (or 1 -> EntryPoint; in PrimalGameData_BP_AwesomeSpyglass offset 0x10 is 0, 0x14 is 1)
    w.i32(1); // Children = Export[1] (EntryPoint)
    w.i32(0); // ScriptBytecodeSize = 0
    w.i32(0); // ScriptStorageSize = 0
    w.u32(0); // FunctionFlags
    return w.finish();
  })();

  // --- Export 3: <AssetName>_C (UBlueprintGeneratedClass, 92 bytes) ---
  const exp3 = (() => {
    const w = new Writer();
    w.fname(NONE); // empty tagged properties
    w.i32(0); // UObject/UField padding
    w.i32(0); // UField::Next = 0
    w.i32(impParent); // SuperStruct = parent class import
    w.i32(2); // Children = Export[2] (ExecuteUbergraph)
    w.i32(0); // ScriptBytecodeSize = 0
    w.i32(0); // ScriptStorageSize = 0
    w.i32(1); // FuncMap.Num() = 1
    w.fname(nameIdx(uberName));
    w.i32(2); // Export[2]
    w.u32(0x00040030); // ClassFlags (CLASS_CompiledFromBlueprint | CLASS_HasInstancedReference | CLASS_Native? exact from AwesomeSpyglass)
    w.i32(impObject); // ClassWithin = /Script/CoreUObject.Object
    w.fname(nameIdx(configName)); // ClassConfigName = "Game"
    w.i32(5); // ClassGeneratedBy = Export[5] (Blueprint)
    w.i32(0); // Interfaces.Num() = 0
    w.i32(0); // bDeprecatedForceScriptOrder = 0
    w.fname(NONE); // Dummy = None
    w.i32(1); // bCooked = 1
    w.i32(4); // ClassDefaultObject = Export[4]
    return w.finish();
  })();

  // --- Export 4: Default__<AssetName>_C (CDO tagged property stream) ---
  const exp4 = (() => {
    const w = new Writer();
    for (const [k, v] of Object.entries(spec.properties)) {
      switch (v.type) {
        case "str": {
          const valW = new Writer();
          valW.fstring(v.value);
          const vb = valW.finish();
          writeTag(w, k, "StrProperty", vb.length);
          w.bytes(vb);
          break;
        }
        case "int": {
          writeTag(w, k, "IntProperty", 4);
          w.i32(v.value);
          break;
        }
        case "float": {
          writeTag(w, k, "FloatProperty", 4);
          w.f32(v.value);
          break;
        }
        case "bool": {
          writeTag(w, k, "BoolProperty", 0);
          w.u8(v.value ? 1 : 0);
          break;
        }
        case "name": {
          writeTag(w, k, "NameProperty", 8);
          w.fname(nameIdx(v.value));
          break;
        }
        case "object": {
          writeTag(w, k, "ObjectProperty", 4);
          w.i32(ensureObjectImport(v.ref));
          break;
        }
        case "object_array": {
          const inner = new Writer();
          inner.i32(v.refs.length);
          for (const r of v.refs) inner.i32(ensureObjectImport(r));
          const ib = inner.finish();
          writeTag(w, k, "ArrayProperty", ib.length);
          w.fname(nameIdx("ObjectProperty"));
          w.bytes(ib);
          break;
        }
        case "remap_array": {
          const inner = new Writer();
          inner.i32(v.entries.length);
          for (const e of v.entries) {
            writeTag(inner, "FromClass", "ObjectProperty", 4);
            inner.i32(ensureObjectImport(e.from));
            writeTag(inner, "ToClass", "ObjectProperty", 4);
            inner.i32(ensureObjectImport(e.to));
            inner.fname(NONE);
          }
          const ib = inner.finish();
          writeTag(w, k, "ArrayProperty", ib.length);
          w.fname(nameIdx("StructProperty"));
          w.bytes(ib);
          break;
        }
        case "class_additions": {
          const inner = new Writer();
          inner.i32(v.entries.length);
          for (const row of v.entries) {
            writeTag(inner, "ForClass", "ObjectProperty", 4);
            inner.i32(ensureObjectImport(row.forClass));
            writeTag(inner, "ClassAdditions", "ArrayProperty", 4 * (row.additions.length + 1));
            inner.fname(nameIdx("ObjectProperty"));
            inner.i32(row.additions.length);
            for (const addition of row.additions) inner.i32(ensureObjectImport(addition));
            inner.fname(NONE);
          }
          const bytes = inner.finish();
          writeTag(w, k, "ArrayProperty", bytes.length);
          w.fname(nameIdx("StructProperty"));
          w.bytes(bytes);
          break;
        }
        case "resource_array": {
          const inner = new Writer();
          inner.i32(v.entries.length);
          for (const e of v.entries) {
            writeTag(inner, "BaseResourceRequirement", "FloatProperty", 4);
            inner.f32(e.quantity);
            writeTag(inner, "ResourceItemType", "ObjectProperty", 4);
            inner.i32(ensureObjectImport(e.resource));
            writeTag(inner, "bCraftingRequireExactResourceType", "BoolProperty", 0);
            inner.u8(e.exact ? 1 : 0);
            inner.fname(NONE);
          }
          const ib = inner.finish();
          writeTag(w, k, "ArrayProperty", ib.length);
          w.fname(nameIdx("StructProperty"));
          w.bytes(ib);
          break;
        }
      }
    }
    w.fname(NONE); // End of CDO property list
    return w.finish();
  })();

  // --- Export 5: <AssetName> (UBlueprint, 198 bytes) ---
  const bpGuid = deterministicGuid(spec.guidSeed ?? `bp:${spec.packagePath}`);
  const exp5 = (() => {
    const w = new Writer();
    writeTag(w, "ParentClass", "ObjectProperty", 4);
    w.i32(impParent);
    writeTag(w, "BlueprintSystemVersion", "IntProperty", 4);
    w.i32(2);
    writeTag(w, "GeneratedClass", "ObjectProperty", 4);
    w.i32(3);
    writeTag(w, "bLegacyNeedToPurgeSkelRefs", "BoolProperty", 0);
    w.u8(0);
    writeTag(w, "bLegacyGeneratedClassIsAuthoritative", "BoolProperty", 0);
    w.u8(1);
    writeTag(w, "BlueprintGuid", "StructProperty", 16);
    w.fname(nameIdx("Guid"));
    w.bytes(bpGuid);
    w.fname(NONE);
    w.i32(0); // UBlueprint::bHasBeenRegenerated / trailing 0
    w.i32(1); // trailing 1 (matches AwesomeSpyglass & EngramEntry_AwesomeSpyglass verbatim)
    return w.finish();
  })();

  // Build DependsMap (5 arrays matching cooked UE4 layout).
  const depends = (() => {
    const w = new Writer();
    // Exp 1 (EntryPoint): []
    w.i32(0);
    // Exp 2 (ExecuteUbergraph): [1]
    w.i32(1);
    w.i32(1);
    // Exp 3 (Class_C): [impParent, 2, 5, 4]
    w.i32(4);
    w.i32(impParent);
    w.i32(2);
    w.i32(5);
    w.i32(4);
    // Exp 4 (CDO): [...cdoDepImports, 3, impParentCdo]
    const deps4 = [...cdoDepImports, 3, impParentCdo];
    w.i32(deps4.length);
    for (const d of deps4) w.i32(d);
    // Exp 5 (Blueprint): [impParent, 3]
    w.i32(2);
    w.i32(impParent);
    w.i32(3);
    return w.finish();
  })();

  return buildCookedPackage(spec.packagePath, names, imports, [
    { cls: impIntProperty, sup: 0, outer: 2, name: "EntryPoint", flags: 0x1, notEditorGame: 1 },
    { cls: impFunction, sup: 0, outer: 3, name: uberName, flags: 0x1, notEditorGame: 1 },
    { cls: impBpGenClass, sup: impParent, outer: 0, name: className, flags: 0x9, notEditorGame: 1 },
    { cls: 3, sup: 0, outer: 0, name: cdoName, flags: 0x19, notEditorGame: 0 },
    { cls: impBlueprint, sup: 0, outer: 0, name: spec.assetName, flags: 0xb, notEditorGame: 0 },
  ], [exp1, exp2, exp3, exp4, exp5], depends, spec.guidSeed);
}

/** `version` 405 is stock ARK's own cook (64-bit export size and offset); mods are cooked as 404. */
export function buildCookedPackage(
  packagePath: string,
  names: string[],
  imports: ImportEntry[],
  exportDefs: Array<{ cls: number; sup: number; outer: number; name: string; flags: number; notEditorGame: number }>,
  exportBlobs: Buffer[],
  depends: Buffer,
  guidSeed?: string,
  version: 404 | 405 = FILE_VERSION_UE4,
): Buffer {
  const nameIdx = (name: string) => names.indexOf(name);
  // Build NameTable bytes.
  const nameTable = (() => {
    const w = new Writer();
    for (const n of names) w.fstring(n);
    return w.finish();
  })();

  // Build ImportTable bytes.
  const importTable = (() => {
    const w = new Writer();
    for (const im of imports) {
      w.fname(nameIdx(im.classPackage));
      w.fname(nameIdx(im.className));
      w.i32(im.outerIndex);
      w.fname(nameIdx(im.objectName));
    }
    return w.finish();
  })();

  // Layout offsets (header is always 171 bytes for folder="None").
  const HEADER_SIZE = 171;
  const EXPORT_ENTRY_SIZE = version === 405 ? 76 : 68;
  const nameOffset = HEADER_SIZE;
  const importOffset = nameOffset + nameTable.length;
  const exportOffset = importOffset + importTable.length;
  const dependsOffset = exportOffset + exportDefs.length * EXPORT_ENTRY_SIZE;
  const strRefsOffset = dependsOffset + depends.length;
  const assetRegOffset = strRefsOffset;
  const totalHeaderSize = assetRegOffset + 4; // 4-byte 0 for AssetRegistryData

  const exportOffsets: number[] = [];
  let curOff = totalHeaderSize;
  for (const b of exportBlobs) {
    exportOffsets.push(curOff);
    curOff += b.length;
  }
  const bulkDataStartOffset = BigInt(curOff);

  // Build ExportTable (68 bytes per entry).
  const exportTable = (() => {
    const w = new Writer();
    for (let i = 0; i < exportDefs.length; i++) {
      const d = exportDefs[i];
      w.i32(d.cls);
      w.i32(d.sup);
      w.i32(d.outer);
      w.fname(nameIdx(d.name));
      w.u32(d.flags);
      if (version === 405) {
        w.i64(BigInt(exportBlobs[i].length));
        w.i64(BigInt(exportOffsets[i]));
      } else {
        w.i32(exportBlobs[i].length);
        w.i32(exportOffsets[i]);
      }
      w.i32(0); // bForcedExport
      w.i32(0); // bNotForClient
      w.i32(0); // bNotForServer
      w.bytes(Buffer.alloc(16, 0)); // PackageGuid
      w.u32(0); // PackageFlags
      w.i32(d.notEditorGame); // bNotForEditorGame
    }
    return w.finish();
  })();

  // Build 171-byte FPackageFileSummary header.
  const pkgGuid = deterministicGuid(guidSeed ?? `pkg:${packagePath}`);
  const pkgSrc = pkgGuid.readUInt32LE(0);
  const hdr = new Writer();
  hdr.u32(PACKAGE_FILE_TAG);
  hdr.i32(LEGACY_FILE_VERSION);
  hdr.i32(LEGACY_UE3_VERSION);
  hdr.i32(version);
  hdr.i32(FILE_VERSION_LICENSEE_UE4);
  hdr.i32(0); // CustomVersions.Num()
  hdr.i32(totalHeaderSize);
  hdr.fstring("None");
  hdr.u32(PKG_FILTER_EDITOR_ONLY);
  hdr.i32(names.length);
  hdr.i32(nameOffset);
  hdr.i32(exportDefs.length);
  hdr.i32(exportOffset);
  hdr.i32(imports.length);
  hdr.i32(importOffset);
  hdr.i32(dependsOffset);
  hdr.i32(0); // StringAssetReferencesCount
  hdr.i32(strRefsOffset);
  hdr.i32(0); // ThumbnailTableOffset
  hdr.bytes(pkgGuid);
  hdr.i32(1); // Generations.Num()
  hdr.i32(exportDefs.length);
  hdr.i32(names.length);
  // EngineVersion (0.0.0-0 "")
  hdr.u16(0);
  hdr.u16(0);
  hdr.u16(0);
  hdr.u32(0);
  hdr.fstring("");
  hdr.u32(0); // CompressionFlags
  hdr.i32(0); // CompressedChunks.Num()
  hdr.u32(pkgSrc);
  hdr.i32(0); // AdditionalPackagesToCook.Num()
  // FTextureAllocations: 3 empty TArrays (12 bytes: 0x8b..0x97)
  hdr.i32(0);
  hdr.i32(0);
  hdr.i32(0);
  hdr.i32(assetRegOffset); // 0x97..0x9b
  hdr.i64(bulkDataStartOffset); // 0x9b..0xa3
  hdr.i32(0); // WorldTileInfoDataOffset (0xa3..0xa7)
  hdr.i32(0); // ChunkIDs.Num() (0xa7..0xab = 171)
  const hdrBuf = hdr.finish();
  if (hdrBuf.length !== HEADER_SIZE) {
    throw new Error(`internal error: header size ${hdrBuf.length} != ${HEADER_SIZE}`);
  }

  const out = new Writer();
  out.bytes(hdrBuf);
  out.bytes(nameTable);
  out.bytes(importTable);
  out.bytes(exportTable);
  out.bytes(depends);
  out.i32(0); // AssetRegistryData (0 entries)
  for (const b of exportBlobs) out.bytes(b);
  out.u32(PACKAGE_FILE_TAG);
  return out.finish();
}

/** Writes `mod.info` (mod folder name, 1 map entry matching folder, 8-byte timestamp). */
export function buildIconUasset(packagePath: string, icon: { width: number; height: number; rgba: Uint8Array }): Buffer {
  const { width, height, rgba } = icon;
  if (width <= 0 || height <= 0 || rgba.length !== width * height * 4) throw new Error("invalid icon dimensions");
  const name = packagePath.split("/").pop()!;
  const format = "PF_B8G8R8A8";
  const names = [packagePath, "/Script/CoreUObject", "/Script/Engine", "Class", "ImportedSize", "IntPoint",
    "None", name, "Package", format, "StructProperty", "Texture2D"];
  const imports = [
    { classPackage: "/Script/CoreUObject", className: "Class", outerIndex: -2, objectName: "Texture2D" },
    { classPackage: "/Script/CoreUObject", className: "Package", outerIndex: 0, objectName: "/Script/Engine" },
  ];
  const fname = (w: Writer, value: string) => w.fname(names.indexOf(value));
  const w = new Writer();
  // UTexture and UTexture2D cooked serialization, as in Stock Note_Icon.uasset.
  fname(w, "ImportedSize");
  fname(w, "StructProperty");
  w.i32(8);
  w.i32(0);
  fname(w, "IntPoint");
  w.i32(width);
  w.i32(height);
  fname(w, "None");
  w.i32(0); // no UObject GUID
  w.u16(1); // UTexture strip flags
  w.u16(1); // UTexture2D strip flags
  w.i32(1); // bCooked
  fname(w, format);
  // UTexture::SerializeCookedPlatformData reads this as 4 bytes below package version 405.
  const skipOffset = w.offset;
  w.i32(0);
  w.i32(width);
  w.i32(height);
  w.i32(1); // NumSlices
  w.fstring(format);
  w.i32(0); // FirstMipToSerialize
  w.i32(1); // NumMips
  w.i32(1); // mip bCooked
  w.i32(0x40); // BULKDATA_ForceInlinePayload
  w.i32(rgba.length);
  w.i32(rgba.length);
  const mipOffset = w.offset;
  w.i64(0n);
  const bgra = Buffer.from(rgba);
  for (let i = 0; i < bgra.length; i += 4) {
    bgra[i] = rgba[i + 2];
    bgra[i + 2] = rgba[i];
  }
  w.bytes(bgra);
  w.i32(width);
  w.i32(height);
  const endPlatformData = w.offset;
  fname(w, "None");
  const deps = new Writer();
  deps.i32(1);
  deps.i32(-1);
  const buf = buildCookedPackage(packagePath, names, imports,
    [{ cls: -1, sup: 0, outer: 0, name, flags: 3, notEditorGame: 0 }], [w.finish()], deps.finish());
  const start = parseUasset(buf).exports[0].serialOffset;
  buf.writeInt32LE(start + endPlatformData, start + skipOffset);
  buf.writeBigInt64LE(BigInt(start + mipOffset + 8), start + mipOffset);
  return buf;
}

export function buildModInfo(folderName: string, maps: string[] = [folderName], timestampMs: bigint = BigInt(Date.now())): Buffer {
  const w = new Writer();
  w.fstring(folderName);
  w.u32(maps.length);
  for (const m of maps) w.fstring(m);
  w.u64(timestampMs);
  return w.finish();
}

/** Writes `modmeta.info` (5 key/value FString pairs read by ARK's mod loader). */
export function buildModMeta(opts: {
  primalGameDataPath: string;
  guidHex: string;
  modType?: string;
  version?: string;
}): Buffer {
  const pairs: Array<[string, string]> = [
    ["ModType", opts.modType ?? "1"],
    ["GameModBaseAsset", "TODO"],
    ["PrimalGameData", opts.primalGameDataPath],
    ["Version", opts.version ?? "2"],
    ["GUID", opts.guidHex],
  ];
  const w = new Writer();
  w.u32(pairs.length);
  for (const [k, v] of pairs) {
    w.fstring(k);
    w.fstring(v);
  }
  return w.finish();
}

/** Writes `<id>.mod` (matches `FSteamWorkshop::LoadInstalledMods` and `crates/panel/src/modinstall.rs` byte-for-byte). */
export function buildDotMod(id: bigint, maps: string[], modMeta: Buffer): Buffer {
  const w = new Writer();
  w.u64(id);
  w.fstring(""); // title empty (matches server installer)
  w.fstring(`../../../ShooterGame/Content/Mods/${id.toString()}`);
  w.u32(maps.length);
  for (const m of maps) w.fstring(m);
  w.bytes(Buffer.from([0x33, 0xff, 0x22, 0xff, 0x02, 0x00, 0x00, 0x00]));
  w.u8(1);
  w.bytes(modMeta);
  return w.finish();
}

export interface ParsedUasset {
  tag: number;
  ue4Version: number;
  licenseeVersion: number;
  totalHeaderSize: number;
  packageFlags: number;
  names: string[];
  imports: Array<{ classPackage: string; className: string; outerIndex: number; objectName: string }>;
  exports: Array<{ classIndex: number; superIndex: number; outerIndex: number; objectName: string; flags: number; serialSize: number; serialOffset: number }>;
  trailingMagic: number;
}

/** Parses and validates a cooked UE4.5-ARK `.uasset` file. */
export function parseUasset(buf: Buffer): ParsedUasset {
  let pos = 0;
  const u32 = () => {
    const v = buf.readUInt32LE(pos);
    pos += 4;
    return v;
  };
  const i32 = () => {
    const v = buf.readInt32LE(pos);
    pos += 4;
    return v;
  };
  const fstr = () => {
    const n = i32();
    if (n === 0) return "";
    if (n > 0) {
      const s = buf.subarray(pos, pos + n - 1).toString("utf8");
      pos += n;
      return s;
    }
    const chars = -n;
    const s = buf.subarray(pos, pos + (chars - 1) * 2).toString("utf16le");
    pos += chars * 2;
    return s;
  };

  const tag = u32();
  if (tag !== PACKAGE_FILE_TAG) throw new Error(`invalid uasset magic 0x${tag.toString(16)}`);
  i32(); // legacy
  i32(); // ue3
  const ue4Version = i32();
  const licenseeVersion = i32();
  const customCnt = i32();
  pos += customCnt * 20;
  const totalHeaderSize = i32();
  fstr(); // folder
  const packageFlags = u32();
  const nameCount = i32();
  const nameOffset = i32();
  const exportCount = i32();
  const exportOffset = i32();
  const importCount = i32();
  const importOffset = i32();

  pos = nameOffset;
  const names: string[] = [];
  for (let i = 0; i < nameCount; i++) names.push(fstr());

  pos = importOffset;
  const imports: ParsedUasset["imports"] = [];
  for (let i = 0; i < importCount; i++) {
    const cp = i32();
    i32();
    const cn = i32();
    i32();
    const outerIndex = i32();
    const on = i32();
    i32();
    imports.push({ classPackage: names[cp], className: names[cn], outerIndex, objectName: names[on] });
  }

  pos = exportOffset;
  const exports: ParsedUasset["exports"] = [];
  for (let i = 0; i < exportCount; i++) {
    const classIndex = i32();
    const superIndex = i32();
    const outerIndex = i32();
    const on = i32();
    i32();
    const flags = u32();
    const serialSize = i32();
    const serialOffset = i32();
    pos += 36; // 3 bools (12) + guid (16) + pflags (4) + bNotForEditorGame (4)
    exports.push({ classIndex, superIndex, outerIndex, objectName: names[on], flags, serialSize, serialOffset });
  }

  const trailingMagic = buf.readUInt32LE(buf.length - 4);
  return { tag, ue4Version, licenseeVersion, totalHeaderSize, packageFlags, names, imports, exports, trailingMagic };
}
