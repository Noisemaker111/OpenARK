"""What ARK's client is asked about its animations: which moments of them come when (a footstep, a sound, a swing that may
hit), and how montages are played, stopped, blended and steered. One frame is `UAnimInstance::UpdateAnimation` as a whole,
over ARK's own nodes: slots that show montages, and below them a sequence that is played. Every different shape of the game's
sequences and montages is played with its own numbers (`tools/animation-files.sh` reads them)."""
import json
import random
import re
import struct
from collections import Counter
from pathlib import Path

from ark_image import BASE, Unanswered
from ask import family
from engine_calls import class_of, construct, name_bytes, register

FILES = Path.home() / ".cache/openark/animations/all.jsonl"
SEQUENCE, MONTAGE = "UAnimSequence", "UAnimMontage"
# What a moment is: nothing at all, a name, something done at once, something that goes on.
NOTHING, NAME, AT_ONCE, GOES_ON = range(4)
HAPPENS, BEGINS, STAYS, ENDS, BRANCH = range(5)
# What a montage is told, in the order both sides number it.
CALLS = ["UAnimInstance::Montage_Play_WithBlending", "UAnimInstance::Montage_Play", "UAnimInstance::Montage_Stop", "UAnimInstance::Montage_JumpToSection",
         "UAnimInstance::Montage_JumpToSectionsEnd", "UAnimInstance::Montage_SetNextSection", "UAnimInstance::Montage_SetPosition", "UAnimInstance::Montage_SetPlayRate",
         "UAnimInstance::StopAllMontages", "UAnimInstance::StopAllMontagesByGroupName"]
ASKED = ["UAnimInstance::Montage_IsActive", "UAnimInstance::Montage_IsPlaying", "UAnimInstance::Montage_GetIsStopped", "UAnimInstance::Montage_GetPosition", "UAnimInstance::Montage_GetPlayRate"]


def single(v):
    return struct.unpack("<f", struct.pack("<f", v))[0]


class Animations:
    """The animations of the game, by the name others call them by."""

    def __init__(self):
        self.by_name = {}
        for line in open(FILES):
            d = json.loads(line)
            path = re.sub(r"^.*?(ShooterGame|Engine)/Content/", lambda m: "/Game/" if m[1] == "ShooterGame" else "/Engine/", d["path"])[:-7]
            for e in d["exports"]:
                if e["class"] in ("AnimSequence", "AnimMontage") and not e["outer"]:
                    self.by_name[f"{path}.{e['name']}".lower()] = (path, "U" + e["class"], {p["name"]: p["value"] for p in e["props"] if p["index"] == 0})

    def named(self, ref):
        """What `AnimSequence'/Game/...'` points at; nothing for a file the game left out."""
        m = re.search(r"'(.*)'", ref or "")
        return self.by_name.get(m[1].lower()) if m else None

    def shape(self, of):
        """What tells one animation from another for the code that plays it: everything but its times and names."""
        _, kind, props = of
        moments = tuple(sorted(Counter(map(does, props.get("Notifies") or [])).items()))
        if kind == SEQUENCE:
            return kind, moments, adds(props)
        parts = [p["SectionName"].lower() for p in props.get("CompositeSections") or []]
        leads = tuple(parts.index(p["NextSectionName"].lower()) if p["NextSectionName"].lower() in parts else -1 for p in props.get("CompositeSections") or [])
        slots = []
        for slot in props["SlotAnimTracks"]:
            pieces = [(g["LoopingCount"], self.named(g["AnimReference"])) for g in slot["AnimTrack"]["AnimSegments"]]
            slots.append(tuple((times, bool(p and p[2].get("Notifies")), bool(p and adds(p[2]))) for times, p in pieces))
        return kind, moments, leads, tuple(slots), len(props.get("BranchingPoints") or []), carries(props), bool(props.get("SequenceLength"))


