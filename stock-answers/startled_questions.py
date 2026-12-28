"""What a creature does as it notices something, and whether it goes to sleep once nobody is near."""
from ark_image import Unanswered
from content_questions import name_number
from ground import Ground
from nearby import Nearby
from place_questions import CONTROLLER, SURVIVOR, SURVIVOR_PACKAGE, Body, brain_of
from questions import family
from target_questions import PLAYER_TEAM, wild_team
from world import DINO

NOTICES, SLEEPS = "APrimalDinoAIController::AddToAggro", f"{DINO}::Stasis"
# Whether it is on the left, whether the creature flies, which of a list is drawn, how much of its wait since the last time is over, and
# whether it noticed for itself or a neighbour told it.
MOMENTS = [(0, 0, 0, 9.0, 1), (1, 0, 0, 9.0, 1), (0, 1, 0, 9.0, 1), (1, 0, 1, 9.0, 1), (0, 0, 0, 0.9, 1), (0, 0, 0, 1.1, 1), (0, 0, 0, 9.0, 0)]


@family("startled", NOTICES)
def startled(w, rows):
    """The animation a wild creature at rest plays as it gets angry at a survivor 1000 off."""
    a = w.ark
    rows.head(NOTICES, ["on_left", "flying", "last_of_list", "since", "for_itself"], ["plays"])
    ground = Ground(w)
    Nearby(w)
    foe = Body(w, ground, SURVIVOR, SURVIVOR_PACKAGE)
    a.set(foe.who, SURVIVOR, "TargetingTeam", PLAYER_TEAM)
    played, draw = [], [0]
    a.answer("APrimalCharacter::PlayAnimEx", lambda a: played.append(a.arg(1)))
    a.answer("UVictoryCore::RandInt", lambda a: (a.arg(0) - 1) * draw[0])
    # Whom it then goes for is asked by `find_target`.
    a.answer("APrimalDinoAIController::SetTarget", lambda a: None)
    a.answer("AAIController::AbortMove", lambda a: None)
    now = a.get(w.world, "UWorld", "TimeSeconds")

    def one(package):
        start = a.top
        body = Body(w, ground, DINO, package)
        mind = brain_of(body, package)
        wild_team(w, body.who)
        body.put(0.0, 0.0, 0.0)
        wait = a.get(body.who, DINO, "StartledAnimationCooldown")
        names = {at: reference for reference, at in a.assets.items()}
        fresh = a.between_questions(start)
        for left, flying, last, part, itself in MOMENTS:
            fresh()
            played.clear()
            draw[0] = last
            body.moves_by("Flying" if flying else "Walking")
            foe.put(600.0, -800.0 if left else 800.0, 0.0)
            since = part * wait
            a.set(body.who, DINO, "LastStartledTime", now - since)
            with rows.reading(NOTICES, package, body.who, DINO), rows.reading(NOTICES, package, mind, CONTROLLER, marks=("bAlwaysStartledWhenAggroedByNeighbor",)):
                a.call(NOTICES, mind, foe.who, 1.0, itself, 0, 0, 1)
            if len(played) > 1:
                raise Unanswered("more than one animation")
            shown = name_number(names[played[0]].split(" ")[-1].split(".")[0]) if played and played[0] else 0.0
            rows.add(NOTICES, package, [left, flying, last, since, itself], [shown])
    rows.each(w.creatures(), one)


@family("asleep", SLEEPS)
def asleep(w, rows):
    """Whether a wild creature, and a player's, may stop once nobody is near, and whether it is then gone for good."""
    a = w.ark
    rows.head(SLEEPS, ["tamed"], ["sleeps", "gone"])
    ground = Ground(w)
    did = {}
    a.answer("APrimalCharacter::Stasis", lambda a: did.update(sleeps=1.0))
    a.answer("AActor::Destroy", lambda a: did.update(gone=1.0) or 1)

    def one(package):
        start = a.top
        body = Body(w, ground, DINO, package)
        wild_team(w, body.who)
        # Hale: a player's Mek with no health left goes too.
        a.set(w.give_status(body.who, package), "UPrimalDinoStatusComponent", "CurrentStatusValues", 100.0, 0)
        fresh = a.between_questions(start)
        for tamed in (0, 1):
            fresh()
            did.update(sleeps=0.0, gone=0.0)
            if tamed:
                a.set(body.who, DINO, "TargetingTeam", PLAYER_TEAM)
            with rows.reading(SLEEPS, package, body.who, DINO, marks=("bPreventStasis", "bPreventStasisOnDedi", "bDestroyOnStasis")):
                a.call(SLEEPS, body.who)
            rows.add(SLEEPS, package, [tamed], [did["sleeps"], did["gone"]])
    rows.each(w.creatures(), one)
