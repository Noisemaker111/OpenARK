"""Runs every script of a list in ARK's own interpreter and writes down what it did, step by step.

    bash tools/script-answers.sh          (docs/script-answers.md says what is asked and how it is compared)

A script is started from its class's own state on inputs made from its parameters' types, the variables it reads and the
numbers it names. Inputs are kept when they reach a statement no earlier ones did. Written down per run: every statement in
order, what each left in the variable it sets, the arguments of each call, and what comes back.
"""
import gzip
import hashlib
import io
import os
import re
import struct
import sys
import time
from pathlib import Path

from unicorn import UcError

import script_code as S
import text_library
from ark_image import BASE, HEAP, HEAP_SIZE, PROGRAM, Unanswered
from blueprints import OUT, PARM, RETURNED, READER_CODE, Blueprints, Package, reader
from cooked import ANIMATIONS, CONTENT, FROM_FILE, NAMED_WITH, apply, asset, class_package, element_type, package_file, put
from engine_calls import BUILT_PARTS, class_of, construct, name_bytes, weak
from kept_answers import client_only_set, script_inventory, scripts_by_class
from questions import dice
from world import GAME_DATA, World

# How many runs one script gets: each variable alone, then several at once while statements are left.
ALONE, MIXED, TRIES, STEPS = 60, 30, 260, 3000
OF_DATA = "/Script/ShooterGame.PrimalGameData."
# Engine functions that look something up there.
READS_DATA = {"GetItemColorIDFromDyeItemID": "MasterItemList"}
# And how much work: one that copies long lists at each of its steps would be asked for half an hour.
WORK = 12_000_000
KIND_DECL = {"BoolProperty": "bool", "FloatProperty": "float", "IntProperty": "int", "DoubleProperty": "double", "ByteProperty": "unsigned char", "UInt32Property": "unsigned int", "UInt16Property": "unsigned short",
             "Int16Property": "short", "Int8Property": "signed char", "UInt64Property": "unsigned __int64", "Int64Property": "__int64", "NameProperty": "FName", "StrProperty": "FString", "TextProperty": "FText", "ObjectProperty": "UObject *",
             "ClassProperty": "TSubclassOf<UObject>", "AssetClassProperty": "TAssetSubclassOf<UObject>", "AssetObjectProperty": "TAssetPtr<UObject>", "WeakObjectProperty": "TWeakObjectPtr<UObject>", "InterfaceProperty": "FScriptInterface", "DelegateProperty": "FScriptDelegate", "MulticastDelegateProperty": "TArray<FScriptDelegate"}
WHOLE = {"int": "i", "unsigned int": "I", "short": "h", "unsigned short": "H", "char": "b", "signed char": "b", "unsigned char": "B", "__int64": "q", "unsigned __int64": "Q"}
QUIET = "?"
# Nodes of a moving body that bend its bones to what is around it.
MEETS_WORLD = {"GroundBones", "MultiFabrik", "ModifyBones", "WheelHandler"}
# What keeps one script from being asked and says so, rather than ending the run: ARK's code stopping, or a value nobody here can lay out.
# Whatever goes wrong with one script is told of that script alone: a list of kinds lacked one, and it cost a tenth of them all.
FAULTS = Exception
DODO = "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP"
# What stands in a variable whose C++ class is only ever the parent of what the game has.
STANDS_FOR = {"AActor": DODO, "APawn": DODO, "ACharacter": DODO, "APrimalCharacter": DODO, "APrimalDinoCharacter": DODO, "AController": "AShooterPlayerController", "APlayerController": "AShooterPlayerController"}


def quoted(text):
    return re.sub(r"[%\t\r\n;|!()=,\[\]@>]", lambda m: f"%{ord(m[0]):02x}", text)


