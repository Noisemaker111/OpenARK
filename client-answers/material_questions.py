"""Asks ARK's own client what every material of the game comes to, from the material's own cooked file and those it names
(`tools/material-files.sh`): which material's compiled shaders draw it, how it blends, shades and is used, the value of each of
its parameters, and the textures its shaders count."""
import hashlib
import json
import multiprocessing
import os
import re
import shutil
import struct
import subprocess
import time
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from ask import family

FILES = Path.home() / ".cache/openark/materials"
LIST = Path(__file__).parent.parent / "ark-client-list/stock.tsv"
# Every way ARK asks a material how it is drawn, in the order the answers come.
DRAWN = """GetMaterialDomain GetBlendMode GetShadingModel IsTwoSided IsMasked GetOpacityMaskClipValue IsTangentSpaceNormal ShouldInjectEmissiveIntoLPV
ShouldGenerateSphericalParticleNormals ShouldDisableDepthTest ShouldEnableResponsiveAA ShouldDoSSR ShouldDoTrueSkyScatter IsWireframe IsLightFunction
IsUsedWithEditorCompositing IsUsedWithDeferredDecal IsSpecialEngineMaterial HasVertexPositionOffsetConnected HasPixelDepthOffsetConnected
HasMaterialAttributesConnected HasNormalConnected IsUsedWithSkeletalMesh IsUsedWithLandscape IsUsedWithParticleSprites IsUsedWithBeamTrails
IsUsedWithMeshParticles IsUsedWithInstancedStaticMeshes IsUsedWithGroundClutter IsUsedWithStaticMeshes IsUsedWithParticleSystem IsUsedWithStaticLighting
IsUsedWithMorphTargets IsUsedWithSplineMeshes UsesAdditionalSkyLightMultiplier IsUsedWithAPEXCloth IsUsedWithUI GetTessellationMode
IsCrackFreeDisplacementEnabled IsSeparateTranslucencyEnabled IsAdaptiveTessellationEnabled IsFullyRough IsNonmetal UseLmDirectionality
GetTranslucencyLightingMode IsSecondaryTarget GetDownsampleFactor GetUsedWithFlagOptimizationsOptOut IsDistorted GetTranslucencyDirectionalLightingIntensity
GetTranslucentShadowDensityScale GetTranslucentSelfShadowDensityScale GetTranslucentSelfShadowSecondDensityScale GetTranslucentSelfShadowSecondOpacity
GetTranslucentBackscatteringExponent GetTranslucentShadowStartOffset GetRefractionDepthBiasValue UseTranslucencyVertexFog GetDecalBlendMode
GetMaterialDecalResponse""".split()
FLOATS = {"GetOpacityMaskClipValue", "GetTranslucencyDirectionalLightingIntensity", "GetRefractionDepthBiasValue"} | {n for n in DRAWN if n.startswith("GetTranslucent") and n != "GetTranslucencyLightingMode"}
# A kind of parameter: the list an instance keeps its own in, the node of a master that declares one, and ARK's question.
KINDS = {
    "scalars": ("ScalarParameterValues", "UMaterialExpressionScalarParameter", "GetScalarParameterValue"),
    "vectors": ("VectorParameterValues", "UMaterialExpressionVectorParameter", "GetVectorParameterValue"),
    "textures": ("TextureParameterValues", "UMaterialExpressionTextureSampleParameter", "GetTextureParameterValue"),
    "fonts": ("FontParameterValues", "UMaterialExpressionFontSampleParameter", "GetFontParameterValue"),
    "switches": ("StaticSwitchParameters", "UMaterialExpressionStaticBoolParameter", "GetStaticSwitchParameterValue"),
    "masks": ("StaticComponentMaskParameters", "UMaterialExpressionStaticComponentMaskParameter", "GetStaticComponentMaskParameterValue"),
}
# How many bytes ARK writes for each: the value, and for a switch where it came from.
OUTPUTS = {"ScalarParameterValues": (4,), "VectorParameterValues": (16,), "TextureParameterValues": (8,), "FontParameterValues": (8, 4), "StaticSwitchParameters": (1, 16),
           "StaticComponentMaskParameters": (1, 1, 1, 1, 16)}
