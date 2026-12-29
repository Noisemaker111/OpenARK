"""Generate native Blood RepLayouts and array-element structs from ARK's FRepLayout::InitFromObjectClass.

Run in the stock-answers environment. Reads only ARK's own class registrations and
FRepLayout commands from ShooterGameServer.exe; never reads replicated.tsv.
"""
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
SERVER = ROOT / "blood-ark-server"
sys.path.insert(0, str(ROOT / "stock-answers"))
from replicated_values import Registry, Replication

EXTRA_CLASSES = (
    "UPrimalShipAbilityComponent",
    "AMissionType",
    "AMissionType_ModularMissionBase",
    "USceneComponent",
    "UStaticMeshComponent",
    "APrimalBuff_Grappled",
    "APrimalBuff_MissionData",
    "APrimalBuff_Companion",
    "AShooterWeapon_Climb",
    "APrimalWeaponGPS",
    "AShooterWeapon_MeleeLock",
    "APrimalWeaponBoomerang",
    "APrimalWeaponBow",
    "AShooterWeapon_InstantCharging",
    "ASkeletalMeshActor",
    "APrimalRift",
    "ADroppedItemMission",
    "ADroppedItemTorch",
    "AExponentialHeightFog",
    "AHazardTrigger",
    "ALight",
    "AReverbVolume",
    "ASkyLight",
    "AWaterVolumeWithBuffs",
    "UTimelineComponent",
    "UWheeledVehicleMovementComponent",
)

# Complex nested-struct arrays whose inner serializers are not yet in StockStructKind.
SKIP_PROPERTIES = {
    ("APrimalBuff_MissionData", "CurrentMissions"),
}

SPECIAL_STRUCTS = {
    "RepMovement": ".RepMovement",
    "Vector": ".Vector",
    "Vector2D": ".Vector2D",
    "Vector_NetQuantize": ".QuantizeVector { q: .Whole }",
    "Vector_NetQuantize10": ".QuantizeVector { q: .Tenth }",
    "Vector_NetQuantize100": ".QuantizeVector { q: .Hundredth }",
    "Vector_NetQuantizeNormal": ".NormalVector",
    "Rotator": ".RotatorShort",
    "Rotator_NetQuantize": ".RotatorBytes",
    "Rotator_NetQuantizeSmartPitch": ".RotatorSmartPitch",
    "ItemNetInfo": ".Struct { kind: .ItemNetInfo }",
    "UniqueNetIdRepl": ".UniqueNetId",
    "NetworkGUID": ".NetworkGuid",
}

ARRAY_ELEM_TYPES = {
    "Bool": ".Bool",
    "Byte": ".Byte",
    "Int": ".Int32",
    "UInt32": ".UInt32",
    "UInt64": ".UInt64",
    "Float": ".Float",
    "Double": ".Double",
    "Name": ".Name",
    "Str": ".Str",
    "Object": ".Object",
    "WeakObject": ".Object",
    "Class": ".Object",
}


def prop_type(r, prop):
    a = r.a
    kind = r.kind(prop).removesuffix("Property")
    if kind == "Byte":
        enum = a.get(prop, "UByteProperty", "Enum")
        if enum:
            count = a.i32(enum + a.layouts.field("UEnum", "Names")[0] + 8)
            return f".Enum {{ max_value: {count}u32 }}"
        return ".Byte"
    if kind == "Struct":
        sname = r.name(a.get(prop, "UStructProperty", "Struct"))
        if sname in SPECIAL_STRUCTS:
            return SPECIAL_STRUCTS[sname]
        raise ValueError("unsupported atomic struct " + sname)
    return "." + {
        "Class": "Object",
        "WeakObject": "Object",
        "Int": "Int32",
    }.get(kind, kind)


