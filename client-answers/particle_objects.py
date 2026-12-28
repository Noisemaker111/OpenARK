"""ARK's particle effects as the objects its own code works on: every module, level of detail and emitter of a cooked effect,
made by its own C++ constructor and given the values its file sets, and the component that plays it."""
import json
import math
import re
import struct
import subprocess
from pathlib import Path

from ark_image import BASE, Unanswered
from cooked import element_type, put
from engine_calls import class_of, construct, name_bytes, register

REFERENCE = re.compile(r"(.+) \((\w+)\)$")


def read_effects(files):
    """The cooked files as `openark asset dump` says them, one at a time."""
    for at in range(0, len(files), 40):
        run = subprocess.run(["openark", "asset", "dump", *map(str, files[at:at + 40]), "--json"], capture_output=True, text=True)
        for line in run.stdout.splitlines():
            if line.startswith("{"):
                yield json.loads(line)


class Templates:
    """An object of a class as its constructor leaves it, kept as bytes: the constructor of each runs once."""

    def __init__(self, a):
        self.a, self.made = a, {}

    def new(self, kind):
        a = self.a
        size = a.layouts.size(kind)
        if kind not in self.made:
            mark = a.mark()
            obj = construct(a, kind)
            self.made[kind] = a.read(obj, size)
            a.release(mark)
        at = a.alloc(size, kind)
        a.write(at, self.made[kind])
        register(a, at)
        return at


def _assets(v):
    """Every file of the game that a value names."""
    if isinstance(v, dict):
        for x in v.values():
            yield from _assets(x)
    elif isinstance(v, list):
        for x in v:
            yield from _assets(x)
    elif isinstance(v, str) and re.match(r"\w+'/", v):
        yield v


class Effect:
    """A cooked effect in the emulator's memory."""

    def __init__(self, a, templates, dumped):
        self.a, self.exports = a, dumped["exports"]
        self.unread = {}
        a.assets = {}
        for reference in sorted(set(_assets(dumped["exports"]))):
            # Something to point at: its own fields are not loaded, so a read of one is an error.
            at = a.assets[reference] = a.alloc(0x400, note=f"asset {reference}", zero=False)
            a.write(at + 8, bytes(4))
            if reference.startswith("StaticMesh'"):
                a.set(at, "UStaticMesh", "RenderData", 0)
        self.at = [templates.new(f"U{e['class']}") if not e["default"] else 0 for e in self.exports]
        self.named = {}
        for k, e in enumerate(self.exports):
            self.named.setdefault((e["name"], e["class"]), []).append(k)
        self.system = next(k for k, e in enumerate(self.exports) if e["class"] == "ParticleSystem" and not e["default"])
        for k, e in enumerate(self.exports):
            if e["default"]:
                continue
            kind = f"U{e['class']}"
            outer = [n for (name, _), ks in self.named.items() if name == e["outer"] for n in ks]
            a.write(self.at[k] + 0x18, name_bytes(a, e["name"]))
            a.set(self.at[k], kind, "Outer", self.at[outer[0]] if outer else 0)
            for p in e["props"]:
                if p["name"] in ("CurveEdSetup", "ThumbnailImage"):
                    continue
                self._put(k, kind, p)

    def _put(self, k, kind, p):
        fields = self.a.layouts.of(kind)[1]
        owner = kind
        while p["name"] not in fields:
            bases = self.a.layouts.of(owner)[2]
            if not bases:
                self.unread[f"{kind}.{p['name']}"] = "no such field"
                return
            owner = bases[0][1]
            fields = self.a.layouts.of(owner)[1]
        value = self._value(k, p["value"])
        self._left_out(kind, fields[p["name"]][4], value)
        put(self.a, self.at[k], owner, p["name"], p["index"], value)

    def _left_out(self, kind, decl, value):
        """Notes what a file says inside a value that the C++ structure has no field for, which `put` passes over."""
        inside = element_type(decl) if decl.startswith("TArray<") else decl.split(" ")[0]
        for v in value if isinstance(value, list) else [value]:
            if isinstance(v, dict):
                own = self.a.layouts.of(inside)[1]
                for n, x in v.items():
                    if n in own:
                        self._left_out(kind, own[n][4], x)
                    else:
                        self.unread[f"{kind}.{inside}.{n}"] = "no such field"

    def _value(self, k, v):
        if isinstance(v, dict) and v.keys() == {"raw_len", "f32"} and v["raw_len"] == 24:
            # Two places in one key of a curve, which the dump says as six numbers.
            six = [float(x) for x in v["f32"].split(",")]
            return {n: dict(zip("XYZ", six[at:at + 3])) for n, at in (("v1", 0), ("v2", 3))}
        if isinstance(v, dict):
            # The one setting whose name in C++ is not the one its file has.
            return {"LookupTable" if n == "Table" else n: self._value(k, x) for n, x in v.items()}
        if isinstance(v, list):
            return [self._value(k, x) for x in v]
        m = REFERENCE.match(v) if isinstance(v, str) else None
        if m and (m[1], m[2]) in self.named:
            return self.at[self.find(k, m[1], m[2])]
        return v

    def find(self, k, name, kind):
        """The export an object names: the one inside it, else the one beside it."""
        found = self.named[name, kind]
        if len(found) == 1:
            return found[0]
        own = [n for n in found if self.exports[n]["outer"] == self.exports[k]["name"]]
        if len(own) != 1:
            raise Unanswered(f"{len(found)} objects are called {name}")
        return own[0]

    def of(self, kind):
        return [self.at[k] for k, e in enumerate(self.exports) if e["class"] == kind and not e["default"]]