# What of a node decides anything here: its links to other nodes are compiled away.
NODE = {"ParameterName", "DefaultValue", "DefaultR", "DefaultG", "DefaultB", "DefaultA", "ExpressionGUID", "Texture", "Font", "FontTexturePage", "MaterialFunction"}
REFERENCE = re.compile(r"(\w+)'(/.+)'$")
INSIDE = re.compile(r"(.+) \((\w+)\)$")
# As players have it: today's cards, high quality, and the usual surfaces (at the lowest, skin and leaves are shaded like stone).
SM5, HIGH, SURFACE = 3, 1, 1
# The classes ARK compares every node with, and how many textures one group of materials may name.
COMPARED = [k[1] for k in KINDS.values()] + ["UMaterialExpressionMaterialFunctionCall"]
TEXTURES = 4096
# The classes most nodes are of or come from: ARK goes up from class to class at every comparison.
CLIMBED = ["UObject"] + ["UMaterialExpression" + n for n in ("", "Multiply", "FunctionInput", "FunctionOutput", "Parameter", "LinearInterpolate", "Constant", "ComponentMask", "ScalarParameter", "Add", "TextureBase", "TextureSample", "AppendVector")]
# The machine is shared: two at a time, and never long at once.
WORKERS, SECONDS = 2, 70
NEXT = multiprocessing.Value("i", 0)


def file_of(package):
    """The files' names have small letters: they name each other without minding capitals."""
    return FILES / (re.sub("^/engine/", "engine/content/", re.sub("^/game/", "shootergame/content/", package.lower())) + ".uasset")


def add(total, data):
    """FNV-1a over bytes."""
    for b in data:
        total = (total ^ b) * 16777619 & 0xFFFFFFFF
    return total


def named(reference):
    """The package and the object a reference names."""
    return REFERENCE.match(reference)[2].rsplit(".", 1)


def native_part(path, size):
    """What a file with one object says behind its tagged values, and its table of names."""
    d = path.read_bytes()
    at = 4 + 4 + 4 + 4 + 4
    count, = struct.unpack_from("<i", d, at)
    at += 4 + 20 * count + 4
    n, = struct.unpack_from("<i", d, at)
    at += 4 + (n if n >= 0 else -2 * n) + 4
    count, at = struct.unpack_from("<ii", d, at)
    names = []
    for _ in range(count):
        n, = struct.unpack_from("<i", d, at)
        at += 4
        names.append(d[at:at + n - 1].decode("latin-1") if n >= 0 else d[at:at - 2 * n - 2].decode("utf-16-le"))
        at += n if n >= 0 else -2 * n
    return d[len(d) - 4 - size:len(d) - 4], names


def static_parameters(path, size):
    """The switches an instance was compiled with, as `UMaterialInstance::Serialize` reads them."""
    d, names = native_part(path, size)
    at, out = 0, {}
    for field, what in (("StaticSwitchParameters", ("Value",)), ("StaticComponentMaskParameters", "RGBA"), ("TerrainLayerWeightParameters", ("WeightmapIndex",))):
        count, = struct.unpack_from("<i", d, at)
        at += 4
        out[field] = []
        for _ in range(count):
            index, number, *values, own, a, b, c, e = struct.unpack_from(f"<ii{len(what)}ii4I", d, at)
            at += 28 + 4 * len(what)
            text = names[index] + (f"_{number - 1}" if number else "")
            values = [v if n == "WeightmapIndex" else bool(v) for n, v in zip(what, values)]
            out[field].append({"ParameterName": text, **dict(zip(what, values)), "bOverride": bool(own), "ExpressionGUID": struct.pack("<4I", a, b, c, e).hex()})
    # How many compiled shader maps follow: the free server's copy has none.
    if d[at:] != bytes(4):
        raise ValueError(f"{path} says {len(d) - at} bytes more than its switches")
    return out


