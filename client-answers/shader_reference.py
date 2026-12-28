"""What ARK's compiled shaders do, told by Wine's `vkd3d-compiler`, which turns the bytecode into SPIR-V and has nothing of ours in it.

wgpu's SPIR-V reader, which `shader_run.py` runs it with, knows less than Vulkan. What it lacks is written here in words it has, each
meaning the same: a list becomes plain memory of four numbers an entry, a layer goes between programs like any other number."""
import re
import subprocess

RAW = ["--raw-id", "--no-color"]


def told(dxbc):
    """The reference for a program's file, as SPIR-V text the harness can read."""
    made = subprocess.run(["vkd3d-compiler", "-x", "dxbc-tpf", "-b", "spirv-binary", "-o", "-", dxbc], capture_output=True)
    if made.returncode:
        raise ValueError(f"vkd3d-compiler: {made.stderr.decode()[:200]}")
    text = subprocess.run(["spirv-dis", *RAW, "-"], input=made.stdout, capture_output=True, check=True).stdout.decode()
    return plain(text)


def plain(text):
    kinds = {i: rest.split() for i, rest in re.findall(r"(%\d+) = OpType(.*)", text)}
    text = re.sub(r".*OpCapability (?:StorageImage(?:Write|Read)WithoutFormat|DrawParameters|SampledBuffer|ImageBuffer|Geometry|ShaderLayer|ShaderViewportIndexLayerEXT)\n", "", text)
    text = re.sub(r'.*OpExtension "SPV_\w+"\n', "", text)
    text = re.sub(r".*OpExecutionMode \S+ EarlyFragmentTests\n", "", text)
    # What a picture that is written to is made of is the owner's to say: here it holds every number whole.
    form = {"Float": "Rgba32f", "Int0": "Rgba32ui", "Int1": "Rgba32i"}
    text = re.sub(r"(OpTypeImage (%\d+) (?:1D|2D|3D) \d \d \d 2) \w+", lambda m: m[1] + " " + form["".join(kinds[m[2]][::2])], text)
    # A fence for the memory alone leaves the order of the threads to the card. Threads that wait there are one of the orders it may
    # take, and the only one WGSL can ask for: so both are run in that one.
    text = re.sub(r"OpMemoryBarrier (%\d+) (%\d+)", r"OpControlBarrier \1 \1 \2", text)
    text = from_nought(text)
    text = layers(text)
    text = lists(text)
    return no_number(one_kind(text))


def one_kind(text):
    """Whole numbers with and without a sign may be added in SPIR-V; in WGSL both sides are of one kind."""
    out, n = [], 500000
    kinds = {" ".join(rest.split()): i for i, rest in re.findall(r"(%\d+) = OpType(.*)", text)}
    signed, plus = {}, []
    if "Int 32 1" in kinds and "Int 32 0" in kinds:
        signed[kinds["Int 32 1"]] = kinds["Int 32 0"]
    if "Int 32 0" in kinds:
        # A type of each size with a sign, for what wgpu only takes the opposite of with one.
        whole = [("", kinds["Int 32 0"])] + [(k[-1], i) for k, i in kinds.items() if re.fullmatch(f"Vector {kinds['Int 32 0']} \\d", k)]
        one = kinds.get("Int 32 1", "%600000")
        if one == "%600000":
            plus.append("%600000 = OpTypeInt 32 1")
        opposite = {kinds["Int 32 0"]: one}
        for size, i in whole[1:]:
            opposite[i] = kinds.get(f"Vector {one} {size}", f"%60000{size}")
            if opposite[i] == f"%60000{size}":
                plus.append(f"%60000{size} = OpTypeVector {one} {size}")
    else:
        opposite = {}
    for line in text.splitlines():
        words = line.split()
        if words[2:3] == ["OpFunction"] and plus:
            out, plus = out + plus, []
        if len(words) > 3 and words[1] == "=" and not words[2].startswith("OpType"):
            if words[2] == "OpSNegate" and words[3] in opposite:
                with_sign = opposite[words[3]]
                out += [f"%{n} = OpBitcast {with_sign} {words[4]}", f"%{n + 1} = OpSNegate {with_sign} %{n}"]
                line, n = f"{words[0]} = OpBitcast {words[3]} %{n + 1}", n + 2
            if words[2].startswith("OpImageQuery") and signed.get(words[3]):
                # wgpu counts levels and samples without a sign, whatever it is told.
                out.append(" ".join([f"%{n}", "=", words[2], signed[words[3]], *words[4:]]))
                line, n = f"{words[0]} = OpBitcast {words[3]} %{n}", n + 1
            if words[2] in ("OpIAdd", "OpISub", "OpIMul", "OpBitwiseAnd", "OpBitwiseOr", "OpBitwiseXor"):
                for k in (4, 5):
                    # Said of every one: wgpu's reader forgets the kind after some instructions.
                    out.append(f"%{n} = OpBitcast {words[3]} {words[k]}")
                    words[k] = f"%{n}"
                    n += 1
                line = " ".join(words)
        out.append(line)
    return "\n".join(out) + "\n"