def does(moment):
    return GOES_ON if moment.get("NotifyStateClass") else AT_ONCE if moment.get("Notify") else NAME if moment["NotifyName"] not in ("None", "") else NOTHING


def adds(props):
    """What `UAnimSequence::IsValidAdditive` says of it."""
    if props.get("AdditiveAnimType", "AAT_None") == "AAT_None":
        return False
    against, other = props.get("RefPoseType"), props.get("RefPoseSeq") not in (None, "None")
    return against == "ABPT_RefPose" or other and (against == "ABPT_AnimScaled" or against == "ABPT_AnimFrame" and props.get("RefFrameIndex", 0) >= 0)


def carries(props):
    return bool(props.get("bEnableRootMotionTranslation") or props.get("bEnableRootMotionRotation"))


class Stage:
    """Somebody whom animations move, made of ARK's own objects, and what they are told while they move."""

    def __init__(self, a, files):
        self.a, self.files = a, files
        self.happened, self.told = [], []
        a.notes += [self.happened, self.told]
        entry = a.alloc(0x40, keep=True)
        listed = a.alloc(8, keep=True)
        a.write(listed, struct.pack("<Q", entry))
        # The text of a name is only made to look a script's function up by, and nobody here has a script.
        a.answer("FName::GetNames", lambda a: listed)
        a.answer("TStaticIndirectArrayThreadSafeRead<FNameEntry,4194304,16384>::operator[]", lambda a: listed)
        a.answer("FNameEntry::AppendNameToString", lambda a: 0)
        self.no_script = [a.handlers["UClass::FindFunctionByName"], a.handlers["UObject::FindFunctionChecked"]]
        a.answer("UClass::FindFunctionByName", lambda a: 0)
        for script in ("BlueprintUpdateAnimation", "BlueprintInitializeAnimation"):
            a.answer(f"UAnimInstance::{script}", lambda a: 0)
        a.answer("FAnimMontageInstance::TriggerEventHandler", lambda a: self.happened.append((BRANCH, a.arg(1) & 0xFFFFFFFF)) or 1)
        a.answer("UAnimMontage::ExtractRootMotionFromTrackRange", self.moves)
        a.answer("TMulticastScriptDelegate<FWeakObjectPtr>::ProcessMulticastDelegate<UObject>", self.tells)
        a.set(BASE + a.rva("GUObjectArray") + a.layouts.field("FUObjectArray", "ObjObjects")[0], "FChunkedFixedUObjectArray", "NumChunks", 1)

        def failed(a):
            raise Unanswered(f"ARK's own check: {a.text(a.arg(0))} at line {a.arg(2)} of {a.text(a.arg(1))}")
        a.answer("FDebug::AssertFailed", failed)
        a.answer("FDebug::EnsureFailed", failed)
        a.set_global("FAnimSlotGroup::DefaultGroupName", name_bytes(a, "DefaultGroup"))
        a.set_global("ContextCounter", struct.pack("<I", 1))
        self.sorts = {n[13:n.index(",")]: n for n in a.by_name if n.startswith(("SortInternal<FAnimNotifyEvent,", "SortInternal<FBranchingPoint,"))}
        self.tables = {}
        for kind, slots in (("notify", {0x228: HAPPENS}), ("state", {0x238: BEGINS, 0x240: STAYS, 0x248: ENDS})):
            at = self.tables[kind] = a.alloc(0x300, keep=True)
            for offset, turn in slots.items():
                label = f"a moment's {turn}"
                a.handlers[label] = lambda a, turn=turn: self.happened.append((turn, a.arg(0))) or 0
                a.write(at + offset, struct.pack("<Q", a._slot(label)))
        self.mesh_table, self.owner_table = a.alloc(0x400, keep=True), a.alloc(0x800, keep=True)
        a.handlers["the mesh's world"] = lambda a: 0
        a.write(self.mesh_table + 0x108, struct.pack("<Q", a._slot("the mesh's world")))
        a.handlers["AnimNotifyCustomEvent"] = lambda a: self.happened.append((HAPPENS, a.arg(1) & 0xFFFFFFFF)) or 0
        a.write(self.owner_table + 0x408, struct.pack("<Q", a._slot("AnimNotifyCustomEvent")))

    def leave(self):
        a = self.a
        a.answer("UClass::FindFunctionByName", self.no_script[0])

    def moves(self, a):
        """How far a montage carries somebody is not asked here."""
        a.write(a.arg(1), struct.pack("<12f", 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 1, 0))
        return a.arg(1)

    def tells(self, a):
        """Those who wait for a montage's end are told that it leaves, or that it is over."""
        montage, interrupted = struct.unpack("<Q?", a.read(a.arg(1), 9))
        over = a.arg(0) - self.instance == a.layouts.field("UAnimInstance", "OnMontageEnded")[0]
        self.told.append((int(over), self.of_object.get(montage, -1), int(interrupted)))
        return 0

    def begin(self, slots):
        """`slots`: the names of the slots that montages may be shown in, with the group of each."""
        a = self.a
        self.pictures, self.of_object, self.numbers, self.moments = [], {}, [], {}
        self.slot_names, self.part_names = list(slots), []
        self.instance = construct(a, "UAnimInstance")
        mesh = a.alloc(a.layouts.size("USkeletalMeshComponent"), "USkeletalMeshComponent")
        owner = a.alloc(a.layouts.size("AActor"), "AActor")
        a.write(mesh, struct.pack("<Q", self.mesh_table))
        a.write(owner, struct.pack("<Q", self.owner_table))
        a.set(owner, "AActor", "Class", class_of(a, "AActor"))
        a.set(mesh, "USkeletalMeshComponent", "bHasCachedOwner", 1)
        a.set(mesh, "USkeletalMeshComponent", "CachedOwner", owner)
        a.set(self.instance, "UAnimInstance", "Outer", mesh)
        self.skeleton = a.alloc(a.layouts.size("USkeleton"), "USkeleton")
        groups = sorted(set(slots.values()))
        rows = b""
        for g in groups:
            names = [n for n, of in slots.items() if of == g]
            at = a.alloc(8 * len(names))
            a.write(at, b"".join(name_bytes(a, n) for n in names))
            rows += name_bytes(a, self.group(g)) + struct.pack("<Qii", at, len(names), len(names))
        at = a.alloc(max(len(rows), 16))
        a.write(at, rows)
        a.set(self.skeleton, "USkeleton", "SlotGroups", struct.pack("<Qii", at, len(groups), len(groups)))
        a.call("USkeleton::BuildSlotToGroupMap", self.skeleton)
        a.set(self.instance, "UAnimInstance", "CurrentSkeleton", self.skeleton)
        self.numbers = [len(slots), *slots.values()]

    def group(self, g):
        return "DefaultGroup" if g == 0 else f"Group{g}x"

    def array(self, obj, kind, field, rows):
        a = self.a
        data = b"".join(rows)
        at = a.alloc(max(16, len(data)))
        a.write(at, data)
        a.set(obj, kind, field, struct.pack("<Qii", at, len(rows), len(rows)))

    def sort(self, obj, kind, field, rows):
        """Puts them in order with the sort that ARK's `PostLoad` calls."""
        a = self.a
        at, count = struct.unpack("<Qi", a.read(obj + a.layouts.field(kind, field)[0], 12))
        a.call(self.sorts[rows], at, count, a.alloc(16))

    def node(self, kind):
        """A node of ARK's, whose constructor is only part of the constructors of the game's own scripts."""
        a = self.a
        at = a.alloc(a.layouts.size(kind), kind)
        a.write(at, struct.pack("<Q", BASE + a.rva(f"??_7{kind}@@6B@")))
        return at

    def picture(self, of):
        """ARK's object of an animation, loaded as ARK loads it, and its number."""
        a = self.a
        for k, (name, obj) in enumerate(self.pictures):
            if name == of[0]:
                return k, obj
        _, kind, props = of
        obj = construct(a, kind)
        k = len(self.pictures)
        self.pictures.append((of[0], obj))
        self.of_object[obj] = k
        a.set(obj, kind, "Skeleton", self.skeleton)
        for name in ("SequenceLength", "RateScale"):
            if name in props:
                a.set(obj, kind, name, props[name])
        if kind == SEQUENCE and adds(props):
            a.set(obj, kind, "AdditiveAnimType", 1)
            a.set(obj, kind, "RefPoseType", 1)
        rows, moments = [], []
        for n, m in enumerate(props.get("Notifies") or []):
            what = does(m)
            thing = 0
            if what in (AT_ONCE, GOES_ON):
                it = "UAnimNotify" if what == AT_ONCE else "UAnimNotifyState"
                thing = a.alloc(a.layouts.size(it), it)
                a.write(thing, struct.pack("<Q", self.tables["notify" if what == AT_ONCE else "state"]))
                self.moments[thing] = (k, n)
            name = name_bytes(a, "None")
            if what != NOTHING:
                name = name_bytes(a, f"m{k}x{n}x")
                if what == NAME:
                    self.moments[struct.unpack("<i", name[:4])[0]] = (k, n)
            times = [m["DisplayTime"], m["TriggerTimeOffset"], m["EndTriggerTimeOffset"], m["TriggerWeightThreshold"]]
            rows.append(struct.pack("<4f8sQQ?3xf", *times, name, thing if what == AT_ONCE else 0, thing if what == GOES_ON else 0, False, m["Duration"]))
            moments += [*map(single, times), single(m["Duration"]), what]
        self.array(obj, kind, "Notifies", rows)
        more = []
        if kind == MONTAGE:
            for name in ("BlendInTime", "BlendOutTime", "bEnableRootMotionTranslation", "bEnableRootMotionRotation"):
                if name in props:
                    a.set(obj, kind, name, props[name])
            parts = props.get("CompositeSections") or []
            known = [p["SectionName"].lower() for p in parts]
            self.array(obj, kind, "CompositeSections",
                       [name_bytes(a, p["SectionName"]) + struct.pack("<ff", 0, p["StartTime"]) + name_bytes(a, p["NextSectionName"]) for p in parts])
            more += [len(parts)]
            for p in parts:
                more += [self.part(p["SectionName"]), single(p["StartTime"]), self.part(p["NextSectionName"]) if p["NextSectionName"].lower() in known else -1]
            tracks = []
            more += [len(props["SlotAnimTracks"])]
            for track in props["SlotAnimTracks"]:
                slot = next(n for n in self.slot_names if n.lower() == track["SlotName"].lower())
                pieces, inner = [], []
                for g in track["AnimTrack"]["AnimSegments"]:
                    other = self.files.named(g["AnimReference"])
                    number, its = self.picture(other) if other else (-1, 0)
                    numbers = [g["StartPos"], g["AnimStartTime"], g["AnimEndTime"], g["AnimPlayRate"]]
                    pieces.append(struct.pack("<Qf8x3fi4x", its, *numbers, g["LoopingCount"]))
                    inner += [number, *map(single, numbers), g["LoopingCount"]]
                at = a.alloc(max(16, 40 * len(pieces)))
                a.write(at, b"".join(pieces))
                tracks.append(name_bytes(a, slot) + struct.pack("<Qii", at, len(pieces), len(pieces)))
                more += [self.slot_names.index(slot), len(pieces), *inner]
            self.array(obj, kind, "SlotAnimTracks", tracks)
            branches = props.get("BranchingPoints") or []
            rows = []
            for n, b in enumerate(branches):
                name = name_bytes(a, f"b{k}x{n}x")
                self.moments[struct.unpack("<i", name[:4])[0]] = (k, n)
                rows.append(name + struct.pack("<ff", b["DisplayTime"], b["TriggerTimeOffset"]))
            self.array(obj, kind, "BranchingPoints", rows)
            more += [len(branches), *(v for b in branches for v in (single(b["DisplayTime"]), single(b["TriggerTimeOffset"])))]
            self.sort(obj, kind, "BranchingPoints", "FBranchingPoint")
        self.sort(obj, kind, "Notifies", "FAnimNotifyEvent")
        said = [k, int(kind == MONTAGE), a.get(obj, kind, "SequenceLength"), a.get(obj, kind, "RateScale"), int(kind == SEQUENCE and adds(props)), int(carries(props)),
                *([a.get(obj, kind, "BlendInTime"), a.get(obj, kind, "BlendOutTime")] if kind == MONTAGE else [0, 0]), len(moments) // 6, *moments, *more]
        self.numbers += said
        return k, obj

    def part(self, name):
        """The number of a section's name."""
        if name.lower() not in self.part_names:
            self.part_names.append(name.lower())
        return self.part_names.index(name.lower())

    def nodes(self, chain, base, rate, loops, seconds):
        """What `chain` of slots shows, over the animation `base`: as ARK's scripts make of it."""
        a = self.a
        play = self.node("FAnimNode_SequencePlayer")
        a.set(play, "FAnimNode_SequencePlayer", "GroupIndex", -1)
        a.set(play, "FAnimNode_SequencePlayer", "Sequence", base)
        a.set(play, "FAnimNode_SequencePlayer", "PlayRate", rate)
        a.set(play, "FAnimNode_SequencePlayer", "bLoopAnimation", loops)
        context = a.alloc(16)
        a.write(context, struct.pack("<Q", self.instance))
        a.call("FAnimNode_SequencePlayer::Initialize", play, context)
        a.set(play, "FAnimNode_SequencePlayer", "InternalTimeAccumulator", seconds)
        self.player, self.slots = play, []
        below = play
        for name in reversed(chain):
            node = self.node("FAnimNode_Slot")
            a.set(node, "FAnimNode_Slot", "SlotName", name_bytes(a, name))
            a.write(node + a.layouts.field("FAnimNode_Slot", "Source")[0] + 8, struct.pack("<Q", below))
            a.call("UAnimInstance::RegisterSlotNode", self.instance, struct.unpack("<Q", name_bytes(a, name))[0])
            self.slots.insert(0, node)
            below = node
        a.set(self.instance, "UAnimInstance", "RootNode", below)

    def frame(self, dt):
        """One frame, and what has come of it: where the sequence is, how much of each slot is seen, every montage, who was
        told what, and the moments in ARK's order."""
        a = self.a
        a.call("UAnimInstance::UpdateAnimation", self.instance, dt)
        out = [a.get(self.player, "FAnimNode_SequencePlayer", "InternalTimeAccumulator")]
        for node in self.slots:
            out += [a.get(node, "FAnimNode_Slot", "SlotNodeWeight"), a.get(node, "FAnimNode_Slot", "SourceWeight")]
        at, count = struct.unpack("<Qi", a.read(self.instance + a.layouts.field("UAnimInstance", "MontageInstances")[0], 12))
        out.append(count)
        for n in range(count):
            m = a.u64(at + 8 * n)
            get = lambda f: a.get(m, "FAnimMontageInstance", f)
            out += [self.of_object[get("Montage")], get("Position"), get("Weight"), get("DesiredWeight"), get("BlendTime"), int(get("bPlaying")), int(get("bInterrupted"))]
        out += [len(self.told), *(v for row in self.told for v in row)]
        out += [len(self.happened)]
        for turn, thing in self.happened:
            k, n = self.moments[thing]
            out += [turn, k, n]
        self.told.clear()
        self.happened.clear()
        return out


def alike(files, kind):
    """The animations of one kind, by their shape."""
    found = {}
    for of in sorted(files.by_name.values(), key=lambda of: of[0]):
        if of[1] == kind:
            found.setdefault(files.shape(of), []).append(of)
    return found


def some_dt(r, long):
    # Some montages say that they last for days.
    long = min(long, 12.0)
    return single(r.choice([1 / 64, 1 / 64, 1 / 32, 1 / 32, 0.1, 0.1, 0.25, 0.25, 0.0, 0.4 * long, 1.2 * long]))


@family("moments")
def moments(a, s):
    """Sequences alone: forward, backward, over and over, half seen."""
    name = "UAnimSequenceBase::TickAssetPlayerInstance"
    s.function(name, "session...", "came...")
    files = Animations()
    stage = Stage(a, files)

    def ask(q):
        subject, of, k, r = q
        stage.begin({})
        _, obj = stage.picture(of)
        long = a.get(obj, SEQUENCE, "SequenceLength")
        rate, loops, start = single([1.0, -1.0, 1.0][k]), int(k < 2), single(r.choice([0, 0.3, 0.9]) * long)
        stage.nodes([], obj, rate, loops, start)
        numbers, out = [rate, loops, start], []
        for _ in range(20):
            dt = some_dt(r, long)
            numbers.append(dt)
            out += stage.frame(dt)
        s.add(name, subject, [1, *stage.numbers, *numbers], out)

    r = random.Random(7)
    questions = []
    for ofs in alike(files, SEQUENCE).values():
        s.proves(name, ofs[0][0], [of[0] for of in ofs])
        questions += [(ofs[0][0], ofs[0], k, r) for k in range(3)]
    s.each(questions, ask)
    stage.leave()


@family("montages")
def montages(a, s):
    """Every shape of montage from its beginning to its end, and sessions in which they are told to stop, jump and follow."""
    whole = "FAnimMontageInstance::Advance"
    for name in (whole, *CALLS):
        s.function(name, "session...", "came...")
    for name in ASKED:
        s.function(name, "session...", "answer...")
    files = Animations()
    stage = Stage(a, files)
    shapes = alike(files, MONTAGE)
    base = next(of for of in files.by_name.values() if of[1] == SEQUENCE and does_all(of))

    def ask(q):
        name, subject, ofs, r = q
        mine = [t["SlotName"] for of in ofs for t in of[2]["SlotAnimTracks"]]
        slots = {n.lower(): None for n in mine}
        for n in slots:
            slots[n] = r.choice([0, 0, 1])
        stage.begin(slots)
        objects = [stage.picture(of) for of in ofs]
        number, obj = stage.picture(base)
        chain = [n for n in slots if r.random() < 0.9]
        r.shuffle(chain)
        stage.nodes(chain, obj, 1.0, 1, 0.0)
        pictures = [len(stage.pictures), *stage.numbers, number, len(chain), *(stage.slot_names.index(n) for n in chain)]
        steady = name == whole
        numbers, out, long = [], [], max(a.get(o, MONTAGE, "SequenceLength") for _, o in objects)

        def one(call):
            """Tells it one thing; its numbers and what it answered."""
            short = CALLS[call].split("::")[1]
            n, montage = r.choice(objects)
            everybody = r.random() < 0.2
            on, at = (-1, 0) if everybody else (n, montage)
            parts = [struct.unpack("<Q", name_bytes(a, p))[0] for p in stage.part_names]
            part = lambda: r.randrange(len(parts)) if parts else -1
            of = lambda p: parts[p] if p >= 0 else 0
            if short == "Montage_Play_WithBlending":
                given = [single(r.choice([0.0, 0.1, 0.25, 0.6])), single(r.choice([0.0, 0.1, 0.25, 0.6])), single(r.choice([1.0, 1.0, 0.7, 1.6, -1.0])), int(r.random() < 0.2)]
                if steady:
                    given = [a.get(montage, MONTAGE, "BlendInTime"), a.get(montage, MONTAGE, "BlendOutTime"), 1.0, 0]
                return [n, *given], a.call(CALLS[call], stage.instance, montage, *given, returns="float")
            if short == "Montage_Play":
                rate = single(r.choice([1.0, 1.0, 0.7, 1.6, -1.0]))
                stays = int(r.random() < 0.2)
                return [n, rate, stays], a.call(CALLS[call], stage.instance, montage, rate, stays, returns="float")
            if short == "Montage_Stop":
                over = single(r.choice([0.0, 0.05, 0.3]))
                a.call(CALLS[call], stage.instance, over, at)
                return [on, over], 0
            if short.startswith("Montage_JumpToSection"):
                p = part()
                a.call(CALLS[call], stage.instance, of(p), at)
                return [on, p], 0
            if short == "Montage_SetNextSection":
                p, q = part(), part()
                a.call(CALLS[call], stage.instance, of(p), of(q), at)
                return [on, p, q], 0
            if short == "Montage_SetPosition":
                to = single(r.uniform(-0.05, 1.05) * min(long, 12.0))
                a.call(CALLS[call], stage.instance, at, to)
                return [on, to], 0
            if short == "Montage_SetPlayRate":
                rate = single(r.choice([1.0, 0.5, 2.0, -1.0, 0.0]))
                a.call(CALLS[call], stage.instance, at, rate)
                return [on, rate], 0
            over, group = single(r.choice([0.0, 0.05, 0.3])), r.randrange(2)
            if short == "StopAllMontages":
                a.call(CALLS[call], stage.instance, over)
                return [over], 0
            a.call(CALLS[call], stage.instance, struct.unpack("<Q", name_bytes(a, stage.group(group)))[0], over)
            return [group, over], 0
        mine = CALLS.index(name) if name in CALLS else 2
        for step in range(40):
            dt = single(r.choice([1 / 64, 1 / 32, 0.1])) if r.random() < 0.8 else some_dt(r, long)
            events = []
            if steady:
                calls = [0] if step == 0 else []
            else:
                calls = [r.choice([0, 0, 1])] if step == 0 else [r.choice([mine, mine, 0, r.randrange(len(CALLS))])] if r.random() < 0.3 else []
            for call in calls:
                given, answer = one(call)
                events.append([call, *given])
                out.append(answer)
            numbers += [dt, len(events), *(v for e in events for v in e)]
            if name in ASKED:
                n, montage = r.choice(objects) if r.random() < 0.8 else (-1, 0)
                numbers.append(n)
                if name.endswith("IsPlaying"):
                    left = single(r.choice([0.0, 0.0, 0.2, 0.6]))
                    numbers.append(left)
                    out.append(int(a.call(name, stage.instance, montage, left, returns="bool")))
                elif name.endswith(("Position", "PlayRate")):
                    out.append(a.call(name, stage.instance, montage, returns="float"))
                else:
                    out.append(int(a.call(name, stage.instance, montage, returns="bool")))
                stage.frame(dt)
            else:
                out += stage.frame(dt)
        s.add(name, subject, [*pictures, *numbers], out)

    r = random.Random(11)
    questions = []
    for ofs in shapes.values():
        s.proves(whole, ofs[0][0], [of[0] for of in ofs])
        questions.append((whole, ofs[0][0], [ofs[0]], r))
    many = [ofs[0] for ofs in shapes.values()]
    parted = [of for of in many if len(of[2].get("CompositeSections") or []) > 1]
    for name in (*CALLS, *ASKED):
        questions += [(name, f"{name.split('::')[1]} {k}", [r.choice(parted), r.choice(many), r.choice(parted)][:r.choice([1, 2, 3])], r) for k in range(24)]
    s.each(questions, ask)
    stage.leave()


def does_all(of):
    """An animation with moments of both sorts."""
    kinds = {does(m) for m in of[2].get("Notifies") or []}
    return AT_ONCE in kinds and GOES_ON in kinds
