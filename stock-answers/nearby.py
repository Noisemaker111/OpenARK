"""Who is near: what `UWorld::OverlapMultiInternalOctree` finds of the bodies a question puts in the world."""
import struct

from ark_image import Unanswered
from world import DINO

PART = "StasisComponent"
TAMED = 0x8000


def search_radius(cooked, package):
    """The radius of the ball a body is found by: a part its Blueprint adds."""
    for p in cooked.chain(package):
        exports = cooked.packages[p]["exports"]
        for node in exports:
            props = {q["name"]: q["value"] for q in node["props"]}
            if node["class"] == "SCS_Node" and props.get("VariableName") == PART:
                name = props["ComponentTemplate"].split(" ")[0]
                ball = next(e for e in exports if e["name"] == name)
                return next(q["value"] for q in ball["props"] if q["name"] == "SphereRadius")
    raise Unanswered(f"{package} has no {PART}")


class Nearby:
    """The world's bodies. ARK keeps each by the box around its ball and by marks of what it is; a search names a box and
    the marks it wants any of. They are found in the order they came, where ARK's own order is that of its tree."""

    def __init__(self, w):
        self.w, self.a, self.bodies = w, w.ark, []
        self.a.answer("UWorld::OverlapMultiInternalOctree", self._search)

    def clear(self):
        self.bodies.clear()

    def add(self, body, package):
        """Puts a body in the world. The ball it gets the first time stays its own."""
        a = self.a
        marks = a.get(body.who, body.kind, "DefaultStasisComponentOctreeFlags")
        if body.kind == DINO and a.get(body.who, DINO, "TargetingTeam") >= 50000:
            marks |= TAMED
        radius = search_radius(self.w.cooked, package)
        ball = a.get(body.who, "AActor", "StasisCheckComponent") or self.w.made("USphereComponent", {})
        for field, value in (("bHasCachedOwner", 1), ("CachedOwner", body.who)):
            a.set(ball, "UActorComponent", field, value)
        a.set(ball, "USphereComponent", "SphereRadius", radius)
        a.set(ball, "UPrimitiveComponent", "InternalOctreeMask", marks)
        a.set(body.who, "AActor", "StasisCheckComponent", ball)
        self.bodies.append((body, ball, radius, marks))

    def _search(self, a):
        found = a.arg(1)
        middle, reach = struct.unpack("<3f4x3f", a.read(a.arg(2), 28))[:3], struct.unpack("<3f", a.read(a.arg(2) + 16, 12))
        wanted, more = a.arg(3) & 0xFFFFFFFF, a.arg(4) & 0xFF
        if more:
            raise Unanswered("a search that adds to what an earlier one found")
        balls = [ball for body, ball, radius, marks in self.bodies
                 if marks & wanted and all(abs(p - m) <= e + radius for p, m, e in zip(body.at(), middle, reach))]
        memory = a.alloc(8 * max(len(balls), 1), note="what a search found")
        a.write(memory, struct.pack(f"<{len(balls)}Q", *balls))
        a.write(found, struct.pack("<Qii", memory if balls else 0, len(balls), len(balls)))
        return bool(balls)
