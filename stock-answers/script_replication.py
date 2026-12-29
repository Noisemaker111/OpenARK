"""Bind live script properties to the native actor channels from ARK's FRepLayout."""
from collections import defaultdict
from pathlib import Path
import re

from replicated_values import References, Registry, Replication

ROOT = Path(__file__).resolve().parents[1]
CHANNELS = (
    "APrimalDinoCharacter", "AShooterCharacter", "AShooterGameState",
    "AShooterWeapon", "APrimalBuff", "AWorldSettings", "ADroppedItem", "AShooterPlayerController",
    "AShooterPlayerState", "AMatineeActor", "UStructurePaintingComponent",
    "UPrimalCharacterStatusComponent", "UPrimalPlayerStatusComponent", "UPrimalDinoStatusComponent",
    "APrimalStructure", "APrimalStructureItemContainer", "APrimalStructureElevatorPlatform",
    "APrimalStructureMovingContainer", "APrimalStructureTurretBallista", "APrimalStructureElevatorTrack",
    "APrimalStructureExplosive", "APrimalStructureSeaMine", "APrimalStructureTripwire",
    "APrimalStructureUnderwaterBase",
    "UPrimalShipAbilityComponent", "AMissionType", "AMissionType_ModularMissionBase",
    "USceneComponent", "UStaticMeshComponent",
    "APrimalBuff_Grappled", "APrimalBuff_MissionData", "APrimalBuff_Companion",
    "AShooterWeapon_Climb", "APrimalWeaponGPS", "AShooterWeapon_MeleeLock",
    "APrimalWeaponBoomerang", "APrimalWeaponBow", "AShooterWeapon_InstantCharging",
    "ASkeletalMeshActor", "APrimalRift",
    "ADroppedItemMission", "ADroppedItemTorch", "AExponentialHeightFog",
    "AHazardTrigger", "ALight", "AReverbVolume", "ASkyLight",
    "AWaterVolumeWithBuffs", "UTimelineComponent", "UWheeledVehicleMovementComponent",
)
SCALARS = {"Bool", "Byte", "Int", "UInt32", "UInt64", "Float", "Double", "Str", "Name",
           "WeakObject", "Object", "Class", "Vector", "Rotator", "Vector_NetQuantize100",
           "Vector_NetQuantize", "Vector_NetQuantizeNormal", "Rotator_NetQuantize", "Rotator_NetQuantizeSmartPitch"}
STRUCT_ARRAYS = {
    "AShooterGameState", "UPrimalShipAbilityComponent", "AMissionType",
    "AMissionType_ModularMissionBase", "APrimalBuff_Grappled",
}


def serializer(r, prop):
    kind = r.kind(prop).removesuffix("Property")
    if kind == "Struct":
        return r.name(r.a.get(prop, "UStructProperty", "Struct"))
    return kind


def member_path(r, cmd, owner, base_offset):
    """Nested reflected members have a wire name and a separate source path."""
    a = r.a
    field = a.get(cmd, "FRepLayoutCmd", "Property")
    outer = a.get(field, "UObject", "Outer")
    name = r.name(field)
    delta = (a.get(cmd, "FRepLayoutCmd", "Offset") - base_offset
             - a.get(field, "UProperty", "Offset_Internal"))
    if owner != outer:
        parents = [v for v in r.fields(owner) if r.kind(v) == "StructProperty"
                   and a.get(v, "UStructProperty", "Struct") == outer
                   and a.get(v, "UProperty", "Offset_Internal") == delta
                   and a.get(v, "UProperty", "ArrayDim") == 1]
        if len(parents) != 1:
            raise ValueError("unresolved member " + name)
        name = r.name(parents[0]) + "." + name
    elif delta:
        raise ValueError("wrong offset for " + name)
    if not re.fullmatch(r"\w+(?:\.\w+)?", name):
        raise ValueError(name)
    return name


def array_paths(r, rep, element, first, end):
    """Follow the same inner command ranges as tools/gen-game-state-arrays.py."""
    a = r.a
    owner = a.get(element, "UStructProperty", "Struct")
    paths = []
    j = first + 1
    while j < end - 1:
        command = rep.commands[j]
        prop = a.get(command, "FRepLayoutCmd", "Property")
        if not prop or a.get(command, "FRepLayoutCmd", "RelativeHandle") != len(paths) + 1:
            raise ValueError("unexpected member command")
        paths.append(member_path(r, command, owner, 0))
        if r.kind(prop) == "ArrayProperty":
            after = a.get(command, "FRepLayoutCmd", "EndCmd")
            if not j < after <= end - 1:
                raise ValueError("invalid nested array")
            j = after
        else:
            j += 1
    if not paths or j != end - 1 or a.get(rep.commands[j], "FRepLayoutCmd", "Property"):
        raise ValueError("invalid array command range")
    return paths


