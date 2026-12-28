"""Asks ARK's own client what its blend spaces show: animations laid out over one or two directions (how fast, which way, where
somebody looks), of which the nearest are laid together. Every one of the game's is walked over with its own files: which
animations are seen, how much, at which time of them, which of their moments come, and where that puts every bone
(`tools/pose-files.sh`)."""
import multiprocessing
import os
import random
import re
import struct
from concurrent.futures import ProcessPoolExecutor

from animation_questions import NOTHING, does, single
from ask import family
from engine_calls import name_bytes
from pose_questions import FILES, LIST, Poser, dumps_of, package_of, sums_of

BASE_KIND = "UBlendSpaceBase"
TICK, POSE, NEAR, WHERE = f"{BASE_KIND}::TickAssetPlayerInstance", "FAnimationRuntime::GetPoseFromBlendSpace", f"{BASE_KIND}::GetSamplesFromBlendInput", f"{BASE_KIND}::GetNormalizedBlendInput"
SLIDE, WHOLE, LONG = f"{BASE_KIND}::InterpolateWeightOfSampleData", f"{BASE_KIND}::NormalizeSampleDataWeight", f"{BASE_KIND}::GetAnimationLengthFromSampleData"
LATER = "FFIRFilterTimeBased::GetFilteredData"
KINDS = ("BlendSpace", "BlendSpace1D", "AimOffsetBlendSpace", "AimOffsetBlendSpace1D")
SMOOTH = ["BSIT_Average", "BSIT_Linear", "BSIT_Cubic"]
TRIGGER = ["ENotifyTriggerMode::AllAnimations", "ENotifyTriggerMode::HighestWeightedAnimation", "ENotifyTriggerMode::None"]
READ = {"BlendParameters", "SampleData", "GridSamples", "Skeleton", "InterpolationParam", "TargetWeightInterpolationSpeedPerSec", "NotifyTriggerMode"}
# It says how bones that are blended one by one are turned; none of the game's says so of any bone.
NO_PART = {"bRotationBlendInMeshSpace", "MetaData"}
STEPS, POSED = 20, 5
NEXT = multiprocessing.Value("i", 0)