class Materials:
    """The game's materials in the emulator's memory, each made once, for as long as those of one master are asked about."""

    def __init__(self, a, dumped):
        import particle_objects as P
        self.a, self.dumped, self.made, self.failed, self.names, self.textures = a, dumped, {}, {}, {}, {}
        self.templates, self.told, self.names_of = P.Templates(a), {}, {}
        self.master_table = self.listen()

    def listen(self):
        """The master's table of functions, with those that look a parameter up leading here: many instances ask one master the same,
        and ARK's own function is run for the first of them."""
        import particle_objects as P
        from ark_image import BASE
        a = self.a
        start = P.virtual_functions(a, "UMaterial")
        words = list(struct.unpack("<300Q", a.read(start, 2400)))
        for field, _, question in KINDS.values():
            own = BASE + a.rva(f"UMaterial::{question}")
            outs = OUTPUTS[field]

            def answer(a, question=question, own=own, outs=outs):
                args = [a.arg(k) for k in range(2 + len(outs))]
                key = question, args[0], args[1]
                if key not in self.told:
                    for at, size in zip(args[2:], outs):
                        a.write(at, bytes(size))
                    found = a.call(own, *args)
                    self.told[key] = found, [a.read(at, size) for at, size in zip(args[2:], outs)]
                found, given = self.told[key]
                for at, data in zip(args[2:], given):
                    a.write(at, data)
                return found
            label = f"UMaterial->{question}"
            if label not in a.handlers:
                a.material_slots[label] = a._slot(label)
            a.handlers[label] = answer
            words[words.index(own)] = a.material_slots[label]
        table = a.alloc(2400, note="a master's functions")
        a.write(table, struct.pack("<300Q", *words))
        return table

    def texture(self, reference):
        """Something to point at, which only its name is asked of."""
        a = self.a
        path = ".".join(named(reference)).lower() if REFERENCE.match(reference) else reference.lower()
        if path.startswith("/engine/"):
            return engine_asset(a, path)
        if path not in self.textures:
            if len(self.textures) == TEXTURES:
                raise ValueError("more textures than there is room for")
            at = self.textures[path] = a.texture_room + 16 * len(self.textures)
            a.write(at + 8, bytes(4))
            self.names[at] = path
        return self.textures[path]

    def object(self, reference):
        """The object a reference to another file names, made from that file."""
        package, name = named(reference)
        return self.load(package).get(name.lower(), 0)

    def load(self, package):
        """Makes what a package holds, and returns its objects by name."""
        from ark_image import Unanswered
        key = package.lower()
        if key in self.failed:
            raise Unanswered(self.failed[key])
        if key in self.made:
            return self.made[key]
        try:
            return self.make(package, key)
        except Unanswered as e:
            self.failed[key] = str(e)
            raise

    def make(self, package, key):
        from ark_image import Unanswered
        from engine_calls import name_bytes
        if key not in self.dumped:
            raise Unanswered(f"no file of {package}")
        a, exports = self.a, [e for e in self.dumped[key]["exports"] if not e["default"]]
        at = self.made[key] = {}
        kinds = {}
        for e in exports:
            if e["class"].startswith("Material"):
                at[e["name"].lower()] = self.templates.new(f"U{e['class']}")
                kinds[e["name"].lower()] = f"U{e['class']}"
                a.write(at[e["name"].lower()] + 0x18, name_bytes(a, e["name"]))
                self.names[at[e["name"].lower()]] = f"{key}.{e['name'].lower()}"
        for e in exports:
            if not e["class"].startswith("Material"):
                continue
            obj, kind = at[e["name"].lower()], f"U{e['class']}"
            node = e["class"].startswith("MaterialExpression")
            for p in e["props"]:
                if node and p["name"] not in NODE or p["name"] in ("MaterialFunctionInfos", "MaterialParameterCollectionInfos", "AdditionalIncludes", "ThumbnailInfo", "StateId", "ParentLightingGuid"):
                    continue
                self.put(obj, kind, p["name"], p["index"], self.value(at, key, p["value"]))
            if e["class"] == "MaterialInstanceConstant" and any(p["name"] == "bHasStaticPermutationResource" and p["value"] for p in e["props"]):
                if len(exports) != 1:
                    raise Unanswered(f"{package} holds {len(exports)} objects")
                self.put(obj, kind, "StaticParameters", 0, self.value(at, key, static_parameters(file_of(package), e["native_bytes"])))
        for e in exports:
            if e["class"] in ("Material", "MaterialInstanceConstant"):
                self.ready(at[e["name"].lower()], f"U{e['class']}")
        return at

    def put(self, obj, kind, name, index, value):
        from ark_image import Unanswered
        from cooked import put
        owner = kind
        while name not in self.a.layouts.of(owner)[1]:
            bases = self.a.layouts.of(owner)[2]
            if not bases:
                raise Unanswered(f"{kind} has no {name}")
            owner = bases[0][1]
        put(self.a, obj, owner, name, index, value)

    def value(self, at, package, v):
        """A cooked value with every reference as the address of the thing."""
        if isinstance(v, dict):
            return {n: self.value(at, package, x) for n, x in v.items() if n not in ("StateId", "ParentLightingGuid")}
        if isinstance(v, list):
            return [self.value(at, package, x) for x in v]
        if isinstance(v, str):
            if re.fullmatch("[0-9a-f]{32}", v):
                return dict(zip("ABCD", struct.unpack("<4I", bytes.fromhex(v))))
            if m := REFERENCE.match(v):
                return self.object(v) if m[1].startswith("Material") and m[1] != "MaterialParameterCollection" else self.texture(v)
            if (m := INSIDE.match(v)) and m[1].lower() in at:
                return at[m[1].lower()]
            if (m := INSIDE.match(v)) and m[2].startswith("Texture"):
                return self.texture(f"{package}.{m[1]}")
        return v

    def ready(self, obj, kind):
        """What the engine does once a cooked material's values are in place: ARK's own `PostLoad`. A master makes the places for
        its compiled shaders when it is born."""
        a = self.a
        if kind == "UMaterial":
            a.call("UMaterial::UpdateResourceAllocations", obj)
            a.call("UMaterial::PostLoad", obj)
            a.write(obj, struct.pack("<Q", self.master_table))
        else:
            a.call("UMaterialInstance::PostLoad", obj)

    def nodes(self, master):
        """The nodes of a master and of the functions it calls."""
        a, out, seen = self.a, [], set()
        todo = [(master, "UMaterial", "Expressions")]
        while todo:
            obj, kind, field = todo.pop()
            if obj in seen or not obj:
                continue
            seen.add(obj)
            items, count, _ = struct.unpack("<Qii", a.read(obj + a.layouts.field(kind, field)[0], 16))
            for node in struct.unpack(f"<{count}Q", a.read(items, 8 * count)) if count else ():
                if node:
                    out.append(node)
                    if a.class_names[a.get(node, "UObjectBase", "Class")] == "UMaterialExpressionMaterialFunctionCall":
                        todo.append((a.get(node, "UMaterialExpressionMaterialFunctionCall", "MaterialFunction"), "UMaterialFunction", "FunctionExpressions"))
        return out

    def declared(self, master):
        """The parameters a master's nodes declare, by the list an instance keeps its own of that kind in."""
        a = self.a
        if master not in self.names_of:
            found = self.names_of[master] = {field: set() for field, *_ in KINDS.values()}
            for node in self.nodes(master):
                kind = a.class_names[a.get(node, "UObjectBase", "Class")]
                for field, declared, _ in KINDS.values():
                    if self.is_a(kind, declared):
                        own = "UMaterialExpressionParameter" if "ParameterName" not in a.layouts.of(declared)[1] else declared
                        found[field].add(self.name_at(node + a.layouts.field(own, "ParameterName")[0]))
        return self.names_of[master]

    def is_a(self, kind, base):
        while kind and kind != base:
            bases = self.a.layouts.of(kind)[2]
            kind = bases[0][1] if bases else None
        return bool(kind)

    def name_at(self, at):
        from engine_calls import name_index
        index, number = struct.unpack("<ii", self.a.read(at, 8))
        name_index(self.a, "none")
        return self.a.name_of_index[index].lower() + (f"_{number - 1}" if number else "")


