"""What every status class of the list makes of levels, taming, experience and its hits, and which of two bodies a creature
that is built with both uses. Our side reads the class from its cooked file."""
from body_questions import COMPONENT, bodies, with_body
from questions import family, spread, stats
from world import DINO, STATUS, TRIBE_TEAM

BORN, TAMED, RAISED = f"{COMPONENT}::SetBaseLevel", f"{COMPONENT}::SetTamed", f"{COMPONENT}::ServerApplyLevelUp"
EARNS, WORTH, HITS, CHOSEN = f"{COMPONENT}::AddExperience", "APrimalCharacter::GetKillXP", f"{COMPONENT}::GetMeleeDamageModifier", "APrimalCharacter::PreInitializeComponents"
VALUES = ["Health", "Stamina", "Torpidity", "Oxygen", "Food", "Water", "Temperature", "Weight", "Melee", "Speed", "Fortitude", "Crafting"]
DEEDS = ("XP_GENERIC", "XP_KILL", "XP_HARVEST", "XP_CRAFT", "XP_SPECIAL", "XP_ALPHAKILL")
# One of a tribe has a team above every survivor's own (`AddExperience` 0x3b9b8d50).
A_TRIBE = 1_100_000_000
LEVEL, ADDED = 60, 7


@family("growth", BORN, TAMED, RAISED, EARNS, WORTH, HITS, CHOSEN)
def growth(w, rows):
    a = w.ark
    points = [f"points.{n}" for n in VALUES]
    most = [f"max.{n}" for n in VALUES]
    rows.head(BORN, ["body", "level", *points], most)
    rows.head(TAMED, ["body", "level", *points, "ineffectiveness", *(f"gained.{n}" for n in VALUES)], ["level", *most])
    rows.head(RAISED, ["body", "stat", "times"], ["max"])
    rows.head(EARNS, ["body", "deed", "has", "amount"], ["now", "ready", "shared_within"])
    rows.head(WORTH, ["body", "level"], ["worth"])
    rows.head(HITS, ["body", "tamed", "melee"], ["times"])
    rows.head(CHOSEN, ["body", "rival", "first"], ["chosen"])
    deeds = a.layouts.enum("EXPType::Type")
    news = {}
    a.answer("AShooterPlayerState::IsInTribe", lambda a: 1)
    a.answer("AShooterPlayerState::GetShooterController", lambda a: 0)
    a.answer("AShooterPlayerState::ClientNotifyLevelUpAvailable", lambda a: news.__setitem__("ready", 1.0))
    a.answer("UVictoryCore::OverlappingActors", lambda a: news.__setitem__("within", a.farg(3)) or 0)
    for told in ("APawn::PreInitializeComponents", "APrimalCharacter::ValidatePaintingComponentOctree", f"{COMPONENT}::UpdateInventoryWeight"):
        a.answer(told, lambda a: 0)
    a.answer("UPrimitiveComponent::GetCollisionProfileName", lambda a: a.write(a.arg(1), bytes(8)) or a.arg(1))
    a.answer("AActor::IsInGameplayWorld", lambda a: 1)
    a.answer("UEngine::UseSound", lambda a: 0)
    a.answer("AActor::IsActorTickAllowed", lambda a: 0)

    def one(thing):
        native, package = thing
        survivor = native == "UPrimalPlayerStatusComponent"
        who, kind, _, status = with_body(w, native, package)
        body = "survivor" if survivor else "creature"
        a.set(status, STATUS, "OriginalMaxTorpor", a.get(status, STATUS, "MaxStatusValues", 2))
        root = a.get(who, kind, "RootComponent")
        for field in ("bRequiresCustomLocation", "ComponentToWorld"):
            at, size = a.layouts.field("USceneComponent", field)[:2]
            a.write(root + at, bytes(size))
        again = a.between_questions(who)

        def put():
            return [a.get(status, STATUS, "NumberOfLevelUpPointsApplied", i) for i in range(12)]

        def dice(shift):
            can = sum(a.get(status, STATUS, "CanLevelUpValue", i) != 0 for i in range(12))
            a.rolls[:] = [(r + shift) % can for r in spread(400)] if can else []

        if not survivor:
            with rows.reading(BORN, package, status, STATUS):
                dice(LEVEL)
                a.call(BORN, status, LEVEL, 0)
                born = put()
                rows.add(BORN, package, [body, LEVEL, *born], stats(a, status))
            with rows.reading(TAMED, package, status, STATUS):
                for ineffectiveness in (0.0, 0.25):
                    again()
                    dice(LEVEL)
                    a.call(BORN, status, LEVEL, 0)
                    a.call(TAMED, status, ineffectiveness, 0)
                    gained = [now - then for now, then in zip(put(), born)]
                    rows.add(TAMED, package, [body, LEVEL, *born, ineffectiveness, *gained], [float(a.get(status, STATUS, "BaseCharacterLevel")), *stats(a, status)])
            again()

        def grown():
            """One that has the experience for every level there is, and is its owner's."""
            again()
            a.set(who, kind, "TargetingTeam", A_TRIBE if survivor else TRIBE_TEAM)
            a.set(who, kind, "Controller", w.made("AShooterPlayerController", {}) if survivor else 0)
            a.set(status, STATUS, "bAllowLevelUps", 1)
            a.set(status, STATUS, "ExperiencePoints", 1e9)

        def raises(stat):
            grown()
            for _ in range(ADDED):
                a.call(RAISED, status, stat, a.get(who, kind, "Controller"))
            rows.add(RAISED, package, [body, stat, ADDED], [stats(a, status)[stat]])

        def raised():
            with rows.reading(RAISED, package, status, STATUS, unsaid=("MaxStatusValueToAutoUpdate", "StatusStateThresholds")):
                for stat in range(12):
                    raises(stat)

        def earned():
            state = w.made("AShooterPlayerState", {})
            for field in ("MyPlayerData", "MyPlayerDataStruct"):
                if field in a.layouts.of("AShooterPlayerState")[1]:
                    a.set(state, "AShooterPlayerState", field, bytes(a.layouts.field("AShooterPlayerState", field)[1]))
            # One that never earns is never asked whether it shares.
            never = a.get(status, STATUS, "bNeverAllowXP")
            with rows.reading(EARNS, package, status, STATUS, marks=("bNeverAllowXP",) if never else ("bNeverAllowXP", "bAllowSharingXPWithTribe")):
                for deed in DEEDS:
                    for has in ("none", "nearly"):
                        grown()
                        a.set(who, kind, "TargetingTeam", A_TRIBE)
                        a.set(who, kind, "PlayerState", state)
                        limit = a.get(status, STATUS, "MaxExperiencePoints") if not survivor else a.call("UPrimalGameData::GetXPMax", w.data, a.get(status, STATUS, "LevelExperienceRampType"), returns="float")
                        a.set(status, STATUS, "ExperiencePoints", 0.0 if has == "none" else limit - 1.0)
                        news.update(ready=0.0, within=0.0)
                        a.call(EARNS, status, 100.0, 1, deeds[deed])
                        rows.add(EARNS, package, [body, deed, has, 100.0], [a.get(status, STATUS, "ExperiencePoints"), news["ready"], news["within"]])

        def worth():
            with rows.reading(WORTH, package, status, STATUS):
                for level in (1, 41):
                    again()
                    a.set(who, kind, "KillXPBase", 10.0)
                    a.set(status, STATUS, "BaseCharacterLevel", level)
                    rows.add(WORTH, package, [body, level], [a.call(WORTH, who, returns="float")])

        def hits():
            with rows.reading(HITS, package, status, STATUS, marks=("bDontScaleMeleeDamage",)):
                for tamed in (0, 1):
                    again()
                    a.set(who, kind, "TargetingTeam", TRIBE_TEAM if tamed or survivor else 0)
                    a.set(status, STATUS, "MaxStatusValues", 0.5, 8)
                    rows.add(HITS, package, [body, tamed, 0.5], [a.call(HITS, status, returns="float")])

        def chosen():
            with rows.reading(CHOSEN, package, status, STATUS):
                own = a.get(status, STATUS, "CharacterStatusComponentPriority")
                for rival in sorted({-1.0, 0.0, 1.0, own}):
                    for first in (0, 1):
                        again()
                        other = w.copy(STATUS, status)
                        a.set(other, STATUS, "CharacterStatusComponentPriority", rival)
                        built = a.alloc(16, note="the components it is built with")
                        a.write(built, b"".join(x.to_bytes(8, "little") for x in ((status, other) if first else (other, status))))
                        a.set(who, kind, "OwnedComponents", built.to_bytes(8, "little") + (2).to_bytes(4, "little") * 2)
                        a.set(who, kind, "MyCharacterStatusComponent", 0)
                        a.call(CHOSEN, who)
                        rows.add(CHOSEN, package, [body, float(rival), first], [float(a.get(who, kind, "MyCharacterStatusComponent") == status)])

        for name, ask in (("levels of its own", raised), ("experience", earned), ("its death", worth), ("its hits", hits), ("the choice", chosen)):
            rows.part(name, ask)

    rows.each(bodies(), one)
