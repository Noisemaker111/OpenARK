"""Which attack a creature uses: what ARK's own chooser says of every attack in every creature's Blueprint."""
import struct

from ark_image import Unanswered
from cooked import class_package
from ground import Ground
from nearby import Nearby
from place_questions import SURVIVOR, Body, brain_of
from questions import family
from target_questions import PLAYER_TEAM, cast, wild_team
from world import DINO

CHOOSE = "APrimalDinoCharacter::GetWiegthedAttack"
ATTACK = "FDinoAttackInfo"
STATE = "UPrimalAIState"
NONE = 255
# What the chooser answers of one attack at a time: its numbers, and the marks that rule it out.
NUMBERS = ["AttackWeight", "AttackRange", "MinAttackRange", "AttackInterval", "DotProductCheckMin", "DotProductCheckMax"]
MARKS = ["bSkipAI", "bSkipTamed", "bSkipUntamed", "bOnlyOnWildDinos", "bOnlyUseWithPlayers", "bOnlyUseWithPlayersOrRiders", "bSkipOnFlyers", "bPreventOnFemale", "bPreventOnMale",
         "bRequiresWalking", "bRequiresSwimming", "bPreventWhenSwimming", "bAttackStopsMovement", "bAttackStopsMovementAllowFalling", "bHighQualityAttack", "bTamedAISpecialAttack",
         "bAIForceAttackDotProductCheck", "bUseBlueprintCanAttack"]
# Whom it stands before, how much of the attack's range is between them, and what else differs from a wild creature on
# its feet, facing its target, that has not used the attack yet.
SCENES = [
    ("Player", 0.5, {}), ("Player", 0.0, {}), ("Player", 0.98, {}), ("Player", 1.02, {}), ("Player", 1.3, {}), ("Player", 0.5, {"since": 0.5}), ("Player", 0.5, {"since": 1.5}),
    ("Player", 0.5, {"behind": 1}), ("Player", 0.5, {"mode": "Falling"}), ("Player", 0.5, {"mode": "Swimming"}), ("Player", 0.5, {"mode": "Flying"}), ("Player", 0.5, {"other_sex": 1}),
    ("Asleep", 0.5, {}), ("Dodo", 0.5, {}), ("Dodo", 0.5, {"target_tamed": 1}), ("Ptero", 0.5, {}),
    ("Player", 0.5, {"tamed": 1}), ("Dodo", 0.5, {"tamed": 1}), ("Dodo", 0.5, {"tamed": 1, "since": 0.5})]
# A high-quality attack with this is not used on a wild creature.
SPARES_WILD = "bHighQualityAttackOnlyPlayerOrTamed"
NOW = 1000.0


def attacks_of(w, hunter, package):
    """Where each attack of a creature lies, with the state that runs it made, as `PostInitializeComponents` makes them."""
    a = w.ark
    at, count, _ = struct.unpack("<Qii", a.read(hunter.who + a.layouts.field(DINO, "AttackInfos")[0], 16))
    size = a.layouts.size(ATTACK)
    listed = w.cooked.defaults(package).get(("AttackInfos", 0), {"value": []})["value"]
    out = []
    for k in range(count):
        attack = at + size * k
        state = class_package(listed[k].get("AttackStateTypeClass") or "")
        if state:
            made = w.thing(STATE, state)
            a.set(made, STATE, "Pawn", hunter.who)
            a.set(made, STATE, "Outer", hunter.who)
            a.set(attack, ATTACK, "AttackStateType", made)
        a.set(attack, ATTACK, "LastAttackTime", 0.0)
        out.append(attack)
    return out


@family("attacks", CHOOSE)
def attacks(w, rows):
    """Whether a creature may use one of its attacks now, asked of each attack with `bSkipAI` on all its others, so
    a script still gets the number the attack has. `distance` is to
    the nearest of the target and `offset` what the target's own size takes off it. `since` is how long ago it last used
    the attack, -1 for never."""
    a = w.ark
    rows.head(CHOOSE, ["attack", "target", *NUMBERS, *MARKS, "has_state", "distance", "offset", "ahead", "since", "mode", "tamed", "female", "target_tamed", "target_flies", SPARES_WILD], ["used"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, -50000.0, 0.0, 0.0))
    nearby = Nearby(w)
    others, as_they_were = cast(w, ground, nearby, [who for who, *_ in SCENES])
    interface = a.call("UTargetableInterface::StaticClass")

    def one(package):
        as_they_were()
        nearby.clear()
        hunter = Body(w, ground, DINO, package)
        brain_of(hunter, package)
        team = wild_team(w, hunter.who)
        hunter.put(0.0, 0.0, 0.0)
        flies, female = (a.get(hunter.who, DINO, f) for f in ("bIsFlyerDino", "bIsFemale"))
        its = attacks_of(w, hunter, package)
        skipped = [a.get(attack, ATTACK, "bSkipAI") for attack in its]
        a.set(hunter.who, DINO, "CurrentAttackIndex", NONE)
        mark = a.mark()

        def one_attack(k, attack):
            a.set(attack, ATTACK, "bSkipAI", skipped[k])
            numbers, marks = ([a.get(attack, ATTACK, f) for f in fields] for fields in (NUMBERS, MARKS))
            spares_wild = a.get(attack, ATTACK, SPARES_WILD)
            has_state = int(a.get(attack, ATTACK, "AttackStateType") != 0)
            reach, interval = numbers[1], numbers[3]
            for other, its_own in zip(its, skipped):
                a.set(other, ATTACK, "bSkipAI", its_own if other == attack else 1)
                a.set(other, ATTACK, "LastAttackTime", 0.0)
            # One no creature ever chooses by itself is asked about once.
            for who, part, more in SCENES if has_state and numbers[0] > 0 and not marks[0] else SCENES[:1]:
                target = others[who]
                flyer, theirs = who == "Ptero", more.get("target_tamed", 0)
                target.moves_by("Flying" if flyer else "Walking")
                if theirs:
                    a.set(target.who, DINO, "TargetingTeam", PLAYER_TEAM)
                mode = more.get("mode", "Flying" if flies else "Walking")
                hunter.moves_by(mode)
                a.set(hunter.who, DINO, "TargetingTeam", PLAYER_TEAM if more.get("tamed") else team)
                sex = female ^ more.get("other_sex", 0)
                a.set(hunter.who, DINO, "bIsFemale", sex)
                since = more["since"] * interval if "since" in more else -1.0
                a.set(attack, ATTACK, "LastAttackTime", NOW - since if since >= 0 else 0.0)
                face = a.call("UObjectBaseUtility::GetInterfaceAddress", target.who, interface)
                offset = a.call(a.u64(a.u64(face) + 0x90), face, returns="float")
                distance = offset + part * reach
                ahead = -1.0 if more.get("behind") else 1.0
                target.put(ahead * distance, 0.0, 0.0)
                a.rolls[:] = [0]
                got = a.call(CHOOSE, hunter.who, distance, offset, target.who) & 0xFF
                if got not in (k, NONE):
                    raise Unanswered(f"attack {got} when only {k} may be used")
                rows.add(CHOOSE, package, [k, who, *numbers, *marks, has_state, distance, offset, ahead, since, mode, more.get("tamed", 0), sex, theirs, int(flyer), spares_wild], [float(got == k)])
                a.release(mark)

        for k, attack in enumerate(its):
            rows.part(f"attack {k}", lambda: one_attack(k, attack))
            a.release(mark)

    rows.each(w.creatures(), one)
