"""Whether a creature has its target in reach of the attack it settled on, and whether one in the air may set down here:
what the behaviour trees of nearly every creature ask on each look."""
import struct

from attack_questions import ATTACK
from buff_questions import DODO, buffs_listed
from cooked import class_package
from ground import Ground
from nearby import Nearby
from place_questions import CONTROLLER, Body, brain_of
from questions import Scripts, family
from target_questions import DINOS, cast
from world import DINO

REACHES = "APrimalDinoAIController::IsWithinAttackRangeAndCalculateBestAttack"
LANDS = "APrimalDinoAIController::CanLand"
ASKED = ["attack", "target", "x", "y", "z", "half_height", "radius"]
TOLD = ["within", "near_x", "near_y", "near_z"]
# How much of the way it may start from lies between them, and how many of the target's half heights it is over the creature.
PLACES = [(0.0, 0.0), (0.5, 0.0), (0.98, 0.0), (1.02, 0.0), (0.9, 0.6), (0.9, -1.5), (0.5, 4.0), (1.5, 0.0)]
# Which way the target lies, across the ground.
WAY = (0.8, 0.6)
# Who comes at every creature, with its first attack.
HUNTER = f"{DINOS}Raptor/Raptor_Character_BP"


class Reach:
    """Asks how a creature with one attack settled on has a target in reach."""

    def __init__(self, w, rows):
        self.w, self.a, self.rows = w, w.ark, rows
        rows.head(REACHES, ASKED, TOLD)
        self.flag = self.a.alloc(16, note="whether it looks anew")
        self.interface = self.a.call("UTargetableInterface::StaticClass")

    def attacks(self, hunter):
        a = self.a
        at, count, _ = struct.unpack("<Qii", a.read(hunter.who + a.layouts.field(DINO, "AttackInfos")[0], 16))
        return [at + a.layouts.size(ATTACK) * k for k in range(count)]

    def ask(self, subject, read, name, hunter, mind, k, target, part, over):
        a, attack = self.a, self.attacks(hunter)[k]
        face = a.call("UObjectBaseUtility::GetInterfaceAddress", target.who, self.interface)
        offset = a.call(a.u64(a.u64(face) + 0x90), face, returns="float")
        starts = a.get(attack, ATTACK, "ActivateAttackRange") or a.get(attack, ATTACK, "AttackRange") + a.get(hunter.who, DINO, "DefaultActivateAttackRangeOffset")
        away = target.radius + offset + part * starts
        at = struct.unpack("<3f", struct.pack("<3f", WAY[0] * away, WAY[1] * away, over * target.half))
        hunter.put(0.0, 0.0, 0.0)
        target.put(*at)
        a.set(hunter.who, DINO, "CurrentAttackIndex", k)
        with self.rows.reading(REACHES, subject, read.who, read.kind):
            within = a.call(REACHES, mind, target.who, self.flag) & 0xFF
        near = struct.unpack("<3f", a.read(mind + a.layouts.field(CONTROLLER, "LastCheckAttackRangeClosestPoint")[0], 12))
        self.rows.add(REACHES, subject, [k, name, *at, target.half, target.radius], [float(within), *near])


@family("in_reach", REACHES)
def in_reach(w, rows):
    """Each attack of every creature, settled on, with a survivor about as far off as it starts from. What the size of the
    one it goes for does is asked by `reached`."""
    ground, nearby = Ground(w), Nearby(w)
    reach = Reach(w, rows)
    others, as_they_were = cast(w, ground, nearby, ["Player"])

    def one(package):
        as_they_were()
        start = w.ark.top
        hunter = Body(w, ground, DINO, package)
        mind = brain_of(hunter, package)
        fresh = w.ark.between_questions(start, as_they_were)

        def one_attack(k):
            for name, target in others.items():
                for part, over in PLACES[:5]:
                    fresh()
                    reach.ask(package, hunter, name, hunter, mind, k, target, part, over)
        listed = w.cooked.defaults(package).get(("AttackInfos", 0), {"value": []})["value"]
        for k, attack in enumerate(reach.attacks(hunter)):
            # One no creature settles on by itself is never measured.
            if w.ark.get(attack, ATTACK, "bSkipAI") or not class_package(listed[k].get("AttackStateTypeClass") or "") or min(w.ark.get(attack, ATTACK, f) for f in ("AttackWeight", "AttackRange")) < 0:
                continue
            rows.part(f"attack {k}", lambda: one_attack(k))
    rows.each(w.creatures(), one)