class Spaces(Poser):
    def __init__(self, a):
        super().__init__(a)
        self.came = []
        a.notes.append(self.came)
        a.answer("UAnimInstance::AddAnimNotifies", self.comes)
        # Only the editor asks for the filters to be made again.
        a.set_global("bNeedReinitializeFilter", bytes(1))
        self.sort = next(n for n in a.by_name if n.startswith("SortInternal<FAnimNotifyEvent,"))
        self.name_at = a.layouts.field("FAnimNotifyEvent", "NotifyName")[0]

    def comes(self, a):
        at, count = struct.unpack("<Qi", a.read(a.arg(1), 12))
        for n in range(count):
            # Its name's two numbers are which animation and which of its moments.
            self.came.append(struct.unpack("<ii", a.read(a.u64(at + 8 * n) + self.name_at, 8)))
        return 0

    def moments(self, obj, number, props):
        """The moments of an animation, in the order ARK puts them in."""
        a, rows = self.a, b""
        for n, m in enumerate(props.get("Notifies") or []):
            times = [m["DisplayTime"], m["TriggerTimeOffset"], m["EndTriggerTimeOffset"], m["TriggerWeightThreshold"]]
            rows += struct.pack("<4fiiQQ?3xf", *times, number, -1 if does(m) == NOTHING else n, 0, 0, False, m["Duration"])
        count = len(props.get("Notifies") or [])
        self.array(obj, "UAnimSequenceBase", "Notifies", rows, count)
        if count:
            a.call(self.sort, a.u64(obj + a.layouts.field("UAnimSequenceBase", "Notifies")[0]), count, a.alloc(16))

    def space(self, package):
        """ARK's blend space with its animations; the skeleton; and what the file says."""
        from ark_image import Unanswered
        a = self.a
        e = next(e for e in self.dump(package)["exports"] if e["class"] in KINDS)
        p = {q["name"]: q["value"] for q in e["props"]}
        if set(p) - READ - NO_PART:
            raise Unanswered(f"it says {', '.join(sorted(set(p) - READ - NO_PART))}, which nobody hands on")
        kind = "U" + e["class"]
        obj = self.templates.new(kind)
        made_for = package_of(p["Skeleton"])
        skeleton, rest, count = self.skeleton(made_for)
        a.set(obj, "UAnimationAsset", "Skeleton", skeleton)
        for q in e["props"]:
            if q["name"] == "BlendParameters":
                at = obj + a.layouts.field(BASE_KIND, "BlendParameters")[0] + q["index"] * a.layouts.size("FBlendParameter")
                for name in ("Min", "Max", "GridNum", "Offset"):
                    if name in q["value"]:
                        a.set(at, "FBlendParameter", name, q["value"][name])
            if q["name"] == "InterpolationParam":
                at = obj + a.layouts.field(BASE_KIND, "InterpolationParam")[0] + q["index"] * a.layouts.size("FInterpolationParameter")
                a.set(at, "FInterpolationParameter", "InterpolationTime", q["value"].get("InterpolationTime", 0.0))
                a.write(at + a.layouts.field("FInterpolationParameter", "InterpolationType")[0], bytes([SMOOTH.index(q["value"].get("InterpolationType", SMOOTH[0]))]))
        if "TargetWeightInterpolationSpeedPerSec" in p:
            a.set(obj, BASE_KIND, "TargetWeightInterpolationSpeedPerSec", p["TargetWeightInterpolationSpeedPerSec"])
        if "NotifyTriggerMode" in p:
            a.write(obj + a.layouts.field(BASE_KIND, "NotifyTriggerMode")[0], bytes([TRIGGER.index(p["NotifyTriggerMode"])]))
        rows, among, numbers = b"", {}, {}
        # One is made of nothing; another has an animation of another creature, whose bones it takes by their number.
        skeletons = {made_for: skeleton}
        samples = p.get("SampleData", [])
        for s in samples:
            of = package_of(s["Animation"])
            at = 0
            if of:
                its = next(e for e in self.dump(of)["exports"] if e["class"] == "AnimSequence")
                made_on = package_of(next(q["value"] for q in its["props"] if q["name"] == "Skeleton"))
                if made_on not in skeletons:
                    skeletons[made_on] = self.skeleton(made_on)[0]
                at, props = self.whole(of, skeletons[made_on], among)
                if of not in numbers:
                    numbers[of] = len(numbers)
                    self.moments(at, numbers[of], props)
            rows += struct.pack("<Q3f4x", at, *(s["SampleValue"][k] for k in "XYZ"))
        self.array(obj, BASE_KIND, "SampleData", rows, len(samples))
        grid = b"".join(struct.pack("<3i3f", *(g[f"Indices{k}"] for k in ("", "[1]", "[2]")), *(g[f"Weights{k}"] for k in ("", "[1]", "[2]"))) for g in p.get("GridSamples", []))
        self.array(obj, BASE_KIND, "GridSamples", grid, len(p.get("GridSamples", [])))
        # What `PostLoad` does: animations that are not there, or in the place of another, are taken out.
        a.call(f"{BASE_KIND}::ValidateSampleData", obj)
        left = struct.unpack("<i", a.read(obj + a.layouts.field(BASE_KIND, "SampleData")[0] + 8, 4))[0]
        return obj, rest, count, left

    def places(self, obj, r, count):
        """Where somebody is on it: held for a while, then elsewhere; sometimes beyond its edge."""
        a, size = self.a, self.a.layouts.size("FBlendParameter")
        first = obj + a.layouts.field(BASE_KIND, "BlendParameters")[0]
        out, here = [], None
        for _ in range(count):
            if here is None or r.random() < 0.3:
                here = []
                for k in range(3):
                    low, high = (a.get(first + k * size, "FBlendParameter", n) for n in ("Min", "Max"))
                    here.append(single(r.choice([low, high, low + (high - low) * r.uniform(-0.1, 1.1), low + (high - low) * r.random()])))
            out.append(here)
        return out

    def seen(self, at):
        """Which animations are seen, how much, and at which time of each: a list ARK made."""
        a = self.a
        rows, count = struct.unpack("<Qi", a.read(at, 12))
        out = [count]
        for n in range(count):
            out += struct.unpack("<iff", a.read(rows + 32 * n, 12))
        return out

    def empty(self, size=16):
        at = self.a.alloc(size)
        self.a.write(at, bytes(size))
        return at

    def shares(self, r, samples):
        """A list of some animations and how much each is seen."""
        a = self.a
        which = r.sample(range(samples), min(samples, r.randrange(1, 5)))
        said = [(w, single(r.choice([r.random(), r.random(), 1.0, 0.00001, 0.0, 1.0 / len(which)]))) for w in which]
        at = self.empty()
        # Room for more: ARK adds to the list.
        rows = self.empty(32 * 32)
        for n, (w, v) in enumerate(said):
            a.write(rows + 32 * n, struct.pack("<iff20x", w, v, 0.0))
        a.write(at, struct.pack("<Qii", rows, len(said), len(said)))
        return at, [len(said), *(v for s in said for v in s)]

    def ask(self, package):
        """All rows about one blend space: (function, inputs, outputs)."""
        a, r = self.a, random.Random(package)
        obj, rest, count, samples = self.space(package)
        out = []
        for here in self.places(obj, r, 6):
            place = self.empty()
            a.write(place, struct.pack("<3f", *here))
            to = self.empty()
            a.call(WHERE, obj, to, place)
            out.append((WHERE, here, list(struct.unpack("<3f", a.read(to, 12)))))
            near = self.empty()
            some = a.call(NEAR, obj, place, near, returns="bool")
            out.append((NEAR, here, [int(some), *self.seen(near)]))
        kept = a.get(obj, BASE_KIND, "TargetWeightInterpolationSpeedPerSec")
        for _ in range(4 if samples else 0):
            speed, dt = single(r.choice([0.8, 1.2, 2.0])), single(r.choice([1 / 64, 1 / 32, 0.1, 1.0]))
            a.set(obj, BASE_KIND, "TargetWeightInterpolationSpeedPerSec", speed)
            (old, said_old), (new, said_new) = self.shares(r, samples), self.shares(r, samples)
            to = self.empty()
            some = a.call(SLIDE, obj, dt, old, new, to, returns="bool")
            out.append((SLIDE, [speed, dt, *said_old, *said_new], [int(some), *self.seen(to)]))
            at, said = self.shares(r, samples)
            out.append((LONG, said, [a.call(LONG, obj, at, returns="float")]))
            if sum(min(max(v, 0.0), 1.0) for v in said[2::2]) > 0.0001:
                a.call(WHOLE, obj, at)
                out.append((WHOLE, said, self.seen(at)))
        a.set(obj, BASE_KIND, "TargetWeightInterpolationSpeedPerSec", kept)
        self.walk(obj, r, rest, count, out)
        return out

    def walk(self, obj, r, rest, count, out):
        a = self.a
        who = self.templates.new("UAnimInstance")
        bones = self.body(who + a.layouts.field("UAnimInstance", "RequiredBones")[0], rest, count)
        cache, long, sheet = self.empty(), self.empty(), self.empty(a.layouts.size("FBlendFilter"))
        a.call(f"{BASE_KIND}::InitializeFilter", obj, sheet)
        rate, loops = single(r.choice([1.0, 1.0, 0.6, 1.7, -1.0])), int(r.random() < 0.8)
        a.write(long, struct.pack("<f", 1.0 if rate < 0 else 0.0))
        record = a.alloc(a.layouts.size("FAnimTickRecord"), "FAnimTickRecord")
        a.write(record, bytes(a.layouts.size("FAnimTickRecord")))
        for name, v in (("SourceAsset", obj), ("BlendSampleDataCache", cache), ("BlendFilter", sheet), ("TimeAccumulator", struct.pack("<Q", long)), ("PlayRateMultiplier", rate),
                        ("bLooping", loops), ("EffectiveBlendWeight", 1.0)):
            a.set(record, "FAnimTickRecord", name, v)
        said, came, posed = [rate, loops], [], []
        for step, here in enumerate(self.places(obj, r, STEPS)):
            dt = single(r.choice([1 / 64, 1 / 32, 1 / 32, 0.1, 0.1, 0.4]))
            # Now and then another of its group leads, and says how far on all are.
            follows = r.random() < 0.1
            sync = single(r.random()) if follows else -1.0
            said += [dt, sync, *here]
            a.write(record + a.layouts.field("FAnimTickRecord", "BlendSpacePosition")[0], struct.pack("<3f", *here))
            context = self.empty(a.layouts.size("FAnimAssetTickContext"))
            for name, v in (("DeltaTime", dt), ("bIsLeader", int(not follows)), ("SyncPoint", max(sync, 0.0))):
                a.set(context, "FAnimAssetTickContext", name, v)
            self.came.clear()
            a.call(TICK, obj, record, who, context)
            came += [a.f32(long), *self.seen(cache), len(self.came), *(v for m in self.came for v in m)]
            if step % POSED == POSED - 1:
                pose = self.empty()
                self.array_at(pose, bytes(48 * count), count)
                a.call(POSE, obj, cache, bones, pose)
                posed += self.summed(pose)
        out.append((TICK, said, came))
        out.append((POSE, said, [count, *posed]))