def engine_asset(a, path):
    """One of the engine's own files, which its classes' constructors point at as well as the game's files: the same thing for both."""
    if path not in a.assets:
        at = a.assets[path] = a.alloc(16, note=f"asset {path}", zero=False, keep=True)
        a.write(at + 8, bytes(4))
        a.asset_paths[at] = path
    return a.assets[path]


def print_words(a):
    """`_vsnwprintf(room, length, words, values)`, which a node's constructor names its outputs with."""
    from ark_image import Unanswered
    room, length, at = a.arg(0), a.arg(1), a.arg(3)

    def value(m):
        nonlocal at
        at += 8
        if m[1] in "diu":
            return str(struct.unpack("<I" if m[1] == "u" else "<i", a.read(at - 8, 4))[0])
        if m[1] == "s":
            return a.wide(a.u64(at - 8))
        raise Unanswered(f"printing with {m[0]}")
    text = re.sub(r"%(\S)", value, a.wide(a.arg(2)))
    if len(text) >= length:
        return -1 & (1 << 64) - 1
    a.write(room, (text + "\0").encode("utf-16-le"))
    return len(text)


def prepare(a):
    """What loading a material asks of the rest of the engine."""
    import particle_objects as P
    from ark_image import BASE
    P.answer_engine(a)
    a.answer("UMaterialInterface::InitDefaultMaterials", lambda a: None)
    a.answer("UMaterialInterface::PostLoadDefaultMaterials", lambda a: None)
    a.answer("UMaterialInterface::AssertDefaultMaterialsPostLoaded", lambda a: None)
    a.answer("UMaterialInterface::AssertDefaultMaterialsExist", lambda a: None)
    a.answer("UObject::ConditionalPostLoad", lambda a: None)
    # The words an editor's menu lists a node under.
    nothing = a.alloc(16, note="no words", keep=True)

    def no_words(a):
        a.write(a.arg(0), bytes(a.layouts.size("FText")))
        a.set(a.arg(0), "FText", "DisplayString", nothing)
        return a.arg(0)
    a.answer("FInternationalization::ForUseOnlyByLocMacroAndGraphNodeTextLiterals_CreateText", no_words)
    a.answer("FTextHistory::Rebuild", lambda a: None)
    a.handlers["MSVCR120!_vsnwprintf"] = print_words
    # A cooked file is as new as the game: no repair of an old one is due.
    a.answer("UObjectBaseUtility::GetLinker", lambda a: 0)
    a.answer("UObjectBaseUtility::GetLinkerUE4Version", lambda a: 402)
    # Compiled shaders are asked about apart from what the material says.
    for kind in ("UMaterial", "UMaterialInstance"):
        a.answer(f"{kind}::CacheResourceShadersForRendering", lambda a: None)
    # A number nobody else has: which one, no answer depends on.
    a.handlers["ole32!CoCreateGuid"] = lambda a: a.write(a.arg(0), bytes(range(1, 17))) and 0 or 0
    # The manager of the platforms an editor cooks for, which `UMaterial::PostLoad` reads by its address: a game has none.
    a.write(BASE + 0x4BF2DA8, bytes(8))
    # What stands in for the painted weights of the land in every material of it.
    weights = engine_asset(a, "/engine/engineresources/weightmapplaceholdertexture.weightmapplaceholdertexture")
    a.set(a.u64(BASE + a.rva("GEngine")), "UEngine", "WeightMapPlaceholderTexture", weights)
    # A client started as players start it.
    for flag in ("GIsSuperDetailMode", "GIsConsoleServer"):
        a.set_global(flag, bytes(1))
    # The default material: nothing of the game is it.
    a.set_global("GDefaultMaterials", struct.pack("<4Q", *[a.alloc(a.layouts.size("UMaterial"), "UMaterial", "the default material", zero=False, keep=True)] * 4))


