"""Names the cooked files the questions need and this machine lacks, one a line, as Steam names them: every structure an
item builds, the settings each uses, creature controllers, every buff, projectile, weapon and harvesting component of the list, and every parent of all these."""
from content_questions import LIST
from cooked import CONTENT, Cooked, class_package


def things_that_act():
    rows = (line.split("\t") for line in LIST.open() if not line.startswith("#"))
    return [r[1] for r in rows if r[0] in ("buff", "projectile", "weapon", "harvest") and r[3] == "ARK" and not r[4]]


def missing():
    cooked, lacks = Cooked(), set()

    def here(package):
        while package:
            cooked.read([package])
            if cooked.packages[package] is None:
                lacks.add(package)
                return False
            package = cooked.parent(package)
        return True

    def of(*patterns):
        return sorted("/Game/" + p.relative_to(CONTENT).as_posix()[:-7] for pattern in patterns for p in CONTENT.rglob(pattern))

    items = of("PrimalItemStructure*.uasset")
    every = of("*_Character_BP*.uasset", "PrimalItem*.uasset", "DmgType*.uasset") + things_that_act()
    cooked.read(every)
    for package in every:
        here(package)
    names = lambda package, field: class_package(cooked.defaults(package).get((field, 0), {"value": ""})["value"] or "")
    for controller in {names(p, "AIControllerClass") for p in every if "_Character_BP" in p and here(p)} - {""}:
        here(controller)
    for built in {names(item, "StructureToBuild") for item in items if here(item)} - {""}:
        if here(built) and (settings := names(built, "StructureSettingsClass")):
            here(settings)
    return sorted(f"ShooterGame/Content/{p[6:]}.uasset" for p in lacks)


if __name__ == "__main__":
    print("\n".join(missing()))