@family("reached", REACHES)
def reached(w, rows):
    """Every creature as the one a Raptor goes for: how big it is to whoever comes at it."""
    ground = Ground(w)
    reach = Reach(w, rows)
    hunter = Body(w, ground, DINO, HUNTER)
    mind = brain_of(hunter, HUNTER)

    def one(package):
        start = w.ark.top
        target = Body(w, ground, DINO, package)
        fresh = w.ark.between_questions(start)
        for part, over in PLACES:
            fresh()
            reach.ask(package, target, "by_Raptor", hunter, mind, 0, target, part, over)
    rows.each(w.creatures(), one)


# How high its middle is, as a share of how far down it looks for the ground.
HEIGHTS = [0.3, 0.98, 1.02, 2.0]


@family("lands", LANDS)
def lands(w, rows):
    """Whether one that flies may set down where it is, over level dry ground. What its script says is given to both sides."""
    a = w.ark
    rows.head(LANDS, ["over", "half_height", "script_can"], ["may"])
    ground = Ground(w)
    asks = f"{DINO}::BPCanLand"
    scripts = Scripts(a, [asks])

    def one(package):
        body = Body(w, ground, DINO, package)
        mind = brain_of(body, package)
        if not a.get(body.who, DINO, "bIsFlyerDino"):
            return
        body.moves_by("Flying")
        down = body.half * 2.5 + a.get(mind, CONTROLLER, "AIFlightMaxLandingZDistance")
        fresh = a.between_questions(a.top)
        for share in HEIGHTS:
            fresh()
            ground.lay((0.0, 0.0, 0.0, 0.0, 0.0))
            body.put(0.0, 0.0, share * down)
            scripts.fresh()
            with rows.reading(LANDS, package, body.who, DINO), rows.reading(LANDS, package, mind, CONTROLLER):
                may = a.call(LANDS, mind) & 0xFF
            rows.add(LANDS, package, [body.at()[2], body.half, scripts.yes(asks)], [float(may)])
    rows.each(w.creatures(), one)


KEPT_DOWN = "APrimalDinoCharacter::HasBuffPreventingFlight"
BUFF = "APrimalBuff"


@family("kept_down", KEPT_DOWN)
def kept_down(w, rows):
    """Whether a creature that wears a buff, still going or already over, may not take off. The buff's own script is run."""
    a = w.ark
    rows.head(KEPT_DOWN, ["over"], ["kept"])
    natives = dict(buffs_listed())
    wearer, *_ = w.standing(DINO, DODO)

    def one(package):
        start = a.top
        kind = natives[package]
        buff = w.thing(kind, package)
        for field in ("Instigator", "Owner"):
            a.set(buff, kind, field, wearer)
        worn = a.alloc(8, note="the buffs it wears")
        a.write(worn, struct.pack("<Q", buff))
        a.write(wearer + a.layouts.field(DINO, "Buffs")[0], struct.pack("<Qii", worn, 1, 1))
        fresh = a.between_questions(start)
        for over in (0, 1):
            fresh()
            a.set(buff, kind, "bDeactivated", over)
            with rows.reading(KEPT_DOWN, package, buff, kind, marks=("bUseBPPreventFlight",)):
                kept = a.call(KEPT_DOWN, wearer) & 0xFF
            rows.add(KEPT_DOWN, package, [over], [float(kept)])
    rows.each(list(natives), one)