def names():
    return [m[1] for m in re.finditer(rf"^moving picture\t(/\S+) \([^)]*\b({'|'.join(KINDS)})\b[^)]*\)", LIST.read_text(), re.M)]


def share(_):
    from ark_image import Ark, Unanswered
    a = Ark()
    spaces, every, out = Spaces(a), names(), []
    reached = {n: a.watch(n)[0] for n in (WHERE, NEAR, SLIDE, LONG, WHOLE, TICK, POSE)}
    while True:
        with NEXT.get_lock():
            at, NEXT.value = NEXT.value, NEXT.value + 8
        if at >= len(every):
            break
        spaces.dumps = dumps_of(every[at:at + 8])
        spaces.dumps.update(dumps_of(sorted({n for d in spaces.dumps.values() for n in re.findall(r"AnimSequence'([^'.]*)", str(d))})))
        for name in every[at:at + 8]:
            mark = a.mark()
            try:
                out.append((name, spaces.ask(name), ""))
            except Unanswered as e:
                out.append((name, [], str(e).split(" < ")[0]))
            a.release(mark)
    return out, reached


@family("spaces")
def spaces(a, sheet):
    sheet.function(WHERE, "x y z", "x y z")
    sheet.function(NEAR, "x y z", "some seen...")
    sheet.function(SLIDE, "speed dt lists...", "some seen...")
    sheet.function(LONG, "list...", "seconds")
    sheet.function(WHOLE, "list...", "seen...")
    sheet.function(TICK, "rate loops dt,sync,x,y,z...", "came...")
    sheet.function(POSE, "rate loops dt,sync,x,y,z...", sums_of(STEPS // POSED))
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
                for function, asked, numbers in rows:
                    sheet.add(function, name, asked, numbers)
                sheet.proves(TICK, name, [name])
                sheet.proves(POSE, name, [name])
    sheet.lines.sort()
    sheet.proofs.sort()
    later(a, sheet)


def later(a, sheet):
    """A number that follows another a while later: how far somebody runs or looks, as the blend spaces take it."""
    sheet.function(LATER, "seconds how " + " ".join(f"to.{n} dt.{n}" for n in range(30)), " ".join(f"is.{n}" for n in range(30)))
    r = random.Random(3)
    size = a.layouts.size("FFIRFilterTimeBased")
    for k in range(120):
        seconds, how = single(r.choice([0.0, 0.1, 0.24, 0.5, 1.0, 1.675, 3.0])), k % 3
        mark = a.mark()
        at = a.alloc(size, "FFIRFilterTimeBased")
        a.write(at, bytes(size))
        a.call("FFIRFilterTimeBased::Initialize", at, seconds, how)
        said, is_, to = [seconds, how], [], 0.0
        for _ in range(30):
            if r.random() < 0.4:
                to = single(r.uniform(-100, 100))
            dt = single(r.choice([1 / 64, 1 / 32, 0.1, 0.1, 0.5]))
            said += [to, dt]
            is_.append(a.call(LATER, at, to, dt, returns="float"))
        sheet.add(LATER, f"follows {k}", said, is_)
        a.release(mark)