def answer_engine(a):
    """What the effects' code asks of the rest of the engine."""
    def failed(a):
        raise Unanswered(f"ARK's own check failed: {a.text(a.arg(0)).decode()} ({a.text(a.arg(1)).decode().rsplit(chr(92))[-1]}:{a.arg(2) & 0xFFFFFFFF}) in {a.where()}")
    a.answer("FDebug::AssertFailed", failed)
    # Settings files and translated text: no effect has either.
    a.answer("UObject::PostLoad", lambda a: None)
    a.answer("UObject::GetArchetypeFromRequiredInfo", lambda a: 0)


    # An emitter's constructor sets single bits of a word it never cleared, so new memory is clear here. ARK clears each
    # particle's own before it is born.
    given = lambda first: lambda a: a.alloc(max(a.arg(first), 1), note="memory ARK allocated")
    a.answer("FMemory::Malloc", given(0))
    a.handlers["GMalloc->Malloc"] = given(1)
    # The settings menu's highest: every detail there is and no console override of it.
    a.set_global("bIsOverriden", bytes(4))
    kind = "FCachedSystemScalabilityCVars"
    at = BASE + a.rva("GCachedScalabilityCVars")
    a.write(at, bytes(a.layouts.size(kind)))
    a.set(at, kind, "DetailMode", 2)

    def quality(a):
        at = a.arg(0)
        for field in a.layouts.of("Scalability::FQualityLevels")[1]:
            a.set(at, "Scalability::FQualityLevels", field, 100 if field == "ResolutionQuality" else 3)
        return at
    a.answer("Scalability::GetQualityLevels", quality)
    # The first kind of thing in the engine's list of what can be hit is the world that stands still.
    def object_type(a):
        if a.arg(1) & 0xFF:
            raise Unanswered(f"collision channel {a.arg(1) & 0xFF} in {a.where()}")
        return 0
    a.answer("UCollisionProfile::ConvertToObjectType", object_type)
    # Handing something to the graphics card: what is handed over is asked, not what the card does with it.
    a.answer("BeginInitResource", lambda a: None)
    # A mesh is only pointed at: its vertices are asked for by nothing that moves.
    a.answer("UStaticMesh::HasValidRenderData", lambda a: 0)
    # Which passes its materials are drawn in is asked apart from how it moves.
    a.answer("UParticleSystemComponent::ConditionalCacheViewRelevanceFlags", lambda a: None)

    # C's `rand`, as Microsoft's library has it, from the seed `roll` sets.
    def rand(a):
        a.rand_seed = (a.rand_seed * 214013 + 2531011) & 0xFFFFFFFF
        return a.rand_seed >> 16 & 0x7FFF
    a.handlers["MSVCR120!rand"] = rand
    # Microsoft's single sines work in double numbers and round once. Linux's own are a last digit off one time in a hundred.
    for name, by in (("sinf", math.sin), ("cosf", math.cos)):
        a.handlers[f"MSVCR120!{name}"] = lambda a, by=by: by(a.farg(0))
    # Console variables that start as nothing: the file gives them no value of their own.
    a.set_global("FXConsoleVariables::bFreezeParticleSimulation", bytes(4))
    # Where the effect stands is what we say. ARK works it out again from the thing it hangs on when its bounds change: the same place.
    a.answer("USceneComponent::UpdateComponentToWorld", lambda a: None)
    engine = a.alloc(a.layouts.size("UEngine"), "UEngine", zero=False, keep=True)
    # The game's own engine, not the editor's.
    a.write(engine, struct.pack("<Q", BASE + next(rva for rva, *_, mangled in a.by_name["UGameEngine::`vftable'"] if mangled.endswith("6BUObject@@@"))))
    # BaseEngine.ini: MaxParticleResize=0, no limit.
    a.set(engine, "UEngine", "MaxParticleResize", 0)
    a.set_global("GEngine", struct.pack("<Q", engine))
    roll(a, 1)


