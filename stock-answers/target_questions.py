"""Whom a creature wants to attack: how much ARK's own function says a wild creature wants each of a set of targets."""
import math
from itertools import product

from ark_image import Unanswered
from ground import Ground
from nearby import Nearby
from place_questions import CONTROLLER, SURVIVOR, SURVIVOR_PACKAGE, Body, brain_of
from questions import family
from world import DINO

DESIRE = "APrimalDinoAIController::GetTargetingDesire"
DINOS = "/Game/PrimalEarth/Dinos/"
# A player's team is their own number, all above fifty thousand.
PLAYER_TEAM = 1000001
# One target of each kind a creature tells apart: a player, one who logged out and sleeps there, prey, plant eaters, hunters, a flyer, and its own kind.
TARGETS = [("Player", 600.0), ("Player", 3000.0), ("Player", 20000.0), ("Asleep", 600.0), ("Dodo", 600.0), ("Dodo", 3000.0), ("Trike", 600.0), ("Raptor", 600.0),
           ("Troodon", 600.0), ("Rex", 600.0), ("Turtle", 600.0), ("Ptero", 600.0), ("itself", 600.0)]
HUNTER_MARKS = ["bIsCarnivore", "bIgnoreTargetingCarnivores", "bTargetingIgnoreWildDinos", "bIgnoreTargetingLiveUnriddenDinos", "bIsWaterDino", "bIsFlyerDino", "bIsBossDino"]
BRAIN_MARKS = ["bForceOnlyTargetingPlayerOrTamed", "bForceOnlyTargetingPlayers", "bIgnoreWaterOrAmphibiousTargets"]
TARGET_MARKS = ["bIsCarnivore", "bTargetingIgnoredByWildDinos", "bIsWaterDino", "bIsFlyerDino", "bIsBossDino"]
REACH = ["NaturalTargetingRange", "TargetingDistanceReductionFactorLinear", "TargetingDistanceReductionFactorExponent", "BeyondTargetingRangeAggroAddition", "AggroFactorDesirabilityMultiplier"]


def wild_team(w, who):
    """The team a wild creature is in: looked up by its name, as `GetUntamedTargetingTeam` does."""
    a = w.ark
    if a.u64(who + a.layouts.field(DINO, "TargetingTeamNameOverride")[0]):
        a.set(who, DINO, "TargetingTeam", a.call("APrimalDinoCharacter::GetUntamedTargetingTeam", who, returns="i32"))
    # Without a name it stays in its class's own team, which the cooked values gave it.
    return a.get(who, DINO, "TargetingTeam")


def cast(w, ground, nearby, names):
    """The bodies every creature is asked about: made once, and put back as they were before each creature."""
    a, start, out = w.ark, w.ark.top, {}
    for name in dict.fromkeys(names):
        player = name in STANCES
        kind, what = (SURVIVOR, SURVIVOR_PACKAGE) if player else (DINO, f"{DINOS}{name}/{name}_Character_BP")
        body = Body(w, ground, kind, what)
        body.name, body.package = name, what
        if player:
            survivor(w, body, name)
        else:
            brain_of(body, what)
            wild_team(w, body.who)
        nearby.add(body, what)
        out[name] = body
    return out, a.keep(start)


# How angry it is at the target, and whether its anger counts by itself, as in a creature a mission made
# (`AMissionType` sets `bUseImprovedAggroFalloffBehavior`): without that it only adds to how far the target is.
MOODS = [(0.4, 0), (3.0, 0), (0.4, 1), (3.0, 1)]
FOES = [("Player", 600.0), ("Player", 2999.0), ("Player", 20000.0), ("Dodo", 600.0), ("Trike", 3000.0), ("Raptor", 150.0), ("Turtle", 600.0)]


@family("targets", DESIRE)
def targets(w, rows):
    """How much a wild creature at rest, angry at nobody, wants each target standing in front of it. Under nought is
    never. `teams_allow` is what ARK's own `CanTeamTarget` says of the two teams."""
    wanted(w, rows, TARGETS, [])


@family("angry_targets", DESIRE)
def angry_targets(w, rows):
    """The same of a creature someone has hurt: `anger` is what ARK's own `GetAggroDesirability` says of its target."""
    wanted(w, rows, FOES, MOODS)


