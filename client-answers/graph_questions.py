"""Asks ARK's own client what its animation graphs show: the nodes of an animation blueprint, which choose among animations, lay
them over each other and bend single bones. Every one of the game's runs with its own nodes, animations and skeleton
(`tools/pose-files.sh`), on somebody in no world: a graph's script does not run, dice set in its place what it would set, so
that each choice is taken and left again; and nothing is on the ground, so what bends legs to it stays out."""
import multiprocessing
import os
import re
import struct
from concurrent.futures import ProcessPoolExecutor

from animation_questions import single
from ark_image import BASE, Unanswered
from ask import family
from engine_calls import name_bytes
from pose_questions import FILES, LIST, WEIGHTS, dumps_of, package_of, sums_of
from space_questions import KINDS as SPACES, Spaces

GRAPH = "AnimBlueprintGeneratedClass"
WHO = "UAnimInstance"
STEP, POSE = f"{WHO}::UpdateAnimation", f"{WHO}::EvaluateAnimation"
STEPS, POSED = 12, 4
# The file calls a node by its editor's name; the ones whose own is another.
CALLED = {"ComponentToLocalSpace": "FAnimNode_ConvertComponentToLocalSpace", "LocalToComponentSpace": "FAnimNode_ConvertLocalToComponentSpace",
          "TwoWayBlend": "FAnimationNode_TwoWayBlend", "IdentityPose": "FAnimNode_RefPose", "LocalRefPose": "FAnimNode_RefPose", "MeshRefPose": "FAnimNode_MeshSpaceRefPose",
          "StateResult": "FAnimNode_Root"}
LINKS = {"Result", "Source", "Pose", "ComponentPose", "LocalPose", "Base", "Additive", "A", "B", "BasePose", "LinkToCachingNode"}
BONES = {"BoneToModify", "LookAtBone", "TargetBone", "SourceBone"}
ENUMS = {"GroupRole": "EAnimGroupRole::Type", "TranslationMode": "EBoneModificationMode", "RotationMode": "EBoneModificationMode", "ScaleMode": "EBoneModificationMode",
         "TranslationSpace": "EBoneControlSpace", "RotationSpace": "EBoneControlSpace", "ScaleSpace": "EBoneControlSpace", "LookAtAxis": "EAxisOption::Type",
         "RefPoseType": "ERefPoseType"}
# What a node keeps for itself, and what only an editor or a script needs.
OWN = {"BlendWeights", "RemainingBlendTimes", "LastActiveChildIndex", "BlendFilter", "BlendSampleDataCache", "CurrentState", "ElapsedTime", "EvaluateGraphExposedInputs",
       "bDebug", "bEnableDebugDraw", "NodeName"}
CROSS = ["TBM_Linear", "TBM_Cubic"]
TURNS = [(0.6, 0.0, 0.0, 0.8), (0.0, 0.6, 0.0, 0.8), (0.0, 0.0, 0.6, 0.8), (0.5, 0.5, 0.5, 0.5)]
# Where in its world the body stands: turned, moved and of another size.
STANDS = (0.1, -0.7, 0.1, 0.7), (120.0, -45.0, 30.0), (1.25, 0.8, 1.5)
# With their own dice these two mix a bone from two animations that are half a turn apart to the last bit (measured: 1e-8). Which way
# round it then goes is the rounding of the processor ARK runs on, and another answer from ARK itself when time moves by a
# millionth: they roll other dice.
OTHER_DICE = {"/Game/Extinction/Dinos/Scout/Animations/TPV_Female_ScoutGrenade_AnimBlueprint": 1,
              "/Game/PrimalEarth/CoreBlueprints/BaseAnimBlueprints/DinoBlueprintBase_RootTransformIK_Diving": 1}
NEXT = multiprocessing.Value("i", 0)


class Dice:
    """The C library's dice, from 0 up to but not 1."""

    def __init__(self, seed):
        self.seed = seed

    def roll(self):
        self.seed = (self.seed * 214013 + 2531011) & 0xFFFFFFFF
        return (self.seed >> 16 & 0x7FFF) / 32768


def told(numbers):
    """Any count of numbers in one, each times a weight of its own."""
    return single(sum(v * WEIGHTS[n] for n, v in enumerate(numbers)))


