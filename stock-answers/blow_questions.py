"""What each kind of damage leaves on whoever it hits: the buff it gives, and what it goes on doing to them. Asked of every
damage type of the list, on a survivor, a wild creature and a tamed one, of the part of ARK's own function that decides it."""
import struct

from ark_image import Unanswered
from content_questions import default_object, listed, name_number
from engine_calls import class_of, construct
from questions import family
from world import DINO, STATUS, TRIBE_TEAM

HIT, KIND = "APrimalCharacter::TakeDamage", "UShooterDamageType"
# From where the victim is known to live on, to where the blow is over. What its stack holds there.
LEFT_FROM, LEFT_TO = 0x1404C2656, 0x1404C300B
VICTIM, DEALT, ASKED, EVENT, BY, WITH = 0x1490, 0x74, 0x3C0, 0x14A0, 0x14A8, 0x14B0
PICKS = "OverrideBuffToGiveVictimCharacter"
VICTIMS = ("survivor", "wild", "tame")
CHANGES = 2  # No damage type has more.
SAID = ("status", "amount", "speed", "keeps_on", "sets", "label", "replaces", "most", "adds_to_most", "untameable", "scaled_by")


def word(v):
    return struct.unpack("<I", struct.pack("<f", v))[0]


@family("blows", HIT)
def blows(w, rows):
    a = w.ark
    rows.head(HIT, ["victim", "asked", "dealt"], ["buff", "changes", *(f"{what}.{k}" for k in range(CHANGES) for what in SAID)])
    survivor, dino, status = construct(a, "AShooterCharacter"), construct(a, DINO), construct(a, STATUS)
    usual = w.made(STATUS, {})
    # The most of each value a creature's class gives it: 100 of the first, 200 of the second and so on.
    for i in range(12):
        a.set(usual, STATUS, "MaxStatusValues", 100.0 * (i + 1), i)
    a.set(class_of(a, STATUS), "UClass", "ClassDefaultObject", usual)
    for who, kind in ((survivor, "AShooterCharacter"), (dino, DINO)):
        a.set(who, kind, "MyCharacterStatusComponent", status)
    event = a.alloc(a.layouts.size("FDamageEvent"), "FDamageEvent", keep=True)
    gives, left = [], []

    def own_buff(a):
        """What its class names: one whose own script picks another is not asked about."""
        a.write(a.arg(1), struct.pack("<Q", a.get(a.arg(0), KIND, "BuffToGiveVictimCharacter")))
        return a.arg(1)

    a.answer(f"{KIND}::{PICKS}", own_buff)
    a.answer("APrimalBuff::AddBuff", lambda a: gives.append(name_number(a.class_names[a.get(a.arg(0), "APrimalBuff", "Class")])))

    def changed(a):
        by = a.arg(12)
        left.append([float(a.arg(1) & 0xFF), a.farg(2), a.farg(3), float(a.arg(4) & 0xFF), float(a.arg(5) & 0xFF), float(struct.unpack("<i", struct.pack("<I", a.arg(6) & 0xFFFFFFFF))[0]),
                     float(a.arg(7) & 0xFF), struct.unpack("<f", struct.pack("<I", a.arg(8) & 0xFFFFFFFF))[0], float(a.arg(9) & 0xFF), float(a.arg(11) & 0xFF), name_number(a.class_names[by]) if by else 0.0])

    a.answer(f"{STATUS}::AddStatusValueModifier", changed)

    def picks_its_own(package):
        return any(f"{w.blueprints.class_path(p)}.{PICKS}".lower() in map(str.lower, w.blueprints.of(p).functions) for p in w.cooked.chain(package) if p.startswith("/Game/"))

    def ask(package):
        if picks_its_own(package):
            raise Unanswered("its own script picks the buff")
        kind = default_object(w, KIND, package)
        buff = a.get(kind, KIND, "BuffToGiveVictimCharacter")
        if buff:
            a.set(buff, "UClass", "ClassDefaultObject", w.thing("APrimalBuff", a.class_names[buff]))
        a.set(event, "FDamageEvent", "DamageTypeClass", a.get(kind, KIND, "Class"))
        again = a.between_questions(kind, a.keep(dino))
        with rows.reading(HIT, package, kind, KIND, marks=("bOnlyGiveBuffToPlayer", "bOnlyGiveBuffToPlayerOrTamed", "bOnlyGiveBuffToDino")):
            for who in VICTIMS:
                again()
                gives.clear()
                left.clear()
                a.set(dino, DINO, "TargetingTeam", TRIBE_TEAM if who == "tame" else 0)
                a.set(survivor, "AShooterCharacter", "TargetingTeam", TRIBE_TEAM)
                a.stretch(HIT, LEFT_FROM, LEFT_TO, {VICTIM: survivor if who == "survivor" else dino, DEALT: word(40.0), ASKED: word(100.0), EVENT: event, BY: 0, WITH: 0})
                if len(left) > CHANGES:
                    raise Unanswered(f"it leaves {len(left)} changes")
                said = [v for one in left for v in one]
                rows.add(HIT, package, [who, 100.0, 40.0], [gives[0] if gives else 0.0, float(len(left)), *said, *[0.0] * (len(SAID) * CHANGES - len(said))])

    kinds = listed("damage type", KIND, mods=True)
    w.cooked.read(kinds[::rows.some])
    rows.each(kinds, ask)