def wanted(w, rows, places, moods):
    a = w.ark
    rows.head(DESIRE, ["target", "hunter_team", "target_team", "teams_allow", "distance", "desirability", "player_multiplier", *REACH, *(f"hunter.{m}" for m in HUNTER_MARKS),
                       *(f"brain.{m}" for m in BRAIN_MARKS), *(f"target.{m}" for m in TARGET_MARKS),
                       *(["anger", "bUseImprovedAggroFalloffBehavior"] if moods else [])], ["desire"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, 0.0, 0.0, 0.0))
    nearby = Nearby(w)
    others, as_they_were = cast(w, ground, nearby, [name for name, _ in places if name != "itself"])

    def stands(body, x):
        body.moves_by("Flying" if body.kind == DINO and a.get(body.who, DINO, "bIsFlyerDino") else "Walking")
        body.put(x, 0.0, body.half + 2.15)

    def one(package):
        as_they_were()
        start = a.top
        hunter = Body(w, ground, DINO, package)
        if a.get(hunter.who, DINO, "bIsWaterDino"):
            raise Unanswered("a swimmer: no water is laid yet")
        brain = brain_of(hunter, package)
        team = wild_team(w, hunter.who)
        stands(hunter, 0.0)
        nearby.clear()
        nearby.add(hunter, package)
        fresh = a.between_questions(start, as_they_were)
        for (name, away), (anger, weighs) in product(places, moods or [(0.0, 0)]):
            fresh()
            if name == "itself":
                target = Body(w, ground, DINO, package)
                target.package = package
                brain_of(target, package)
                wild_team(w, target.who)
            else:
                target = others[name]
            player, kind = target.kind == SURVIVOR, target.kind
            its_team = a.get(target.who, kind, "TargetingTeam")
            stands(target, away)
            nearby.add(target, target.package)
            allow = a.call("UPrimalGameData::CanTeamTarget", w.data, team, its_team, its_team, hunter.who, target.who, returns="bool")
            marks = [a.get(hunter.who, DINO, m) for m in HUNTER_MARKS] + [a.get(brain, CONTROLLER, m) for m in BRAIN_MARKS]
            marks += [0 if player else a.get(target.who, DINO, m) for m in TARGET_MARKS]
            asked = [float(team), float(its_team), float(allow), math.dist(hunter.at(), target.at()), a.get(target.who, kind, "LoggedOutTargetingDesirability" if name == "Asleep" else "BaseTargetingDesirability"),
                     a.get(hunter.who, DINO, "AttackPlayerDesirabilityMultiplier"),
                     *(a.get(brain, CONTROLLER, f) for f in REACH), *map(float, marks)]
            if moods:
                a.set(brain, CONTROLLER, "bUseImprovedAggroFalloffBehavior", weighs)
                a.call("APrimalDinoAIController::AddToAggro", brain, target.who, anger, 0, 0, 0, 0)
                asked += [a.call("APrimalDinoAIController::GetAggroDesirability", brain, target.who, returns="float"), float(weighs)]
            rows.add(DESIRE, package, [name, *asked], [a.call(DESIRE, brain, target.who, returns="float")])
            nearby.bodies.pop()

    rows.each(w.creatures(), one)


FIND = "APrimalDinoAIController::FindTarget"
# Who stands around, each as (who, how far in parts of the creature's own range, which way, how much higher in units).
# On the diagonal a body can be in the box ARK looks in and still be outside the range.
AHEAD, ASLANT = (1.0, 0.0), (0.7071, 0.7071)
SCENES = [
    [("Player", 0.5, AHEAD, 0)], [("Player", 0.95, AHEAD, 0)], [("Player", 1.1, AHEAD, 0)], [("Player", 1.2, ASLANT, 0)],
    [("Crouched", 0.7, AHEAD, 0)], [("Crouched", 0.9, AHEAD, 0)], [("Prone", 0.5, AHEAD, 0)], [("Prone", 0.7, AHEAD, 0)],
    [("Asleep", 0.5, AHEAD, 0)], [("Asleep", 0.7, AHEAD, 0)], [("Asleep", 0.02, AHEAD, 0)],
    [("Player", 0.5, AHEAD, 700)], [("Player", 0.5, AHEAD, -700)], [("Player", 0.5, AHEAD, 2500)],
    [("Dodo", 0.2, AHEAD, 0)], [("Dodo", 0.4, AHEAD, 0)], [("Dodo", 0.9, AHEAD, 0)], [("Raptor", 0.2, AHEAD, 0)], [("Trike", 0.2, AHEAD, 0)],
    [("Player", 0.8, AHEAD, 0), ("Dodo", 0.2, ASLANT, 0)], [("Dodo", 0.1, AHEAD, 0), ("Trike", 0.2, ASLANT, 0)],
    [("Asleep", 0.4, AHEAD, 0), ("Player", 0.6, ASLANT, 0)], []]
