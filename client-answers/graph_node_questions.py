"""Asks ARK's own client what each node of an animation graph does by itself, while the graphs play as `graph_questions.py` has them
play: which poses it lets begin and move on and how much of each is seen, the pose it hands on, the bone it bends. A graph can
only be right as a whole when its nodes are, so these say where one is not. Forty graphs a function, those with most of it."""
import multiprocessing
import os
import struct
from collections import Counter
from concurrent.futures import ProcessPoolExecutor

import capstone
import unicorn
import unicorn.x86_const as X

import graph_questions as whole
from animation_questions import single
from ark_image import BASE, Unanswered
from ask import family
from graph_questions import POSED, STEPS, WHO, Graphs, names, told
from pose_questions import FILES, WEIGHTS, summed

MOST = 40
GET = "FAnimNode_"
SEQUENCES, SPACES = [f"{GET}SequencePlayer", f"{GET}SequenceEvaluator"], [f"{GET}BlendSpacePlayer", f"{GET}RotationOffsetBlendSpace"]
BENT = [f"{GET}ModifyBone", f"{GET}LookAt", f"{GET}CopyBone"]
WORLD = [f"{GET}{n}" for n in ("GroundBones", "MultiFabrik", "MultiFabrik_Dinos", "ModifyBones", "WheelHandler")]
LISTS = [f"{GET}BlendListBy{n}" for n in ("Bool", "Enum", "Int")]
TWO_WAY = "FAnimationNode_TwoWayBlend"
# Where a node's poses come from, what the others are laid over first.
FROM = ["Result", "Source", "Pose", "LinkToCachingNode", "LocalPose", "ComponentPose", "Base", "Additive", "A", "B", "BasePose", "BlendPose", "BlendPoses"]
# What a function is asked: of which nodes, and what of it.
#   begins   whether the node and each of those below it began anew
#   moves    how much is seen of the node and of each of those below it
#   shows    the pose it hands on, each bone on its parent; `body`: some where the body sees them
OWN = {
    "begins": {"FAnimNode_ApplyAdditive": 0, "FAnimNode_BlendListBase": LISTS, "FAnimNode_BlendSpacePlayer": SPACES, "FAnimNode_LayeredBoneBlend": 0, "FAnimNode_RotationOffsetBlendSpace": 0,
               "FAnimNode_SaveCachedPose": 0, "FAnimNode_SequencePlayer": 0, "FAnimNode_StateMachine": 0, "FAnimNode_Slot": 0, "FAnimNode_SkeletalControlBase": BENT + WORLD, TWO_WAY: 0},
    "moves": {"FAnimNode_ApplyAdditive": 0, "FAnimNode_BlendListBase": LISTS, "FAnimNode_BlendSpacePlayer": SPACES, "FAnimNode_ConvertComponentToLocalSpace": 0, "FAnimNode_LayeredBoneBlend": 0,
              "FAnimNode_Root": 0, "FAnimNode_RotationOffsetBlendSpace": 0, "FAnimNode_SaveCachedPose": 0, "FAnimNode_SequenceEvaluator": 0, "FAnimNode_SequencePlayer": 0,
              "FAnimNode_StateMachine": 0, "FAnimNode_Slot": 0, "FAnimNode_SkeletalControlBase": BENT + WORLD, TWO_WAY: 0},
    "shows": {"FAnimNode_ApplyAdditive": 0, "FAnimNode_BlendListBase": LISTS, "FAnimNode_BlendSpacePlayer": 0, "FAnimNode_ConvertComponentToLocalSpace": 0, "FAnimNode_LayeredBoneBlend": 0,
              "FAnimNode_RefPose": 0, "FAnimNode_RotationOffsetBlendSpace": 0, "FAnimNode_SaveCachedPose": 0, "FAnimNode_SequenceEvaluator": 0, "FAnimNode_StateMachine": 0,
              "FAnimNode_Slot": 0, TWO_WAY: 0},
    "body": {"FAnimNode_ConvertLocalToComponentSpace": 0, "FAnimNode_MeshSpaceRefPose": 0, "FAnimNode_SkeletalControlBase": [f"{GET}LookAt", f"{GET}CopyBone"], "FAnimNode_ModifyBone": 0},
    "bends": {"FAnimNode_ModifyBone": 0, "FAnimNode_LookAt": 0, "FAnimNode_CopyBone": 0},
    "picks": {k: 0 for k in LISTS},
}
METHOD = {"begins": "Initialize", "moves": "Update", "shows": "Evaluate", "body": "EvaluateComponentSpace", "bends": "EvaluateBoneTransforms", "picks": "GetActiveChildIndex"}
ASKED = {f"{node}::{METHOD[what]}": (what, kinds or [node]) for what, of in OWN.items() for node, kinds in of.items()}
CALCULATE = "FA2CSPose::CalculateComponentSpaceTransform"
# Functions that are no node's own, asked where a node of these kinds calls them; and which argument the pose is in.
FOR_NODES = {"FAnimationRuntime::GetPoseFromSequence": ("shows", SEQUENCES, 2), f"{WHO}::SequenceEvaluatePose": ("shows", SEQUENCES, 2), f"{WHO}::BlendRotationOffset": ("shows", [f"{GET}RotationOffsetBlendSpace"], 4),
             "FAnimationRuntime::BlendAdditivePose": ("shows", [f"{GET}ApplyAdditive"], 4), "FAnimationRuntime::BlendLocalPosesPerBoneWeights": ("shows", [f"{GET}LayeredBoneBlend"], 4),
             "FAnimationRuntime::BlendMeshPosesPerBoneWeights": ("shows", [f"{GET}LayeredBoneBlend"], 5), "FA2CSPose::ConvertToLocalPoses": ("shows", [f"{GET}ConvertComponentToLocalSpace"], 1),
             "FA2CSPose::AllocateLocalPoses": ("body", [f"{GET}ConvertLocalToComponentSpace"], 0), "FA2CSPose::LocalBlendCSBoneTransforms": ("body", BENT, 0),
             "FA2CSPose::SafeSetCSBoneTransforms": ("body", BENT, 0), "FA2CSPose::GetComponentSpaceTransform": ("bone", BENT, 1), CALCULATE: ("bone", BENT, 0)}
