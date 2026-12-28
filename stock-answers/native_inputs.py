"""Inputs from ARK package names, cooked reference poses and the program's own type layouts."""
from pathlib import Path
import struct

from ark_image import HEAP, HEAP_SIZE, Unanswered
import cooked
from engine_calls import name_bytes
from script_questions import quoted


class Samples:
    def __init__(self, skeleton=None):
        path = Path(__file__).resolve().parents[1] / "ark-client-list/stock.tsv"
        with path.open() as lines:
            self.package = next(line.split("\t")[1].split(" (")[0] for line in lines if "\t/Game/" in line)
        self.bones = []
        if skeleton:
            from particle_objects import read_effects
            self.bones = next((e["bones"] for package in read_effects([skeleton])
                               for e in package["exports"] if e["class"] == "Skeleton" and e.get("bones")), [])
            if not self.bones:
                raise Unanswered(f"no reference pose in {skeleton}")
            if "/Content/" in str(skeleton):
                self.package = "/Game/" + str(skeleton).split("/Content/")[-1].removesuffix(".uasset")

    def data(self, frame, kind, index):
        """Return an owned argument value or no sample of this type."""
        a = frame.a
        short = self.package.rsplit("/", 1)[-1]
        text = (short, self.package, self.package+"."+short)[index]
        if kind == "FString":
            return cooked._bytes(a, kind, text, 16)
        if kind == "FName":
            return name_bytes(a, text)
        if kind.startswith("TArray<") and (element := cooked.element_type(kind)):
            count = index+1
            if element in ("FString", "FName"):
                return cooked._array(a, element, [short, self.package, text][:count])
            if element in ("float", "int", "unsigned char", "bool"):
                return cooked._array(a, element, [0, 1, 0][:count])
            if self.bones and element in ("FTransform", "FQuat", "FVector", "FMeshBoneInfo"):
                items = [self.data(frame, element, i) for i in range(min(count, len(self.bones)))]
                raw = b"".join(items)
                place = a.alloc(len(raw), note="reference pose")
                a.write(place, raw)
                return struct.pack("<Qii", place, len(items), len(items))
        if self.bones and kind in ("FTransform", "FQuat", "FVector", "FMeshBoneInfo"):
            bone = self.bones[index % len(self.bones)]
            if kind == "FMeshBoneInfo":
                return cooked._struct(a, kind, {"Name": bone["name"], "ParentIndex": bone["parent"]})
            if kind == "FTransform":
                return struct.pack("<12f", *bone["quat"], *bone["pos"], 0.0, *bone["scale"], 0.0)
            if kind == "FQuat":
                return struct.pack("<4f", *bone["quat"])
            return struct.pack("<3f", *bone["pos"])
        return None

    def fill(self, frame, args, index):
        changed = False
        for i, t in enumerate(frame.sig.params):
            kind = t.removesuffix("&").strip()
            if kind.endswith(("*", "&")):
                continue
            data = self.data(frame, kind, index)
            if data is None:
                continue
            if len(data) != frame.size(kind):
                raise Unanswered("sample layout mismatch for "+kind)
            if i in frame.buffers:
                frame.a.write(frame.buffers[i][0], data)
            else:
                args[i] = int.from_bytes(data, "little")
            changed = True
        return changed


def contents(frame, kind, header):
    at, count, capacity = struct.unpack("<Qii", header)
    if count < 0 or count > capacity:
        raise Unanswered("invalid container length "+kind)
    if count == 0:
        return "s;" if kind == "FString" else "[]"
    if frame.payloads is None:
        raise Unanswered("indirect container field "+kind)
    a = frame.a
    element = "wchar_t" if kind == "FString" else cooked.element_type(kind)
    if not element or count > (512 if kind == "FString" else 64):
        raise Unanswered("unsupported container extent "+kind)
    stride = frame.size(element)
    size = count*stride
    if not 0 < size <= 8192 or not HEAP <= at <= HEAP+HEAP_SIZE-size:
        raise Unanswered("container storage outside heap "+kind)
    if not any(p <= at and at+size <= p+n for p, n, *_ in reversed(a.objects)) or not all(a.filled[at-HEAP:at-HEAP+size]):
        raise Unanswered("uninitialized container storage "+kind)
    if (at, size) in frame.decoding:
        raise Unanswered("recursive container "+kind)
    frame.payloads.add((at, size))
    data = a.read(at, size)
    if kind == "FString":
        if not data.endswith(b"\0\0"):
            raise Unanswered("unterminated FString")
        return "s" + quoted(data[:-2].decode("utf-16-le")) + ";"
    frame.decoding.add((at, size))
    try:
        return "[" + ",".join(frame.aggregate(element, data[i:i+stride]) for i in range(0, size, stride)) + "]"
    finally:
        frame.decoding.remove((at, size))
