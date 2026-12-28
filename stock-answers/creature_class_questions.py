"""What the class of a creature says of it, asked of every creature of the list: how long its body lies, whose side it is on
while nobody owns it, and which colours it is given."""
from content_questions import default_object, listed, name_number
from cooked import class_package
from questions import family
from speed_questions import KINDS
from world import DINO, TRIBE_TEAM

LIES, SIDE, COLOURS = (f"{DINO}::{f}" for f in ("GetCorpseLifespan", "GetUntamedTargetingTeam", "SetupColorization"))
PICKS = "UPrimalColorSet::GetRandomColorDefinitionIndex"
NOW, PARTS = 5000.0, 6


@family("creature_class", LIES, SIDE, COLOURS)
def creature_class(w, rows):
    a = w.ark
    rows.head(LIES, ["tamed", "nobody_near_for"], ["seconds"])
    rows.head(SIDE, ["as"], ["team"])
    rows.head(COLOURS, ["female"], [f"{what}.{part}" for part in range(PARTS) for what in ("set", "colour")])
    picked = {}

    def pick(a):
        cls = a.get(a.arg(0), "UPrimalColorSet", "Class")
        picked[a.arg(1) & 0xFFFFFFFF] = name_number(a.class_names[cls])
        return 7

    a.answer(PICKS, pick)

    def one(thing):
        native, package = thing
        who, *_ = w.standing(native, package)
        w.give_status(who, package)
        mesh = a.get(who, DINO, "Mesh")
        cls = w.blueprint_class(package)
        a.set(cls, "UClass", "ClassDefaultObject", w.copy(DINO, who))
        again = a.between_questions(who, a.keep(mesh))

        def lies():
            # Longer alone it lies another time of its class, which the server does not know yet: that needs the size of its mesh.
            with rows.reading(LIES, package, who, DINO, marks=("bIsOceanManagerDino",)):
                for tamed, alone in ((0, 0), (0, 19), (1, 21)):
                    again()
                    a.set(who, DINO, "TargetingTeam", TRIBE_TEAM if tamed else 0)
                    a.set(w.world, "UWorld", "TimeSeconds", NOW)
                    a.set(mesh, "USkeletalMeshComponent", "LastMeshGameplayRelevantTime", NOW - alone)
                    rows.add(LIES, package, [tamed, alone], [a.call(LIES, who, returns="float")])

        def side():
            again()
            with rows.reading(SIDE, package, who, DINO):
                rows.add(SIDE, package, ["wild"], [float(a.call(SIDE, who, returns="i32"))])

        def coloured():
            for female in (0, 1):
                again()
                picked.clear()
                a.set(who, DINO, "bIsFemale", female)
                a.set(who, DINO, "ColorSetIndices", bytes(PARTS))
                with rows.reading(COLOURS, package, who, DINO, marks=("bUseColorization",)):
                    a.call(COLOURS, who)
                rows.add(COLOURS, package, [female], [x for part in range(PARTS) for x in (picked.get(part, 0.0), float(a.get(who, DINO, "ColorSetIndices", part) != 0))])

        for name, part in (("how long it lies", lies), ("its side", side), ("its colours", coloured)):
            rows.part(name, part)

    creatures = [(native, package) for native in KINDS for package in listed("creature", native, mods=True)]
    w.cooked.read([package for _, package in creatures[::rows.some]])
    said = (w.cooked.defaults(package).get((name, 0)) or {} for _, package in creatures[::rows.some] for name in ("RandomColorSetsMale", "RandomColorSetsFemale"))
    # Made before the first question: what is made later is gone by the next one.
    for chosen in sorted({class_package(s["value"]) for s in said if s.get("value")} - {None, ""}):
        default_object(w, "UPrimalColorSet", chosen)
    rows.each(creatures, one)
