"""What ARK does with a mission besides paying for it: how it ends, how long it may last, what it says and how much its
creatures are hurt, for every mission of the list."""
import struct

from ark_image import Double
from content_questions import default_object, listed
from damage_questions import HURT as TAKES_DAMAGE, Hit
from engine_calls import name_bytes
from ground import Ground
from place_questions import Body
from questions import family, text_number
from target_questions import DINOS, PLAYER_TEAM, wild_team
from world import DINO

KIND = "AMissionType"
ENDS = "AMissionType::OnMissionDeactivated"
LEFT = "AMissionType::GetRemainingTime"
SAYS = "AMissionType::GetTaggedString"
SEATS = 4
# How many take part, who of them did what it asks (a bit each), and whether it is called done whatever they did.
ENDINGS = [(1, 1, 0), (3, 7, 0), (4, 5, 0), (2, 0, 0), (2, 0, 1), (4, 8, 0)]
END_MARKS = ("bForceCompleteOnDeactivate", "bForceCheatComplete", "bAutoRewardFromCustomItemSets", "bEqualRewardsToAllParticipants", "bRollExtraLootSetsPerPlayer",
             "bDivideHexogonsOnCompletion", "bDestroyMissionDinosOnDeactivate")
# Seconds since it began, the last longer than any mission lasts.
ELAPSED = [0.0, 1.5, 59.0, 600.0, 1e6]
# What it says under names of its own; the rest are in its `MissionStrings`.
WORDS = ["MissionDisplayName", "MissionDescription", "MissionSuccessMessage", "MissionFailedMessage", "MissionAlertTitle", "NobodyWroteThis"]


def missions():
    return listed("mission", KIND) + listed("mission", "AMissionType_ModularMissionBase")


def text_of(a, name):
    index, number = struct.unpack("<ii", name)
    return a.name_of_index[index] + (f"_{number - 1}" if number else "")


def whole(word):
    return float(struct.unpack("<i", struct.pack("<I", word & 0xFFFFFFFF))[0])


@family("mission_ends", ENDS)
def ends(w, rows):
    """What everyone who took part is handed on to be paid, and what the map gets."""
    a = w.ark
    seats = range(1, SEATS + 1)
    rows.head(ENDS, ["players", "who_did_it", "called_done"], [*(f"{what}_{k}" for k in seats for what in ("done", "sets", "hexagons")), "buffs", "which_buffs", "buff_stacks", "creatures_vanish", "tames_die_in"])
    given = {}
    who = [a.alloc(16, note=f"survivor {k}", keep=True) for k in seats]
    pairs = a.alloc(16 * SEATS, keep=True)
    a.write(pairs, b"".join(struct.pack("<QQ", one, 0) for one in who))
    creature = a.alloc(16, note="a creature of the mission", keep=True)
    creatures = a.alloc(8, keep=True)
    a.write(creatures, struct.pack("<Q", creature))

    def paid(a):
        given["paid"].append((float(a.arg(2) & 0xFF != 0), whole(a.arg(5)), whole(a.arg(6))))

    a.answer("AMissionType::IsMissionComplete", lambda a: given["did"] >> who.index(a.arg(1)) & 1)
    a.answer("AMissionType::GenerateMissionRewardsForPlayer", paid)
    a.answer("UPrimalWorldBuffData::AddWorldBuff", lambda a: given["buffs"].append((text_of(a, struct.pack("<Q", a.arg(1))), whole(a.arg(2)))))
    a.answer("UVictoryCore::KillTargetCharacterOrStructure", lambda a: given.update(vanish=float(a.arg(2) & 0xFF != 0)))
    a.answer("UVictoryCore::DestroyAllCharactersWithinMissionTileVolumes", lambda a: given.update(zone=text_number(text_of(a, struct.pack("<Q", a.arg(2))))))
    a.answer("UVictoryCore::GetShooterCharacterFromController", lambda a: 0)
    a.answer("UVictoryCore::GetRealWorldUtcTimeInSeconds", lambda a: Double(0.0))
    # What it tells players, scripts and its own dispatcher decides nothing of this.
    for name in ("AShooterGameMode::SetLastMissionDeactivatedUtcTime", "AMissionType::BPOnMissionComplete", "AMissionType::SendMissionCompleteMessages", "AMissionType::BPOnMissionDeactivated",
                 "AMissionType::TryCompletePhase", "AMissionType::RemovePlayerFromMission", "AMissionType::StopMissionMusic"):
        a.answer(name, lambda a: None)

    def ask(package):
        obj = default_object(w, w.blueprints.native_class(w.cooked.native(package)), package)
        # One chest for all, rolled once, is not asked about here.
        if a.get(obj, KIND, "bAutoRewardFromCustomItemSets") and a.get(obj, KIND, "bEqualRewardsToAllParticipants"):
            a.answer("AMissionType::CreateMissionInventory", lambda a: None)
        for field, value in (("Role", 3), ("MissionDispatcher", 0)):
            a.set(obj, KIND, field, value)
        a.set(obj, KIND, "MissionDinos", struct.pack("<Qii", creatures, 1, 1))
        again = a.between_questions(obj)
        with rows.reading(ENDS, package, obj, KIND, marks=END_MARKS):
            for players, did, called in ENDINGS:
                again()
                given.clear()
                given.update(did=did, paid=[], buffs=[], vanish=-1.0, zone=0.0)
                a.set(obj, KIND, "PlayersOnMission", struct.pack("<Qii", pairs, players, SEATS))
                a.set(obj, KIND, "bForceCompleteOnDeactivate", called)
                a.call(ENDS, obj)
                buffs = given["buffs"]
                each = given["paid"] + [(-1.0, -1.0, -1.0)] * (SEATS - players)
                rows.add(ENDS, package, [players, did, called],
                         [*(v for one in each for v in one), float(len(buffs)), text_number("|".join(b[0] for b in buffs)), sum(b[1] for b in buffs) + 0.0, given["vanish"], given["zone"]])
    rows.each(missions(), ask)