class Teller:
    """What memory holds, as text both sides can read. `?` is what nobody filled or this cannot read."""

    def __init__(self, w):
        self.w, self.a, self.b = w, w.ark, w.blueprints
        self.names, self.props = {}, {}
        # A list longer than this is not written out.
        self.longest = 256
        # The things from the game's files this class was told the kind of, and whom to tell.
        self.told, self.tell = set(), lambda *_: None

    def prop(self, at):
        if at not in self.props:
            a = self.a
            kind = a.kind_of(at) or ""
            if not kind.endswith("Property"):
                raise Unanswered(f"a variable nobody could make: {a.label(at)}")
            of = {"kind": kind[1:], "offset": a.get(at, "UProperty", "Offset_Internal"), "size": a.get(at, "UProperty", "ElementSize"), "count": a.get(at, "UProperty", "ArrayDim"), "flags": a.get(at, "UProperty", "PropertyFlags")}
            if kind == "UBoolProperty":
                of["at"], of["mask"] = a.get(at, kind, "ByteOffset"), a.get(at, kind, "FieldMask")
            if kind == "UStructProperty":
                of["of"] = "F" + self.name(a.read(a.get(at, kind, "Struct") + a.layouts.field("UObject", "Name")[0], 8))
            if kind == "UArrayProperty":
                of["inner"] = a.get(at, kind, "Inner")
            if kind == "UObjectProperty":
                of["class"] = a.get(at, kind, "PropertyClass")
            self.props[at] = of
        return self.props[at]

    def name(self, raw):
        index, number = struct.unpack("<iI", raw)
        return self.a.name_of_index.get(index, f"name {index}") + (f"_{number - 1}" if number else "")

    def filled(self, at, size):
        return not HEAP <= at < HEAP + HEAP_SIZE or 0 not in self.a.filled[at - HEAP:at - HEAP + size]

    def value(self, prop, at):
        """The value of a variable whose first byte is at `at`."""
        p = self.prop(prop)
        kind, size = p["kind"], p["size"]
        if kind == "BoolProperty":
            at += p["at"]
            return ("T" if self.a.read(at, 1)[0] & p["mask"] else "F") if self.filled(at, 1) else QUIET
        if kind != "StructProperty" and not self.filled(at, size):  # of a struct each field is looked at by itself
            return QUIET
        if kind == "ArrayProperty":
            data, n = struct.unpack("<Qi", self.a.read(at, 12))
            each = self.prop(p["inner"])["size"]
            return "[" + ",".join(self.value(p["inner"], data + each * k) for k in range(n)) + "]" if n <= self.longest else QUIET
        decl = p.get("of") or KIND_DECL.get(kind)
        return self.typed(decl, at, size) if decl else QUIET

    def typed(self, decl, at, size):
        a = self.a
        decl = decl.removeprefix("const ")
        if size <= 0:  # the symbols do not say how much of it there is
            return QUIET
        # A struct is as well known as each of its fields: what lies between them nobody writes.
        kind = decl.split(" ")[0]
        whole = kind[0] == "F" and kind not in ("FName", "FString", "FText", "FTransform", "FScriptDelegate") and "*" not in decl and self.a.layouts.known(kind)
        if not whole and not self.filled(at, size):
            return QUIET
        raw = a.read(at, size)
        if decl.startswith("float"):
            return "f" + raw[3::-1].hex()
        if decl.startswith("double"):
            return "d" + raw[7::-1].hex()
        if decl.startswith("bool"):
            return "T" if raw[0] else "F"
        if decl.startswith("TEnumAsByte") or decl.startswith("enum "):
            return f"{raw[0]}"
        if "*" in decl and not (decl.startswith("TArray<") and size == 16) or decl.startswith(("TSubclassOf<", "TSubobjectPtr<")):
            return self.thing(struct.unpack("<Q", raw[:8])[0])
        if decl.startswith("TWeakObjectPtr<"):
            index, serial = struct.unpack("<ii", raw[:8])
            return self.thing(a.u64(a.object_slots + 16 * index) if index > 0 and serial else 0)
        if decl.startswith("FScriptDelegate"):
            index, serial = struct.unpack("<ii", raw[:8])
            return f"#{self.thing(a.u64(a.object_slots + 16 * index) if index > 0 and serial else 0)[1:]}{quoted(self.name(raw[8:16]))};"
        if decl.startswith("TArray<"):
            of = element_type(decl) or ("FScriptDelegate" if "FScriptDelegate" in decl else None)
            data, n = struct.unpack("<Qi", raw[:12])
            if not n:
                return "[]"
            each = self.size_of(of) if of else 0
            return "[" + ",".join(self.typed(of, data + each * k, each) for k in range(n)) + "]" if each and n <= self.longest else QUIET
        # A share of nothing, and an asset nobody named: each is nothing on both sides.
        if decl.startswith("TSharedPtr<") and not any(raw):
            return "-"
        if decl.startswith(("TAssetPtr<", "TAssetSubclassOf<")) and size == 32 and struct.unpack("<i", raw[:4])[0] <= 0:
            data, n = struct.unpack("<Qi", raw[16:28])
            return f"s{quoted(a.wide(data))};" if n > 1 else "-"
        word = decl.split(" ")[0]
        if word == "FName":
            return f"n{quoted(self.name(raw[:8]))};"
        if word == "FText":
            # Its words as they are now, when it has any: with one language they never change.
            said = struct.unpack("<Q", raw[0x18:0x20])[0]
            data, n = struct.unpack("<Qi", a.read(said, 12)) if said else (0, 0)
            return f"s{quoted(a.wide(data)) if n > 1 else ''};" if said else QUIET
        if word == "FString":
            data, n = struct.unpack("<Qi", raw[:12])
            return f"s{quoted(a.wide(data)) if n > 1 else ''};"
        if word == "FTransform":
            f = struct.unpack("<12f", raw[:48])
            part = lambda kind, names, v: f"({kind} " + ",".join(f"{n}=f{struct.pack('>f', x).hex()}" for n, x in zip(names, v)) + ")"
            return f"(Transform Rotation={part('Quat', 'XYZW', f[:4])},Translation={part('Vector', 'XYZ', f[4:7])},Scale3D={part('Vector', 'XYZ', f[8:11])})"
        form = next((WHOLE[k] for k in sorted(WHOLE, key=len, reverse=True) if re.match(re.escape(k) + r"\b", decl)), None)
        if form:
            return str(struct.unpack("<" + form, raw[:struct.calcsize(form)])[0])
        if word[0] == "F" and word != "FText" and a.layouts.known(word):
            return f"({word[1:]} " + ",".join(f"{n}={self.field(at, f)}" for n, f in a.layouts.of(word)[1].items() if n != "AlignmentDummy") + ")"
        return QUIET

    def size_of(self, decl):
        return {"float": 4, "int": 4, "unsigned int": 4, "unsigned char": 1, "bool": 1, "FName": 8, "FString": 16, "FScriptDelegate": 16, "double": 8}.get(decl) or (1 if decl.startswith("TEnumAsByte") else 8 if "*" in decl or decl.startswith(("TSubclassOf", "TWeak")) else
                16 if decl.startswith("TArray") else self.a.layouts.size(decl) if self.a.layouts.known(decl) else 0)

    def field(self, at, f):
        """A C++ field of the thing at `at`."""
        offset, size, bit, nbits, decl = f
        if nbits:
            offset += bit // 8
            if not self.filled(at + offset, 1):
                return QUIET
            v = self.a.read(at + offset, 1)[0] >> bit % 8 & (1 << nbits) - 1
            return ("T" if v else "F") if nbits == 1 else str(v)
        count = re.search(r"\[(\d+)\]$", decl)
        if count:
            n = int(count[1])
            return "{" + ",".join(self.typed(decl, at + offset + size // n * k, size // n) for k in range(n)) + "}" if n <= 64 else QUIET
        return self.typed(decl, at + offset, size)

    def thing(self, at):
        """An object, by the name both sides know it by."""
        if not at:
            return "@;"
        a = self.a
        if at in self.names:
            return f"@{self.names[at]};"
        if at in a.class_names:
            if (path := a.class_names[at]).startswith("/") and path not in self.told and self.w.cooked.packages.get(path):
                self.told.add(path)
                self.tell("line", "|".join([*self.w.cooked.chain(path), "U" + self.w.cooked.native(path)]))
            return f"@class {quoted(path)};"
        note = a.noted.get(at, "")
        if note.startswith("asset "):
            if (m := re.match(r"asset (\w+)'([^']*)'", note)) and m[2] not in self.told:
                self.told.add(m[2])
                self.tell("object", "asset " + m[2], "U" + m[1], "")
            return f"@asset {quoted(m[2] if m else note[6:])};"
        if note.startswith("enum /Game/"):
            if (path := note[5:]) not in self.told:
                self.told.add(path)
                self.tell("makes", path.split(".")[0])
            return f"@asset {quoted(path)};"
        if note.startswith("the default "):
            return f"@default {quoted(note[12:])};"
        try:
            kind = a.class_names.get(a.u64(at + 0x10)) if self.filled(at, 24) else None
        except UcError:  # a pointer to nothing that was made
            return QUIET
        if kind:
            return f"@new {quoted(kind)};"
        return f"@asset {quoted(note.split(' (')[0])};" if note.startswith("/") else QUIET


# Where a call leaves an answer: what was there before is not asked for.
ANSWERS = {("Array_Get", 2)}

# The place of a variable of no object at all: `-`, which the interpreter leaves alone and reads as nothing.
NOWHERE = (0, 0)


def own_name(name, class_path):
    """The compiler gives the variables it makes the same names in every class: those go by their class too, as in our interpreter."""
    return f"{name}@{class_path.rsplit('.', 1)[1]}" if re.match("(?i)(CallFunc|K2Node|Temp)_", name) else name


class Frame:
    def __init__(self, function, at, thing):
        self.function, self.at, self.thing, self.waiting, self.step = function, at, thing, None, 0


class Follower:
    """Follows the interpreter through every script it runs, from its reads of their bytecode."""

    def __init__(self, w):
        self.w, self.a, self.b, self.t = w, w.ark, w.blueprints, Teller(w)
        self.codes, self.paths, self.frames, self.steps, self.last = {}, {}, [], [], 0
        # What a run goes on with instead: an object after a statement that found none, and the way to go at a branch.
        self.gifts, self.turns, self.holds, self.turned = {}, {}, {}, []
        # A call that starts over because of a global takes back what it did, and so what is written of it.
        self.a.notes += [self.frames, self.steps, self.turned]
        self.a.hear("UObject::ProcessInternal", self._enter, self._leave)
        self.a.follow_scripts(self._read)
        # Told of every class one of whose scripts runs.
        self.met = lambda package: None
        # And of every function that runs, by its full path.
        self.looks = lambda path: None
        self.fresh()

    def fresh(self):
        self.frames.clear()
        self.steps.clear()
        self.turned.clear()
        self.last, self.covered, self.call = 0, set(), ""

    def code(self, path):
        """The tree of a function's script, by its full path."""
        if path not in self.codes:
            _, code, places = self.b.of(path.split(".")[0]).functions[path]
            self.codes[path] = S.Code(code, places)
        return self.codes[path]

    def _enter(self, a):
        frame = a.arg(1)
        node = a.get(frame, "FFrame", "Node")
        if node not in self.paths:
            self.paths[node] = a.noted[node][9:]
            self.met(self.paths[node].split(".")[0])
            self.looks(self.paths[node])
        path = self.paths[node]
        self.last = 0
        self.frames.append(Frame(path, frame, a.arg(0)))
        self.steps.append(">" + quoted(path.rsplit(".", 1)[1]))

    def _leave(self, *_):
        if self.frames:
            self._settle(self.frames.pop())
        self.steps.append("<")

    def _read(self, address):
        if address == self.last or not self.frames:
            return
        self.last = address
        frame = self.frames[-1]
        if not hasattr(frame, "base"):
            frame.base = self.a.u64(self.a.get(frame.at, "FFrame", "Node") + self.a.layouts.field("UFunction", "Script")[0])
            frame.code = self.code(frame.function)
        at = address - frame.base
        n = frame.code.statements.get(at)
        if n is None:
            return
        self._settle(frame)
        self.covered.add((frame.function, at))
        frame.waiting = n
        self.steps.append(str(at))
        frame.step = len(self.steps) - 1
        key = (frame.function, at)
        if key in self.turns and key not in self.turned:
            self.turned.append(key)
            if key in self.holds and self.pointer(frame, of := n.subs[-1].subs[0], frame.thing) == 0 and (spot := self.place(frame, of, frame.thing)) and spot != NOWHERE:
                self.a.write(spot[1], struct.pack("<Q", self.holds[key]))
            place = self.place(frame, n.subs[-1], frame.thing)
            if place and place != NOWHERE:
                p = self.t.prop(place[0])
                spot = place[1] + p["at"]
                old = self.a.read(spot, 1)[0] & ~p["mask"]
                self.a.write(spot, bytes([old | (p["mask"] if p["mask"] != 255 else 1) if self.turns[key] else old]))
        if len(self.steps) > STEPS:
            raise Unanswered("more steps than are followed")
        for thing, call in self._calls(n, None):
            self.call = S.called(call)
            # A library's functions never look at what they are called on, and some scripts call them on themselves.
            library = re.search(r"\.(\w+Library)\.\w+$", call.text) if call.op == S.FINAL and not thing else None
            on = f"@default U{library[1]};" if library else self.t.thing(frame.thing) if not thing else self.said(frame, thing)
            self.steps[-1] += f"!{quoted(self.call)}({on}" + "".join("|" + ("!" if (self.call, k) in ANSWERS else self.said(frame, x)) for k, x in enumerate(x for x in call.subs if not self._about_a_list(x))) + ")"

    def fields(self, struct_path):
        """The members of a struct, in the order a script lists them."""
        at = self.b.named(struct_path)
        return self.b.members(at) if self.a.kind_of(at) == "UScriptStruct" else []

    def _about_a_list(self, n):
        """What a list function is told of its list's type: the compiler puts it there, not the script."""
        return n.op == S.OBJECT and self.a.kind_of(self.b.named(n.text)) == "UArrayProperty"

    def _calls(self, n, thing):
        if n.op in (S.FINAL, S.VIRTUAL):
            yield thing, n
        for k, s in enumerate(n.subs):
            yield from self._calls(s, n.subs[0] if n.op in (S.CONTEXT, S.CONTEXT_SILENT) and k == 1 else None)

    def _settle(self, frame):
        n, frame.waiting = frame.waiting, None
        left = n.subs[0] if n is not None and n.op in S.CHANGES else self.answer_of(n) if n is not None else None
        if left is not None:
            place = self.place(frame, left, frame.thing)
            text = "-" if place == NOWHERE else QUIET if place is None else self.t.value(*place)
            at = frame.step  # its own step: a script it called may have a statement at the same place
            head, mark, calls = self.steps[at].partition("!")
            self.steps[at] = f"{head}={text}{mark}{calls}"
            gift = self.gifts.get((frame.function, n.at))
            if gift and text == "@;" and place:
                self.a.write(place[1], struct.pack("<Q", gift))

    def answer_of(self, n):
        """Where a statement that is only a call leaves its answer, if it is known to."""
        while n.op in (S.CONTEXT, S.CONTEXT_SILENT):
            n = n.subs[1]
        if n.op in (S.FINAL, S.VIRTUAL):
            args = [x for x in n.subs if not self._about_a_list(x)]
            return next((x for k, x in enumerate(args) if (S.called(n), k) in ANSWERS), None)

    # ---- what an expression means, without running it ----

    def place(self, frame, n, thing):
        """`(variable, address)` of what an expression names, or nothing."""
        a = self.a
        if n.op == S.LOCAL:
            prop = self.b.named(n.text)
            return prop, a.get(frame.at, "FFrame", "Locals") + self.t.prop(prop)["offset"]
        if n.op == S.OUT:
            prop, at = self.b.named(n.text), a.get(frame.at, "FFrame", "OutParms")
            while at:
                if a.get(at, "FOutParmRec", "Property") == prop:
                    return prop, a.get(at, "FOutParmRec", "PropAddr")
                at = a.get(at, "FOutParmRec", "NextOutParm")
        if n.op == S.INSTANCE:
            if not thing:
                return NOWHERE
            prop = self.b.named(n.text)
            return prop, thing + self.t.prop(prop)["offset"]
        if n.op in (S.CONTEXT, S.CONTEXT_SILENT):
            on = self.pointer(frame, n.subs[0], thing)
            return NOWHERE if on == 0 else self.place(frame, n.subs[1], on) if on else None
        if n.op == S.MEMBER:
            inside = self.place(frame, n.subs[0], thing)
            prop = self.b.named(n.text)
            return inside if inside in (None, NOWHERE) else (prop, inside[1] + self.t.prop(prop)["offset"])
        return None

    def pointer(self, frame, n, thing):
        if n.op == S.SELF:
            return frame.thing
        if n.op == S.OBJECT:
            return self.b.named(n.text)
        if n.op == S.INTERFACE:
            return self.pointer(frame, n.subs[0], thing)
        place = self.place(frame, n, thing)
        if place == NOWHERE:
            return 0
        if place and self.t.prop(place[0])["kind"] in ("ObjectProperty", "ClassProperty", "InterfaceProperty") and self.t.filled(place[1], 8):
            return self.a.u64(place[1])
        if place and self.t.prop(place[0])["kind"] == "WeakObjectProperty" and self.t.filled(place[1], 8):
            index, serial = struct.unpack("<ii", self.a.read(place[1], 8))
            return self.a.u64(self.a.object_slots + 16 * index) if index > 0 and serial else 0
        return None

    def said(self, frame, n):
        """An argument, or `?` when only running it tells."""
        fixed = S.constant(n)
        if fixed is not None:
            return ("T" if fixed else "F") if n.op in (S.TRUE, S.FALSE) else "f" + struct.pack(">f", fixed).hex() if n.op == S.FLOAT else str(fixed)
        if n.op == S.SELF:
            return self.t.thing(frame.thing)
        if n.op == S.OBJECT:
            return self.t.thing(self.b.named(n.text))
        if n.op == S.NO_OBJECT:
            return "@;"
        if n.op == S.NAME:
            number, word = n.text
            return f"n{quoted(word + (f'_{number - 1}' if number else ''))};"
        if n.op in (S.STRING, S.WIDE):
            return f"s{quoted(n.text)};"
        if n.op == S.TRANSLATED:  # what it reads in the game's own language, and the number it goes by in others
            return self.said(frame, n.subs[0])
        if n.op == S.DOUBLE:
            return "d" + struct.pack(">d", n.text).hex()
        if n.op == S.PLACE:
            part = lambda kind, names, v: f"({kind} " + ",".join(f"{k}=f{struct.pack('>f', x).hex()}" for k, x in zip(names, v)) + ")"
            return f"(Transform Rotation={part('Quat', 'XYZW', n.text[:4])},Translation={part('Vector', 'XYZ', n.text[4:7])},Scale3D={part('Vector', 'XYZ', n.text[7:])})"
        if n.op == S.STRUCT:
            fields = self.fields(n.text)
            return f"({n.text.rsplit('.', 1)[-1]} " + ",".join(f"{k}={self.said(frame, x)}" for k, x in zip(fields, n.subs)) + ")" if len(fields) == len(n.subs) else QUIET
        if n.op == S.SKIP_TO:
            return str(n.number)
        if n.op in (S.VECTOR, S.ROTATION):
            kind, names = ("Vector", "XYZ") if n.op == S.VECTOR else ("Rotator", ("Pitch", "Yaw", "Roll"))
            return f"({kind} " + ",".join(f"{k}=f{struct.pack('>f', v).hex()}" for k, v in zip(names, n.text)) + ")"
        if n.op == S.INTERFACE and (thing := self.pointer(frame, n, frame.thing)) is not None:
            return self.t.thing(thing)
        place = self.place(frame, n, frame.thing)
        return "-" if place == NOWHERE else self.t.value(*place) if place else QUIET


class Asker:
    def __init__(self, out):
        self.w = World()
        self.a, self.b, self.out = self.w.ark, self.w.blueprints, out
        # Every part with a place is built whole: scripts ask where things are.
        self.a.built_parts = re.compile(BUILT_PARTS.pattern + r"|U(Scene|Capsule|Sphere|Box|Arrow|SkeletalMesh|StaticMesh|ParticleSystem|PointLight|SpotLight|Audio|Brush)Component|U\w*(Fog|Light|PostProcess|Arrow|Billboard|Movement|Destructible|Spline)Component")
        self.f = Follower(self.w)
        self.defaults, self.parts, self.made_of = [], {}, set()
        self.animations, self.collections, self.shared = {}, [], {}
        self.a.animation = self.animation
        # The settings of whoever plays at this machine: nobody, so those it starts with.
        settings = construct(self.a, "UShooterGameUserSettings")
        self.a.call("UShooterGameUserSettings::SetToDefaults", settings)
        engine = self.a.u64(BASE + self.a.rva("GEngine"))
        self.a.set(engine, "UEngine", "GameUserSettings", settings)
        # The one world this engine runs.
        around = self.a.alloc(self.a.layouts.size("FWorldContext"), "FWorldContext")
        self.world_context = around
        for field, value in (("WorldType", 1), ("OwningGameInstance", self.a.get(self.w.world, "UWorld", "OwningGameInstance")), ("RunAsDedicated", 1), ("ThisCurrentWorld", self.w.world)):
            self.a.set(around, "FWorldContext", field, value)
        worlds = self.a.alloc(8, note="the worlds of the engine")
        self.a.write(worlds, struct.pack("<Q", around))
        self.a.set(engine, "UEngine", "WorldList", struct.pack("<Qii", worlds, 1, 1))
        # Nobody paused it, so its own clock and the wall's have run as long.
        self.a.set(self.w.world, "UWorld", "RealTimeSeconds", 1000.0)
        # Where nobody made water or anything else is the air of the whole map, which the world makes for itself.
        a = self.a
        physics = class_of(a, "UPhysicsSettings")
        construct(a, "UPhysicsSettings", before=lambda made: a.set(physics, "UClass", "ClassDefaultObject", made))
        a.set(self.w.world, "UWorld", "DefaultPhysicsVolume", construct(a, "ADefaultPhysicsVolume"))
        a.set(self.w.mode, "AShooterGameMode", "GameState", self.w.state)
        # Unless its command line says otherwise, a server puts together moves of players that belong together.
        a.set_global("GAllowServerCombineMoves", b"\1")
        self.a.make_default = self._default
        self.a.make_members = self.b.link_variables
        self.a.make_templates, self.a.make_copy = self._templates, self._from_template
        self.a.load_asset = self.loaded
        self.a.make_new, self.a.is_actor = self._new, self.w.is_actor
        if text_library.here():
            text_library.start(a)
        self.t = self.f.t
        self.f.met, self.f.looks, self.t.tell = self.met, self.looks, self.say

    def animation(self, path):
        """An animation, with how long it lasts. Its other fields are not loaded, so a read of one is an error."""
        if path not in self.animations:
            package, _, name = path.partition(".")
            self.w.cooked.read([package])
            at = self.w.cooked.packages[package]
            e = next((e for e in at["exports"] if e["name"] == name and e["class"] in ANIMATIONS), None) if at else None
            made = self.collection(path) if at else 0
            whole = self.loaded(e["class"], path, f"{e['class']}'{path}'") if e else 0
            if whole:
                made = whole
            elif e:
                a, kind = self.a, "U" + e["class"]
                made = a.alloc(max(0x400, a.layouts.size(kind)), note=f"asset {e['class']}'{path}'", zero=False, keep=True)
                a.write(made, struct.pack("<Q", BASE + a.table_of(kind)))
                a.set(made, kind, "ObjectFlags", 0)
                a.set(made, kind, "Class", class_of(a, kind))
                # One that leaves its length out lasts as long as ARK's constructor says: not at all.
                a.set(made, kind, "SequenceLength", next((p["value"] for p in e["props"] if p["name"] == "SequenceLength"), 0.0))
            self.animations[path] = made
        return self.animations[path]

    def loaded(self, kind, path, reference):
        """An asset as its class's constructor and then its own file leave it."""
        return self.w.loaded(kind, path, reference)

    def collection(self, path):
        """The numbers and colours materials share, and what this world has made of them: so far what the file says."""
        a, package = self.a, path.split(".")[0]
        e = next((e for e in self.w.cooked.packages[package]["exports"] if e["class"] == "MaterialParameterCollection"), None)
        if not e:
            return 0
        kind, held = "UMaterialParameterCollection", "UMaterialParameterCollectionInstance"
        lists = {p["name"]: p["value"] for p in e["props"]}
        made = a.alloc(a.layouts.size(kind), kind, note=f"asset {e['class']}'{path}'", keep=True)
        a.set(made, kind, "Class", class_of(a, kind))
        for field, of in (("ScalarParameters", "FCollectionScalarParameter"), ("VectorParameters", "FCollectionVectorParameter")):
            put(a, made, kind, field, 0, lists.get(field, []))
        here = a.alloc(a.layouts.size(held), held, note="what this world has of " + path, keep=True)
        a.set(here, held, "Class", class_of(a, held))
        a.set(here, held, "Collection", made)
        a.set(here, held, "World", self.w.world)
        self.collections.append(here)
        self._sync_collections()
        self.shared[made] = path
        return made

    def _sync_collections(self):
        if not self.collections:
            return
        a = self.a
        room = a.alloc(8 * len(self.collections), note="the collections of the world", keep=True)
        a.write(room, struct.pack(f"<{len(self.collections)}Q", *self.collections))
        a.set(self.w.world, "UWorld", "ParameterCollectionInstances", struct.pack("<Qii", room, len(self.collections), len(self.collections)))

    def say(self, *cells):
        self.out.write("\t".join(map(str, cells)) + "\n")

    # ---- one class ----

    def ask_class(self, package, native, scripts):
        a = self.a
        mark, before = a.mark(), dict(self.t.names)
        self.assets_before = dict(a.assets)
        a.kept_by_thread.clear()
        self.t.told.clear()
        # A script's own line comes after its class's, and both are said even when the class cannot be made.
        self.w.cooked.read([package])
        placed = []
        chain = self.w.cooked.chain(package)
        native = native or self.b.native_class(self.w.cooked.native(package))
        self.say("package", package, native, "|".join(chain))
        # Whose scripts these are decides whose program they run in: what only a player's own does counts with a moving body's
        # and with client-only scripts.
        is_moving = scripts is None
        S.Code.server = not is_moving
        # `USkeletalMeshComponent::TickComponentInternal` has this up while a body's blueprint runs.
        a.set_global("GIsUpdatingFastPathAnimations", bytes([is_moving]))
        if is_moving:
            scripts = carried(self.b, package)
            nodes = {m[1] for p in chain for of in self.b.of(p).variables.values() for v in of if (m := re.match(r"AnimGraphNode_(\w+?)_[0-9A-F]{32}$", v[0]))}
            self.say("carries", len(scripts), "|".join(chain[1:]), " ".join(sorted(nodes & MEETS_WORLD)) or "touches nothing")
            for path in sorted({path for p in chain for path in animations_named(self.b, self.w.cooked, p)}):
                if self.animation(path):
                    self.say("animation", path)
        try:
            self.standing, self.others, self.made_of, self.sits_on = [], {}, set(chain), ""
            self.f.paths.clear()
            if native == "ALevelScriptActor":
                placed = self.place(package)
            made = self.w.thing(native, package)
            self.thing, self.kind, self.package = made, native, package
            self.t.names[made] = "self"
            self.t.names[self.w.world] = "World"
            self.t.names[self.w.data], self.of_data = "GameData", set()
            for called, at, of in (("GameState", self.w.state, "AShooterGameState"), ("GameMode", self.w.mode, "AShooterGameMode"), ("WorldSettings", self.w.settings, "APrimalWorldSettings")):
                self.t.names[at] = called
                self.tell_state(called, at, of)
            for path in dict.fromkeys(m[1] for p in chain for r in self.w.cooked.packages[p]["refs"] if (m := re.match(r"MaterialParameterCollection'([^']+)'", r))):
                if shared := self.animation(path):
                    self.t.told.add(path)
                    self.tell_state("asset " + path, shared, "UMaterialParameterCollection")
            self._sync_collections()
            self.parts.clear()
            for called, at, of, blueprint in placed:
                self.furnish(called, at, of, blueprint)
                self.stand(called, at, of, (1500.0, -3000.0, 600.0))
                self.tell_state(called, at, of, blueprint)
            self.furnish("self", made, native, package)
            self.stand("self", made, native, (1200.0, -3400.0, 560.0))
            self.tell_state("self", made, native, package)
            if self.sits_on:
                self.say("set", "self", "Owner", f"@{quoted(self.sits_on)};")
            for name, *place in self.standing:
                self.say("stands", name, *place)
        except FAULTS as e:
            for name in scripts:
                self.say("script", name)
                self.say("blocked", f"making its object: {reason(e)}")
            return
        finally:
            if "made" not in locals():
                a.release(mark)
        client_only = getattr(self, "_client_only", None)
        if client_only is None:
            client_only = self._client_only = client_only_set()
        for name in scripts:
            S.Code.server = not is_moving and (package, name) not in client_only
            vp = 0 if S.Code.server else self.w.viewport
            a.set(self.w.engine, "UEngine", "GameViewport", vp)
            a.set(self.world_context, "FWorldContext", "GameViewport", vp)
            self.say("script", name)
            try:
                self.ask_script(name)
            except FAULTS as e:
                self.say("blocked", reason(e))
            finally:
                a.work_limit = 0
        self.forget_defaults()
        a.assets = self.assets_before
        self.t.names = before
        a.release(mark)

    def met(self, blueprint):
        """Says once for each class asked about that the scripts of another one are needed too."""
        if blueprint not in self.made_of:
            self.made_of.add(blueprint)
            self.say("makes", "|".join(self.w.cooked.chain(blueprint)))

    def looks(self, path):
        """Says what the game's own data holds in the variables a function names. All of it would be thousands of lines."""
        for _, what in self.b.of(path.split(".")[0]).functions[path][2]:
            field = what[len(OF_DATA):] if isinstance(what, str) and what.startswith(OF_DATA) else READS_DATA.get(str(what).rsplit(".", 1)[-1], "")
            if field and field not in self.of_data and (f := self.a.layouts.of("UPrimalGameData")[1].get(field)):
                if not self.of_data:
                    self.say("object", "GameData", "UPrimalGameData", "")
                self.of_data.add(field)
                self.t.longest = 20000
                self.say("set", "GameData", field, self.t.field(self.w.data, f))
                self.t.longest = 256

    def _default(self, cls):
        """Makes the default object of a class, when ARK's code first asks for it. It goes with the class now asked about."""
        a, at = self.a, cls + self.a.default_at
        name = a.class_names[cls]
        self.defaults.append(cls)
        texts, a.texts = a.texts, False
        # Its own constructor may look at it too: then it is the very object being built, as in the engine.
        try:
            if name.startswith("/"):
                self.w.cooked.read([name])
                made = self.w.thing(self.b.native_class(self.w.cooked.native(name)), name)
            else:
                made = construct(a, name, before=lambda made: a.set(cls, "UClass", "ClassDefaultObject", made))
        except BaseException:
            a.unfill(at, 8)
            raise
        finally:
            a.texts = texts
        a.set(cls, "UClass", "ClassDefaultObject", made)
        a.set(made, "UObject", "Outer", 0)  # the file it is from, which no script asks for
        self.t.names[made] = "default " + name
        # What a script reads of it is there on both sides, and is told where every run that sees it starts from.
        blueprint = name if name.startswith("/") else ""
        try:
            if blueprint:
                self.met(name)
            self.tell_state("default " + name, made, self.b.native_class(self.w.cooked.native(name)) if blueprint else name, blueprint)
        except FAULTS as e:
            self.say("without", "default " + name, reason(e))
        return made

    def _new(self, cls):
        """An object a script makes, with its parts knowing whose they are."""
        a = self.a
        made, name = self.w.new(cls), a.class_names[cls]
        blueprint = name if name[0] == "/" else ""
        if blueprint:
            # A spawned actor inherits its construction components. Their classes
            # must be present on both sides even when no script names them.
            for package in component_packages(self.w.cooked, blueprint):
                self.w.cooked.all_here(package)
                self.met(package)
            self.met(blueprint)
        self.furnish("new", made, self.b.native_class(self.w.cooked.native(name)) if blueprint else name, blueprint)
        self.parts.pop(made, None)
        return made

    def _templates(self, cls):
        """The parts a Blueprint's scripts can add, by name, for as long as this program runs. Only copies are looked into."""
        a, made = self.a, []
        package = a.class_names[cls]
        self.w.cooked.read([package])
        for e in self.w.cooked.packages[package]["templates"]:
            one = a.alloc(a.layouts.size("UActorComponent"), "UActorComponent", note=f"part {e['name']} of {package}", zero=False, keep=True)
            a.set(one, "UActorComponent", "Name", name_bytes(a, e["name"]))
            a.templates[one] = package, e
            made.append(one)
        room = a.alloc(8 * len(made) or 8, note=f"parts of {package}", keep=True)
        a.write(room, struct.pack(f"<{len(made)}Q", *made))
        a.set(cls, "UBlueprintGeneratedClass", "ComponentTemplates", struct.pack("<Qii", room, len(made), len(made)))

    def _from_template(self, template, outer):
        a, (package, e) = self.a, self.a.templates[template]
        refs = self.w.cooked.packages[package]["refs"]
        blueprint = next((class_package(r) for r in refs if r.rstrip("'").endswith("." + e["class"]) and "/Game/" in r), "")
        made = self._new(self.w.blueprint_class(blueprint) if blueprint else class_of(a, self.b.native_class(e["class"])))
        kind = self.b.native_class(self.w.cooked.native(blueprint)) if blueprint else self.b.native_class(e["class"])
        apply(a, made, kind, {(p["name"], p["index"]): p for p in e["props"]})
        if blueprint:
            self.b.fill(made, blueprint, {**self.w.cooked.defaults(blueprint), **{(p["name"], p["index"]): p for p in e["props"]}})
        a.set(made, kind, "Outer", outer)
        if "UActorComponent" in self.b.native_chain(kind):
            a.set(made, "UActorComponent", "CachedOwner", outer)
            a.set(made, "UActorComponent", "bHasCachedOwner", 1)
        return made

    def forget_defaults(self, since=0):
        """Takes back the default objects made after the first `since`, and says whose they were."""
        made = self.defaults[since:]
        for cls in made:
            if self.t.filled(cls + self.a.default_at, 8):
                self.t.names.pop(self.a.u64(cls + self.a.default_at), None)
                self.a.unfill(cls + self.a.default_at, 8)
        del self.defaults[since:]
        return made

    def place(self, package):
        """Makes what stands in a level that its script speaks of: `(name, object, C++ class, Blueprint)` of each."""
        a, out, level = self.a, [], self.w.cooked.packages[package]
        self.w.cooked.all_here(package)
        for name, of in level["placed"].items():
            kind = of["class"]
            blueprint = next((class_package(r) for r in level["refs"] if r.rstrip("'").endswith("." + kind) and "/Game/" in r), "")
            reference = f"{name} ({kind})"
            try:
                if blueprint:
                    self.w.cooked.read([blueprint])
                    native = self.b.native_class(self.w.cooked.native(blueprint))
                    made = self.w.thing(native, blueprint)
                else:
                    native = self.b.native_class(kind)
                    made = self.w.made(native, {})
                for prop in of["props"]:
                    try:
                        apply(a, made, native, {(prop["name"], prop["index"]): prop})
                    except FAULTS:
                        pass
                if native[0] == "A":
                    a.set(made, native, "Outer", self.w.level)
            except FAULTS as e:
                self.say("without", reference, reason(e))
                continue
            a.assets[reference] = made
            self.t.names[made] = "level." + name
            out.append(("level." + name, made, native, blueprint))
        return out

    def furnish(self, name, at, kind, package):
        """What the engine gives an object when it comes into the world: the parts its Blueprint lists, and for each part
        who has it and which world it is in."""
        a = self.a
        for p in self.w.cooked.chain(package) if package else ():
            for offset, field, prop_kind, count, holds in self.b.lay_out(p)[1]:
                if prop_kind == "ObjectProperty" and count == 1 and not self.t.filled(at + offset, 8):
                    try:
                        cls = self.b.named(holds)
                        of = a.class_names.get(cls)
                        if of and of[0] == "/":
                            self.w.cooked.read([of])
                            part = self.w.thing(self.b.native_class(self.w.cooked.native(of)), of)
                        elif of:
                            part = self.w.made(of, {})
                        else:
                            continue
                    except FAULTS:
                        continue
                    a.write(at + offset, struct.pack("<Q", part))
                    self.parts.setdefault(at, []).append((f"{name}.{field}", part))
        for field, f in a.layouts.of(kind)[1].items():
            if f[1] == 8 and ("Component *" in f[4] or "TSubobjectPtr" in f[4]) and self.t.filled(at + f[0], 8) and (to := a.u64(at + f[0])) and HEAP <= to < a.top:
                self.parts.setdefault(at, []).append((f"{name}.{field}", to))
        for _, part in self.parts.get(at, ()):
            of = a.class_names.get(a.u64(part + 0x10)) if self.t.filled(part, 24) else None
            native = of if of and of[0] != "/" else self.b.native_class(self.w.cooked.native(of)) if of else ""
            if native and "CachedOwner" in a.layouts.of(native)[1] and self.t.filled(part, a.layouts.size("UActorComponent")):
                for field, value in (("Outer", at), ("CachedOwner", at), ("bHasCachedOwner", 1), ("World", self.w.world)):
                    a.set(part, native, field, value)
                # Coming into the world an actor looks through its parts for the one with its stats and the one with its things.
                for field, of in (("MyCharacterStatusComponent", "UPrimalCharacterStatusComponent"), ("MyInventoryComponent", "UPrimalInventoryComponent")):
                    if field in a.layouts.of(kind)[1] and of in self.b.native_chain(native) and self.t.filled(at + a.layouts.field(kind, field)[0], 8):
                        had, first = a.get(at, kind, field), "CharacterStatusComponentPriority"
                        if not had or first in a.layouts.of(native)[1] and a.get(had, of, first) < a.get(part, of, first):
                            a.set(at, kind, field, part)
                            if first in a.layouts.of(native)[1]:
                                self.begin_stats(part, native)
        if "MyHUD" in a.layouts.of(kind)[1] and (screen := self.another(self.w.blueprint_class("/Script/ShooterGame.ShooterHUD"))):
            a.set(at, kind, "MyHUD", screen)  # what a player's own scripts draw on
        if name == "self" and "bIsInstanced" in a.layouts.of(kind)[1] and "TreeAsset" in a.layouts.of(kind)[1]:
            self.plant(at, kind)
        if "WidgetTree" in a.layouts.of(kind)[1] and not a.get(at, kind, "WidgetTree"):
            a.set(at, kind, "WidgetTree", self.w.made("UWidgetTree", {}))  # what is on it is only seen
        if name == "self" and kind[0] == "U" and "IsInAnimationState" in a.layouts.of(kind)[1] and (body := self.another(self.w.blueprint_class(DODO))):
            a.set(at, kind, "Pawn", body)  # a state is always some creature's
        if name == "self" and package and any(self._is(self.w.blueprint_class(package), of) for of in ("UMissionModuleBase", "UNewMissionModuleBase")) and (mission := self.another(self.w.blueprint_class("/Script/ShooterGame.MissionType_ModularMissionBase"))):
            a.set(at, kind, "Outer", mission)  # a part of a mission's plan
            if "MyOuter" in a.layouts.of(kind)[1]:
                a.set(at, kind, "MyOuter", mission)
        if name == "self" and self._is(class_of(a, kind), "UPrimalItem") and (body := self.another(self.w.blueprint_class("/Script/ShooterGame.ShooterCharacter"))):
            # Somebody has it, and is who had it last.
            if not a.get(body, "APrimalCharacter", "MyInventoryComponent"):
                bag = self.w.made("UPrimalInventoryComponent", {})
                for field, value in (("Outer", body), ("CachedOwner", body), ("bHasCachedOwner", 1), ("World", self.w.world)):
                    a.set(bag, "UPrimalInventoryComponent", field, value)
                a.set(body, "APrimalCharacter", "MyInventoryComponent", bag)
                called = self.t.names[bag] = f"{self.t.names[body]}.MyInventoryComponent"
                self.tell_state(called, bag, "UPrimalInventoryComponent")
                self.say("set", self.t.names[body], "MyInventoryComponent", f"@{called};")
            a.set(at, kind, "OwnerInventory", weak(a, a.get(body, "APrimalCharacter", "MyInventoryComponent")))
            a.set(at, kind, "LastOwnerPlayer", weak(a, body))
        if name == "self" and kind[0] == "U" and "OwnerActor" in a.layouts.of(kind)[1] and "MeshContext" not in a.layouts.of(kind)[1] and (body := self.another(self.w.blueprint_class(DODO))):
            a.set(at, kind, "OwnerActor", body)
        if name == "self" and kind[0] == "U" and "RequiredBones" in a.layouts.of(kind)[1]:
            self.embody(at, kind, package)
        if kind[0] == "U" and "CachedOwner" in a.layouts.of(kind)[1] and not (self.t.filled(at + a.layouts.field(kind, "CachedOwner")[0], 8) and a.get(at, kind, "CachedOwner")):
            owner = self.another(self.w.blueprint_class(DODO)) if name == "self" else 0
            # StaticConstructObject supplies the actual outer after furnishing a new component.
            # Caching a null owner here prevents native GetOwner from following that outer.
            for field, value in (("Outer", owner), ("CachedOwner", owner), ("bHasCachedOwner", bool(owner)), ("World", self.w.world)):
                a.set(at, kind, field, value)

    def begin_stats(self, part, native):
        """Its stats as they start, the way `UPrimalCharacterStatusComponent::InitializeComponent` leaves them: full, but no torpor and nothing carried."""
        a = self.a
        most = [a.get(part, native, "MaxStatusValues", k) for k in range(12)]
        for k, v in enumerate(most):
            a.set(part, native, "CurrentStatusValues", 0.0 if k in (2, 7) else v, k)
        for field, value in (("OriginalMaxTorpor", most[2]), ("DefaultMaxOxygen", most[3]), ("bServerFirstInitialized", 1), ("bInitializedMe", 1)):
            a.set(part, native, field, value)

    def plant(self, at, kind):
        """A node with scripts is made anew for each tree that runs, and belongs to what runs it: a part of somebody's mind."""
        a = self.a
        mind = self.another(self.w.blueprint_class("/Script/ShooterGame.PrimalDinoAIController"))
        runs = self.w.made("UBehaviorTreeComponent", {})
        for field, value in (("Outer", mind), ("CachedOwner", mind), ("bHasCachedOwner", 1), ("World", self.w.world)):
            a.set(runs, "UBehaviorTreeComponent", field, value)
        # One tree runs, with nothing in it but the node.
        one = a.alloc(a.layouts.size("FBehaviorTreeInstance"), note="the running tree")
        a.set(runs, "UBehaviorTreeComponent", "InstanceStack", struct.pack("<Qii", one, 1, 1))
        a.set(runs, "UBehaviorTreeComponent", "ActiveInstanceIdx", 0)
        self.t.names[runs] = "self.runs"
        self.tell_state("self.runs", runs, "UBehaviorTreeComponent")
        a.set(at, kind, "Outer", runs)
        a.set(at, kind, "bCreateNodeInstance", 1)
        a.set(at, kind, "bIsInstanced", 1)

    def embody(self, at, kind, package):
        """What moves a body sits on that body, and the body on somebody: of the first class its scripts take its owner for."""
        a, somebody = self.a, 0
        takes = [n.text for path in self.b.of(package).functions for statement in self.f.code(path).statements.values() for n in self.f.code(path).inside(statement) if n.op == S.CAST]
        for path in dict.fromkeys(takes):
            cls = self.b.named(path)
            if cls in a.class_names and self._is(cls, "AActor") and (somebody := self.another(cls)):
                break
        somebody = somebody or self.another(self.w.blueprint_class(DODO))
        body = next((part for of, part in self.parts.get(somebody, ()) if of.endswith(".Mesh") and self.t.filled(part, a.layouts.size("USkinnedMeshComponent"))), 0)
        if not body:
            body = self.w.made("USkeletalMeshComponent", {})
            for field, value in (("Outer", somebody), ("CachedOwner", somebody), ("bHasCachedOwner", 1), ("World", self.w.world)):
                a.set(body, "USkeletalMeshComponent", field, value)
            self.t.names[body] = "self.body"
            self.tell_state("self.body", body, "USkeletalMeshComponent")
        a.set(at, kind, "Outer", body)
        a.set(body, "USkeletalMeshComponent", "AnimScriptInstance", at)
        self.sits_on = self.t.names[body]

    def _is(self, cls, native):
        while cls:
            if self.a.class_names.get(cls) == native:
                return True
            cls = self.a.get(cls, "UClass", "SuperStruct")
        return False

    def stand(self, name, at, kind, place):
        """Puts an actor somewhere: its first part with a place is there, turned a quarter right."""
        a = self.a
        if kind[0] != "A":
            return
        root = a.get(at, kind, "RootComponent")
        if not root or not self.t.filled(root + a.layouts.field("USceneComponent", "ComponentToWorld")[0], 48):
            return
        given = a.alloc(32, note="which way it looks")
        a.write(given, struct.pack("<3f", 0, 90, 0))
        a.call("FRotator::Quaternion", given, given + 16)
        a.set(root, "USceneComponent", "ComponentToWorld", a.read(given + 16, 16) + struct.pack("<8f", *place, 0, 1, 1, 1, 0))
        a.set(root, "USceneComponent", "RelativeLocation", struct.pack("<3f", *place))
        a.set(root, "USceneComponent", "RelativeRotation", struct.pack("<3f", 0, 90, 0))
        self.standing.append((name, *place))
        # And what hangs on it is where that puts it, as it is once an actor is in the world.
        for _, part in self.parts.get(at, ()):
            of = a.class_names.get(a.u64(part + 0x10)) if self.t.filled(part, 24) else None
            native = of if of and of[0] != "/" else self.b.native_class(self.w.cooked.native(of)) if of else ""
            if native and "USceneComponent" in self.b.native_chain(native) and self.t.filled(part + a.layouts.field("USceneComponent", "AttachParent")[0], 8) and a.get(part, "USceneComponent", "AttachParent"):
                try:
                    a.call("USceneComponent::UpdateComponentToWorld", part, 0)
                except FAULTS:
                    continue

    def tell_state(self, name, at, kind, package=""):
        a = self.a
        parts = []
        for called, part in self.parts.get(at, ()):
            if part not in self.t.names and self.t.filled(part, 24):
                self.t.names[part] = called
                parts.append((called, part, a.class_names[a.u64(part + 0x10)]))
        self.say("object", name, package or kind, "|".join(self.w.cooked.chain(package)) if package else "")
        for field, f in a.layouts.of(kind)[1].items():
            if f[0] < a.layouts.size("UObject"):
                continue
            if "*" in f[4] or "TSubobjectPtr" in f[4]:
                to = a.u64(at + f[0]) if f[1] == 8 and self.t.filled(at + f[0], 8) else 0
                if to and to not in self.t.names and HEAP <= to < a.top and self.t.filled(to, 24) and (of := a.class_names.get(a.u64(to + 0x10))) and of[0] in "UA":
                    self.t.names[to] = f"{name}.{field}"
                    parts.append((f"{name}.{field}", to, of))
            text = self.t.field(at, f)
            if text not in (QUIET, "0", "F", "f00000000", "@;", "[]", "nNone;", "s;", "d0000000000000000"):
                self.say("set", name, field, text)
        if name == "self" and self.t.filled(at + a.layouts.field("UObject", "Outer")[0], 8) and (inside := a.get(at, "UObject", "Outer")) in self.t.names:
            self.say("set", name, "Outer", self.t.thing(inside))
        for p in self.w.cooked.chain(package) if package else ():
            for offset, field, *_ in self.b.lay_out(p)[1]:
                prop = self.b.things[f"{self.b.class_path(p)}.{field}"]
                for k in range(self.t.prop(prop)["count"]):
                    text = self.t.value(prop, at + offset + self.t.prop(prop)["size"] * k)
                    self.say("set", name, own_name(field, self.b.class_path(p)) + (f"[{k}]" if k else ""), text)
        for part, to, of in parts:
            native = of if of[0] != "/" else self.b.native_class(self.w.cooked.native(of))
            if self.t.filled(to, a.layouts.size(native)):
                self.tell_state(part, to, native, of if of[0] == "/" else "")
            else:
                self.say("object", part, of, "")

    # ---- one script ----

    def ask_script(self, name):
        a = self.a
        functions = self.b.of(self.package).functions
        path = f"{self.b.class_path(self.package)}.{name}" if functions else None
        if path not in functions:
            raise Unanswered("the class's file has no such function")
        function = self.b.named(path)
        if a.kind_of(function) != "UFunction":
            raise Unanswered(a.label(function))
        code = self.f.code(path)
        reachable = code.reach()
        need = {(path, at) for at in reachable}
        starts, graph = [(path, None)], None
        waiting = list(code.graph_calls(reachable))
        seen = set()
        while waiting:
            graph_name, entry = waiting.pop()
            if entry in seen:
                continue
            seen.add(entry)
            graph = f"{self.b.class_path(self.package)}.{graph_name}"
            if graph not in self.b.of(self.package).functions:
                raise Unanswered(f"no {graph_name} in the class's own file")
            inside = self.f.code(graph)
            found = inside.reach(0) | inside.reach(entry)
            need |= {(graph, at) for at in found}
            # What a latent action goes on with is started by itself.
            for later in inside.later(found):
                if later not in seen:
                    waiting.append((graph_name, later))
                    starts.append((graph, later))
        asked, stops, how = set(), {}, {}
        self.runs = self.tried = 0

        a.work, a.work_limit = 0, WORK

        def one(start, entry, case, given=()):
            """Asks once more; whether it reached anything new."""
            if a.work >= a.work_limit:
                stops["not asked with every input: each takes long, and its work was up"] = 1
                return False
            self.tried += 1
            seed = self.tried
            try:
                got = self.run(start, entry, case, seed, given)
            except FAULTS as e:
                got = (reason(e),)
            if got[0] is not None:
                stops[got[0]] = stops.get(got[0], 0) + 1
                return False
            fresh = (got[1] & need) - asked
            if fresh or self.runs < 4:
                asked.update(fresh)
                self.runs += 1
                self.tell_run(start, entry, case, seed, got, given)
                how.update(dict.fromkeys(fresh, (start, entry, case, given)))
            return bool(fresh)
        for start, entry in starts:
            inputs = self.inputs(start, path, graph, need)
            for case in self.cases(inputs, lambda: need - asked):
                one(start, entry, case)
        # What no input reaches, other answers do: from the run that came to a branch, once with an object wherever a call
        # or a cast found none, and then with the branch going the other way.
        done, objects = set(), {}
        while need - asked and self.tried < TRIES and a.work < a.work_limit:
            shut = next((x for x in self.shut(need, asked) if x[:2] not in done), None)
            if not shut:
                break
            done.add(shut[:2])
            start, entry, case, given = how[shut[:2]]
            of = {g for g in given if g[0] in "th"}
            if shut[0] not in objects:
                objects[shut[0]] = self.objects(shut[0], need)
            more = of | {g for g in given if g[0] == "g"} | objects[shut[0]]
            if more != set(given) and one(start, entry, case, tuple(sorted(more))) and shut[2] in asked:
                continue
            turn = ("t", shut[0].rsplit(".", 1)[1].lower(), shut[1], shut[3], shut[0])
            if one(start, entry, case, tuple(sorted(more | {turn}))) or one(start, entry, case, (*given, turn)):
                continue
            if thing := self.asked_of(shut[0], shut[1]):
                one(start, entry, case, tuple(sorted(more | {turn, ("h", *turn[1:3], thing, shut[0])})))
        runs, tried, a.work_limit = self.runs, self.tried, 0
        self.say("asked", len(asked), len(need), runs, tried)
        if need - asked:
            self.say("closed", *self.closed(need, asked))
        for why, n in sorted(stops.items(), key=lambda x: -x[1])[:6]:
            self.say("stop", n, why)

    def shut(self, need, asked):
        """`(script, branch, where it never went, what it would have to be)` of every branch that only ever went one way."""
        for path, at in sorted(asked):
            code = self.f.code(path)
            n = code.statements[at]
            if n.op in (S.JUMP_IF_NOT, S.POP_IF_NOT):
                on = (path, code.after[at])
                if on in need - asked:
                    yield path, at, on, True
                elif n.op == S.JUMP_IF_NOT and (path, n.number) in need - asked:
                    yield path, at, (path, n.number), False
                elif n.op == S.POP_IF_NOT and on in asked:
                    yield path, at, None, False

    def objects(self, path, need):
        """An object for every call and cast of a script that can find none."""
        out, code = set(), self.f.code(path)
        for at, n in code.statements.items():
            left = n.subs[0] if n.op in S.LETS else self.f.answer_of(n)
            if (path, at) not in need or left is None or left.op not in (S.LOCAL, S.INSTANCE) or not re.match("CallFunc_|K2Node_", left.text.rsplit(".", 1)[1]):
                continue
            try:
                p = self.t.prop(self.b.named(left.text))
                if p["kind"] == "ObjectProperty" and any(c.op in (S.CAST, S.FINAL, S.VIRTUAL) for c in code.inside(n)) and p["class"] in self.a.class_names:
                    if thing := self.another(p["class"]):
                        out.add(("g", path.rsplit(".", 1)[1].lower(), at, thing, path))
            except FAULTS:
                continue
        return out

    def asked_of(self, path, at):
        """An object of the class whose own flag a branch looks at, for where the variable that leads there holds none."""
        on = self.f.code(path).statements[at].subs[-1]
        if on.op not in (S.CONTEXT, S.CONTEXT_SILENT):
            return 0
        of = on.subs[0]
        while of.op in (S.CONTEXT, S.CONTEXT_SILENT):
            of = of.subs[1]
        if of.op not in (S.LOCAL, S.INSTANCE, S.OUT):
            return 0
        try:
            p = self.t.prop(self.b.named(of.text))
            return self.another(p["class"]) if p["kind"] == "ObjectProperty" and p["class"] in self.a.class_names else 0
        except FAULTS:
            return 0

    def closed(self, need, asked):
        """The branches that only ever went one way, each by the call its answer comes from and what it never was."""
        out = []
        for path, at in sorted(asked):
            code = self.f.code(path)
            n = code.statements[at]
            if n.op not in (S.JUMP_IF_NOT, S.POP_IF_NOT):
                continue
            went = (path, code.after[at]) in asked
            if went if n.op == S.POP_IF_NOT else went and (path, n.number) in asked:
                continue
            on = n.subs[-1]
            while on.op in (S.CONTEXT, S.CONTEXT_SILENT):
                on = on.subs[1]
            of = S.called(on) if on.op in (S.FINAL, S.VIRTUAL) else str(on.text).rsplit(".", 1)[-1]
            made = [m for m in code.statements.values() if m.op in S.LETS and m.subs[0].text == on.text and on.op in (S.LOCAL, S.OUT)]
            calls = [S.called(c) for m in made for _, c in self.f._calls(m.subs[1], None)]
            cast = [c for m in made for c in code.inside(m.subs[1]) if c.op == 0x38]
            out.append(f"{calls[0] if calls else 'a cast' if cast else 'its own ' + of} is never {'false' if went else 'true'}")
        return out

    def tell_run(self, start, entry, case, seed, got, given=()):
        self.say("run", start.rsplit(".", 1)[1], "" if entry is None else entry, seed, *(f"{where}{quoted(name)}={text}" for where, name, _, _, text in case),
                 *(f"{what}:{quoted(of)}:{at}={self.t.thing(v) if what in 'gh' else 'T' if v else 'F'}" for what, of, at, v, *_ in given))
        self.say("did", *got[2])
        self.say("gave", *got[3])

    def inputs(self, start, path, graph, need):
        """What can be varied: the parameters of the function started and the variables the script reads of its own object."""
        numbers, names, self.casts, out = set(), set(), [], []
        reads = {}
        for of in {path, graph} - {None}:
            code = self.f.code(of)
            for at in sorted(at for p, at in need if p == of):
                for n, own in self._own(code.statements[at], True):
                    if S.constant(n) is not None and n.op not in (S.TRUE, S.FALSE):
                        numbers.add(S.constant(n))
                    elif n.op == S.NAME:
                        names.add(n.text[1])
                    elif n.op == S.CAST and n.text not in self.casts:
                        self.casts.append(n.text)
                    elif n.op == S.INSTANCE and own:
                        reads.setdefault(n.text)
        if start != graph:
            for name, kind, count, marks, holds in self.b.of(self.package).variables.get(start, ()):
                if marks & PARM and not marks & RETURNED:
                    out.append(("p:", name, self.b.named(f"{start}.{name}")))
        for each in reads:
            out.append(("v:", own_name(each.rsplit(".", 1)[1], each.rsplit(".", 1)[0]), self.b.named(each)))
        found = []
        for where, name, prop in out:
            try:
                p = self.t.prop(prop)
            except Unanswered:
                continue
            tries = self.values(p, numbers, names)
            if tries:
                found.append((where, name, prop, tries))
        return found

    def _own(self, n, own):
        yield n, own
        for k, s in enumerate(n.subs):
            yield from self._own(s, own and not (n.op in (S.CONTEXT, S.CONTEXT_SILENT) and k == 1 and n.subs[0].op != S.SELF))

    def values(self, p, numbers, names):
        kind = p["kind"]
        if kind == "BoolProperty":
            return [True, False]
        whole = sorted({int(v) for v in numbers if abs(v) < 1 << 30 and v == int(v)})
        if kind == "ByteProperty":
            return [bytes([v]) for v in sorted({0, 1, 2, 3, *(v for v in whole if 0 <= v < 256)})[:12]]
        if kind == "IntProperty":
            return [struct.pack("<i", v) for v in list(dict.fromkeys([1, 0, -1, 7, *whole, *(v + 1 for v in whole)]))[:14]]
        if kind == "FloatProperty":
            some = sorted({float(v) for v in numbers})
            return [struct.pack("<f", v) for v in list(dict.fromkeys([1.0, 0.0, -1.0, 0.37, 2500.25, *some, *(v + 0.5 for v in some)]))[:16]]
        if kind == "NameProperty":
            return [name_bytes(self.a, v) for v in ["None", *sorted(names)][:8]]
        if kind == "ObjectProperty":
            return [struct.pack("<Q", at) for at in self.things_of(p["class"])]
        if kind == "StructProperty" and p["of"] in ("FVector", "FRotator"):
            return [struct.pack("<3f", *v) for v in ((1.0, 2.0, 3.0), (0.0, 0.0, 0.0), (1000.0, -500.0, 250.5))]
        return []

    def things_of(self, cls):
        """Nothing, the object itself where it fits, and another: of each class the script casts to that fits, or of the
        variable's own."""
        a = self.a
        fits = lambda at: at and (at == cls or fits(a.get(at, "UClass", "SuperStruct")))
        out = [0] + ([self.thing] if fits(a.u64(self.thing + 0x10)) else [])
        wanted = [c for c in map(self.b.named, self.casts) if c in a.class_names and fits(c)] or ([cls] if cls in a.class_names else [])
        for c in wanted[:3]:
            if thing := self.another(c):
                out.append(thing)
        return out

    def another(self, cls):
        """An object of a class, beside the one whose script is asked. A C++ class nothing is made of has a common one of its kind."""
        a = self.a
        name = a.class_names[cls]
        name = STANDS_FOR.get(name, name)
        if name not in self.others:
            made = 0
            try:
                if name.startswith("/"):
                    self.w.cooked.read([name])
                    native = self.b.native_class(self.w.cooked.native(name))
                    made = self.w.thing(native, name)
                elif name[0] == "A":
                    native, made = name, self.w.made(name, {})
                if made:
                    called = "other." + name.rsplit("/", 1)[-1]
                    self.t.names[made] = called
                    self.furnish(called, made, native, name if name[0] == "/" else "")
                    self.stand(called, made, native, (1500.0, -3000.0, 600.0))
                    self.tell_state(called, made, native, name if name[0] == "/" else "")
                    for of, *place in self.standing:
                        if of == called:
                            self.say("stands", of, *place)
            except FAULTS as e:
                self.say("without", name, reason(e))
                made = 0
            self.others[name] = made
        return self.others[name]

    def cases(self, inputs, left):
        """The class's own state, each variable alone, then several at once for as long as statements are left."""
        yield []
        alone = [(where, name, prop, v, "") for where, name, prop, tries in inputs for v in tries]
        step = max(1, len(alone) // ALONE)
        for k in range(0, len(alone), step):
            if not left() and k > 4:
                return
            yield [alone[k]]
        roll = iter(dice(len(alone) + 1, MIXED * (len(inputs) + 1)))
        for _ in range(MIXED if inputs else 0):
            if not left():
                return
            yield [(where, name, prop, tries[next(roll) % len(tries)], "") for where, name, prop, tries in inputs]

    def run(self, start, entry, case, seed, given=()):
        """One run: `(why it stopped, statements reached, steps, what came back)`, and everything as it was before."""
        a, f = self.a, self.f
        function = self.b.named(start)
        mark, noted, known = a.mark(), [len(n) for n in a.notes], len(self.defaults)
        a.journal, a.began, a.kept_before, a.texts = {}, a.top, a.kept, True
        f.fresh()
        f.gifts, f.turns, f.holds = given_plans(given)
        try:
            size = a.get(function, "UFunction", "ParmsSize")
            parms = a.alloc(max(size, 16), note="parameters")
            # Whoever calls it hands it structs as their own constructors leave them.
            for name, kind, count, marks, _ in self.b.of(self.package).variables.get(start, ()):
                if marks & PARM and kind == "StructProperty":
                    prop = self.b.named(f"{start}.{name}")
                    a.call("UScriptStruct::InitializeScriptStruct", a.get(prop, "UStructProperty", "Struct"), parms + self.t.prop(prop)["offset"], count)
                elif marks & PARM and kind == "TextProperty":
                    prop = self.b.named(f"{start}.{name}")
                    off, sz = self.t.prop(prop)["offset"], a.layouts.size("FText")
                    empty = a.alloc(16, "FString", "empty text")
                    for k in range(count):
                        a.call("FText::FromString", parms + off + k * sz, empty)
            for k, (where, name, prop, v, _) in enumerate(case):
                p = self.t.prop(prop)
                at = (parms if where == "p:" else self.thing) + p["offset"]
                if isinstance(v, bool):
                    old = a.read(at + p["at"], 1)[0]
                    a.write(at + p["at"], bytes([old | p["mask"] & (255 if p["mask"] != 255 else 1) if v else old & ~p["mask"]]))
                else:
                    a.write(at, v)
                case[k] = (where, name, prop, v, self.t.value(prop, at))
            if entry is not None:
                a.write(parms, struct.pack("<i", entry))
            a.rolls[:] = dice(seed, 64)
            try:
                a.call(a.process_event, self.thing, function, parms)
            except Unanswered as e:
                return f"{f.call or 'its own steps'}: {reason(e)}", f.covered, None, None
            back = []
            for name, kind, count, marks, holds in self.b.of(self.package).variables.get(start, ()):
                if marks & PARM and marks & (RETURNED | OUT):
                    prop = self.b.named(f"{start}.{name}")
                    back.append(f"{'return' if marks & RETURNED else quoted(name)}={self.t.value(prop, parms + self.t.prop(prop)['offset'])}")
            return None, set(f.covered), list(f.steps), back
        finally:
            a.texts = False
            journal = a.journal
            a.journal = {} if journal is None else journal
            # A default object made on the way went into this run's own memory: from here on it is there for every run.
            made = self.forget_defaults(known)
            a._start_over(mark, [], noted)
            for cls in made:
                if not self.t.filled(cls + a.default_at, 8):
                    try:
                        self._default(cls)
                    except FAULTS:
                        self.forget_defaults(len(self.defaults) - 1)


def given_plans(given):
    """Gifts, turns and holds by the full path of the function each is for."""
    plans = {"g": {}, "t": {}, "h": {}}
    for what, _of, at, value, full in given:
        if what in plans:
            plans[what][(full, at)] = value
    return plans["g"], plans["t"], plans["h"]


def reason(e):
    """What stopped ARK's own code, without the addresses that differ from object to object."""
    if not isinstance(e, Unanswered):
        e = f"this program: {e!r}"
    first, _, rest = str(e).partition(" < ")
    return re.sub(r"0x[0-9a-f]{6,}", lambda m: m[0] if os.environ.get("PLAIN") else "an address", first.replace("\t", " "))[:220]


def carried(b, package):
    """Every script a moving body's blueprint has of its own that does anything. The shared body of its events is asked through each."""
    out = []
    for path, (_, code, places) in b.of(package).functions.items():
        name = path.rsplit(".", 1)[1]
        if not name.startswith("ExecuteUbergraph_") and any(n.op not in (S.RETURN, S.END, S.NOTHING) for n in S.Code(code, places).statements.values()):
            out.append(name)
    return out


def animations_named(b, cooked, package):
    """The animations a moving body's blueprint speaks of, in its scripts and in what it sets, as paths."""
    out = {what for _, _, places in b.of(package).functions.values() for _, what in places if isinstance(what, str) and what.startswith("/Game/") and not what.endswith("_C") and what.split(".")[0] != package}
    for e in cooked.packages[package]["exports"]:
        if e["default"]:
            out.update(path for kind, path in re.findall(r"(\w+)'(/Game/[^']+)'", str(e["props"])) if kind in ANIMATIONS)
    return out


def component_packages(cooked, package):
    """Blueprint classes of the components constructed by a class and its parents."""
    return sorted({part["from"] for part in cooked.parts(package).values() if part.get("from")})


REFERENCE_VALUE = re.compile(r"(\w+)'((?:/Game|/Engine)/[^']+)'")


def typed_references(value):
    """`(kind, path)` of every cook reference written as `Kind'/Game/...'` in a value."""
    if isinstance(value, str):
        for match in REFERENCE_VALUE.finditer(value):
            yield match[1], match[2]
    elif isinstance(value, dict):
        for item in value.values():
            yield from typed_references(item)
    elif isinstance(value, (list, tuple)):
        for item in value:
            yield from typed_references(item)


def reference_package(path):
    return path.split(".", 1)[0]


def _content_package(package):
    return bool(package) and package.startswith(("/Game/", "/Engine/")) and ":" not in package


def cooked_dependencies(data):
    """Packages a cooked class or asset names that this program can read from their own files."""
    out = set()
    for path in data.get("refs") or ():
        match = re.match(r"(\w+)'((?:/Game|/Engine)/[^']+)'", path)
        if match and NAMED_WITH.search(match[1]):
            out.add(reference_package(match[2]))
    for export in data.get("exports") or ():
        for prop in export.get("props") or ():
            for kind, path in typed_references(prop.get("value")):
                if kind not in ANIMATIONS and NAMED_WITH.search(kind):
                    out.add(reference_package(path))
    return out


def _discover(classes, include_globals=True):
    """Read the full cooked and script dependency closure of the classes and report every file it lacks."""
    from cooked import Cooked
    cooked, lacks = Cooked(), set()
    b = Blueprints.__new__(Blueprints)
    b.packages, b.reader = {}, reader()

    def here(package):
        if not _content_package(package):
            return
        cooked.read([package])
        current = package
        while current:
            if current not in cooked.packages or cooked.packages[current] is None:
                lacks.add(current)
                break
            current = cooked.parent(current)

    own = {package for (package, _), _ in classes} | ({GAME_DATA, DODO} if include_globals else set())
    moving_roots = {package for (package, _), scripts in classes if scripts is None}
    levels = {package for (package, native), _ in classes if native == "ALevelScriptActor"}
    cooked.read(sorted(own))
    for package in sorted(own):
        here(package)
    moving = {up for package in moving_roots for up in cooked.chain(package)}

    def want(package):
        package = reference_package(package)
        if not _content_package(package):
            return
        if package not in cooked.packages:
            here(package)

    analyzed, scripted, script_needed, anim_seen = set(), set(), set(), set()
    while True:
        progress = False
        for package in list(cooked.packages):
            if package in analyzed:
                continue
            analyzed.add(package)
            progress = True
            data = cooked.packages.get(package)
            if data is None:
                continue
            if package in own or package in moving or any(e["class"].endswith("BlueprintGeneratedClass") for e in data["exports"]):
                script_needed.add(package)
            for dependency in cooked_dependencies(data):
                want(dependency)
            for component in component_packages(cooked, package):
                want(component)
        batch = sorted(p for p in script_needed if p not in scripted and cooked.packages.get(p) is not None)
        if batch:
            progress = True
            scripted.update(batch)
            for package, (libraries, nearby, lines) in b.read_packages(batch):
                if package in moving:
                    b.packages[package] = Package(package, lines)
                for lib in libraries:
                    want(lib)
                for near in nearby:
                    want(near)
        for package in moving:
            if package in anim_seen or package not in b.packages:
                continue
            anim_seen.add(package)
            progress = True
            for path in animations_named(b, cooked, package):
                want(path)
        if not progress:
            break
    lacks.update(p for p, data in cooked.packages.items() if data is None and _content_package(p))
    return cooked, lacks, levels


def construction_assets(cooked):
    """Find assets used by spawned components and nested assets such as a behavior tree's blackboard."""
    seen, missing = set(), set()
    while pending := cooked.packages.keys() - seen:
        seen.update(pending)
        needed = set()
        for package in pending:
            data = cooked.packages[package]
            if not data:
                continue
            for export in data["exports"]:
                for prop in export["props"]:
                    for kind, path in typed_references(prop["value"]):
                        if kind not in ANIMATIONS and NAMED_WITH.search(kind):
                            needed.add(reference_package(path))
        fresh = sorted(needed - cooked.packages.keys())
        cooked.read(fresh)
        missing.update(p for p in fresh if cooked.packages[p] is None)
    return missing


def content_path(package, level=False):
    """Where a cooked package lives, relative to the game's install folder."""
    f = package_file(package)
    if package.startswith("/Engine/"):
        base = CONTENT.parent.parent
        try:
            rel = f.relative_to(base)
        except ValueError:
            rel = Path("Engine/Content") / (package[len("/Engine/"):] + ".uasset")
        if level:
            rel = rel.with_suffix(".umap")
        return rel.as_posix()
    try:
        rel = f.relative_to(CONTENT)
    except ValueError:
        rel = Path(package.removeprefix("/Game/") + ".uasset")
    if level:
        rel = rel.with_suffix(".umap")
    return (Path("ShooterGame/Content") / rel).as_posix()


def missing(classes):
    """The cooked files these classes need and this machine lacks: their own, their parents' and those of the classes
    and assets their scripts name."""
    cooked, lacks, levels = _discover(classes)
    lacks.update(construction_assets(cooked))
    return sorted(content_path(p, p in levels) for p in lacks if _content_package(p)) + ([] if text_library.here() else [text_library.FILES])


def stock_dependency_files(package, native, scripts, client_only=()):
    """Cooked files whose contents can change this class's stock trace: its class and parents, the classes its scripts
    name, and the files of the assets those name, followed through material and other asset references."""
    from collections import deque
    from cooked import Cooked
    cooked, paths, expanding = Cooked(), set(), deque()
    expanded = set()

    def remember(p):
        try:
            paths.add(package_file(p))
        except OSError:
            pass

    def include(p, expand=False):
        if not _content_package(p):
            return []
        try:
            cooked.read([p])
        except Exception:
            remember(p)
            return []
        chain = cooked.chain(p)
        if not chain:
            remember(p)
        for item in chain:
            data = cooked.packages.get(item)
            if data is None:
                remember(item)
                continue
            remember(item)
            if expand:
                expanding.append(item)
        return chain

    def is_asset(data):
        return not any(e["class"].endswith("BlueprintGeneratedClass") for e in data.get("exports") or ())

    root_chain = include(package, expand=True)
    include(GAME_DATA)
    include(DODO)
    b = Blueprints.__new__(Blueprints)
    b.packages, b.reader = {}, reader()
    try:
        for p, (libraries, nearby, _lines) in b.read_packages([package]):
            for lib in libraries:
                include(lib)
            for near in nearby:
                include(near)
    except Exception:
        pass
    for p in root_chain:
        data = cooked.packages.get(p)
        if not data:
            continue
        try:
            for component in component_packages(cooked, p):
                include(component)
        except Exception:
            pass
    while expanding:
        p = expanding.popleft()
        if p in expanded:
            continue
        expanded.add(p)
        data = cooked.packages.get(p)
        if not data:
            continue
        try:
            dependencies = cooked_dependencies(data)
        except Exception:
            continue
        for dependency in sorted(dependencies):
            if not _content_package(dependency):
                continue
            if dependency not in cooked.packages:
                try:
                    cooked.read([dependency])
                except Exception:
                    remember(dependency)
                    continue
            data = cooked.packages.get(dependency)
            if data is None:
                remember(dependency)
                continue
            chain = cooked.chain(dependency)
            if not chain:
                remember(dependency)
            for item in chain:
                item_data = cooked.packages.get(item)
                if item_data is None:
                    remember(item)
                    continue
                remember(item)
                if is_asset(data):
                    expanding.append(item)
    remember(package)
    return sorted(paths, key=str)


STOCK_CACHE_VERSION = "v2"
_STOCK_CACHE_SOURCES = (
    "script_questions.py",
    "ark_image.py",
    "blueprints.py",
    "script_code.py",
    "cooked.py",
    "engine_calls.py",
    "world.py",
    "text_library.py",
    "kept_answers.py",
    "questions.py",
)


def stock_cache_dir():
    return Path(os.environ.get("STOCK_ANSWERS_CACHE", "/var/tmp/stock-answers")) / "script-stock-cache"


def _refresh_stock():
    return os.environ.get("STOCK_ANSWERS_REFRESH", "").strip().lower() in ("1", "true", "yes")


def _ark_program_path():
    if ark_dir := os.environ.get("ARK_DIR"):
        return Path(ark_dir) / "ShooterGame/Binaries/Win64/ShooterGameServer.exe"
    return PROGRAM


def _file_stat_identity(path):
    try:
        st = Path(path).stat()
    except OSError:
        return f"{path}|missing"
    return f"{path}|{st.st_size}|{st.st_mtime_ns}"


def _stock_code_digest(here=None):
    base = Path(here) if here is not None else Path(__file__).parent
    h = hashlib.sha256()
    for name in _STOCK_CACHE_SOURCES:
        h.update(name.encode("utf-8"))
        h.update(b"\0")
        p = base / name
        try:
            h.update(p.read_bytes())
        except OSError:
            h.update(b"<missing>")
        h.update(b"\0")
    return h.hexdigest()


def stock_cache_key(package, native, scripts, client_only=(), code_digest=None, target_path=None, program_path=None, dependency_paths=None):
    h = hashlib.sha256()
    h.update(STOCK_CACHE_VERSION.encode("utf-8"))
    h.update(b"\0")
    h.update((code_digest if code_digest is not None else _stock_code_digest()).encode("utf-8"))
    h.update(b"\0")
    h.update(READER_CODE.encode("utf-8"))
    h.update(b"\0")
    h.update(_file_stat_identity(target_path if target_path is not None else package_file(package)).encode("utf-8"))
    h.update(b"\0")
    h.update(_file_stat_identity(program_path if program_path is not None else _ark_program_path()).encode("utf-8"))
    h.update(b"\0")
    if dependency_paths is None:
        dependency_paths = stock_dependency_files(package, native, scripts, client_only)
    if isinstance(dependency_paths, (str, Path)):
        dependency_paths = [dependency_paths]
    for path in sorted({str(p) for p in dependency_paths}):
        h.update(_file_stat_identity(path).encode("utf-8"))
        h.update(b"\0")
    h.update(f"{package}\0{native}\0".encode("utf-8"))
    if scripts is None:
        h.update(b"<moving>\0")
    else:
        for s in scripts:
            h.update(s.encode("utf-8"))
            h.update(b"\x1f")
        h.update(b"\0")
        for s in scripts:
            if (package, s) in client_only:
                h.update(s.encode("utf-8"))
                h.update(b"\x1f")
        h.update(b"\0")
    h.update(os.environ.get("PLAIN", "").encode("utf-8"))
    return h.hexdigest()


def _read_stock_cache(cache_file):
    try:
        return cache_file.read_text(encoding="utf-8")
    except OSError:
        return None


def _write_stock_cache(cache_file, text):
    cache_file.parent.mkdir(parents=True, exist_ok=True)
    tmp = cache_file.with_name(f"{cache_file.name}.{os.getpid()}.tmp")
    tmp.write_text(text, encoding="utf-8")
    os.replace(tmp, cache_file)


def main():
    """`files <share> <shares> <part of a path>` names the files still needed; `ask <share> <shares> <part> <out>` asks."""
    if sys.argv[1] == "prime":
        Asker(sys.stdout)
        return
    what, share, shares, part = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
    by_class, client_only = script_inventory("" if part == "moving bodies" else part)
    if listed := os.environ.get("ONLY_SCRIPTS"):
        # `<file>`: a line a script, its class and its name (kept_answers.py). A moving body's is asked whole.
        only = {}
        for line in Path(listed).read_text(encoding="utf-8").splitlines():
            package, script = line.split("\t")
            only.setdefault(package, set()).add(script)
        by_class = {of: v if v is None else [s for s in v if s in only[of[0]]] for of, v in by_class.items() if of[0] in only}
    classes = sorted(((k, v) for k, v in by_class.items() if (v is None if part == "moving bodies" else part in k[0])), key=lambda x: x[0])[share::shares]
    if what == "files":
        print("\n".join(missing(classes)))
        return
    out = Path(sys.argv[5])
    half = out.with_suffix(".part")
    refresh = _refresh_stock()
    cache_dir = stock_cache_dir()
    code_digest = _stock_code_digest() if classes else ""
    program_path = _ark_program_path() if classes else None
    with gzip.open(half, "wt", 5) as f:
        # Each shard still emits a valid stream. Only the pre-warm and shards with
        # uncached work need a world, its executable, layouts and cooked game data.
        asker = None
        for (package, native), scripts in classes:
            key = stock_cache_key(package, native, scripts, client_only, code_digest=code_digest, program_path=program_path)
            entry = cache_dir / key[:2] / f"{key}.txt"
            cached = None if refresh else _read_stock_cache(entry)
            if cached is not None:
                f.write(cached)
                continue
            if asker is None:
                asker = Asker(f)
                asker._client_only = client_only
            buf = io.StringIO()
            asker.out = buf
            began = time.monotonic()
            try:
                asker.ask_class(package, native, scripts)
            finally:
                asker.out = f
            text = buf.getvalue()
            f.write(text)
            _write_stock_cache(entry, text)
            if (took := time.monotonic() - began) > 30:
                print(f"{took:.0f} s: {package}", file=sys.stderr, flush=True)
    half.replace(out)


if __name__ == "__main__":
    main()
