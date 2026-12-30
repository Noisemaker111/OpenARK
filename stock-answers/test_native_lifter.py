"""Parity tests between compiled Blood `native-lifter` hot passes and Python reference implementations."""
import re
from unittest import TestCase

import ark_image as image
import native_program


class NativeLifterParity(TestCase):
    def test_parse_type_matches_python_reference(self):
        samples = [
            (
                "class AActor  // size 0x478 (1144)\n"
                "  // AActor : base UObject, at 0x000, size 0x28\n"
                "  // UObject : base UObjectBaseUtility, at 0x000, size 0x28\n"
                "  0x000     +0x8     void** __vfptr;\n"
                "  0x010     +0x8     UClass* Class;\n"
                "  0x038.2   +0x1     unsigned char bHidden : 1;\n"
                "  0x040     +0x10    float Vals[4];\n"
                "  0x050     +0x8     void (*OnTick)(void);\n"
                "  0x058     +0x8     void (AActor::*MemberFn)(int);\n"
                "  0x060     +0x4     int Duplicate;\n"
                "  0x064     +0x4     int Duplicate;\n"
            ),
            (
                "enum ENetRole  // size 0x4 (4)\n"
                "  ROLE_Neg = -5\n"
                "  ROLE_None = 0\n"
                "  ROLE_Authority = 3\n"
            ),
            (
                "struct FEmpty  // size 0x1 (1)\n"
            ),
        ]
        for text in samples:
            self.assertEqual(image.type_from(text), image._type_from_py(text))

    def test_batch_template_keys_matches_python_reference(self):
        names = [
            "TArray< FVector , FDefaultAllocator >",
            "TMap< FName, UObject * , FDefaultSetAllocator >",
            "const Foo * & Bar",
            "PlainClass",
            "Outer< Inner< int > >",
        ]
        self.assertEqual(
            image.batch_template_keys(names),
            [image.Layouts.template_key(n) for n in names],
        )

    def test_batch_layout_keys_matches_python_reference(self):
        names = [
            "enum ENetRole",
            "const struct Foo * __ptr64",
            "my_const_enum",
            "TArray< const AActor * __ptr64 , FDefaultAllocator >",
            "enum_prefix const_suffix __ptr64_extra",
        ]
        self.assertEqual(
            image.batch_layout_keys(names),
            [native_program.layout_key(n) for n in names],
        )

    def test_answer_all_prefix_narrowing_matches_full_scan(self):
        ark = image.Ark.__new__(image.Ark)
        ark.by_name = {
            "GetPrivateStaticClassBody<AActor>": [(0x100, 16, "func", "")],
            "GetPrivateStaticClassBody<UObject>": [(0x200, 16, "func", "")],
            "FPaths::GameDir": [(0x300, 16, "func", "")],
            "FPaths::EngineDir": [(0x400, 16, "func", "")],
            "FPaths::Other": [(0x500, 16, "func", "")],
            "Foo": [(0x600, 16, "func", "")],
            "Bar": [(0x700, 16, "func", "")],
        }
        diverted = []
        ark._divert = lambda rva, name, handler: diverted.append((rva, name, handler))
        ark.answer_all(r"GetPrivateStaticClassBody<(\w+)>", lambda m: m[1])
        self.assertEqual(diverted, [(0x100, "GetPrivateStaticClassBody<AActor>", "AActor"),
                                    (0x200, "GetPrivateStaticClassBody<UObject>", "UObject")])
        diverted.clear()
        ark.answer_all(r"FPaths::(Game\w*Dir|EngineDir)", lambda m: m[1])
        self.assertEqual(diverted, [(0x400, "FPaths::EngineDir", "EngineDir"),
                                    (0x300, "FPaths::GameDir", "GameDir")])
        diverted.clear()
        # Top-level alternation must NOT narrow by prefix.
        ark.answer_all(r"Foo|Bar", lambda m: m[0])
        self.assertEqual(sorted(rva for rva, _, _ in diverted), [0x600, 0x700])

    def test_decode_stream_matches_capstone(self):
        import ctypes
        from array import array
        import capstone

        code = bytes([
            0x48, 0x83, 0xEC, 0x28,              # sub rsp, 0x28
            0x8B, 0x41, 0x10,                    # mov eax, dword ptr [rcx + 0x10]
            0x85, 0xC0,                          # test eax, eax
            0x74, 0x05,                          # je +5
            0x83, 0xC0, 0x01,                    # add eax, 1
            0xEB, 0x02,                          # jmp +2
            0x33, 0xC0,                          # xor eax, eax
            0xF3, 0x0F, 0x10, 0x41, 0x04,        # movss xmm0, dword ptr [rcx + 4]
            0xF3, 0x0F, 0x58, 0xC1,              # addss xmm0, xmm1
            0x0F, 0x2E, 0xC1,                    # ucomiss xmm0, xmm1
            0xF3, 0xAA,                          # rep stosb
            0xF0, 0xFF, 0x01,                    # lock inc dword ptr [rcx]
            0x48, 0x83, 0xC4, 0x28,              # add rsp, 0x28
            0xC3,                                # ret
        ])
        base = 0x140001000
        md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
        cs_insns = list(md.disasm(code, base))
        out = array("q", [0]) * (len(cs_insns) * 16 + 16)
        mbuf = ctypes.create_string_buffer(512)
        cnt = image.native_lifter().ark_decode_stream(
            code, len(code), base, out.buffer_info()[0], len(out), mbuf, len(mbuf)
        )
        self.assertEqual(cnt, len(cs_insns))
        raw_m = mbuf.raw
        for k, ci in enumerate(cs_insns):
            b = k * 16
            mnem = raw_m[out[b + 3] : out[b + 3] + out[b + 4]].decode("ascii")
            self.assertEqual((out[b], out[b + 1], mnem), (ci.address, ci.size, ci.mnemonic))