def from_nought(text):
    """The first corner and copy drawn are number nought here, so nothing is to be taken off."""
    for what in ("BaseVertex", "BaseInstance"):
        m = re.search(r"OpDecorate (%\d+) BuiltIn " + what, text)
        if not m:
            continue
        v = re.escape(m[1]) + r"\b"
        for held in re.findall(r"(%\d+) = OpLoad %\d+ " + v, text):
            text, n = re.subn(r"= OpISub (%\d+) (%\d+) " + held + r"\b", r"= OpCopyObject \1 \2", text)
            if not n:
                raise ValueError(f"{what} is used in another way")
            text = re.sub(r".*" + held + r" = OpLoad .*\n", "", text)
        text = re.sub(r".*OpDecorate " + v + r".*\n", "", text)
        text = re.sub(r"(OpEntryPoint[^\n]*) " + v, r"\1", text)
        text = re.sub(r".*" + v + r" = OpVariable.*\n", "", text)
    return text


def layers(text):
    """Which layer is painted goes from program to program by its register."""
    names = dict(re.findall(r'OpName (%\d+) "([vo]\d+)"', text))
    for v in re.findall(r"OpDecorate (%\d+) BuiltIn Layer", text):
        text = text.replace(f"OpDecorate {v} BuiltIn Layer", f"OpDecorate {v} Location {names[v][1:]}")
        if not re.search(r"OpDecorate " + v + r" Flat", text):
            text = text.replace(f"OpDecorate {v} Location", f"OpDecorate {v} Flat\n OpDecorate {v} Location")
    return text


def lists(text):
    """Every list is memory of four numbers an entry, held as bits."""
    kinds = {i: rest.split() for i, rest in re.findall(r"(%\d+) = OpType(.*)", text)}
    images = {i: kinds[k[1]] for i, k in kinds.items() if k[0] == "Image" and k[2] == "Buffer"}
    if not images:
        return text
    bits = next((i for i, k in kinds.items() if k == ["Int", "32", "0"]), "%200000")
    fresh = iter(range(200100, 900000))
    new = lambda: f"%{next(fresh)}"
    pointers = {i for i, k in kinds.items() if k[0] == "Pointer" and k[2] in images}
    variables = {v for v, p in re.findall(r"(%\d+) = OpVariable (%\d+)", text) if p in pointers}
    names = dict(re.findall(r'OpName (%\d+) "([tu]\d+)"', text))
    text = "".join(f"; list {names[v]} {''.join(images[next(iter(image_of(text, v, kinds)))][::2])}\n" for v in sorted(variables)) + text
    head = [f"{bits} = OpTypeInt 32 0", f"%200001 = OpTypeRuntimeArray {bits}", "%200002 = OpTypeStruct %200001", "%200003 = OpTypePointer Uniform %200002", f"%200004 = OpTypePointer Uniform {bits}",
            "%200005 = OpTypeStruct %200001", "%200006 = OpTypePointer Uniform %200005"]
    head += [f"%20001{k} = OpConstant {bits} {k}" for k in range(5)]
    marks = ["OpDecorate %200001 ArrayStride 4", "OpMemberDecorate %200002 0 Offset 0", "OpDecorate %200002 BufferBlock",
             # Those only read are said to be: a corner's program may not write to any.
             "OpMemberDecorate %200005 0 Offset 0", "OpMemberDecorate %200005 0 NonWritable", "OpDecorate %200005 BufferBlock"]
    held, out = {}, []
    first_named = re.search(r"OpName (%\d+)", text)[1]
    begun = False

    def places(var, at):
        """The four places of an entry."""
        whole, first = new(), new()
        lines, found = [f"{whole} = OpBitcast {bits} {at}", f"{first} = OpIMul {bits} {whole} %200014"], []
        for k in range(4):
            here, spot = new(), new()
            lines += [f"{here} = OpIAdd {bits} {first} %20001{k}", f"{spot} = OpAccessChain %200004 {var} %200010 {here}"]
            found.append(spot)
        return lines, found

    for line in text.splitlines():
        words = line.split()
        if words[:2] == ["OpName", first_named]:
            # By name alone wgpu keeps two types apart that are else the same, and with them which of them is written to.
            out += ['OpName %200002 "written"', 'OpName %200005 "read"']
        if not begun and (len(words) > 2 and words[2].startswith("OpType")):
            out += marks
            begun = True
            out += head
        if words[:1] == [bits] and words[2] == "OpTypeInt":
            continue
        if words[2:4] == ["OpTypePointer", "Image"]:
            continue
        if len(words) > 2 and words[0] in images or len(words) > 2 and words[0] in pointers:
            continue
        if words[:1] == ["OpDecorate"] and words[1] in variables and words[2] in ("NonReadable", "NonWritable", "Coherent"):
            continue
        if len(words) > 3 and words[2] == "OpVariable" and words[0] in variables:
            out.append(f"{words[0]} = OpVariable {'%200006' if names[words[0]][0] == 't' else '%200003'} Uniform")
        elif len(words) > 3 and words[2] == "OpLoad" and words[4] in variables:
            held[words[0]] = words[4]
        elif len(words) > 4 and words[2] in ("OpImageFetch", "OpImageRead") and words[4] in held:
            lines, spots = places(held[words[4]], words[5])
            cell = kinds[words[3]][1]
            got = []
            for spot in spots:
                a = new()
                lines.append(f"{a} = OpLoad {bits} {spot}")
                if cell != bits:
                    b = new()
                    lines.append(f"{b} = OpBitcast {cell} {a}")
                    a = b
                got.append(a)
            out += lines + [f"{words[0]} = OpCompositeConstruct {words[3]} {' '.join(got)}"]
        elif words[:1] == ["OpImageWrite"] and words[1] in held:
            lines, spots = places(held[words[1]], words[2])
            cell = kinds[next(iter(image_of(text, held[words[1]], kinds)))][1]
            for k, spot in enumerate(spots):
                a, b = new(), new()
                lines += [f"{a} = OpCompositeExtract {cell} {words[3]} {k}", f"{b} = OpBitcast {bits} {a}", f"OpStore {spot} {b}"]
            out += lines
        elif len(words) > 4 and words[2] == "OpImageTexelPointer" and words[4] in variables:
            whole, first = new(), new()
            out += [f"{whole} = OpBitcast {bits} {words[5]}", f"{first} = OpIMul {bits} {whole} %200014", f"{words[0]} = OpAccessChain %200004 {words[4]} %200010 {first}"]
        else:
            out.append(line)
    return "\n".join(out) + "\n"


