"""What ARK hands the graphics card to draw an effect with, from its own `FParticleSystemSceneProxy::GetDynamicMeshElements` and
`GatherSimpleLights`, as numbers: every batch, the corners and indices of its sprites, beams and trails, the places of its meshes,
what the shaders are told of an emitter, and the lights. Nothing is drawn. Given, not asked: every material is one that lets light
through, and every mesh has one part."""
import math
import struct

from ark_image import BASE, HEAP, bits
from particle_objects import virtual_functions

PROXY, VIEW, FAMILY, COMPONENT = "FParticleSystemSceneProxy", "FSceneView", "FSceneViewFamily", "UParticleSystemComponent"
TRANSLUCENT = 2
CARD, RESOURCES = "FGPUSpriteEmitterDynamicUniformParameters", "FParticleSimulationResources"
# The one part of every mesh: its material, first index, triangles, and first and last corner.
PART = (0, 0, 12, 0, 23)
# A screen of 16 by 9, ninety degrees across, seen from the eye.
WIDE, HIGH = 1920, 1080


def words(raw):
    return struct.unpack(f"<{len(raw) // 4}I", raw[:len(raw) // 4 * 4])


class Drawer:
    """The scene around one effect, and a list of all that its drawing hands over."""

    def __init__(self, a, world):
        self.a, self.world, self.batches, self.told, self.lent = a, world, [], [], []
        # A call that starts over takes back what it had noted.
        a.notes += [self.batches, self.told, self.lent]
        self.spots, self.locked = {}, None
        proxy = self._object("a material on the card", "FMaterialRenderProxy", "FMaterialInstanceResource", {"GetMaterial": lambda a: compiled})
        compiled = self._object("a compiled material", "FMaterial", "FMaterialResource", {"GetBlendMode": lambda a: TRANSLUCENT})
        self.material = self._object("a material", "UMaterialInterface", "UMaterial", {"GetRenderProxy": lambda a: proxy, "CheckMaterialUsage": lambda a: 1, "CheckMaterialUsage_Concurrent": lambda a: 1})
        card = self._object("the graphics card", "FD3D11DynamicRHI", "??_7FD3D11DynamicRHI@@6BFDynamicRHI@@@", {
            "RHICreateUniformBuffer": lambda a: self._told("FMeshParticleUniformParameters", a.arg(2), a.arg(1)),
            "LockVertexBuffer_RenderThread": self._lock, "UnlockVertexBuffer_RenderThread": lambda a: None})
        a.set_global("GDynamicRHI", struct.pack("<Q", card))
        self.mesh = self._mesh()
        self._answers()

    def _mesh(self):
        """A mesh of one part, whose corners nobody asks for."""
        a, whole, level, part = self.a, "FStaticMeshRenderData", "FStaticMeshLODResources", "FStaticMeshSection"
        at, lod, section, list_ = (a.alloc(n, note="a mesh", zero=False, keep=True) for n in (a.layouts.size(whole), a.layouts.size(level), a.layouts.size(part), 8))
        a.write(list_, struct.pack("<Q", lod))
        a.set(at, whole, "LODResources", struct.pack("<Qii", list_, 1, 1))
        a.set(lod, level, "Sections", struct.pack("<Qii", section, 1, 1))
        for field, value in zip(("MaterialIndex", "FirstIndex", "NumTriangles", "MinVertexIndex", "MaxVertexIndex"), PART):
            a.set(section, part, field, value)
        return at

    def _object(self, note, kind, like, answers):
        """Something of which only these virtual functions may be asked. Where each lies is where `like`, a real one, has it."""
        a = self.a
        table = a.alloc(8 * 256, note=f"functions of {note}", zero=False, keep=True)
        real = BASE + a.rva(like) if like.startswith("?") else virtual_functions(a, like)
        for k in range(256):
            place = a.u64(real + 8 * k)
            name = a.names.get(place - BASE, "")
            if not name:
                break
            short = name.split("::")[-1]
            label = f"{note}->{short}"
            if short in answers:
                a.handlers[label] = answers[short]
            a.write(table + 8 * k, struct.pack("<Q", a._slot(label)))
        at = a.alloc(0x1000, note=note, zero=False, keep=True)
        a.write(at, struct.pack("<Q", table))
        return at

    def _answers(self):
        a = self.a
        a.answer_all(r"FParticle(Beam2)?EmitterInstance::GetCurrentMaterial", lambda found: lambda a: self.material)
        # Room in the frame's buffers.
        for kind, last in (("FGlobalDynamicVertexBuffer", 0x20), ("FGlobalDynamicIndexBuffer", 0x20)):
            a.answer(f"{kind}::Get", lambda a, kind=kind: self.some)
            a.answer(f"{kind}::Allocate", self._lend(kind))
        # A developer's counting of what is drawn.
        for name in ("GTrackParticleRenderingStats", "GTrackParticleRenderingStatsForOneFrame"):
            a.set_global(name, bytes(1))
        # No thread of its own draws, and the box a developer may see around a thing is not drawn.
        a.set_global("GRenderingThread", bytes(8))
        # An emitter may be drawn as bare points or crosses instead: those go straight to the picture.
        pen = self._object("the pen", "FSimpleElementCollector", "FSimpleElementCollector", {"DrawPoint": self._point, "DrawLine": self._line})
        a.answer("FMeshElementCollector::GetPDI", lambda a: pen)
        a.answer("FPrimitiveSceneProxy::RenderBounds", lambda a: None)
        # When a mesh was last drawn is kept for its streaming, which these have none of.
        a.set_global("FApp::CurrentTime", bytes(8))
        # One thread does everything, so a lock is always free.
        a.handlers.setdefault("KERNEL32!TryEnterCriticalSection", lambda a: 1)
        # The colours of a developer's wireframe.
        engine = a.u64(BASE + a.rva("GEngine"))
        for name, value in (("WireframeMaterial", 0), ("SelectionHighlightIntensity", 0.0)):
            a.set(engine, "UEngine", name, value)
        # What the inverse square root keeps after its first use.
        for name, value in (("fThree", 3.0), ("fOneHalf", 0.5)):
            a.set_global(f"`FWindowsPlatformMath::InvSqrt'::`2'::{name}", struct.pack("<4f", value, 0, 0, 0))
        a.set_global("`FWindowsPlatformMath::InvSqrt'::`2'::`local static guard'", struct.pack("<I", 3))
        # The frame's scratch memory, whose place each thread keeps for itself.
        self.scratch = a.alloc(a.layouts.size("FMemStack"), "FMemStack", keep=True)
        a.answer("FThreadSingletonInitializer::Get", lambda a: self.scratch)
        # Which buffer is read as what: the same for every effect.
        a.answer_all(r"F(ParticleSprite|ParticleBeamTrail|MeshParticle)VertexFactory::Set(Instance|DynamicParameter|Texture|Vertex)Buffer", lambda found: lambda a: None)
        a.answer_all(r"TUniformBufferRef<(\w+)>::CreateUniformBufferImmediate", self._tell)
        a.answer("UStaticMesh::HasValidRenderData", lambda a: a.get(a.arg(0), "UStaticMesh", "RenderData") != 0)
        # Particles of the card are drawn once it knows which tiles are theirs.
        self.tiles_known = a.handlers["FParticleSimulationGPU::InitResources"]
        a.answer("FParticleSimulationGPU::InitResources", self._tiles)
        # A developer's ways to look at the world.
        a.answer("AllowDebugViewmodes", lambda a: 0)
        # A mesh part with no material has the engine's own.
        a.answer("UMaterialInterface::InitDefaultMaterials", lambda a: None)
        a.write(BASE + a.rva("GDefaultMaterials"), struct.pack("<Q", self.material))
        # Which of a mesh's own corners are read as what, and the materials of its parts: given.
        a.answer("FDynamicMeshEmitterData::SetupVertexFactory", lambda a: None)
        a.answer("FParticleMeshEmitterInstance::GetMeshMaterials", lambda a: a.write(a.arg(1), struct.pack("<QQQii", self.material, 0, 0, 1, 2)))
        self.some = a.alloc(0x100, note="the frame's buffers", zero=False, keep=True)
        a.answer("FMeshElementCollector::AddMesh", self._batch)

    def _lend(self, kind):
        def lend(a):
            to = a.arg(1)
            count, each = a.arg(2) & 0xFFFFFFFF, 1 if "Vertex" in kind else a.arg(3) & 0xFFFFFFFF
            at = a.alloc(max(count * each, 4), note=f"room in {kind}", zero=False)
            self.lent.append((kind, at, count * each))
            a.write(to, struct.pack("<QQII", at, self.some, 0, 0))
            return to
        return lend

    def _tell(self, found):
        """What the shaders are told of an emitter, or of the thing it hangs on."""
        return lambda a: self._told(found[1], a.arg(1), a.arg(0))

    def _told(self, kind, told, to):
        out = []
        for at, size, *_ in self.a.layouts.of(kind)[1].values():
            out += words(self.a.read(told + at, size))
        self.told.append((kind, out))
        self.a.write(to, bytes(8))
        return to

    def _lock(self, a):
        self.locked = a.alloc(a.arg(4) & 0xFFFFFFFF, note="a buffer on the card", zero=False), a.arg(4) & 0xFFFFFFFF
        return self.locked[0]

    def _tiles(self, a):
        simulation, tiles = a.arg(0), a.arg(1)
        self.tiles_known(a)
        a.set(simulation, "FParticleSimulationGPU", "SimulationIndex", 0)
        drawn = simulation + a.layouts.field("FParticleSimulationGPU", "VertexBuffer")[0]
        a.call("FGPUParticleVertexBuffer::Init", drawn, tiles)
        a.set(drawn, "FGPUParticleVertexBuffer", "bInitialized", 1)
        # Where on the card's picture each particle of those tiles lies.
        self.spots[drawn] = self.locked

    def _point(self, a):
        self.batches.append([*words(a.read(a.arg(1), 12)), *words(a.read(a.arg(2), 16)), bits(a.farg(3)), a.arg(4) & 0xFF])

    def _line(self, a):
        self.batches.append([*words(a.read(a.arg(1), 12)), *words(a.read(a.arg(2), 12)), *words(a.read(a.arg(3), 16)), a.arg(4) & 0xFF])

    def _batch(self, a):
        """One thing to draw, with what was filled and told for it since the last: numbers only, no place in memory."""
        batch, element = a.arg(2), "FMeshBatchElement"
        parts = a.u64(batch + a.layouts.field("FMeshBatch", "Elements")[0] + 112) or batch
        out = [a.get(batch, "FMeshBatch", f) for f in ("Type", "ReverseCulling", "bDisableBackfaceCulling", "CastShadow", "DepthPriorityGroup")]
        out += [a.get(parts, element, f) for f in ("FirstIndex", "NumPrimitives", "NumInstances", "MinVertexIndex", "MaxVertexIndex")]
        for kind, at, size in self.lent:
            # ARK takes room twice for sprites and leaves the first empty.
            if any(a.filled[at - HEAP:at - HEAP + size]):
                out += [size, *words(a.read(at, size + 3))]
        for kind, told in self.told:
            out += told
            if kind == CARD:
                factory = a.get(batch, "FMeshBatch", "VertexFactory")
                spots = a.get(factory, "FGPUSpriteVertexFactory", "ParticleIndicesBuffer")
                # Sorted ones are read from where the card's sorter will have put them, the others from their own list.
                at, size = self.spots.get(spots, (0, 0))
                out += [int(not at), a.get(factory, "FGPUSpriteVertexFactory", "ParticleIndicesOffset"), size, *words(a.read(at, size) if at else b"")]
        self.batches.append(out)
        self.lent.clear()
        self.told.clear()

    def view(self, eye, toward):
        """Someone who stands at `eye` and looks `toward` there."""
        a = self.a
        ahead = [t - e for t, e in zip(toward, eye)]
        long = math.sqrt(sum(x * x for x in ahead))
        ahead = [x / long for x in ahead]
        flat = math.hypot(ahead[0], ahead[1])
        right = [-ahead[1] / flat, ahead[0] / flat, 0.0] if flat > 1e-6 else [0.0, 1.0, 0.0]
        up = [ahead[1] * right[2] - ahead[2] * right[1], ahead[2] * right[0] - ahead[0] * right[2], ahead[0] * right[1] - ahead[1] * right[0]]
        down = [-(eye[0] * axis[0] + eye[1] * axis[1] + eye[2] * axis[2]) for axis in (right, up, ahead)]
        look = [v for k in range(3) for v in (right[k], up[k], ahead[k], 0.0)] + [*down, 1.0]
        lens = [1.0, 0, 0, 0, 0, WIDE / HIGH, 0, 0, 0, 0, 0, 1.0, 0, 0, 10.0, 0]
        f32 = lambda m: struct.unpack("<16f", struct.pack("<16f", *m))
        look, lens = f32(look), f32(lens)
        # The lens only stretches and moves: across by nothing, up by the screen's shape, and depth is ten over the distance.
        both = f32([v for i in range(4) for v in (look[4 * i], look[4 * i + 1] * lens[5], look[4 * i + 3] * lens[14], look[4 * i + 2])])
        # And back again: from the screen to the world.
        back = f32([*(right[k] for k in range(3)), 0.0, *(up[k] / lens[5] for k in range(3)), 0.0, *(eye[k] / lens[14] for k in range(3)), 1.0 / lens[14], *ahead, 0.0])
        family = a.alloc(a.layouts.size(FAMILY), FAMILY, zero=False)
        # What a game shows, not an editor.
        a.call("FEngineShowFlags::FEngineShowFlags", family + a.layouts.field(FAMILY, "EngineShowFlags")[0], a.layouts.enum("EShowFlagInitMode")["ESFIM_Game"])
        a.set(family, FAMILY, "Scene", a.get(self.world.at, "UWorld", "Scene"))
        at = a.alloc(a.layouts.size(VIEW), VIEW, zero=False)
        a.set(at, VIEW, "Family", family)
        a.set(at, VIEW, "FeatureLevel", a.layouts.enum("ERHIFeatureLevel::Type")["SM5"])
        m = at + a.layouts.field(VIEW, "ViewMatrices")[0]
        for field, value in (("ViewMatrix", look), ("ProjMatrix", lens)):
            a.set(m, "FViewMatrices", field, struct.pack("<16f", *value))
        a.set(m, "FViewMatrices", "ViewOrigin", struct.pack("<3f", *eye))
        a.set(at, VIEW, "ViewProjectionMatrix", struct.pack("<16f", *both))
        a.set(at, VIEW, "InvViewProjectionMatrix", struct.pack("<16f", *back))
        one = a.alloc(8)
        a.write(one, struct.pack("<Q", at))
        a.set(family, FAMILY, "Views", struct.pack("<Qii", one, 1, 1))
        return family

    def _meshes(self, given):
        """Puts that mesh in every mesh the effect names, or takes it away again, as what moves the particles asks a mesh for its
        size, which is not among what is given. Its materials are ones that may be drawn with."""
        a = self.a
        for reference, at in a.assets.items():
            if reference.startswith("StaticMesh'"):
                a.set(at, "UStaticMesh", "RenderData", given)
                a.set(at, "UStaticMesh", "LinkedStreamers", 0)
            if reference.startswith("Material"):
                a.write(at, a.read(self.material, 8))

    def draw(self, component, eye, toward):
        a = self.a
        for noted in (self.batches, self.told, self.lent):
            noted.clear()
        self._meshes(self.mesh)
        family = self.view(eye, toward)
        proxy = a.alloc(a.layouts.size(PROXY), PROXY)
        data = a.call(f"{COMPONENT}::CreateDynamicData", component)
        a.call(f"{PROXY}::{PROXY}", proxy, component, data)
        if not a.get(proxy, PROXY, "DynamicData"):
            self._meshes(0)
            return [], [], []
        a.call("UPrimitiveComponent::GetRenderMatrix", component, proxy + a.layouts.field("FPrimitiveSceneProxy", "LocalToWorld")[0])
        # What the graphics card is given once, before the first picture.
        a.call(f"{PROXY}::CreateRenderThreadResourcesForEmitterData", proxy)
        # Those are told apart from any one drawing.
        once = [w for _, told in self.told for w in told]
        self.told.clear()
        views = family + a.layouts.field(FAMILY, "Views")[0]
        # Its memory for sorting starts empty, as the program starts with it.
        a.set_global("GParticleOrderPool", bytes(a.layouts.size("FParticleOrderPool")))
        # The card's sorter has nothing to do yet this picture.
        shared = a.get(self.world.card, "FFXSystem", "ParticleSimulationResources")
        a.set(shared, RESOURCES, "SimulationsToSort", bytes(16))
        a.set(shared, RESOURCES, "SortedParticleCount", 0)
        a.set(shared + a.layouts.field(RESOURCES, "SortedVertexBuffer")[0], "FVertexBuffer", "bInitialized", 1)
        collector = a.alloc(a.layouts.size("FMeshElementCollector"), "FMeshElementCollector")
        room = a.alloc(0x20000, note="the frame's scratch memory", zero=False)
        a.set(self.scratch, "FMemStack", "Top", room)
        a.set(self.scratch, "FMemStack", "End", room + 0x20000)
        a.call(f"{PROXY}::GetDynamicMeshElements", proxy, views, family, 1, collector)
        lights = self._lights(proxy, family)
        self._meshes(0)
        return list(self.batches), once, lights

    def _lights(self, proxy, family):
        """The lights its particles are: colour, reach, falloff and place of each."""
        a, kind = self.a, "FSimpleLightArray"
        lights = a.alloc(a.layouts.size(kind), kind)
        a.call(f"{PROXY}::GatherSimpleLights", proxy, family, lights)
        out = []
        for field, each in (("InstanceData", "FSimpleLightEntry"), ("PerViewData", "FSimpleLightPerViewEntry"), ("InstancePerViewDataIndices", "FSimpleLightInstacePerViewIndexData")):
            at = lights + a.layouts.field(kind, field)[0]
            for k in range(a.i32(at + 8)):
                one = a.u64(at) + k * a.layouts.size(each)
                for f, (place, size, *_) in a.layouts.of(each)[1].items():
                    out += [a.get(one, each, f)] if size < 4 or f == "PerViewIndex" else words(a.read(one + place, size))
        return out
