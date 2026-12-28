"""Asks ARK's own client to pose every bone of every animation sequence of the game, from the sequence's own cooked file and
the skeleton it is made for, at some moments of it, and what every montage makes of its sequences on a body at rest
(`tools/pose-files.sh`)."""
import multiprocessing
import os
import re
import struct
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from ark_image import BASE
from ask import family
from engine_calls import name_bytes
from particle_objects import Templates, read_effects

FILES = Path("/var/tmp/openark-poses")
LIST = Path(__file__).parent.parent / "ark-client-list/stock.tsv"
POSES = "UAnimSequence::GetAnimationPose"
SLOT = "UAnimInstance::SlotEvaluatePose"
MONTAGE, PLAYS = "UAnimMontage", "UAnimInstance"
SEQUENCE, SKELETON = "UAnimSequence", "USkeleton"
# How far into the sequence each pose is taken, of its whole length.
TAKEN = tuple(struct.unpack("<f", struct.pack("<f", part))[0] for part in (0.0, 0.13, 0.5, 0.77, 1.0))
ENCODING = ["AKF_ConstantKeyLerp", "AKF_VariableKeyLerp", "AKF_PerTrackCompression"]
FORMAT = ["ACF_None", "ACF_Float96NoW", "ACF_Fixed48NoW", "ACF_IntervalFixed32NoW", "ACF_Fixed32NoW", "ACF_Float32NoW", "ACF_Identity"]
ADDITIVE = ["AAT_None", "AAT_LocalSpaceBase", "AAT_RotationOffsetMeshSpace"]
REFERENCE = ["ABPT_None", "ABPT_RefPose", "ABPT_AnimScaled", "ABPT_AnimFrame"]
RETARGET = ["Animation", "Skeleton", "AnimationScaled"]
# All a sequence may say that this hands to ARK, and what has no part in a pose.
READ = {"NumFrames", "SequenceLength", "Skeleton", "KeyEncodingFormat", "RotationCompressionFormat", "TranslationCompressionFormat", "ScaleCompressionFormat",
        "CompressedTrackOffsets", "TrackToSkeletonMapTable", "CompressedScaleOffsets", "AdditiveAnimType", "RefPoseType", "RefPoseSeq", "RefFrameIndex", "RateScale"}
READ_OF_MONTAGE = {"SequenceLength", "Skeleton", "RateScale", "SlotAnimTracks", "bEnableRootMotionTranslation", "bEnableRootMotionRotation", "RootMotionRootLock"}
NO_PART_OF_MONTAGE = {"Notifies", "BlendInTime", "BlendOutTime", "BranchingPoints", "CompositeSections", "bAnimPauseOnFinish", "bClientPlayWhenNotRendered",
                      "bForceTickPoseAndServerUpdateMesh", "MetaData", "RawCurveData"}
ROOT = ["ERootMotionRootLock::RefPose", "ERootMotionRootLock::AnimFirstFrame", "ERootMotionRootLock::Zero"]
NO_PART = {"Notifies", "RawCurveData", "MetaData"}
# Which of its ways to unpack ARK has made ready, `AnimationFormat_SetInterfaceLinks`: none, as when the game starts.
READY = BASE + 0x4C16F50
# Which forty files are next.
NEXT = multiprocessing.Value("i", 0)


def file_of(package):
    return FILES / (re.sub("^/Engine/", "Engine/Content/", re.sub("^/Game/", "ShooterGame/Content/", package)) + ".uasset")


# A larger file is more than a box can take apart at once: two of the ending's films, 200 MB together.
MOST = 60_000_000


def dumps_of(packages):
    """What `openark asset dump` says of those that are here, by the package's name."""
    at = {str(file_of(n)): n for n in packages if file_of(n).exists() and file_of(n).stat().st_size <= MOST}
    return {at[d["path"]]: d for d in read_effects(list(at))} if at else {}


def package_of(reference, own=""):
    """The file that `AnimSequence'/Game/...'` points into, `own` for `Name (AnimSequence)`, which is in the same file; nothing
    for one that points at nothing."""
    met = re.search(r"'([^'.]*)", reference or "")
    return met[1] if met else own if (reference or "").endswith(" (AnimSequence)") else ""


