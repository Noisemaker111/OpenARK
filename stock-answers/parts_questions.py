"""Where every part of an actor's class stands once the actor does: what C++ builds and what its Blueprints add, each on what it
hangs on. Our side reads the parts from the class's own cooked files."""
import re
import struct
from pathlib import Path

from ark_image import Unanswered
from cooked import put
from engine_calls import name_said
from questions import family, text_number

LIST = Path(__file__).parent.parent / "ark-server-list" / "content.tsv"
STANDS = "USceneComponent::UpdateComponentToWorldWithParent"
PLACE = [f"{part}_{axis}" for part, axes in (("at", "xyz"), ("turned", "xyzw"), ("size", "xyz")) for axis in axes]
SCENE = "USceneComponent"
OWN = ("RelativeLocation", "RelativeRotation", "RelativeScale3D", "bAbsoluteLocation", "bAbsoluteRotation", "bAbsoluteScale", "bAbsoluteTranslation_DEPRECATED")
# The kinds of the list that stand in the world.
STAND = {"buff", "projectile", "weapon", "structure", "creature", "mission", "other thing"}
ACTOR_AT, ACTOR_TURNED = (12.0, -34.0, 5.5), (15.0, 75.0, -20.0)


def actors_listed():
    rows = (line.rstrip("\n").split("\t") for line in LIST.open() if not line.startswith("#"))
    return [(r[1], r[2]) for r in rows if r[0] in STAND and r[2].startswith("A") and r[3] == "ARK" and not r[4]]


@family("parts", STANDS)
def parts(w, rows):
    """Every part a class's files say something of, on an actor put somewhere and turned every way."""
    a = w.ark
    rows.head(STANDS, ["part", "at.far"], [*PLACE, "socket"])
    # A part is built whole here: where it stands is what is asked.
    a.built_parts = re.compile(r"U\w*Component")
    # How far it reaches and what physics makes of its move are told elsewhere; so is where a bone of a mesh is.
    a.answer_all(r"U\w+::UpdateBounds", lambda m: lambda a: None)
    a.answer_all(r"U\w+::OnUpdateTransform", lambda m: lambda a: None)
    a.answer("USceneComponent::UpdateChildTransforms", lambda a: None)
    natives = dict(actors_listed())

    def one(package):
        kind = natives[package]
        w.cooked.read([package])
        found = w.cooked.parts(package)
        if not found:
            return
        w.cooked.read([p["from"] for p in found.values() if p.get("from")])
        first = a.registered
        actor = w.thing(kind, package)
        built = {}
        for index in range(first + 1, a.registered + 1):
            at = a.u64(a.object_slots + 16 * index)
            if at != actor and a.u64(at + 0x20) == actor:
                built[name_said(a, at + 0x18)] = at
        variables = {}
        for name, part in found.items():
            if part["added"]:
                native = "U" + (w.cooked.native(part["from"]) if part["from"] else part["class"])
                at = variables[name] = w.made(native, {})
                if part["from"]:
                    part["values"] = {**w.cooked.defaults(part["from"]), **part["values"]}
            elif name not in built:
                continue
            else:
                at = built[name]
            part["at"] = at
        scene = {name: p for name, p in found.items() if "at" in p and "RelativeLocation" in a.layouts.of(a.class_names[a.u64(p["at"] + 0x10)])[1]}
        for part in scene.values():
            for (field, index), prop in part["values"].items():
                if field in OWN:
                    put(a, part["at"], SCENE, field, index, prop["value"])
        for part in found.values():
            above = part["values"].get(("AttachParent", 0)) if not part["added"] else None
            if above and part.get("at") and (on := built.get(above["value"].split(" ")[0])):
                a.set(part["at"], SCENE, "AttachParent", on)
        root = a.get(actor, "AActor", "RootComponent")
        for name in w.cooked.roots(package):
            part = scene.get(name)
            if not part:
                continue
            if not root:
                root = part["at"]
                continue
            on = built.get(part["on"]) if part["native"] else variables.get(part["on"])
            a.set(part["at"], SCENE, "AttachParent", on or root)
        for name, part in scene.items():
            if part["added"] and part["on"] in variables and not part["native"] and not a.get(part["at"], SCENE, "AttachParent") and part["at"] != root:
                a.set(part["at"], SCENE, "AttachParent", variables[part["on"]])
        if not root:
            raise Unanswered("an actor without a root")
        everyone = {*built.values(), *(p["at"] for p in scene.values())}
        for at in everyone:
            if "RelativeLocation" in a.layouts.of(a.class_names[a.u64(at + 0x10)])[1]:
                a.set(at, SCENE, "bWorldToComponentUpdated", 0)
                a.write(at + a.layouts.field(SCENE, "ComponentToWorld")[0], struct.pack("<12f", 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 1, 0))
        a.set(root, SCENE, "RelativeLocation", struct.pack("<3f", *ACTOR_AT))
        a.set(root, SCENE, "RelativeRotation", struct.pack("<3f", *ACTOR_TURNED))
        a.set(root, SCENE, "AttachParent", 0)

        def ask(name, part):
            at = part["at"]
            with rows.reading(STANDS, package, at, SCENE, marks=("bAbsoluteLocation", "bAbsoluteRotation", "bAbsoluteScale")):
                a.call("USceneComponent::UpdateComponentToWorld", at, 1)
            to = struct.unpack("<12f", a.read(at + a.layouts.field(SCENE, "ComponentToWorld")[0], 48))
            # A sum is as exact as the largest place in it.
            far, on = 1.0, at
            while on:
                far = max(far, *(abs(v) for field, size in (("ComponentToWorld", 48), ("RelativeLocation", 12)) for v in struct.unpack(f"<{size // 4}f", a.read(on + a.layouts.field(SCENE, field)[0], size))[-8 if size == 48 else 0:][:3]))
                on = a.get(on, SCENE, "AttachParent")
            socket = part.get("socket", "None")
            rows.add(STANDS, package, [name.replace(" ", "%20"), far], [*to[4:7], *to[0:4], *to[8:11], text_number("" if socket == "None" else socket.lower())])

        for name, part in scene.items():
            rows.part("a part", lambda: ask(name, part))
    rows.each(list(natives), one)