# A link begins, moves or shows the node it leads to. Most are built into the nodes, so which ones ARK went through is told with the question:
# a thousand for each step or pose, and the node. (`FPoseLinkBase::Update` is built in everywhere: nobody calls it.)
LINKS = {"FPoseLinkBase::Initialize": "begins", "FPoseLink::Evaluate": "shows", "FComponentSpacePoseLink::EvaluateComponentSpace": "body"}
MACHINE = f"{GET}StateMachine"
FIND, STATE = f"{MACHINE}::FindValidTransition", f"{MACHINE}::EvaluateState"
# These call themselves: only the outermost call is asked.
ONCE = (FIND, CALCULATE)
MASK, LEAD = "FAnimationRuntime::CreateMaskWeights", "FAnimGroupInstance::TestTickRecordForLeadership"
WHAT = {**{n: w for n, (w, _) in ASKED.items()}, **{n: w for n, (w, *_) in FOR_NODES.items()}, **LINKS, FIND: "finds", STATE: "shows", MASK: "masks", LEAD: "leads"}
POSES = ("shows", "body", "bends", "bone")


class Nodes(Graphs):
    def __init__(self, a):
        super().__init__(a)
        self.said, self.within = {}, False
        self.clear()
        by_place = {}
        for name in [*ASKED, *FOR_NODES, *LINKS, FIND, STATE, MASK]:
            by_place.setdefault(a.rva(name), []).append(name)
        for names_ in by_place.values():
            self.listen(names_)
        # Every other node's too, as one may be below one that is asked. Of its table's functions the first begins it, the third moves it on.
        self.known, self.heard_at = set(), {BASE + at for at in by_place}

    def listen(self, names_):
        a, name = self.a, names_[0]
        if self.movable(name):
            a.hear(name, lambda a: self.began(names_), lambda asked, number, word: self.ended(names_, asked, word))
            return
        # Of one whose first instructions cannot be moved only that it begins is known, which is enough for those.
        if any(WHAT[n] not in ("begins", "moves") for n in names_):
            raise KeyError(name)
        at = BASE + a.rva(name)
        a.uc.hook_add(unicorn.UC_HOOK_BLOCK, lambda *_: self.reaches(names_), begin=at, end=at)
        a.uc.ctl_flush_tb()

    def movable(self, name):
        """What `Ark.original` asks of a function's first instructions."""
        size, at = 0, BASE + self.a.rva(name)
        for op in capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64).disasm(self.a.read(at, 32), at):
            if "rip" in op.op_str or op.mnemonic[0] == "j" or op.mnemonic == "call":
                return False
            size += op.size
            if size >= 5:
                return True

    def reaches(self, names_, kind=None):
        """That a node begins or moves on, the first time in a step."""
        a = self.a
        for name in names_:
            what = WHAT.get(name, name)
            if name in LINKS:
                n = a.get(a.arg(0), "FPoseLinkBase", "LinkID")
                if n >= 0 and what == "begins":
                    self.linked.add(n)
                continue
            n = self.places.get(a.arg(0))
            if n is None or kind and self.nodes[n][0] != kind:
                continue
            if what == "begins":
                self.begun.add(n)
            elif what == "moves":
                self.moved.setdefault(n, a.f32(a.arg(1) + 8))

    def began(self, names_):
        a = self.a
        self.reaches(names_)
        name = names_[0]
        # ARK begins a call again when it first has to make a constant of its own: what ran below here then never ended, nor did
        # this one. Another at the same place did: it goes over into this one.
        at = a.uc.reg_read(X.UC_X86_REG_RSP)
        again = any(there == at and was == name for _, there, was in self.running)
        while self.running and (self.running[-1][1] < at or again and self.running[-1][1] == at):
            gone = self.running.pop()[2]
            if gone in ONCE:
                self.deep[gone] -= 1
        if name in ONCE:
            self.deep[name] += 1
        its = self.places.get(a.arg(0))
        # A pose is begun again when ARK first has to make a constant of its own.
        if name == f"{MACHINE}::Evaluate":
            self.shown.get(STATE, {}).pop(its, None)
        if name in ASKED or its is not None:
            self.running.append((its, at, name))
        else:
            self.running.append((self.running[-1][0] if self.running else None, at, name))
        return [a.arg(k) for k in range(6)]

    def ended(self, names_, asked, word):
        a = self.a
        node = self.running.pop()[0]
        if names_[0] in ONCE:
            self.deep[names_[0]] -= 1
        for name in names_:
            what = WHAT[name]
            n = node
            if name in LINKS:
                n = a.get(asked[0], "FPoseLinkBase", "LinkID")
                n = None if n < 0 else n
            elif name == FIND:
                if self.deep[name] or n in self.found:
                    continue
                to = a.u64(asked[3] + 8) if word & 0xFF else 0
                self.found[n] = [a.i32(asked[3]), a.i32(to + 8)] if to else [-1, -1]
                continue
            if what in ("begins", "moves") or n is None:
                continue
            kind = self.nodes[n][0]
            if name in ASKED and kind not in ASKED[name][1] or name in FOR_NODES and kind not in FOR_NODES[name][1]:
                continue
            if what == "picks":
                self.picked[n] = [word & 0xFFFFFFFF]
            elif what == "masks":
                rows, count = struct.unpack("<Qi", a.read(asked[1], 12))
                self.masks[n] = [v for k in range(count) for v in struct.unpack("<if", a.read(rows + 8 * k, 8))]
            elif not self.deep.get(name):
                self.keep(name, n, self.told_of(name, what, n, asked))

    def told_of(self, name, what, node, asked):
        a = self.a
        if what == "bends":
            rows, count = struct.unpack("<Qi", a.read(asked[4], 12))
            return summed(struct.unpack("<12f", a.read(rows + 16, 48))) if count else None
        if what == "bone":
            if name == CALCULATE:
                # The bone the node bends, not its parents: whoever is there already is not worked out again.
                bone = "SourceBone" if self.nodes[node][0].endswith("CopyBone") else "BoneToModify"
                if asked[1] != a.i32(self.nodes[node][1] + a.layouts.field(self.nodes[node][0], bone)[0] + 8):
                    return None
                return summed(struct.unpack("<12f", a.read(a.u64(asked[0]) + 48 * asked[1], 48)))
            return summed(struct.unpack("<12f", a.read(asked[1], 48)))
        if name in FOR_NODES:
            at = asked[FOR_NODES[name][2]]
        else:
            at = asked[2 if name == STATE else 1] + 8
        self.within = True
        pose = self.summed(at)
        self.within = False
        if what == "body":
            flags, count = struct.unpack("<Qi", a.read(at + 24, 12))
            pose.append(float(sum(1 for v in a.read(flags, count) if v)))
        return pose

    def keep(self, name, node, numbers):
        if numbers is not None:
            rows = self.shown.setdefault(name, {})
            # The first bone a node asks for is the one it bends; of a pose, what it is in the end.
            if name == STATE:
                rows.setdefault(node, []).append(numbers)
            elif WHAT[name] != "bone" or node not in rows:
                rows[node] = [numbers]

    # ---- the graph ------------------------------------------------------------------------------------------------------

    def graph(self, package):
        self.places, self.said = {}, {n: [] for n in WHAT}
        self.clear()
        self.masks, self.shown = {}, {}
        self.step, self.posed, self.through = 0, 0, {name: [] for name in LINKS}
        props = super().graph(package)
        self.places = {at: n for n, (_, at, _) in enumerate(self.nodes)}
        for kind in {k for k, _, _ in self.nodes} - self.known:
            self.known.add(kind)
            does = [self.a.u64(BASE + self.a.rva(f"{kind}::`vftable'") + 8 * k) for k in range(4)]
            for what, at in (("begins", does[0]), ("moves", does[2])):
                # What does nothing shares one place with all that does nothing: that is not asked. Others may share theirs with another kind.
                if at not in self.heard_at and does.count(at) == 1:
                    self.a.uc.hook_add(unicorn.UC_HOOK_BLOCK, lambda *_, what=what, kind=kind: self.reaches([what], kind), begin=at, end=at)
                    self.a.uc.ctl_flush_tb()
        link = lambda v: (v or {}).get("LinkID", -1)
        self.below = []
        for kind, _, p in self.nodes:
            below = []
            for name in FROM:
                if name in p:
                    below += [link(v) for v in p[name]] if isinstance(p[name], list) else [link(p[name])]
            if kind == MACHINE:
                states = props["BakedStateMachines"][p["StateMachineIndexInClass"]]["States"]
                below = [len(self.nodes) - 1 - s["StateRootNodeIndex"] if s["StateRootNodeIndex"] >= 0 else -1 for s in states]
            self.below.append(below)
        return props

    def clear(self):
        self.begun, self.moved, self.found, self.picked = set(), {}, {}, {}
        self.running, self.deep = [], dict.fromkeys(ONCE, 0)
        self.linked = set()

    def players(self, who):
        """After each step: what every node did in it."""
        out, a = super().players(who), self.a
        for name, what in WHAT.items():
            say = self.said[name]
            kinds = ASKED[name][1] if name in ASKED else None
            of = [n for n, (k, _, _) in enumerate(self.nodes) if not kinds or k in kinds]
            if name in LINKS:
                if what == "begins":
                    say += [1.0] * len(self.linked)
                    self.through[name] += [1000 * self.step + n for n in sorted(self.linked)]
            elif what == "begins":
                for n in of:
                    if n in self.begun:
                        say += [1.0, *(float(c in self.begun) for c in self.below[n])]
            elif what == "moves":
                for n in of:
                    if n in self.moved:
                        say += [self.moved[n], *(self.moved.get(c, 0.0) for c in self.below[n])]
            elif what == "picks":
                for n in of:
                    say += self.picked.get(n, [])
            elif what == "finds":
                # One that began in this step was not yet in the state it is asked in here.
                for n in sorted(self.found):
                    if n not in self.begun:
                        say += self.found[n]
            elif what == "leads":
                groups, count = struct.unpack("<Qi", a.read(who + a.layouts.field(WHO, "SyncGroups")[0], 12))
                say += [a.i32(groups + 24 * k + 16) for k in range(count) if a.i32(groups + 24 * k + 8)]
        self.clear()
        self.shown = {}
        self.step += 1
        return out

    def answers(self, package):
        """For each function: how much there is to say, and that in one number, or a pose's three (and how many bones are where the body sees them)."""
        said, *_ = self.ask(package)
        out = {}
        for name, what in WHAT.items():
            say = self.said[name]
            if what == "masks":
                say = [v for n in sorted(self.masks) for v in self.masks[n]]
            if say:
                out[name] = (len(say), self.through.get(name, []), [single(sum(p[k] * WEIGHTS[i] for i, p in enumerate(say))) for k in range(len(say[0]))] if what in POSES else [told(say)])
        return said, out

    def ask(self, package):
        # A pose is looked at after its step: what its nodes showed is taken before the next one.
        real = self.summed

        def after(pose):
            numbers = real(pose)
            if not self.within:
                self.pose_over()
            return numbers
        self.summed = after
        try:
            return super().ask(package)
        finally:
            self.summed = real

    def pose_over(self):
        for name, rows in self.shown.items():
            for n in sorted(rows):
                self.said[name] += rows[n]
            if name in LINKS:
                self.through[name] += [1000 * self.posed + n for n in sorted(rows)]
        self.shown = {}
        self.posed += 1