class Graphs(Spaces):
    def __init__(self, a):
        super().__init__(a)
        self.bodies, self.among, self.numbers = {}, {}, {}
        a.answer("FPoseLinkBase::AttemptRelink", self.relink)
        a.answer("FAnimationBaseContext::GetAnimBlueprintClass", lambda a: self.kind)
        a.answer("GetNodeFromPropertyIndex<FAnimNode_TransitionResult>", lambda a: self.of_class(a.arg(2)))
        a.answer(f"{WHO}::AddAnimNotifyFromGeneratedClass", self.says)
        a.answer(f"{WHO}::BlueprintUpdateAnimation", lambda a: 0)
        a.answer("UActorComponent::GetWorld", lambda a: 0)
        a.set_global("ContextCounter", struct.pack("<i", 0))
        a.set_global("GIsConsoleServer", bytes(1))
        # Whether `GetRelativeTransform` has made its own constant yet; the symbols give that flag no name.
        a.write(BASE + a.rva("TSHVector<3>::ConstantBasisIntegral") + 4, bytes(4))
        # A bone's name is looked at for blanks around it: how long it is, then its letters.
        entry, listed = a.alloc(0x40, keep=True), a.alloc(8, keep=True)
        a.write(listed, struct.pack("<Q", entry))
        a.answer("FName::GetNames", lambda a: listed)
        a.answer("TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>::operator[]", lambda a: listed)
        a.answer("FName::AppendString", self.spell)
        a.answer("FDebug::AssertFailed", self.fails)
        a.answer("FUObjectArray::AllocateSerialNumber", lambda a: a.arg(1))
        a.set(BASE + a.rva("GUObjectArray") + a.layouts.field("FUObjectArray", "ObjObjects")[0], "FChunkedFixedUObjectArray", "NumChunks", 1)
        a.handlers["MSVCR120!wcsncpy"] = self.copies
        a.handlers["MSVCR120!iswspace"] = lambda a: int(chr(a.arg(0) & 0xFFFF).isspace())

    # ---- what stands in for the class -----------------------------------------------------------------------------------

    def of_class(self, number):
        """A class counts its nodes from the last, the links between them from the first."""
        number = struct.unpack("<i", struct.pack("<I", number & 0xFFFFFFFF))[0]
        return 0 if number < 0 else self.nodes[len(self.nodes) - 1 - number][1]

    def relink(self, a):
        link = a.arg(0)
        number = a.get(link, "FPoseLinkBase", "LinkID")
        if number != -1 and not a.get(link, "FPoseLinkBase", "LinkedNode"):
            a.set(link, "FPoseLinkBase", "LinkedNode", self.nodes[number][1])
        return 0

    def comes(self, a):
        before = len(self.came)
        super().comes(a)
        self.came[before:] = [(n, m, a.farg(2)) for n, m in self.came[before:]]
        return 0

    def says(self, a):
        number = struct.unpack("<i", struct.pack("<I", a.arg(1) & 0xFFFFFFFF))[0]
        if number >= 0:
            self.came.append((-1, number, 1.0))
        return 0

    def spell(self, a):
        index, number = struct.unpack("<ii", a.read(a.arg(0), 8))
        text = (a.name_of_index[index] + (f"_{number - 1}" if number else "")).encode("utf-16-le") + bytes(2)
        self.array_at(a.arg(1), text, len(text) // 2)
        return 0

    def copies(self, a):
        text = a.read(a.arg(1), 2 * a.arg(2))
        end = next((n for n in range(0, len(text), 2) if text[n:n + 2] == bytes(2)), len(text))
        a.write(a.arg(0), text[:end].ljust(len(text), b"\0"))
        return a.arg(0)

    def fails(self, a):
        raise Unanswered(f"ARK stops itself: {a.text(a.arg(0)).decode()} at {a.where()}")

    # ---- files -----------------------------------------------------------------------------------------------------------

    def skeleton(self, package):
        """Each once, with its bones' names."""
        if package not in self.bodies:
            a = self.a
            obj, rest, count = super().skeleton(package)
            bones = next(e for e in self.dump(package)["exports"] if e["class"] == "Skeleton")["bones"]
            self.array(rest, "FReferenceSkeleton", "RefBoneInfo", b"".join(name_bytes(a, b["name"]) + struct.pack("<i", b["parent"]) for b in bones), count)
            a.call("FReferenceSkeleton::RebuildNameToIndexMap", rest)
            self.bodies[package] = obj, rest, count
        return self.bodies[package]

    def whole(self, package, made_for, among):
        """Each animation once, whichever node or blend space shows it."""
        return super().whole(package, made_for, self.among)

    def moments(self, obj, number, props):
        super().moments(obj, self.number(obj), props)

    def number(self, obj):
        return self.numbers.setdefault(obj, len(self.numbers))

    def animation(self, reference):
        of = package_of(reference)
        if not of:
            return 0
        if of not in self.among:
            its = next(e for e in self.dump(of)["exports"] if e["class"] == "AnimSequence")
            made_on = package_of(next(q["value"] for q in its["props"] if q["name"] == "Skeleton"))
            self.whole(of, self.skeleton(made_on)[0], None)
        at, props = self.among[of]
        # One that was read only because another is the difference to it has no moments yet.
        if at not in self.numbers:
            self.moments(at, 0, props)
        return at

    def blend_space(self, reference):
        of = package_of(reference)
        if of and of not in self.spaces:
            self.spaces[of] = self.space(of)[0]
        return self.spaces[of] if of else 0

    def chain(self, package):
        """The blueprint and its parents, the oldest last."""
        out = [package]
        while True:
            e = next(e for e in self.dump(out[-1])["exports"] if e["class"] == GRAPH)
            if not e["super"].startswith("/Game/"):
                return out
            out.append(e["super"].split(".")[0])

    # ---- the graph ------------------------------------------------------------------------------------------------------

    def graph(self, package):
        a = self.a
        chain = self.chain(package)
        said = {}
        for of in reversed(chain):
            for p in next(e for e in self.dump(of)["exports"] if e["default"])["props"]:
                if p["name"].startswith("AnimGraphNode_"):
                    said.setdefault(p["name"], {}).update(p["value"] or {})
        # The oldest declares them all, the last one first; one that says nothing but what it always is has no line of its own.
        oldest = self.dump(chain[-1])["exports"]
        name = next(e["name"] for e in oldest if e["class"] == GRAPH)
        order = [e["name"] for e in reversed(oldest) if e["class"] == "StructProperty" and e["outer"] == name and e["name"].startswith("AnimGraphNode_")]
        if set(said) - set(order):
            raise Unanswered("a node nobody declares")
        self.nodes = []
        for n in order:
            kind = n[len("AnimGraphNode_"):].rsplit("_", 1)[0]
            struct_ = CALLED.get(kind, f"FAnimNode_{kind}")
            at = a.alloc(a.layouts.size(struct_), struct_)
            a.write(at, bytes(a.layouts.size(struct_)))
            a.write(at, struct.pack("<Q", BASE + a.rva(f"{struct_}::`vftable'")))
            self.nodes.append((struct_, at, said.get(n, {})))
        for struct_, at, props in self.nodes:
            self.fill(struct_, at, props)
        props = {p["name"]: p["value"] for p in next(e for e in self.dump(package)["exports"] if e["class"] == GRAPH)["props"]}
        self.kind = self.class_of(props)
        self.machines = [(at, p) for s, at, p in self.nodes if s == "FAnimNode_StateMachine"]
        return props

    def link(self, at, value):
        self.a.write(at, struct.pack("<iiQQ", (value or {}).get("LinkID", -1), 0, 0, 0))

    def fill(self, kind, at, props):
        a = self.a
        where = lambda name: at + a.layouts.field(kind, name)[0]
        for name in LINKS | BONES:
            try:
                place = where(name)
            except (Unanswered, KeyError):
                continue
            if name in LINKS:
                self.link(place, props.get(name))
            else:
                a.write(place, name_bytes(a, (props.get(name) or {}).get("BoneName", "None")) + struct.pack("<i", -1))
        for name, v in props.items():
            if name in LINKS or name in BONES:
                continue
            if name == "BlendWeights" and kind == "FAnimNode_LayeredBoneBlend" or name == "BlendTime":
                self.array(at, kind, name, struct.pack(f"<{len(v)}f", *v), len(v))
            elif name in OWN:
                continue
            elif name in ("BlendPose", "BlendPoses"):
                self.array(at, kind, name, bytes(24 * len(v)), len(v))
                for k, x in enumerate(v):
                    self.link(a.u64(where(name)) + 24 * k, x)
            elif name == "EnumToPoseIndex":
                self.array(at, kind, name, struct.pack(f"<{len(v)}i", *v), len(v))
            elif name == "LayerSetup":
                rows = b""
                for x in v:
                    filters = x["BranchFilters"]
                    inner = b"".join(name_bytes(a, f["BoneName"]) + struct.pack("<i", f["BlendDepth"]) for f in filters)
                    some = a.alloc(max(len(inner), 16))
                    a.write(some, inner)
                    rows += struct.pack("<Qii", some, len(filters), len(filters))
                self.array(at, kind, name, rows, len(v))
            elif name in ENUMS:
                a.write(where(name), bytes([a.layouts.enum(ENUMS[name])[v.split("::")[-1]]]))
            elif name == "SlotName":
                a.write(where(name), name_bytes(a, v))
            elif name == "Sequence":
                a.set(at, kind, name, self.animation(v))
            elif name == "BlendSpace":
                a.set(at, kind, name, self.blend_space(v))
            elif name == "AlphaScaleBias":
                a.write(where(name), struct.pack("<2f", v["Scale"], v["Bias"]))
            elif name == "Rotation":
                a.write(where(name), struct.pack("<3f", v["Pitch"], v["Yaw"], v["Roll"]))
            elif name == "BoneTransform":
                a.write(where(name), b"".join(struct.pack("<4f", *(v[part].get(k, 0.0) for k in "XYZW")) for part in ("Rotation", "Translation", "Scale3D")))
            elif isinstance(v, dict) and set(v) == set("XYZ"):
                a.write(where(name), struct.pack("<3f", v["X"], v["Y"], v["Z"]))
            elif isinstance(v, (bool, int, float)):
                a.set(at, kind, name, v)
            else:
                raise Unanswered(f"{kind} says {name}, which nobody hands on")

    def class_of(self, props):
        a = self.a
        obj = a.alloc(a.layouts.size("UAnimBlueprintGeneratedClass"), "UAnimBlueprintGeneratedClass")
        rows = b""
        machines = props.get("BakedStateMachines") or []
        for m in machines:
            states, between = b"", b""
            for s in m["States"]:
                out = b""
                for t in s["Transitions"]:
                    if t["CustomResultNodeIndex"] != -1 or t["PoseEvaluatorLinks"]:
                        raise Unanswered("a change of state with a graph of its own")
                    out += struct.pack("<iii?3xQQ", t["CanTakeDelegateIndex"], -1, t["TransitionIndex"], t["bDesiredTransitionReturnValue"], 0, 0)
                at = a.alloc(max(len(out), 16))
                a.write(at, out)
                states += struct.pack("<QQiiiiii?3xi", 0, at, len(s["Transitions"]), len(s["Transitions"]), s["StateRootNodeIndex"], s["StartNotify"], s["EndNotify"],
                                      s["FullyBlendedNotify"], s["bIsAConduit"], s["EntryRuleNodeIndex"])
            for t in m["Transitions"]:
                if not t["LogicType"].endswith("TLT_StandardBlend"):
                    raise Unanswered("a change of state with a graph of its own")
                between += struct.pack("<QiifiiiBB2x", 0, t["PreviousState"], t["NextState"], t["CrossfadeDuration"], t["StartNotify"], t["EndNotify"], t["InterruptNotify"],
                                       CROSS.index(t["CrossfadeMode"].split("::")[-1]), 0)
            (s_at, b_at) = (a.alloc(max(len(d), 16)) for d in (states, between))
            a.write(s_at, states)
            a.write(b_at, between)
            rows += struct.pack("<QiiQiiQii", 0, m["InitialState"], 0, s_at, len(m["States"]), len(m["States"]), b_at, len(m["Transitions"]), len(m["Transitions"]))
        self.array(obj, "UAnimBlueprintGeneratedClass", "BakedStateMachines", rows, len(machines))
        # Only how many there are is asked.
        self.array(obj, "UAnimBlueprintGeneratedClass", "AnimNodeProperties", b"", len(self.nodes))
        return obj

    # ---- what a script would set ----------------------------------------------------------------------------------------

    def steer(self, dice, first):
        """Dice in place of the script, for every node a script speaks to: each of its numbers changes now and then."""
        a = self.a
        for kind, at, props in self.nodes:
            if (props.get("EvaluateGraphExposedInputs") or {}).get("BoundFunction", "None") == "None":
                continue

            def turn(set_):
                changes, v = dice.roll(), dice.roll()
                if first or changes < 0.25:
                    set_(v)
            put = lambda name, make: turn(lambda v: a.set(at, kind, name, make(v)))
            short = kind.split("_")[1]
            if short == "BlendListByBool":
                put("bActiveValue", lambda v: v < 0.5)
            elif short == "BlendListByEnum":
                put("ActiveEnumValue", lambda v: int(v * len(props["EnumToPoseIndex"])))
            elif short == "BlendListByInt":
                put("ActiveChildIndex", lambda v: int(v * len(props["BlendPose"])))
            elif short == "SequencePlayer":
                put("PlayRate", lambda v: v * 3 - 0.5)
            elif short == "SequenceEvaluator":
                put("ExplicitTime", lambda v: v * 2)
            elif short in ("BlendSpacePlayer", "RotationOffsetBlendSpace"):
                space = a.get(at, kind, "BlendSpace")
                axes = space + a.layouts.field("UBlendSpaceBase", "BlendParameters")[0] if space else 0
                for k, name in enumerate("XY"):
                    low, high = (a.get(axes + k * a.layouts.size("FBlendParameter"), "FBlendParameter", n) for n in ("Min", "Max")) if axes else (0.0, 1.0)
                    put(name, lambda v: single(low + single(single(high - low) * v)))
                put("PlayRate", lambda v: v * 3 - 0.5)
            elif short == "LayeredBoneBlend":
                for k in range(len(props["BlendWeights"])):
                    turn(lambda v: a.write(a.u64(at + a.layouts.field(kind, "BlendWeights")[0]) + 4 * k, struct.pack("<f", v * 1.25)))
            elif short == "TransitionResult":
                put("bCanEnterTransition", lambda v: v < 0.3)
            if "Alpha" in props:
                put("Alpha", lambda v: v * 1.5 - 0.25)
            if short == "ModifyBone":
                three = lambda name, make: [turn(lambda v: a.write(at + a.layouts.field(kind, name)[0] + 4 * k, struct.pack("<f", make(v)))) for k in range(3)]
                three("Translation", lambda v: v * 40 - 20)
                three("Rotation", lambda v: v * 360 - 180)
                three("Scale", lambda v: v + 0.5)
                turn(lambda v: a.write(at + a.layouts.field(kind, "BoneTransform")[0], struct.pack("<4f", *TURNS[int(v * 4)])))

    # ---- asking ---------------------------------------------------------------------------------------------------------

    def players(self, who):
        """Every animation that moved on, in ARK's order: how much it is seen and how far on it is."""
        a = self.a
        lists = [who + a.layouts.field(WHO, "UngroupedActivePlayers")[0]]
        groups, count = struct.unpack("<Qi", a.read(who + a.layouts.field(WHO, "SyncGroups")[0], 12))
        lists += [groups + 24 * k for k in range(count)]
        out = []
        for at in lists:
            rows, count = struct.unpack("<Qi", a.read(at, 12))
            for k in range(count):
                time, seen = a.u64(rows + 64 * k + 8), a.f32(rows + 64 * k + 0x34)
                out.append((a.f32(time), seen))
        return out

    def ask(self, package):
        a = self.a
        self.bodies, self.among, self.numbers, self.spaces = {}, {}, {}, {}
        props = self.graph(package)
        skeleton, rest, count = self.skeleton(package_of(props["TargetSkeleton"]))
        body = self.templates.new("USkeletalMeshComponent")
        a.write(body + a.layouts.field("USceneComponent", "ComponentToWorld")[0], struct.pack("<12f", *STANDS[0], *STANDS[1], 0.0, *STANDS[2], 0.0))
        who = self.templates.new(WHO)
        a.set(who, "UObjectBase", "Outer", body)
        a.set(who, WHO, "CurrentSkeleton", skeleton)
        bones = a.alloc(16)
        self.array_at(bones, struct.pack(f"<{count}H", *range(count)), count)
        a.call("FBoneContainer::InitializeTo", who + a.layouts.field(WHO, "RequiredBones")[0], bones, skeleton)
        root = self.of_class(int(props["RootAnimNodeIndex"]))
        a.set(who, WHO, "RootNode", root)
        a.set(who, WHO, "bBoneCachesInvalidated", 1)
        seed = sum(ord(c) * (n + 1) for n, c in enumerate(package)) + OTHER_DICE.get(package, 0)
        dice = Dice(seed)
        said, steps, posed = [1.0, seed], [], []
        self.came.clear()
        self.steer(dice, True)
        a.set_global("ContextCounter", struct.pack("<i", a.i32(BASE + a.rva("ContextCounter")) + 1))
        context = a.alloc(16)
        a.write(context, struct.pack("<QQ", who, 0))
        a.call(a.u64(a.u64(root)), root, context)
        for step in range(STEPS):
            dt = [0.015625, 0.03125, 0.03125, 0.1, 0.1, 0.4][int(dice.roll() * 6)]
            if step:
                self.steer(dice, False)
            a.call(STEP, who, dt)
            players = self.players(who)
            steps += [len(players), told([p[0] for p in players]), told([p[1] for p in players]), *(a.get(at, "FAnimNode_StateMachine", "CurrentState") for at, _ in self.machines),
                      len(self.came), sum((n + 2) * 1000 + m for n, m, _ in self.came), told([w for *_, w in self.came])]
            self.came.clear()
            if step % POSED == POSED - 1:
                shown = a.alloc(a.layouts.size("FPoseContext"))
                a.write(shown, struct.pack("<Q", who))
                self.array_at(shown + 8, bytes(48 * count), count)
                a.call(POSE, who, shown, 0, 0.0)
                posed += self.summed(shown + 8)
        return said, steps, [count, *posed]


def names():
    return [m[1] for m in re.finditer(rf"^moving picture\t(/\S+) \([^)]*\b{GRAPH}\b[^)]*\)", LIST.read_text(), re.M)]


def share(_):
    from ark_image import Ark
    a = Ark()
    graphs, every, out = Graphs(a), names(), []
    reached = {n: a.watch(n)[0] for n in (STEP, POSE)}
    while True:
        with NEXT.get_lock():
            at, NEXT.value = NEXT.value, NEXT.value + 4
        if at >= len(every):
            break
        graphs.dumps = {}
        some = every[at:at + 4]
        # Parents, then what their nodes name, then what the blend spaces name: each in one go.
        while some:
            graphs.dumps.update(dumps_of(some))
            text = {n: str(graphs.dumps[n]["exports"]) for n in some if n in graphs.dumps}
            more = {n for t in text.values() for n in re.findall(rf"(?:AnimSequence|Skeleton|{'|'.join(SPACES)})'([^'.]*)", t)}
            more |= {n for t in text.values() for n in re.findall(r"'super': '(/Game/[^'.]*)", t)}
            some = sorted(more - set(graphs.dumps) - {n for n in more if not n.startswith("/")})
            some = [n for n in some if (FILES / re.sub("^/Game/", "ShooterGame/Content/", n)).with_suffix(".uasset").exists()]
        for name in every[at:at + 4]:
            mark = a.mark()
            try:
                out.append((name, graphs.ask(name), ""))
            except Unanswered as e:
                out.append((name, (), str(e)))
            a.release(mark)
    return out, reached


@family("graphs")
def graphs(a, sheet):
    sheet.function(STEP, "size seed...", "went...")
    sheet.function(POSE, "size seed...", sums_of(STEPS // POSED))
    if not FILES.exists():
        raise SystemExit("bash tools/pose-files.sh fetches the animations first")
    NEXT.value = 0
    with ProcessPoolExecutor(os.cpu_count(), multiprocessing.get_context("fork")) as pool:
        for answers, reached in pool.map(share, range(os.cpu_count())):
            for function, blocks in reached.items():
                sheet.heads[function][2][0].update(blocks)
            for name, rows, why in answers:
                if why:
                    sheet.missed.append(f"%! {name}\t{why}")
                    continue
                said, steps, posed = rows
                sheet.add(STEP, name, said, steps)
                sheet.add(POSE, name, said, posed)
                sheet.proves(STEP, name, [name])
                sheet.proves(POSE, name, [name])
    sheet.lines.sort()
    sheet.proofs.sort()