def answers(a, m, package):
    """All the numbers of one material."""
    from ark_image import BASE, Unanswered
    from engine_calls import name_bytes
    mine = next(e for e in m.dumped[package.lower()]["exports"] if e["class"] in ("Material", "MaterialInstanceConstant") and not e["default"])
    obj = m.load(package)[mine["name"].lower()]
    kind = f"U{mine['class']}"
    chain, at = [], obj
    while at and a.class_names[a.get(at, "UObjectBase", "Class")] != "UMaterial":
        chain.append(at)
        at = a.get(at, "UMaterialInstance", "Parent")
        if at in chain:
            raise Unanswered("it hangs on itself")
    if not at:
        raise Unanswered("it has no parent, so it is drawn as the grey default material")
    master, family_of = at, "UMaterial" if kind == "UMaterial" else "UMaterialInstance"
    resource = a.call(f"?GetMaterialResource@{family_of}@@UEBAPEBVFMaterialResource@@W4Type@ERHIFeatureLevel@@W43EMaterialQualityLevel@@W43ERHISurfaceLevel@@@Z", obj, SM5, HIGH, SURFACE)
    drawn_by = a.get(resource, "FMaterialResource", "MaterialInstance") or a.get(resource, "FMaterialResource", "Material")
    out = list(divmod(add(0x811C9DC5, m.names[drawn_by].encode()), 65536))
    for question in DRAWN:
        if question in FLOATS:
            out.append(float(a.call(f"FMaterialResource::{question}", resource, returns="float")))
        else:
            v = a.call(f"FMaterialResource::{question}", resource) & 0xFFFFFFFF
            out.append(v & 0xFF if question.startswith(("Is", "Should", "Has", "Use")) or question in ("GetUsedWithFlagOptimizationsOptOut",) else v & 0xFF)
    value, guid = a.alloc(32), a.alloc(16)
    for field, _, question in KINDS.values():
        names = set(m.declared(master)[field])
        for one in chain:
            base = a.layouts.field("UMaterialInstance", "StaticParameters")[0] if field.startswith("Static") else 0
            decl = a.layouts.field("FStaticParameterSet" if base else "UMaterialInstance", field)
            items, count, _ = struct.unpack("<Qii", a.read(one + base + decl[0], 16))
            size = a.layouts.size(re.match(r"TArray<(\w+)", decl[4])[1])
            names |= {m.name_at(items + k * size) for k in range(count)}
        total = 0x811C9DC5
        for name in sorted(names, key=lambda n: n.encode()):
            index, number = struct.unpack("<ii", name_bytes(a, name))
            packed = struct.unpack("<Q", struct.pack("<ii", index, number))[0]
            a.write(value, bytes(32))
            more = {"fonts": (value + 16,), "switches": (guid,), "masks": (value + 1, value + 2, value + 3, guid)}.get(next(k for k, v in KINDS.items() if v[0] == field), ())
            found = a.call(f"{family_of}::{question}", obj, packed, value, *more) & 0xFF
            total = add(total, name.encode() + bytes([found]))
            if found:
                if field in ("TextureParameterValues", "FontParameterValues"):
                    at = a.u64(value)
                    total = add(total, (m.names.get(at) or a.asset_paths.get(at) or "" if at else "").encode())
                    if field == "FontParameterValues":
                        total = add(total, a.read(value + 16, 4))
                else:
                    total = add(total, a.read(value, {"ScalarParameterValues": 4, "VectorParameterValues": 16, "StaticSwitchParameters": 1}.get(field, 4)))
        out += [len(names), total >> 16, total & 0xFFFF]
    items, count, _ = struct.unpack("<Qii", a.read(master + a.layouts.field("UMaterial", "ExpressionTextureReferences")[0], 16))
    total = 0x811C9DC5
    for at in struct.unpack(f"<{count}Q", a.read(items, 8 * count)) if count else ():
        total = add(total, (m.names.get(at) or a.asset_paths[at] if at else "none").encode() + b"\0")
    return out + [count, total >> 16, total & 0xFFFF]