def image_of(text, var, kinds):
    p = re.search(re.escape(var) + r" = OpVariable (%\d+)", text)[1]
    return {kinds[p][2]}


def no_number(text):
    """A constant that is "not a number" comes out of memory instead: wgpu takes none in a program's text."""
    if not re.search(r"= OpConstant %\d+ -?0x1\.\w+p\+128", text):
        return text
    kinds = {i: rest.split() for i, rest in re.findall(r"(%\d+) = OpType(.*)", text)}
    whole = next((i for i, k in kinds.items() if k == ["Int", "32", "0"]), None)
    early, late = text.split("= OpFunction ", 1)
    cut = early.rindex("\n") + 1
    early, late = early[:cut], early[cut:] + "= OpFunction " + late
    add = ["%300002 = OpTypePointer Private " + (whole or "%300001")]
    if not whole:
        add.insert(0, "%300001 = OpTypeInt 32 0")
        whole = "%300001"
    n, made = 300010, {}
    for c, of, sign, part in re.findall(r"(%\d+) = OpConstant (%\d+) (-?)0x1\.(\w+)p\+128\n", early):
        value = (bool(sign) << 31) | 0xFF << 23 | int(part.ljust(6, "0")[:6], 16) >> 1
        add += [f"%{n} = OpConstant {whole} {value}", f"%{n + 1} = OpVariable %300002 Private %{n}"]
        made[c] = of, f"%{n + 1}"
        early = re.sub(r".*" + c + r" = OpConstant .*\n", "", early)
        n += 2
    parts = {}
    for c, of, rest in re.findall(r"(%\d+) = OpConstantComposite (%\d+) (.*)\n", early):
        if set(rest.split()) & set(made):
            parts[c] = of, rest.split()
            early = re.sub(r".*" + c + r" = OpConstantComposite .*\n", "", early)
    out, fresh = [], 400000
    for line in late.splitlines():
        words = line.split()
        before = []

        def got(c):
            nonlocal fresh
            of, var = made[c]
            before.append(f"%{fresh} = OpLoad {whole} {var}")
            before.append(f"%{fresh + 1} = OpBitcast {of} %{fresh}")
            fresh += 2
            return f"%{fresh - 1}"

        for k, w in enumerate(words):
            if w in made and k:
                words[k] = got(w)
            elif w in parts and k:
                of, cells = parts[w]
                cells = [got(c) if c in made else c for c in cells]
                before.append(f"%{fresh} = OpCompositeConstruct {of} {' '.join(cells)}")
                words[k] = f"%{fresh}"
                fresh += 1
        if before and "OpPhi" in words:
            raise ValueError("a constant that is no number goes into a branch")
        out += before + [" ".join(words) if before else line]
    return early + "\n".join(add) + "\n" + "\n".join(out) + "\n"
