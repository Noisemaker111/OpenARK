#!/usr/bin/env python3
"""Writes blood-ark-client/shader_types.blood: what each of ARK's shader types is called in its shader files.

ARK's program says it itself, in the code that makes each type before the game starts: FShaderType::FShaderType(&T::StaticType,
L"its name", ...). Read from the client's own code as `bun tools/pdb-fast.ts client code <regex>` keeps it here.
"""
import pathlib
import re
import subprocess

HERE = pathlib.Path(__file__).resolve().parent.parent
subprocess.run(["bun", "tools/pdb-fast.ts", "client", "code", "initializer_for_.TOneColorVS"], cwd=HERE, check=True, stdout=subprocess.DEVNULL)
MADE = re.compile(r'FShaderType::FShaderType\((?:\([^()]*\))?&([^;"]+?)::StaticType,L"([^"]+)"')
names = {}
for part in sorted((pathlib.Path.home() / ".cache/openark/decompiled/client").glob("parts-*/*.c")):
    for kind, name in MADE.findall(re.sub(r"\n\s+", "", part.read_text(errors="replace"))):
        assert names.setdefault(kind, name) == name, f"{kind} is made twice"
other = {k: n for k, n in names.items() if k != n}
assert len(names) > 700 and not set(other.values()) & set(other), f"{len(names)} types"
rows = "".join(f'    ("{k}", "{n}"),\n' for k, n in sorted(other.items()))
(HERE / "blood-ark-client/shader_types.blood").write_text(f"""/// What ARK's shader types are called in its shader files, where that is not the type's own name. Written by
/// `python3 tools/shader-types.py` from ARK's own program, which makes {len(names)} types.
/// @derived FShaderType::FShaderType (ShooterGame.pdb)
namespace blood_ark_client

const SHADER_TYPE_NAMES: [(str, str); {len(other)}] = [
{rows}]
""")
print(f"{len(names)} types, {len(other)} called otherwise")