def masters(packages, kept):
    """The packages in groups that hang on the same master, and of each group the files it needs. What each file says is written
    to `kept`, and where in it comes back too."""
    parent, uses, place = {}, {}, {}
    files = sorted(FILES.rglob("*.uasset"))
    for at in range(0, len(files), 400):
        run = subprocess.Popen(["openark", "asset", "dump", *map(str, files[at:at + 400]), "--json"], stdout=subprocess.PIPE)
        for file, line in zip(files[at:at + 400], (x for x in run.stdout if x.startswith(b"{"))):
            rel = str(file.relative_to(FILES))
            key = re.sub("^engine/content/", "/engine/", re.sub("^shootergame/content/", "/game/", rel))[:-7]
            place[key] = kept.tell(), len(line)
            kept.write(line)
            uses[key] = {named(r.decode())[0].lower() for r in re.findall(rb"Material(?:Function|InstanceConstant|)'/[^']+'", line)}
            if m := re.search(rb'"name":\s*"Parent",[^{}]*?"value":\s*"(\w+\'/[^"]+)"', line):
                parent[key] = named(m[1].decode())[0].lower()
        run.wait()
    groups = {}
    for package in packages:
        top, seen = package.lower(), set()
        while top in parent and top not in seen:
            seen.add(top)
            top = parent[top]
        groups.setdefault(top, []).append(package)
    out = []
    for top, mine in groups.items():
        need, todo = set(), [p.lower() for p in mine] + [top]
        while todo:
            p = todo.pop()
            if p not in need:
                need.add(p)
                todo += uses.get(p, ())
        out.append((mine, sorted(need & uses.keys())))
    kept.flush()
    return out, place