def roll(a, seed):
    """Starts both of ARK's dice, C's `rand` and `FMath::SRand`, from a number."""
    a.rand_seed = seed
    a.set_global("GSRandSeed", struct.pack("<I", seed))


NEEDS_POST_LOAD = 1 << 12
COMPONENT = "UParticleSystemComponent"


def load(a, effect):
    """What the engine does once a cooked effect's values are in place: ARK's own `PostLoad`, which sorts the modules."""
    # Every effect is asked on its own, so the picture all curves of the graphics card's particles share starts empty.
    if any(e["class"] == "ParticleModuleTypeDataGpu" for e in effect.exports):
        a.call("FParticleCurveTexture::FParticleCurveTexture", 0)
    for k, e in enumerate(effect.exports):
        if not e["default"]:
            a.set(effect.at[k], f"U{e['class']}", "ObjectFlags", NEEDS_POST_LOAD)
    a.call("UObject::ConditionalPostLoad", effect.at[effect.system])


class World:
    """An empty game world with nobody in it."""

    def __init__(self, a):
        self.a = a
        self.at = a.alloc(a.layouts.size("UWorld"), "UWorld", zero=False, keep=True)
        # Nor any level that could slow time down.
        for field in ("MyParticleEventManager", "NetDriver", "PersistentLevel", "bStartup"):
            a.set(self.at, "UWorld", field, 0)
        self.seconds(0.0)
        a.set(self.at, "UWorld", "OriginLocation", bytes(12))
        for field in ("PlayerControllerList", "ViewLocationsRenderedLastFrame"):
            a.set(self.at, "UWorld", field, bytes(16))
        # A game that is played, not one in the editor.
        a.set(self.at, "UWorld", "WorldType", a.layouts.enum("EWorldType::Type")["Game"])

    def seconds(self, now):
        self.now = now
        for field in ("TimeSeconds", "RealTimeSeconds"):
            self.a.set(self.at, "UWorld", field, now)

    def seen_from(self, place):
        """Where the one who looks stands: how far that is decides an effect's level of detail."""
        a = self.a
        at = a.alloc(12, note="where the viewer is")
        a.write(at, struct.pack("<3f", *place))
        a.set(self.at, "UWorld", "ViewLocationsRenderedLastFrame", struct.pack("<Qii", at, 1, 1))

    def stand(self, component, place, turn=(0.0, 0.0, 0.0, 1.0), size=(1.0, 1.0, 1.0)):
        """Puts the component there."""
        at = component + self.a.layouts.field("USceneComponent", "ComponentToWorld")[0]
        self.a.write(at, struct.pack("<12f", *turn, *place, 0.0, *size, 0.0))

    def play(self, templates, effect, *stand):
        """A component that plays the effect there: registered, switched on, its emitters made by ARK's `InitializeSystem`."""
        a, kind = self.a, COMPONENT
        self.seconds(0.0)
        c = templates.new(kind)
        a.set(c, kind, "Template", effect.at[effect.system])
        for owner, field, value in (("UActorComponent", "World", self.at), ("UActorComponent", "bRegistered", 1), ("UActorComponent", "bIsActive", 1), ("UActorComponent", "bHasCachedOwner", 1), (kind, "bJustRegistered", 1), (kind, "bSkipUpdateDynamicDataDuringTick", 1)):
            a.set(c, owner, field, value)
        self.stand(c, *stand)
        # What runs the graphics card's particles: something to point at, so a read of it is an error.
        a.set(c, kind, "FXSystem", a.alloc(0x100, note="what runs the graphics card's particles", zero=False))
        a.call(f"{kind}::InitializeSystem", c)
        return c

    def tick(self, component, seconds):
        self.seconds(self.now + seconds)
        # It is looked at: ARK stops an effect nobody has seen for a while.
        self.a.set(component, "UPrimitiveComponent", "LastRenderTime", self.now)
        self.a.call(f"{COMPONENT}::TickComponent", component, seconds, 2, 0)

    def going(self, component):
        """Whether ARK still ticks it: it switches an effect off when it is over."""
        return self.a.get(component, "UActorComponent", "bIsActive") != 0

    def emitters(self, component):
        """The running emitters, 0 where the effect has one that does not run."""
        a = self.a
        at = component + a.layouts.field(COMPONENT, "EmitterInstances")[0]
        return [a.u64(a.u64(at) + 8 * k) for k in range(a.i32(at + 8))]
