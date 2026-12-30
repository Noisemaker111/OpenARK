"""Whether a creature goes to sleep once nobody is near, and whether it is then gone for good."""
from ground import Ground
from place_questions import Body
from questions import family
from target_questions import PLAYER_TEAM, wild_team
from world import DINO

SLEEPS = f"{DINO}::Stasis"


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