def share(groups, place, kept, told, until):
    """One processor's part of the list: it takes the next master whenever it is done with one, and writes down what ARK said."""
    from ark_image import BASE, Ark, Unanswered
    from engine_calls import class_of
    a = Ark()
    a.asset_paths, a.material_slots = {}, {}
    # Textures are only pointed at: a read of anything but their flags is an error.
    a.texture_room = a.alloc(16 * TEXTURES, note="textures", zero=False, keep=True)
    prepare(a)

    def asset_named(m):
        def make(a):
            path = a.wide(a.u64(a.arg(0))).split("'")[-2 if "'" in a.wide(a.u64(a.arg(0))) else 0].lower()
            path = path if "." in path else f"{path}.{path.rsplit('/', 1)[-1]}"
            return engine_asset(a, path)
        return make
    a.answer_all(r"ConstructorHelpersInternal::FindOrLoadObject<(\w+)>", asset_named)
    reached = a.watch("UMaterialInstance::GetScalarParameterValue")
    for kind in COMPARED:
        class_of(a, kind)
    a.trust_globals([BASE + rva for kind in COMPARED for rva in a.class_pointers[kind]])
    climbed = [class_of(a, kind) + a.layouts.field("UStruct", "SuperStruct")[0] for kind in CLIMBED]
    said = open(kept, "rb")
    while True:
        with NEXT.get_lock():
            at, NEXT.value = NEXT.value, NEXT.value + 1
        if at >= len(groups) or time.time() > until:
            a.layouts.save()
            return
        mine, need = groups[at]
        out = []
        dumped = {}
        for p in need:
            at, size = place[p]
            dumped[p] = json.loads(os.pread(said.fileno(), size, at))
        whole = a.mark()
        m = Materials(a, dumped)
        for package in mine:
            if time.time() > until:
                break
            try:
                m.load(package)
                a.trust_objects(whole, climbed)
                after = a.mark()
                out.append((package, answers(a, m, package), ""))
                a.release(after)
            except Unanswered as e:
                a.trust_objects()
                out.append((package, [], str(e).split(" < ")[0]))
        a.trust_objects()
        a.release(whole)
        # All at once, so that what the others write does not come in between.
        with open(told, "ab", buffering=0) as f:
            f.write(json.dumps([out, sorted(reached[0])]).encode() + b"\n")


