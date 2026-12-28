"""Asks ARK's own client to pose every bone of every animation sequence of the game, from the sequence's own cooked file and
the skeleton it is made for, at some moments of it (`tools/pose-files.sh`)."""
import multiprocessing
import os
import re
import struct
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from ark_image import BASE
from ask import family
from particle_objects import Templates, read_effects

FILES = Path("/var/tmp/openark-poses")
LIST = Path(__file__).parent.parent / "ark-client-list/stock.tsv"
POSES = "UAnimSequence::GetAnimationPose"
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
        "CompressedTrackOffsets", "TrackToSkeletonMapTable", "CompressedScaleOffsets", "AdditiveAnimType", "RefPoseType", "RefPoseSeq", "RefFrameIndex"}
NO_PART = {"Notifies", "RateScale", "RawCurveData", "MetaData"}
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


def package_of(reference):
    """The file that `AnimSequence'/Game/...'` points into; nothing for one that points at nothing."""
    met = re.search(r"'([^'.]*)", reference or "")
    return met[1] if met else ""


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

    def poses(self, package):
        """How many bones there are, and at each moment the three sums of the pose, each bone on its parent."""
        a = self.a
        e = next(e for e in self.dump(package)["exports"] if e["class"] == "AnimSequence")
        made_for = package_of(next((p["value"] for p in e["props"] if p["name"] == "Skeleton"), ""))
        if not made_for:
            from ark_image import Unanswered
            raise Unanswered("it names no skeleton")
        skeleton, rest, count = self.skeleton(made_for)
        obj, p = self.sequence(package, skeleton)
        based = package_of(p.get("RefPoseSeq"))
        a.set(obj, SEQUENCE, "RefPoseSeq", (obj if based == package else self.sequence(based, skeleton)[0]) if based else 0)
        # A body with exactly the skeleton's bones, all of them wanted.
        bones = a.alloc(a.layouts.size("FBoneContainer"), "FBoneContainer")
        a.write(bones, bytes(a.layouts.size("FBoneContainer")))
        self.array(bones, "FBoneContainer", "BoneIndicesArray", struct.pack(f"<{count}H", *range(count)), count)
        for name in ("SkeletonToPoseBoneIndexArray", "PoseToSkeletonBoneIndexArray"):
            self.array(bones, "FBoneContainer", name, struct.pack(f"<{count}i", *range(count)), count)
        a.set(bones, "FBoneContainer", "RefSkeleton", rest)
        out = [count]
        for part in TAKEN:
            when = a.alloc(a.layouts.size("FAnimExtractContext"), "FAnimExtractContext")
            a.write(when, bytes(a.layouts.size("FAnimExtractContext")))
            a.set(when, "FAnimExtractContext", "CurrentTime", part * p["SequenceLength"])
            pose = a.alloc(16)
            a.write(pose, bytes(16))
            a.call(POSES, obj, pose, bones, when)
            at, many = struct.unpack("<Qi", a.read(pose, 12))
            out += summed(struct.unpack(f"<{12 * many}f", a.read(at, 48 * many)))
        return out


def names():
    return [m[1] for m in re.finditer(r"^moving picture\t(/\S+) \([^)]*\bAnimSequence\b", LIST.read_text(), re.M)]


def share(_):
    from ark_image import Ark, Unanswered
    a = Ark()
    poser, every, out = Poser(a), names(), []
    reached = a.watch(POSES)
    while True:
        with NEXT.get_lock():
            at, NEXT.value = NEXT.value, NEXT.value + 40
        if at >= len(every):
            break
        poser.dumps = dumps_of(every[at:at + 40])
        for name in every[at:at + 40]:
            mark = a.mark()
            try:
                out.append((name, poser.poses(name), ""))
            except Unanswered as e:
                out.append((name, [], str(e).split(" < ")[0]))
            a.release(mark)
    return out, reached[0]


@family("poses")
def poses(a, sheet):
    if not FILES.exists():
        raise SystemExit("bash tools/pose-files.sh fetches the animations first")
    sheet.function(POSES, " ".join(f"part.{n}" for n in range(len(TAKEN))), "bones " + " ".join(f"turns.{n} places.{n} sizes.{n}" for n in range(len(TAKEN))))
    with ProcessPoolExecutor(os.cpu_count(), multiprocessing.get_context("fork")) as pool:
        for answers, reached in pool.map(share, range(os.cpu_count())):
            sheet.heads[POSES][2][0].update(reached)
            for name, numbers, why in answers:
                if why:
                    sheet.missed.append(f"%! {name}\t{why}")
                    continue
                sheet.add(POSES, name, TAKEN, numbers)
                sheet.proves(POSES, name, [name])
    sheet.lines.sort()
    sheet.proofs.sort()