@family("mission_time", LEFT)
def time_left(w, rows):
    a = w.ark
    rows.head(LEFT, ["elapsed"], ["left"])
    given = {}
    a.answer("NetworkHelper::TimeSince", lambda a: Double(given["elapsed"]))

    def ask(package):
        obj = default_object(w, w.blueprints.native_class(w.cooked.native(package)), package)
        again = a.between_questions(obj)
        with rows.reading(LEFT, package, obj, KIND):
            for elapsed in ELAPSED:
                again()
                given["elapsed"] = elapsed
                rows.add(LEFT, package, [elapsed], [a.call(LEFT, obj, returns="float")])
    rows.each(missions(), ask)


@family("mission_words", SAYS)
def words(w, rows):
    a = w.ark
    rows.head(SAYS, ["name"], ["has_it", "text"])

    def written(a):
        """A name as text: the program's own table of names is not loaded."""
        text = text_of(a, a.read(a.arg(0), 8))
        chars = a.alloc(2 * len(text) + 2, note="text")
        a.write(chars, text.encode("utf-16-le") + b"\0\0")
        a.write(a.arg(1), struct.pack("<Qii", chars, len(text) + 1, len(text) + 1))
        return a.arg(1)

    a.answer("?ToString@FName@@QEBA?AVFString@@XZ", written)

    def ask(package):
        obj = default_object(w, w.blueprints.native_class(w.cooked.native(package)), package)
        own = [one.get("Tag") or "None" for one in w.cooked.defaults(package).get(("MissionStrings", 0), {"value": []})["value"]]
        again = a.between_questions(obj)
        with rows.reading(SAYS, package, obj, KIND, marks=("bUseMissionTagAsStringIfLookupFails",)):
            for name in dict.fromkeys(WORDS + own):
                again()
                said = a.alloc(16)
                a.write(said, bytes(16))
                has = a.call(SAYS, obj, struct.unpack("<Q", name_bytes(a, name))[0], said, returns="bool")
                chars, length, _ = struct.unpack("<Qii", a.read(said, 16))
                rows.add(SAYS, package, [name.replace(" ", "~")], [float(has), text_number(a.wide(chars) if length else "")])
    rows.each(missions(), ask)


@family("mission_hurt", TAKES_DAMAGE)
def hurt(w, rows):
    """What is left of 100 damage to one Rex of each mission, wild and tamed. `without` is what is left when it belongs to
    none, which `hurt.tsv` asks about for every creature."""
    a = w.ark
    rows.head(TAKES_DAMAGE, ["tamed", "without"], ["damage"])
    ground = Ground(w)
    ground.lay((0.0, 0.0, -50000.0, 0.0, 0.0))
    hit = Hit(w, rows)
    rex = Body(w, ground, DINO, f"{DINOS}Rex/Rex_Character_BP")
    w.give_status(rex.who, f"{DINOS}Rex/Rex_Character_BP")
    # Only a creature a mission or a horde brought asks whose it is (`IsMissionDino`).
    a.set(rex.who, DINO, "bIsHordeDino", 1)
    team = wild_team(w, rex.who)
    rex.put(0.0, 0.0, 0.0)

    def alone(a):
        a.write(a.arg(1), bytes(16))
        return 0

    a.answer("UVictoryCore::OverlappingActors", alone)
    plain = next(kind for kind, (_, scalers, marks) in sorted(hit.types.items()) if not scalers and not marks)
    hit.with_type(plain)
    without = {}
    for tamed in (0, 1):
        a.set(rex.who, DINO, "TargetingTeam", PLAYER_TEAM if tamed else team)
        without[tamed] = hit.left(TAKES_DAMAGE, rex.who, None)

    def ask(package):
        obj = default_object(w, w.blueprints.native_class(w.cooked.native(package)), package)
        a.set(rex.who, DINO, "OwnerMission", obj)
        again = a.between_questions(obj)
        with rows.reading(TAKES_DAMAGE, package, obj, KIND):
            for tamed in (0, 1):
                again()
                a.set(rex.who, DINO, "TargetingTeam", PLAYER_TEAM if tamed else team)
                rows.add(TAKES_DAMAGE, package, [tamed, without[tamed]], [hit.left(TAKES_DAMAGE, rex.who, None)])
    rows.each(missions(), ask)
