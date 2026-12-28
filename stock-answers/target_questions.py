"""Whom a creature wants to attack: how much ARK's own function says a wild creature wants each of a set of targets."""
import math

from ark_image import Unanswered
from ground import Ground
from place_questions import CONTROLLER, SURVIVOR, SURVIVOR_PACKAGE, Body, brain_of
from questions import family
from world import DINO

WALKING, SWIMMING, FLYING = 1, 4, 5
DESIRE = "APrimalDinoAIController::GetTargetingDesire"
DINOS = "/Game/PrimalEarth/Dinos/"
# A player's team is their own number, all above fifty thousand.
PLAYER_TEAM = 1000001
# One target of each kind a creature tells apart: a player, one who logged out and lies there, prey, plant eaters, hunters, a flyer, and its own kind.
TARGETS = [("Player", 600.0), ("Player", 3000.0), ("Player", 20000.0), ("Away", 600.0), ("Dodo", 600.0), ("Dodo", 3000.0), ("Trike", 600.0), ("Raptor", 600.0),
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


@family("targets", DESIRE)
def targets(w, rows):
    """How much a wild creature at rest, angry at nobody, wants each target standing in front of it. Under nought is
    never. `teams_allow` is what ARK's own `CanTeamTarget` says of the two teams."""
    a = w.ark
    rows.head(DESIRE, ["target", "hunter_team", "target_team", "teams_allow", "distance", "desirability", "player_multiplier", *REACH, *(f"hunter.{m}" for m in HUNTER_MARKS),
                       *(f"brain.{m}" for m in BRAIN_MARKS), *(f"target.{m}" for m in TARGET_MARKS)], ["desire"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, 0.0, 0.0, 0.0))

    def stands(body, x):
        mode = FLYING if body.kind == DINO and a.get(body.who, DINO, "bIsFlyerDino") else WALKING
        a.set(body.moves, body.moves_kind, "MovementMode", mode)
        body.put(x, 0.0, body.half + 2.15)

    def one(package):
        hunter = Body(w, ground, DINO, package)
        if a.get(hunter.who, DINO, "bIsWaterDino"):
            raise Unanswered("a swimmer: no water is laid yet")
        brain = brain_of(hunter, package)
        team = wild_team(w, hunter.who)
        stands(hunter, 0.0)
        mark = a.mark()
        for name, away in TARGETS:
            player = name in ("Player", "Away")
            kind, what = (SURVIVOR, SURVIVOR_PACKAGE) if player else (DINO, package if name == "itself" else f"{DINOS}{name}/{name}_Character_BP")
            target = Body(w, ground, kind, what)
            if player:
                its_team = PLAYER_TEAM
                a.set(target.who, SURVIVOR, "TargetingTeam", its_team)
                if name == "Player":
                    a.set(target.who, SURVIVOR, "Controller", w.made("AShooterPlayerController", {}))
            else:
                brain_of(target, what)
                its_team = wild_team(w, target.who)
            stands(target, away)
            allow = a.call("UPrimalGameData::CanTeamTarget", w.data, team, its_team, its_team, hunter.who, target.who, returns="bool")
            marks = [a.get(hunter.who, DINO, m) for m in HUNTER_MARKS] + [a.get(brain, CONTROLLER, m) for m in BRAIN_MARKS]
            marks += [0 if player else a.get(target.who, DINO, m) for m in TARGET_MARKS]
            asked = [float(team), float(its_team), float(allow), math.dist(hunter.at(), target.at()), a.get(target.who, kind, "LoggedOutTargetingDesirability" if name == "Away" else "BaseTargetingDesirability"),
                     a.get(hunter.who, DINO, "AttackPlayerDesirabilityMultiplier"),
                     *(a.get(brain, CONTROLLER, f) for f in REACH), *map(float, marks)]
            rows.add(DESIRE, package, [name, *asked], [a.call(DESIRE, brain, target.who, returns="float")])
            a.release(mark)

    rows.each(w.creatures(), one)
