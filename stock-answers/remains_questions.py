"""What is left of a creature that died: what its body is harvested for and how much of it there is."""

import struct

from ark_image import BASE
from content_questions import listed, name_number
from engine_calls import class_of
from questions import Scripts, family
from world import DINO

DIES = "APrimalCharacter::Die"
BODY = "UPrimalHarvestingComponent"
CLAMPS = "APrimalDinoCharacter::BPClampMaxHarvestHealth"
PLAYER_TEAM = 1000001
# Its size, how grown it is, whether a player's, and how much health it had at most.
LIVES = [(1.0, 1.0, 0, 100.0), (0.8, 1.0, 0, 100.0), (1.25, 1.0, 0, 100.0), (1.4, 1.0, 0, 2500.0), (1.0, 0.05, 1, 100.0), (1.0, 0.5, 1, 100.0), (1.0, 0.5, 0, 100.0)]


@family("remains", DIES)
def remains(w, rows):
    a = w.ark
    rows.head(DIES, ["size", "age", "tamed", "max_health", "script_least"], ["harvested_as", "health"])
    scripts = Scripts(a, numbers=[(CLAMPS, 0)])
    # How it falls is told to players and asked elsewhere.
    for shown in ("Generic", "Point", "Radial"):
        a.answer(f"APrimalCharacter::PlayDying{shown}", lambda a: None)

    fist = next(p for native in ("UShooterDamageType", "UDamageType") for p in listed("damage type", native) if "DmgType_Melee_Human" in p)
    hurts = w.blueprint_class(fist)
    a.set(hurts, "UClass", "ClassDefaultObject", w.thing("U" + w.cooked.native(fist), fist))

    a.answer_all(r"FTimerManager::Internal(?:Set|Clear)Timer\w*", lambda m: lambda a: None)
    # The body's own record of it only takes over the number read here.
    a.answer("FAttachedInstancedHarvestingElement::FAttachedInstancedHarvestingElement", lambda a: a.arg(0))
    a.make_new = lambda cls: w.thing(BODY, a.class_names[cls])
    # What C++ alone makes of each, which every class starts from.
    for kind in ("UDamageType", "APrimalCharacter"):
        a.set(class_of(a, kind), "UClass", "ClassDefaultObject", w.made(kind, {}))

    def one(package):
        start = a.top
        who, *_ = w.standing(DINO, package)
        status = w.give_status(who, package)
        event = a.alloc(a.layouts.size("FDamageEvent"), "FDamageEvent")
        a.write(event, struct.pack("<Q", BASE + a.by_mangled["??_7FDamageEvent@@6B@"]))
        a.set(event, "FDamageEvent", "DamageTypeClass", struct.pack("<Q", hurts))
        fresh = a.between_questions(start)
        for size, age, tamed, most in LIVES:
            fresh()
            scripts.fresh()
            for field, value in (("WildRandomScale", size), ("BabyAge", age), ("bIsBaby", int(age < 1)), ("Role", 3)):
                a.set(who, DINO, field, value)
            if tamed:
                a.set(who, DINO, "TargetingTeam", PLAYER_TEAM)
            a.set(status, "UPrimalDinoStatusComponent", "MaxStatusValues", most, 0)
            with rows.reading(DIES, package, who, DINO):
                a.call(DIES, who, 100.0, event, 0, 0)
            body = a.get(who, DINO, "MyDeathHarvestingComponent")
            left = [name_number(a.class_names[a.u64(body + 0x10)]), a.get(body, BODY, "MaxHarvestHealth")] if body else [-1.0, 0.0]
            rows.add(DIES, package, [size, age, tamed, most, scripts.number(CLAMPS)[1]], left)
    rows.each(w.creatures(), one)