@family("materials")
def materials(a, sheet):
    if not FILES.exists():
        raise SystemExit("bash tools/material-files.sh fetches the materials first")
    packages = sorted({m[1] for m in re.finditer(r"^material\t(/\S+) \(", LIST.read_text(), re.M)})
    if only := os.environ.get("ONLY"):
        packages = [p for p in packages if re.search(only, p)]
    # A run that is stopped goes on from there, as long as neither the questions nor the files are others.
    files = sorted(f"{f.relative_to(FILES)} {f.stat().st_size}" for f in FILES.rglob("*.uasset"))
    stamp = hashlib.sha256("\n".join([Path(__file__).read_text(), *packages, *files]).encode()).hexdigest()[:16]
    held = Path("/var/tmp/materials-asked") / stamp
    held.mkdir(parents=True, exist_ok=True)
    kept, plan, told = held / "files.jsonl", held / "masters.json", held / "told.jsonl"
    if not plan.exists():
        with open(kept, "wb") as f:
            found = masters(packages, f)
        plan.write_text(json.dumps(found))
    groups, place = json.loads(plan.read_text())
    told.touch()
    done = {x[0] for line in told.read_text().splitlines() for x in json.loads(line)[0]}
    groups = [(left, need) for mine, need in groups if (left := [p for p in mine if p not in done])]
    out = ["drawn_by.high", "drawn_by.low", *DRAWN]
    for kind in (*KINDS, "read"):
        out += [f"{kind}.count", f"{kind}.high", f"{kind}.low"]
    sheet.function("UMaterialInstance::GetScalarParameterValue", "level", " ".join(out))
    if groups:
        with ProcessPoolExecutor(WORKERS, multiprocessing.get_context("fork")) as pool:
            list(pool.map(share, *([x] * WORKERS for x in (groups, place, kept, told, time.time() + SECONDS))))
        done = {x[0] for line in told.read_text().splitlines() for x in json.loads(line)[0]}
        if len(done) < len(packages):
            raise SystemExit(f"{len(done)} of {len(packages)} materials asked so far: the same command goes on from here")
    said = {}
    for line in told.read_text().splitlines():
        answers_, reached = json.loads(line)
        sheet.heads["UMaterialInstance::GetScalarParameterValue"][2][0].update(reached)
        said |= {package: (numbers, why) for package, numbers, why in answers_}
    for package, (numbers, why) in said.items():
        if why:
            sheet.missed.append(f"%! {package}\t{why}")
        else:
            sheet.add("UMaterialInstance::GetScalarParameterValue", package, (SM5,), numbers)
            sheet.proves("UMaterialInstance::GetScalarParameterValue", package, [package])
    shutil.rmtree(held)
    sheet.lines.sort()
    sheet.proofs.sort()