def weights(count):
    """A number from -1 to 1 for each number of a pose, by the C library's dice."""
    seed, out = 1, []
    for _ in range(count):
        seed = (seed * 214013 + 2531011) & 0xFFFFFFFF
        out.append((seed >> 16 & 0x7FFF) / 16383.5 - 1.0)
    return out


WEIGHTS = weights(12 * 2000)


def summed(numbers):
    """A pose in three numbers: how all bones are turned, where they are and how large, each number of each times a weight of
    its own. The last digits of ARK's turns depend on the processor (`rsqrtss`), so a sum over the bits would not do; a
    single bone that is off changes these by as much as it is off, of the size of all of them together."""
    sums, sizes = [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]
    for n, v in enumerate(numbers):
        if n % 12 not in (7, 11):
            sums[n % 12 // 4] += v * WEIGHTS[n]
            sizes[n % 12 // 4] += abs(v * WEIGHTS[n])
    return [s / size if size else 0.0 for s, size in zip(sums, sizes)]


def packed(path, native, curves):
    """The sequence's packed keys: the last thing its file says of it, behind the skeleton's number, two bytes for each
    curve (`FFloatCurve::Serialize`) and two flags."""
    from ark_image import Unanswered
    data, count = path.read_bytes(), native - 22 - 2 * curves
    found = [m.start() for m in re.finditer(re.escape(struct.pack("<I", count)), data) if m.start() + 4 + count <= len(data)]
    if len(found) > 1:
        # Where nothing else follows but the mark that ends a file.
        found = [f for f in found if f + 4 + count + 4 == len(data)]
    if len(found) != 1:
        raise Unanswered(f"its packed keys are in {len(found)} places of the file")
    return data[found[0] + 4:found[0] + 4 + count]


class Poser:
    def __init__(self, a):
        self.a, self.templates, self.dumps, self.skeletons = a, Templates(a), {}, {}
        a.write(READY, bytes(8))

    def dump(self, package):
        if package not in self.dumps:
            self.dumps.update(dumps_of([package]))
        if package not in self.dumps:
            from ark_image import Unanswered
            path = file_of(package)
            raise Unanswered("its file is too large to take apart" if path.exists() and path.stat().st_size > MOST else f"{package} is not among the server's files")
        return self.dumps[package]

    def array(self, obj, kind, field, data, count):
        a = self.a
        at = a.alloc(max(len(data), 16))
        a.write(at, data)
        a.write(obj + a.layouts.field(kind, field)[0], struct.pack("<Qii", at, count, count))

    def skeleton(self, package):
        """ARK's skeleton: where each bone rests, and how it takes its place from an animation. And how many bones it has."""
        a = self.a
        if package not in self.skeletons:
            e = next(e for e in self.dump(package)["exports"] if e["class"] == "Skeleton")
            props = {p["name"]: p["value"] for p in e["props"]}
            pose = b"".join(struct.pack("<12f", *b["quat"], *b["pos"], 0.0, *b["scale"], 0.0) for b in e["bones"])
            info = b"".join(struct.pack("<iii", 0, 0, b["parent"]) for b in e["bones"])
            modes = [RETARGET.index(b.get("TranslationRetargetingMode", "x::Animation").split("::")[-1]) for b in props.get("BoneTree", [])]
            self.skeletons[package] = (pose, info, modes, len(e["bones"]))
        pose, info, modes, count = self.skeletons[package]
        obj = self.templates.new(SKELETON)
        size, mode = a.layouts.size("FBoneNode"), a.layouts.field("FBoneNode", "TranslationRetargetingMode")[0]
        tree = bytearray(size * len(modes))
        for n, m in enumerate(modes):
            tree[size * n + mode] = m
        self.array(obj, SKELETON, "BoneTree", bytes(tree), len(modes))
        rest = obj + a.layouts.field(SKELETON, "ReferenceSkeleton")[0]
        self.array(rest, "FReferenceSkeleton", "RefBoneInfo", info, count)
        self.array(rest, "FReferenceSkeleton", "RefBonePose", pose, count)
        return obj, rest, count

    def sequence(self, package, skeleton):
        from ark_image import Unanswered
        a = self.a
        e = next(e for e in self.dump(package)["exports"] if e["class"] == "AnimSequence")
        p = {q["name"]: q["value"] for q in e["props"]}
        if set(p) - READ - NO_PART:
            raise Unanswered(f"it says {', '.join(sorted(set(p) - READ - NO_PART))}, which nobody hands on")
        obj = self.templates.new(SEQUENCE)
        a.set(obj, "UAnimationAsset", "Skeleton", skeleton)
        a.set(obj, "UAnimSequenceBase", "SequenceLength", p["SequenceLength"])
        if "RateScale" in p:
            a.set(obj, "UAnimSequenceBase", "RateScale", p["RateScale"])
        a.set(obj, SEQUENCE, "NumFrames", p.get("NumFrames", 0))
        for name, among in (("KeyEncodingFormat", ENCODING), ("RotationCompressionFormat", FORMAT), ("TranslationCompressionFormat", FORMAT),
                            ("ScaleCompressionFormat", FORMAT), ("AdditiveAnimType", ADDITIVE), ("RefPoseType", REFERENCE)):
            if name in p:
                a.write(obj + a.layouts.field(SEQUENCE, name)[0], bytes([among.index(p[name])]))
        a.set(obj, SEQUENCE, "RefFrameIndex", p.get("RefFrameIndex", 0))
        offsets = p.get("CompressedTrackOffsets", [])
        self.array(obj, SEQUENCE, "CompressedTrackOffsets", struct.pack(f"<{len(offsets)}i", *offsets), len(offsets))
        # Whose track each is: which of the animation's bones, and which of the skeleton's.
        size, at = a.layouts.size("FTrackToSkeletonMap"), a.layouts.field("FTrackToSkeletonMap", "BoneTreeIndex")[0]
        tracks = p.get("TrackToSkeletonMapTable", [])
        rows = bytearray(size * len(tracks))
        for n, t in enumerate(tracks):
            struct.pack_into("<i", rows, size * n + at, t["BoneTreeIndex"])
        self.array(obj, SEQUENCE, "TrackToSkeletonMapTable", bytes(rows), len(tracks))
        scale = p.get("CompressedScaleOffsets", {})
        block = obj + a.layouts.field(SEQUENCE, "CompressedScaleOffsets")[0]
        a.set(block, "FCompressedOffsetData", "StripSize", scale.get("StripSize", 2))
        self.array(block, "FCompressedOffsetData", "OffsetData", struct.pack(f"<{len(scale.get('OffsetData', []))}i", *scale.get("OffsetData", [])), len(scale.get("OffsetData", [])))
        keys = packed(file_of(package), e["native_bytes"], len((p.get("RawCurveData") or {}).get("FloatCurves", [])))
        self.array(obj, SEQUENCE, "CompressedByteStream", keys, len(keys))
        a.call("AnimationFormat_SetInterfaceLinks", obj)
        return obj, p

    def whole(self, package, made_for, among):
        """ARK's sequence `package` with all it needs; `among` are those there are already."""
        if package not in among:
            among[package] = self.sequence(package, made_for)
            based = package_of(among[package][1].get("RefPoseSeq"), package)
            self.a.set(among[package][0], SEQUENCE, "RefPoseSeq", self.whole(based, made_for, among)[0] if based else 0)
        return among[package]

    def body(self, at, rest, count):
        """A body with exactly the skeleton's bones, all of them wanted."""
        a = self.a
        a.write(at, bytes(a.layouts.size("FBoneContainer")))
        self.array(at, "FBoneContainer", "BoneIndicesArray", struct.pack(f"<{count}H", *range(count)), count)
        for name in ("SkeletonToPoseBoneIndexArray", "PoseToSkeletonBoneIndexArray"):
            self.array(at, "FBoneContainer", name, struct.pack(f"<{count}i", *range(count)), count)
        a.set(at, "FBoneContainer", "RefSkeleton", rest)
        return at

    def summed(self, pose):
        at, many = struct.unpack("<Qi", self.a.read(pose, 12))
        return summed(struct.unpack(f"<{12 * many}f", self.a.read(at, 48 * many)))

    def poses(self, package):
        """How many bones there are, and at each moment the three sums of the pose, each bone on its parent."""
        from ark_image import Unanswered
        a = self.a
        e = next(e for e in self.dump(package)["exports"] if e["class"] == "AnimSequence")
        made_for = package_of(next((p["value"] for p in e["props"] if p["name"] == "Skeleton"), ""))
        if not made_for:
            raise Unanswered("it names no skeleton")
        skeleton, rest, count = self.skeleton(made_for)
        obj, p = self.whole(package, skeleton, {})
        bones = self.body(a.alloc(a.layouts.size("FBoneContainer"), "FBoneContainer"), rest, count)
        out = [count]
        for part in TAKEN:
            when = a.alloc(a.layouts.size("FAnimExtractContext"), "FAnimExtractContext")
            a.write(when, bytes(a.layouts.size("FAnimExtractContext")))
            a.set(when, "FAnimExtractContext", "CurrentTime", part * p["SequenceLength"])
            pose = a.alloc(16)
            a.write(pose, bytes(16))
            a.call(POSES, obj, pose, bones, when)
            out += self.summed(pose)
        return TAKEN, out

    def montage(self, package):
        """What its slot shows over a body at rest while it plays: whole at two times, half seen, twice at once and more than
        whole, and where a piece meets the next, or else at its very end."""
        from ark_image import Unanswered
        a = self.a
        p = {q["name"]: q["value"] for q in next(e for e in self.dump(package)["exports"] if e["class"] == "AnimMontage")["props"]}
        if set(p) - READ_OF_MONTAGE - NO_PART_OF_MONTAGE:
            raise Unanswered(f"it says {', '.join(sorted(set(p) - READ_OF_MONTAGE - NO_PART_OF_MONTAGE))}, which nobody hands on")
        made_for = package_of(p["Skeleton"])
        skeleton, rest, count = self.skeleton(made_for)
        obj = self.templates.new(MONTAGE)
        a.set(obj, "UAnimationAsset", "Skeleton", skeleton)
        for name in ("SequenceLength", "RateScale"):
            if name in p:
                a.set(obj, "UAnimSequenceBase", name, p[name])
        for name in ("bEnableRootMotionTranslation", "bEnableRootMotionRotation"):
            if name in p:
                a.set(obj, MONTAGE, name, p[name])
        if "RootMotionRootLock" in p:
            a.write(obj + a.layouts.field(MONTAGE, "RootMotionRootLock")[0], bytes([ROOT.index(p["RootMotionRootLock"])]))
        tracks, among = p["SlotAnimTracks"], {}
        tracks = tracks if isinstance(tracks, list) else [tracks]
        rows = b""
        for track in tracks:
            pieces = track["AnimTrack"]["AnimSegments"]
            inner = b""
            for g in pieces:
                of = package_of(g["AnimReference"])
                if of:
                    its = next(e for e in self.dump(of)["exports"] if e["class"] == "AnimSequence")
                    made_on = package_of(next(q["value"] for q in its["props"] if q["name"] == "Skeleton"))
                    if made_on != made_for:
                        raise Unanswered(f"{of} moves another skeleton than the montage")
                inner += struct.pack("<Qf8x3fi4x", self.whole(of, skeleton, among)[0] if of else 0, g["StartPos"], g["AnimStartTime"], g["AnimEndTime"], g["AnimPlayRate"], g["LoopingCount"])
            at = a.alloc(max(16, len(inner)))
            a.write(at, inner)
            rows += name_bytes(a, track["SlotName"]) + struct.pack("<Qii", at, len(pieces), len(pieces))
        self.array(obj, MONTAGE, "SlotAnimTracks", rows, len(tracks))
        who = self.templates.new(PLAYS)
        self.body(who + a.layouts.field(PLAYS, "RequiredBones")[0], rest, count)
        still = a.alloc(16)
        self.array_at(still, b"".join(self.skeletons[made_for][:1]), count)
        long = p.get("SequenceLength", 0.0)
        meets = [g["StartPos"] for g in tracks[0]["AnimTrack"]["AnimSegments"][1:]]
        one = lambda v: struct.unpack("<f", struct.pack("<f", v))[0]
        asked = [one(v) for v in (0.13 * long, 1.0, 0.0, 0.0, 0.5 * long, 1.0, 0.0, 0.0, 0.77 * long, 0.35, 0.0, 0.0, 0.3 * long, 0.8, 0.9 * long, 0.7,
                                  meets[0] if meets else long, 1.0, 0.0, 0.0)]
        out = [count]
        size = a.layouts.size("FAnimMontageInstance")
        for k in range(0, len(asked), 4):
            plays = []
            for at, seen in (asked[k:k + 2], asked[k + 2:k + 4]):
                if seen:
                    m = a.alloc(size, "FAnimMontageInstance")
                    a.write(m, bytes(size))
                    for name, v in (("Montage", obj), ("Position", at), ("Weight", seen)):
                        a.set(m, "FAnimMontageInstance", name, v)
                    plays.append(m)
            self.array(who, PLAYS, "MontageInstances", struct.pack(f"<{len(plays)}Q", *plays), len(plays))
            a.call("UAnimInstance::UpdateMontageEvaluationData", who)
            shown = a.alloc(16)
            self.array_at(shown, bytes(48 * count), count)
            a.call(SLOT, who, struct.unpack("<Q", name_bytes(a, tracks[0]["SlotName"]))[0], still, shown, 1.0)
            out += self.summed(shown)
        return asked, out

    def array_at(self, at, data, count):
        a = self.a
        rows = a.alloc(max(len(data), 16))
        a.write(rows, data)
        a.write(at, struct.pack("<Qii", rows, count, count))


def names(kind):
    return [m[1] for m in re.finditer(rf"^moving picture\t(/\S+) \([^)]*\b{kind}\b", LIST.read_text(), re.M)]


def share(what):
    from ark_image import Ark, Unanswered
    function, kind = what
    a = Ark()
    poser, every, out = Poser(a), names(kind), []
    reached = a.watch(function)
    while True:
        with NEXT.get_lock():
            at, NEXT.value = NEXT.value, NEXT.value + 40
        if at >= len(every):
            break
        poser.dumps = dumps_of(every[at:at + 40])
        if kind == "AnimMontage":
            # All their sequences in one go.
            poser.dumps.update(dumps_of(sorted({n for d in poser.dumps.values() for n in re.findall(r"AnimSequence'([^'.]*)", str(d))})))
        for name in every[at:at + 40]:
            mark = a.mark()
            try:
                out.append((name, *(poser.montage if kind == "AnimMontage" else poser.poses)(name), ""))
            except Unanswered as e:
                out.append((name, [], [], str(e).split(" < ")[0]))
            a.release(mark)
    return out, reached[0]


def ask_all(sheet, function, kind):
    if not FILES.exists():
        raise SystemExit("bash tools/pose-files.sh fetches the animations first")
    NEXT.value = 0
    with ProcessPoolExecutor(os.cpu_count(), multiprocessing.get_context("fork")) as pool:
        for answers, reached in pool.map(share, [(function, kind)] * os.cpu_count()):
            sheet.heads[function][2][0].update(reached)
            for name, asked, numbers, why in answers:
                if why:
                    sheet.missed.append(f"%! {name}\t{why}")
                    continue
                sheet.add(function, name, asked, numbers)
                sheet.proves(function, name, [name])
    sheet.lines.sort()
    sheet.proofs.sort()


def sums_of(count):
    return "bones " + " ".join(f"turns.{n} places.{n} sizes.{n}" for n in range(count))


@family("poses")
def poses(a, sheet):
    sheet.function(POSES, " ".join(f"part.{n}" for n in range(len(TAKEN))), sums_of(len(TAKEN)))
    ask_all(sheet, POSES, "AnimSequence")


@family("slots")
def slots(a, sheet):
    sheet.function(SLOT, " ".join(f"at.{n} seen.{n} with_at.{n} with_seen.{n}" for n in range(5)), sums_of(5))
    ask_all(sheet, SLOT, "AnimMontage")