def chosen():
    """The graphs with most nodes of each kind."""
    from pose_questions import dumps_of
    every = names()
    many = {}
    for at in range(0, len(every), 100):
        for n, d in dumps_of(every[at:at + 100]).items():
            kinds = Counter(e["name"][len("AnimGraphNode_"):].rsplit("_", 1)[0] for e in d["exports"] if e["class"] == "StructProperty" and e["name"].startswith("AnimGraphNode_"))
            for k, count in kinds.items():
                many.setdefault(k, []).append((-count, n))
    return sorted({n for rows in many.values() for _, n in sorted(rows)[:3 * MOST]})


def share(job):
    from ark_image import Ark
    a = Ark()
    reached = {n: a.watch(n)[0] for n in WHAT}
    graphs, out = Nodes(a), []
    while True:
        with whole.NEXT.get_lock():
            at, whole.NEXT.value = whole.NEXT.value, whole.NEXT.value + 1
        if at >= len(job):
            return out, reached
        graphs.dumps = whole.dumps_for(job[at:at + 1])
        mark = a.mark()
        try:
            out.append((job[at], *graphs.answers(job[at]), ""))
        except Unanswered as e:
            out.append((job[at], [], {}, str(e)))
        a.release(mark)


@family("graph_nodes")
def graph_nodes(a, sheet):
    for name, what in WHAT.items():
        sheet.function(name, "size seed... links..." if name in LINKS else "size seed...", {"shows": "turns places sizes", "bends": "turns places sizes", "bone": "turns places sizes", "body": "turns places sizes there"}.get(what, "all"))
    if not FILES.exists():
        raise SystemExit("bash tools/pose-files.sh fetches the animations first")
    whole.NEXT.value = 0
    rows = {n: [] for n in WHAT}
    with ProcessPoolExecutor(os.cpu_count(), multiprocessing.get_context("fork")) as pool:
        for answers, reached in pool.map(share, [chosen()] * os.cpu_count()):
            for function, blocks in reached.items():
                sheet.heads[function][2][0].update(blocks)
            for package, said, out, why in answers:
                if why:
                    sheet.missed.append(f"%! {package}\t{why}")
                for name, (size, through, numbers) in out.items():
                    rows[name].append((-size, package, [said[1], *through], numbers))
    for name, its in rows.items():
        for size, package, asked, numbers in sorted(its)[:MOST]:
            sheet.add(name, package, [float(-size), *asked], numbers)
        # Its first block is run elsewhere while somebody listens.
        if its and sheet.heads[name][2]:
            sheet.heads[name][2][0].add(a.rva(name))
    sheet.lines.sort()