def bindings(r, rep, native, arrays, first=1):
    """One tag can feed several handles. A dynamic array has just one outer handle."""
    a = r.a
    roots = defaultdict(list)
    handles = set()
    for i, parent in enumerate(rep.parents):
        # Creature lifetime conditions depend on the cooked species. The channel
        # filters these after collecting the native values, including script writes.
        if i not in rep.eligible and native != "APrimalDinoCharacter":
            continue
        prop = a.get(parent, "FRepParentCmd", "Property")
        if a.get(prop, "UProperty", "ArrayDim") != 1:
            continue
        root = r.name(prop)
        start, end = (a.get(parent, "FRepParentCmd", key) for key in ("CmdStart", "CmdEnd"))
        array = r.kind(prop) == "ArrayProperty"
        for cmd in rep.commands[start:start + 1 if array else end]:
            handle = a.get(cmd, "FRepLayoutCmd", "RelativeHandle")
            if handle < first:
                continue
            field = a.get(cmd, "FRepLayoutCmd", "Property")
            if array:
                if field != prop:
                    raise ValueError(f"unexpected array command for {native}::{root}")
                element = a.get(prop, "UArrayProperty", "Inner")
                kind = serializer(r, element)
                if native in STRUCT_ARRAYS and r.kind(element) == "StructProperty":
                    try:
                        paths = array_paths(r, rep, element, start, end)
                    except ValueError:
                        continue
                    if not kind.isidentifier() or arrays.setdefault(kind, paths) != paths:
                        raise ValueError(kind)
                    kind = "Array"
            else:
                kind = serializer(r, field)
            if kind not in SCALARS and kind != "Array":
                continue
            name, member = root, ""
            if prop != field:
                owner = a.get(prop, "UStructProperty", "Struct")
                try:
                    member = member_path(r, cmd, owner, a.get(prop, "UProperty", "Offset_Internal"))
                except ValueError:
                    continue
                name += "." + r.name(field)
            if not handle or handle in handles or not re.fullmatch(r"\w+(?:\.\w+)?", name):
                raise ValueError((native, name, handle))
            handles.add(handle)
            roots[root].append((handle, name, member))
    if len({k.lower() for k in roots}) != len(roots):
        raise ValueError("ambiguous name on " + native)
    return roots


def generate():
    r = Registry()
    refs = References(r)
    target = ROOT / "blood-ark-server/native_script_commands.blood"
    marker = "// Generated by stock-answers/script_replication.py"
    before, found, _ = target.read_text().partition(marker)
    if not found:
        raise ValueError("missing generator marker")
    lines = [before + marker, """/// The native commands a single script property can change, including struct members.
/// @derived ShooterGameServer.exe FRepLayout::InitFromObjectClass, FRepParentCmd, FRepLayoutCmd
fn native_script_commands(native: str, root: str) -> Vec<(u16, str, str)> {
    match native {"""]
    arrays = {}
    base = CHANNELS[0]
    owners = {line.split("\t")[1].split("::")[0] for line in (ROOT / "ark-server-list/stock.tsv").read_text().splitlines()
              if line.startswith("value\t") and line.endswith("\t")}
    species = sorted(name for name in owners if (0, base) in r.a.layouts.of(name)[2])
    for native in [*CHANNELS, *species]:
        rep = Replication(r, native, refs)
        if native == base:
            first = 1 + max(r.a.get(cmd, "FRepLayoutCmd", "RelativeHandle") for cmd in rep.commands)
        entries = bindings(r, rep, native, arrays, first if native in species else 1)
        print(native, len(entries), "properties,", sum(map(len, entries.values())), "commands")
        lines.append(f'        "{native[1:]}" => match root {{')
        for root, commands in sorted(entries.items()):
            values = ", ".join(f'({handle}u16, "{name}", "{member}")' for handle, name, member in commands)
            lines.append(f'            "{root.lower()}" => [{values}]')
        lines.extend(["            _ => []", "        }"])
    lines.extend(["        _ => []", "    }", "}"])
    lines.extend(["", "/// @derived FRepLayout::InitFromProperty_r inner array handles",
                  "fn native_array_fields(kind: StockStructKind) -> Vec<str> {", "    match kind {"])
    for kind, paths in sorted(arrays.items()):
        words = ", ".join(f'"{path}"' for path in paths)
        lines.append(f"        .{kind} => [{words}]")
    lines.extend(["        _ => []", "    }", "}"])
    target.write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    generate()