GATES = ["NaturalTargetingRange", "RangeTargetWildDinosMultiplier", "WildAboveDeltaZTargetingRange", "WildBelowDeltaZTargetingRange", "bUseOverlapTargetCheck", "bUseOverlapTargetCheckTraces",
         "bOnlyOverlapTargetCorpsesUnlessHasTarget", "bNotAllowedToFindTargets", "bForceOnlyTargetingPlayers", "bForceOnlyTargetingPlayerOrTamed", "bForceTargetingAllStructures"]


@family("find_target", FIND)
def find_target(w, rows):
    """Which of those around it a wild creature at rest goes for: 0 nobody, 1 the first, 2 the second. `desire` is what
    `GetTargetingDesire` says of each, so that only the choosing is asked here."""
    a = w.ark
    one_of = lambda n: [f"{n}.who", *(f"{n}.{c}" for c in "xyz"), f"{n}.desire"]
    rows.head(FIND, [*GATES, "bIsBigDino", "bIsFlyerDino", *one_of("first"), *one_of("second")], ["chosen"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, -50000.0, 0.0, 0.0))
    nearby = Nearby(w)
    others, as_they_were = cast(w, ground, nearby, [name for scene in SCENES for name, *_ in scene])

    def one(package):
        as_they_were()
        start = a.top
        hunter = Body(w, ground, DINO, package)
        if a.get(hunter.who, DINO, "bIsWaterDino"):
            raise Unanswered("a swimmer: no water is laid yet")
        brain = brain_of(hunter, package)
        wild_team(w, hunter.who)
        hunter.moves_by("Flying" if a.get(hunter.who, DINO, "bIsFlyerDino") else "Walking")
        hunter.put(0.0, 0.0, 0.0)
        far = a.get(brain, CONTROLLER, "NaturalTargetingRange")
        gates = [float(a.get(brain, CONTROLLER, g)) for g in GATES] + [float(a.get(hunter.who, DINO, g)) for g in ("bIsBigDino", "bIsFlyerDino")]
        fresh = a.between_questions(start, as_they_were)
        for scene in SCENES:
            fresh()
            nearby.clear()
            nearby.add(hunter, package)
            asked, around = [*gates], []
            for name, part, (x, y), up in scene:
                body = others[name]
                body.moves_by("Flying" if name == "Ptero" else "Walking")
                body.put(far * part * x, far * part * y, float(up))
                nearby.add(body, body.package)
                around.append(body)
                asked += [name, *body.at(), a.call(DESIRE, brain, body.who, returns="float")]
            asked += ["nobody", 0.0, 0.0, 0.0, -1.0] * (2 - len(scene))
            found = a.call(FIND, brain, 1)
            rows.add(FIND, package, asked, [float(1 + [b.who for b in around].index(found) if found else 0)])

    rows.each(w.creatures(), one)


# A survivor's stance: the flags of it, and whether their player is there.
STANCES = {"Player": {}, "Crouched": {"bIsCrouched": 1}, "Prone": {"bIsProne": 1}, "Asleep": {"bIsSleeping": 1}}


def survivor(w, body, stance):
    """A survivor with an empty inventory: their own player's, or logged out and asleep."""
    a = w.ark
    a.set(body.who, SURVIVOR, "TargetingTeam", PLAYER_TEAM)
    for flag, on in STANCES[stance].items():
        a.set(body.who, SURVIVOR, flag, on)
    if stance != "Asleep":
        a.set(body.who, SURVIVOR, "Controller", w.made("AShooterPlayerController", {}))
    a.set(body.who, SURVIVOR, "MyInventoryComponent", w.made("UPrimalInventoryComponent", {}))