def generate():
    r = Registry()
    a = r.a
    conditions = {v: k.removeprefix("COND_") for k, v in a.layouts.enum("ELifetimeCondition").items()}

    struct_variants = {}
    layout_fns = []
    dispatch_arms = []

    for cls in EXTRA_CLASSES:
        rep = Replication(r, cls, None)
        short = cls[1:]
        fn_name = "build_extra_" + re.sub(r"(?<!^)(?=[A-Z])", "_", short).lower().replace("__", "_") + "_layout"
        lines = [
            f"/// @derived ShooterGameServer.pdb {cls}::GetLifetimeReplicatedProps, FRepLayout::InitFromObjectClass",
            f"priv fn {fn_name}() -> RepLayout {{",
            f'    let l = RepLayout.new("{short}")',
        ]
        for i in sorted(rep.eligible):
            parent = rep.parents[i]
            prop = a.get(parent, "FRepParentCmd", "Property")
            root = r.name(prop)
            if (cls, root) in SKIP_PROPERTIES:
                continue
            cond = conditions[a.get(parent, "FRepParentCmd", "Condition")]
            start, end = a.get(parent, "FRepParentCmd", "CmdStart"), a.get(parent, "FRepParentCmd", "CmdEnd")
            dim = a.get(prop, "UProperty", "ArrayDim")
            pkind = r.kind(prop).removesuffix("Property")
            if pkind == "Array":
                cmd = rep.commands[start]
                handle = a.get(cmd, "FRepLayoutCmd", "RelativeHandle")
                inner = a.get(prop, "UArrayProperty", "Inner")
                ikind = r.kind(inner).removesuffix("Property")
                if ikind == "Struct":
                    sname = r.name(a.get(inner, "UStructProperty", "Struct"))
                    if sname in SPECIAL_STRUCTS:
                        elem = {"Vector": ".Vector", "Vector_NetQuantize": ".VectorQuantizeWhole",
                                "Vector_NetQuantizeNormal": ".NormalVector", "Rotator_NetQuantize": ".RotatorBytes"}[sname]
                    else:
                        fields = []
                        j = start + 1
                        while j < end - 1:
                            q = a.get(rep.commands[j], "FRepLayoutCmd", "Property")
                            if not q or a.get(rep.commands[j], "FRepLayoutCmd", "RelativeHandle") != len(fields) + 1:
                                raise ValueError(f"unexpected inner handle in {cls}::{root} at {j}")
                            if r.kind(q) == "ArrayProperty":
                                nested = a.get(q, "UArrayProperty", "Inner")
                                nkind = r.kind(nested).removesuffix("Property")
                                ty = f".DynamicArray {{ elem: {ARRAY_ELEM_TYPES[nkind]} }}"
                                j = a.get(rep.commands[j], "FRepLayoutCmd", "EndCmd")
                            else:
                                ty = prop_type(r, q)
                                j += 1
                            fields.append(f"            f.push({ty}) // {r.name(q)}")
                        if not fields or j != end - 1 or a.get(rep.commands[end - 1], "FRepLayoutCmd", "Property"):
                            raise ValueError(f"invalid struct array range for {cls}::{root}")
                        if sname in struct_variants and struct_variants[sname] != fields:
                            raise ValueError("conflicting struct layout for " + sname)
                        struct_variants[sname] = fields
                        elem = f".Struct {{ kind: .{sname} }}"
                else:
                    elem = ARRAY_ELEM_TYPES[ikind]
                lines.append(f'    l.add({handle}u16, "{root}", .DynamicArray {{ elem: {elem} }}, .{cond})')
            elif pkind == "Struct":
                sname = r.name(a.get(prop, "UStructProperty", "Struct"))
                if sname in SPECIAL_STRUCTS and end == start + 1:
                    handle = a.get(rep.commands[start], "FRepLayoutCmd", "RelativeHandle")
                    lines.append(f'    l.add({handle}u16, "{root}", {SPECIAL_STRUCTS[sname]}, .{cond})')
                else:
                    for j in range(start, end):
                        cmd = rep.commands[j]
                        field = a.get(cmd, "FRepLayoutCmd", "Property")
                        if not field:
                            continue
                        handle = a.get(cmd, "FRepLayoutCmd", "RelativeHandle")
                        fname = root + "." + r.name(field)
                        ty = prop_type(r, field)
                        lines.append(f'    l.add({handle}u16, "{fname}", {ty}, .{cond})')
            else:
                for idx, j in enumerate(range(start, end)):
                    cmd = rep.commands[j]
                    field = a.get(cmd, "FRepLayoutCmd", "Property")
                    handle = a.get(cmd, "FRepLayoutCmd", "RelativeHandle")
                    fname = root if dim == 1 or idx == 0 else f"{root}[{idx}]"
                    ty = prop_type(r, field)
                    lines.append(f'    l.add({handle}u16, "{fname}", {ty}, .{cond})')
        lines.extend(["    l", "}"])
        layout_fns.append("\n".join(lines))
        dispatch_arms.append(f'        "{short}" => .Some({fn_name}())')

    out = [
        "/// Generated native RepLayouts for additional UE4/ARK actor and component classes.",
        "/// Rebuild with: /var/tmp/stock-answers/venv/bin/python tools/gen-extra-rep-layouts.py",
        "namespace blood_ark_server",
        "",
        "/// @derived ShooterGameServer.pdb FRepLayout::InitFromObjectClass",
        "pub fn find_extra_stock_rep_layout(name: str) -> Option<RepLayout> {",
        "    match name {",
        *dispatch_arms,
        "        _ => .None",
        "    }",
        "}",
        "",
        *layout_fns,
        "",
    ]
    (SERVER / "extra_rep_layouts.blood").write_text("\n".join(out))

    # Update StockStructKind and field_types in blood-ark-server/stock_structs.blood
    structs_path = SERVER / "stock_structs.blood"
    text = structs_path.read_text()
    variant_block = "\n".join(["    // Begin generated extra layout arrays",
                               *[f"    {k}" for k in sorted(struct_variants)],
                               "    // End generated extra layout arrays"])
    text, n1 = re.subn(
        r"    // Begin generated extra layout arrays.*?    // End generated extra layout arrays",
        variant_block, text, count=1, flags=re.S,
    )
    case_lines = ["        // Begin generated extra layout arrays"]
    for k in sorted(struct_variants):
        case_lines.extend([f"        .{k} => {{", *struct_variants[k], "        }"])
    case_lines.append("        // End generated extra layout arrays")
    text, n2 = re.subn(
        r"        // Begin generated extra layout arrays.*?        // End generated extra layout arrays",
        "\n".join(case_lines), text, count=1, flags=re.S,
    )
    if (n1, n2) != (1, 1):
        raise ValueError(f"missing extra layout array markers in stock_structs.blood: {(n1, n2)}")
    structs_path.write_text(text)
    print(f"Generated {len(EXTRA_CLASSES)} extra RepLayouts and {len(struct_variants)} struct array types")


if __name__ == "__main__":
    generate()
