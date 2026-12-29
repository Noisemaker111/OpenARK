"""Synthetic checks for the native asker. No game files required."""
from types import SimpleNamespace
from unittest import TestCase, main

import unicorn as U

from ark_image import Ark, BASE, HEAP, STACK, STACK_SIZE, TRAPS, X, Layouts, Unanswered
from native_calls import Calls, StackProbe, spills_only
from native_program import Program, Signature, signature
from native_level import singleton
from native_results import existing_object, returned_fields
from native_questions import Ask, IndirectObject, sheet, stable_frames, words
from native_interfaces import interface_table
from native_registry import Functions, Structs, properties, restore_interfaces


class Objects(TestCase):
    def test_server_frame_rejects_bad_lengths_padding_and_words(self):
        from server_blood import decode
        self.assertEqual(decode("3 43459 120 0"), "éx")
        for invalid in ("-1 0", "3 0", "1 256", "2 0 1"):
            with self.assertRaises(ValueError):
                decode(invalid)
        for invalid in ("2 -1", "2 65536"):
            with self.assertRaises(OverflowError):
                decode(invalid)

    def test_frame_words_use_byte_lengths_and_pad_only_to_the_widest_answer(self):
        from io import StringIO
        self.assertEqual(words(""), [0])
        self.assertEqual(words("éx"), [3, 0xa9c3, 120])
        out = StringIO()
        sheet(out, "f", {"A": "xyz", "BC": ""}, 3, 2)
        self.assertEqual(out.getvalue(), "# f\tframe...\teffect#1 effect#2 effect#3\n% f\t2\t3\n"
                         "f\t0\t1 65\t3 31096 122\nf\t1\t2 17218\t0 0 0\n")

    def test_qualified_members_preserve_layout_and_observed_writes(self):
        ask = Ask.__new__(Ask)
        layout = {
            "Count": (0, 4, 0, 0, "volatile const int Count"),
            "Link": (8, 8, 0, 0, "Archive* const Link"),
            "Items": (16, 8, 0, 0, "const List<const Entry *> Items"),
            "Ready": (24, 1, 3, 1, "volatile unsigned char Ready : 1"),
        }
        ask.obj, ask.kind = 100, "Record"
        ask.containers = {}
        ask.a = SimpleNamespace(layouts=SimpleNamespace(of=lambda _: (25, layout), enum=lambda _: {}),
                                read=lambda at, size: bytes(size))
        fields = list(ask.fields("Record", 0, 25))
        self.assertEqual([f[-1] for f in fields], ["int", "Archive*", "List<const Entry *>", "bool"])
        writes = {(100, 4): b"\xff"*4, (124, 1): b"\x08"}
        self.assertEqual(ask.field_change(100, fields[0], writes), ("0", "-1"))
        self.assertEqual(ask.field_change(100, fields[1], writes), ("@;", "@;"))
        self.assertEqual(ask.field_change(100, fields[3], writes), ("F", "T"))

    def test_setting_arguments_keep_the_first_enum_as_the_default(self):
        from setting_effect_sheet import argument_variants
        labels = {"Ready": 1, "Active": 2, "Alias": 2}
        ask = SimpleNamespace(sig=SimpleNamespace(params=("bool", "enum Mode", "AActor *", "int")),
                              a=SimpleNamespace(layouts=SimpleNamespace(enum=lambda _: labels)))
        self.assertEqual(list(argument_variants(ask)), [
            (True, None), (False, (0, 1)), (True, (0, 1)), (False, (1, 2)), (True, (1, 2))])

    def test_setting_pointer_fields_are_shared_only_with_the_same_argument(self):
        from setting_effect_sheet import fixed_arguments
        obj = "(@UCapsuleComponent%20CapsuleRadius=f41b00000)"
        frames = ["member|T|" + obj + "|.bActive=T", "member|T|@arg1;", "member|T|" + obj]
        self.assertEqual(fixed_arguments(frames, 2), [frames[0], frames[2], frames[2]])
        for different in ("member|F|" + obj, "member|T|@arg0;", "member|T|~",
                          "member|T|" + obj.replace("41b", "42b")):
            with self.assertRaises(Unanswered):
                fixed_arguments([*frames, different], 2)

    def test_secondary_tables_must_match_the_base_and_remain_immutable(self):
        from native_questions import secondary_table
        bases = [(0, "Root"), (16, "Face")]
        symbols = [(120, 8, "data", "??_7Actor@@6BFace@@@")]
        layouts = SimpleNamespace(known=lambda k: k == "Actor", of=lambda k: (64, {}, bases))
        a = SimpleNamespace(layouts=layouts, by_name={"Actor::`vftable'": symbols}, u64=lambda p: BASE + 120)
        def observed(offset=16, size=8, writes=()):
            return secondary_table(a, "Actor", 100, 100 + offset, size, writes)
        self.assertTrue(observed(writes=[(108, 8), (124, 8)]))
        self.assertFalse(observed(size=4))
        self.assertFalse(observed(offset=8))
        self.assertFalse(observed(writes=[(115, 2)]))
        self.assertFalse(observed(writes=[(123, 1)]))
        bases.append((32, "Face"))
        self.assertFalse(observed())
        bases.pop()
        symbols.append((128, 8, "data", "??_7Actor@@6BFace@@@"))
        self.assertFalse(observed())
        symbols.pop()
        a.u64 = lambda p: BASE + 128
        self.assertFalse(observed())

    def test_retained_component_requires_the_same_export_object(self):
        from setting_questions import retained_component
        layout = {"Part": (8, 8, 0, 0, "TSubobjectPtr<UMove> Part"), "Name": (24, 8, 0, 0, "FName Name")}
        fields = {"Class": 301, "Outer": 100}
        a = SimpleNamespace(layouts=SimpleNamespace(field=lambda k, n: layout[n]),
                            objects=[(200, 40, "UMove", "")], classes={"UMove": 301},
                            u64=lambda p: 200, get=lambda p, k, n: fields[n],
                            read=lambda p, n: bytes(8), name_of_index={0: "Movement"})
        def verified(value="Movement (Move)", index=0):
            return retained_component(a, 100, "Actor", "Part", index, value)
        self.assertTrue(verified())
        self.assertFalse(verified("Other (Move)"))
        self.assertFalse(verified("Movement (Other)"))
        self.assertFalse(verified(index=1))
        fields["Outer"] = 101
        self.assertFalse(verified())
        fields.update(Outer=100, Class=302)
        self.assertFalse(verified())
        fields["Class"] = 301
        a.objects.clear()
        self.assertFalse(verified())

    def test_new_setting_batches_keep_old_trials_and_select_sibling_fields(self):
        from pathlib import Path
        from tempfile import TemporaryDirectory
        from setting_effect_sheet import questions_for, publish
        fn = SimpleNamespace(m=SimpleNamespace(name="Actor::Use"))
        prior = "class.effect.Actor::Use.Options.A"
        batch = list(questions_for(fn, {"Options.A": "bool", "Options.B": "i32"},
                                   ["Actor::Options"], True, {prior}))
        self.assertEqual(batch, [("Actor::Options", "Options", "Options.B", "class.effect.Actor::Use.Options.B")])
        with TemporaryDirectory() as folder:
            base = Path(folder)
            (base / "answers").mkdir()
            (base / "files").mkdir()
            path = base / "answers/test.tsv"
            files = base / "files/test.txt"
            previous = f"# {prior}\tx\n{prior}\t/Game/A\tq\ta\n& {prior}\t/Game/A\tOptions\n"
            path.write_text(previous)
            files.write_text("previous-parent\n")
            publish(base, ["# next\tx", "next\t/Game/B\tq\tb"], {"new-parent"}, "test", True)
            self.assertEqual(path.read_text(), previous + "# next\tx\nnext\t/Game/B\tq\tb\n")
            self.assertEqual(files.read_text(), "new-parent\nprevious-parent\n")

    def test_setting_refresh_retains_whole_unselected_batches_only(self):
        from pathlib import Path
        from tempfile import TemporaryDirectory
        from setting_effect_sheet import retain_unselected
        with TemporaryDirectory() as folder:
            sheet = Path(folder) / "sheet.tsv"
            prior = ["# outside\tx", "outside\tasset\tq\ta", "& outside\tasset\tfield"]
            sheet.write_text("\n".join(["# inside\tx", "inside\told\tq\ta", *prior]) + "\n")
            fresh = ["# inside\tx", "inside\tnew\tq\tb"]
            output = fresh.copy()
            self.assertEqual(retain_unselected(sheet, output), {"asset"})
            self.assertEqual(output, fresh + prior)
            self.assertFalse(retain_unselected(sheet, output))
            self.assertEqual(output, fresh + prior)

    def test_rpc_keeps_both_receivers_and_refuses_ambiguous_effects(self):
        ask = Ask.__new__(Ask)
        ask.a = SimpleNamespace(layouts=SimpleNamespace(known=lambda _: True), classes={"Actor": 1}, by_name={})
        sig = SimpleNamespace(owner="Actor", member=True, constructor=False)
        ask.p = SimpleNamespace(body=lambda *_: (8, 16, sig))
        ask.instance = lambda _: 2
        ask.default = lambda _: 3
        answers = {2: {"shared": "same", "placed": "one"}, 3: {"shared": "same", "default": "two"}}
        ask.batch = lambda *_: (dict(answers[ask.obj]), {2, 3}, {ask.obj})
        self.assertEqual(ask.ask("Actor::Call", server_family="client call"),
                         ({"shared": "same", "placed": "one", "default": "two"}, {2, 3}, {2, 3}))
        self.assertEqual(ask.obj, 2)
        answers[3]["shared"] = "different"
        with self.assertRaisesRegex(Unanswered, "inconsistent RPC"):
            ask.ask("Actor::Call", server_family="server call")
        self.assertEqual(ask.obj, 2)
        self.assertEqual(ask.ask("Actor::Tick", server_family="timed"), (answers[2], {2, 3}, {2}))

    def test_repeated_startup_rejects_the_whole_changed_function_only(self):
        from io import StringIO
        first = "%! Missing\tno signature\n# One\tframe...\n% One\t1\t1\nOne\t0\t1\t2\n"
        group = "%! Read#1\tmissing class\n# Read\tframe...\n% Read\t2\t4\nRead\t0\t1\t2\n%? Read\t#1:entry #2:a>b\n"
        end = "# Two\tframe...\n% Two\t1\t1\nTwo\t0\t1\t2\n"
        for part, other in [("missing class", "other class"), ("#2:a>b", "#2:a>c"), ("Read\t0", "Read\t1")]:
            out = StringIO()
            count = stable_frames(StringIO(first+group+end), StringIO(first+group.replace(part, other)+end), out)
            self.assertEqual(count, 1)
            self.assertEqual(out.getvalue(), first+"%! Read\tclient results changed with initial style storage\n"+end)
        with self.assertRaisesRegex(Unanswered, "different function order"):
            stable_frames(StringIO(first+end), StringIO(first), StringIO())

    def test_materials_resolve_in_domain_order_and_reject_unknown_or_escaping_paths(self):
        from pathlib import Path
        from tempfile import TemporaryDirectory
        from native_materials import settings
        names = ["engine-ini:/Script/Engine.Engine.Surface", "engine-ini:/Script/Engine.Engine.Decal"]
        with TemporaryDirectory() as folder:
            root = Path(folder)
            for rel, value in (("Engine/Config/BaseEngine.ini", "Decal=/Engine/Test/D.D\nSurface=/Engine/Test/A.A"),
                               ("ShooterGame/Config/DefaultEngine.ini", "Surface=/Engine/Test/B.B"),
                               ("Engine/Config/Windows/WindowsEngine.ini", "surface=/Engine/Test/C.C")):
                file = root/rel
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text("[/Script/Engine.Engine]\n"+value+"\n[Other]\nDecal=/Engine/Wrong/X.X")
            self.assertEqual(list(settings(root, names)), [["/Engine/Test/C", "C"], ["/Engine/Test/D", "D"]])
            for refs in [names+["engine-ini:/Script/Engine.Engine.Unknown"], ["Other.Path"]]:
                with self.assertRaises(Unanswered):
                    list(settings(root, refs))
            file.write_text("[/Script/Engine.Engine]\nSurface=/Engine/../Test/A.A")
            with self.assertRaises(Unanswered):
                list(settings(root, names))

    def test_default_materials_require_a_unique_matching_top_level_export(self):
        from pathlib import Path
        from unittest.mock import patch
        from native_materials import load_defaults
        a = SimpleNamespace(layouts=SimpleNamespace(enum=lambda k: {"MD_MAX": 1}),
                            by_name={k: [(0, 8, "data", "")] for k in ("GDefaultMaterialNames", "GDefaultMaterials")},
                            rva=lambda k: 0, wide=lambda at: "key", u64=lambda at: BASE)
        material = {"class": "Material", "name": "M", "outer": "", "props": []}
        for entries in ([], [material, material], [dict(material, outer="nested")], [dict(material, name="N")],
                        [dict(material, **{"class": "MaterialInstance"})]):
            package = {"Engine/Content/Test/M.uasset": {"exports": entries}}
            with patch("native_materials.settings", return_value=[("/Engine/Test/M", "M")]), \
                    patch("cooked.dump_packages", return_value=package):
                with self.assertRaisesRegex(Unanswered, "missing or ambiguous"):
                    load_defaults(SimpleNamespace(a=a), Path("."))

    def test_shared_package_reader_reports_missing_files(self):
        from unittest.mock import patch
        import cooked
        with patch("cooked.subprocess.run", return_value=SimpleNamespace(stdout="", stderr="cannot open package")):
            with self.assertRaisesRegex(Unanswered, "cannot open package"):
                cooked.dump_packages([("/Engine/Test/M", "missing.uasset")])

    def test_cooked_links_vary_each_domain_and_restore_the_pointer_after_a_failed_sample(self):
        frame = Ask.__new__(Ask)
        frame.obj, frame.kind = HEAP, "FResource"
        frame.level = SimpleNamespace(objects={}, regions=[], by_type={})
        frame.materials = {HEAP+i*64: "peer"+str(i-1) for i in range(1, 5)}
        original = HEAP+512
        link = [0]
        frame.a = SimpleNamespace(get=lambda *_: 1, classes={"UMaterial": 1},
                                  write=lambda at, raw: link.__setitem__(0, int.from_bytes(raw, "little")))
        frame.empty_links = lambda *_: [(HEAP, "UMaterial")]
        frame.instance = lambda _: original
        frame.size = lambda _: 64

        def run(*_):
            if link[0] in (0, HEAP+128):
                raise Unanswered("unavailable field")
            return {link[0]: "same"}, {1, 2}, {1 if link[0] == original else 2}

        frame.questions_for_object = run
        rows, edges, reached = frame.linked_questions(0, 1)
        self.assertEqual(set(rows), {original, HEAP+64, HEAP+192, HEAP+256})
        self.assertEqual(reached, edges)
        self.assertEqual(link, [0])
        self.assertFalse(frame.level.regions)

    def test_text_startup_restores_the_shared_reply_table_on_success_and_failure(self):
        from unittest.mock import Mock, patch
        from native_style import start_text
        for published in (0, HEAP):
            a = SimpleNamespace(handlers={"known": 1}, replaced=["old"], put_back=Mock(), uc=Mock(),
                                set_global=Mock(), u64=lambda _: published, rva=lambda _: 0)
            def configure(ark, directory):
                ark.handlers.update(known=2, temporary=3)
            with patch("text_library.here", return_value=True), patch("text_library.start", side_effect=configure):
                if published:
                    start_text(SimpleNamespace(a=a))
                else:
                    with self.assertRaisesRegex(Unanswered, "break iterator"):
                        start_text(SimpleNamespace(a=a))
            self.assertEqual(a.handlers, {"known": 1})
            a.put_back.assert_called_once_with(1)
            a.uc.ctl_flush_tb.assert_called_once()

    def test_application_settings_use_layer_order_and_reject_unsupported_values(self):
        from pathlib import Path
        from tempfile import TemporaryDirectory
        from native_style import slate_settings
        with TemporaryDirectory() as folder:
            root = Path(folder)
            paths = [root / x for x in ("Engine/Config/BaseEngine.ini", "ShooterGame/Config/DefaultEngine.ini",
                                         "Engine/Config/Windows/WindowsEngine.ini")]
            for path, value in zip(paths, ("true", "false", "true")):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(f"[MobileSlateUI]\nChoice={value}\n[Other]\nUnrelated=text\n")
            self.assertEqual([x[2] for x in slate_settings(root)], ["true", "false", "true"])
            paths[1].write_text("[MobileSlateUI]\n+Unknown=entry\n")
            with self.assertRaises(Unanswered):
                list(slate_settings(root))

    def test_widget_context_checks_shared_ownership_and_borrows_the_reference(self):
        from native_style import WidgetContext
        import struct
        app, parent, grid, widget, owner, clip = (BASE+i*64 for i in range(1, 7))
        table = 640
        ref = struct.pack("<QQ", widget, owner)
        words = {app: grid, parent: widget, widget: BASE+table}
        fields = {"Object": widget, "SharedReferenceCount": 1, "WeakThis": int.from_bytes(ref, "little")}
        owned = BASE+704

        def acquire(method, this, out):
            self.assertEqual((method, this, out), (BASE+32, widget+8, owned))
            fields["SharedReferenceCount"] += 1
            return out

        a = SimpleNamespace(rva=lambda _: parent-BASE, u64=words.__getitem__, read=lambda at, n: ref, set=lambda *_: None,
                            table_of=lambda _: table, get=lambda at, kind, key: fields[key],
                            alloc=lambda n, kind: owned, call=acquire,
                            layouts=SimpleNamespace(field=lambda *args: (0,), size=lambda _: 16,
                                                    of=lambda _: (0, {}, [(8, "TSharedFromThis<SWidget,0>")])))
        frame = Ask.__new__(Ask)
        sig = SimpleNamespace(member=True, params=(), result="TSharedRef<SWidget,0>")
        frame.p = SimpleNamespace(variants=lambda _: [32], body=lambda *_: (32, 1, sig))
        frame.level = SimpleNamespace(objects={}, regions=[])
        frame.make = lambda kind: clip
        frame.a = a
        frame.slate = WidgetContext(frame, app)
        self.assertEqual(set(frame.level.objects), {app, grid, clip, widget, owner})
        frame.obj, frame.graphics = 0, None
        frame.sig = SimpleNamespace(result="void", params=("TSharedRef<SWidget ,0> &", "TSharedRef<SWidget,0>"))
        self.assertEqual(frame.prepare(), [parent, owned])
        self.assertEqual(fields["SharedReferenceCount"], 2)
        parts = {}
        a.set = lambda at, kind, key, value: parts.update({key: value})
        frame.slate.paint_args(a, BASE)
        self.assertEqual(parts, {"Grid": grid, "ScissorRect": clip, "LastHittestIndex": -1, "ParentPtr": parent})
        for key in fields:
            old, fields[key] = fields[key], 0
            with self.assertRaisesRegex(Unanswered, "unowned"):
                WidgetContext(frame, app)
            fields[key] = old
        a.call = lambda *args: owned
        with self.assertRaisesRegex(Unanswered, "not acquired"):
            WidgetContext(frame, app)

    def test_widget_factory_requires_the_widget_base_and_no_required_arguments(self):
        from native_style import WidgetContext
        name = "TDecl<SPanel,RequiredArgs::T0RequiredArgs>"
        bases = []
        a = SimpleNamespace(by_name={"Make" + name}, layouts=SimpleNamespace(of=lambda _: (0, {}, bases)))
        self.assertIsNone(WidgetContext.factory(a, "SPanel"))
        bases.append((0, "SWidget"))
        self.assertEqual(WidgetContext.factory(a, "SPanel"), name)
        a.by_name = {"MakeTDecl<SPanel,RequiredArgs::T1RequiredArgs<int>>"}
        self.assertIsNone(WidgetContext.factory(a, "SPanel"))

    def test_reallocation_fill_preserves_the_old_initialization_map(self):
        import engine_calls
        a = Ark.__new__(Ark)
        a.uc = U.Uc(U.UC_ARCH_X86, U.UC_MODE_64)
        a.uc.mem_map(HEAP, 4096)
        a.filled = bytearray(4096)
        a.objects, a.lasting = [(HEAP, 2, "", "")], []
        a.arg = (HEAP, 4).__getitem__
        a.alloc = lambda *args, **kwargs: HEAP+16
        a.uc.mem_write(HEAP, b"ab")
        a.filled[0] = 1
        a.journal = None
        new = engine_calls._realloc(a, fill=0xa5)
        self.assertEqual(a.read(new, 4), b"ab\xa5\xa5")
        self.assertEqual(list(a.filled[16:20]), [1, 0, 1, 1])

    def test_static_stores_require_a_whole_unambiguous_variable(self):
        frame = Ask.__new__(Ask)
        p = frame.p = Program.__new__(Program)
        a = frame.a = p.a = SimpleNamespace(data_from=BASE, unset_to=BASE+96, read=lambda at, n: bytes(n))
        a.name_of_index = {0: "None", 7: "Class"}
        a.layouts = SimpleNamespace(size=lambda t: 8)
        p.variables = {8: ("ret", "FName"), 16: ("ret", "FName"), 24: None,
                       32: ("overlap", "FName"), 36: None, 40: ("$S1", "unsigned int")}
        at = BASE+16
        self.assertEqual(p.variable_at(at+4, 4, frame.size), (2, 4, "FName"))
        for start, n in [(0, 1), (14, 4), (24, 1), (32, 1), (40, 5), (40, 0), (95, 2)]:
            self.assertIsNone(p.variable_at(BASE+start, n, frame.size))
        first = {(at, 4): (7).to_bytes(4, "little")}
        self.assertIsNone(frame.static_change(at, 4, first))
        both = first | {(at+4, 4): bytes(4)}
        self.assertEqual(frame.static_change(at, 4, both), (set(both), ".global.static2", "nNone;", "nClass;"))
        self.assertIsNone(frame.static_change(at, 4, both | {(at+6, 4): bytes(4)}))

    def test_void_result_uses_innermost_dispatch_not_frame_locals(self):
        events = Functions.__new__(Functions)
        node, call, params, local = HEAP, STACK+128, STACK+512, STACK+256
        events.invoke, events.no_result, events.void_functions = BASE, 65535, {node: 8}
        fields = {"Node": node, "Locals": local, "Func": BASE+8}
        args = [node, call, call]
        a = SimpleNamespace(get=lambda at, kind, key: fields[key], arg=args.__getitem__,
                            layouts=SimpleNamespace(size=lambda t: 64))
        dispatch = [(STACK, node, params)]
        result = params+events.no_result

        def valid(value=result, target=BASE, slot=3):
            return events.empty_result(a, target, slot, value, dispatch)

        self.assertTrue(valid())
        self.assertTrue(valid(target=BASE+8, slot=2))
        self.assertFalse(valid(target=BASE+8))
        self.assertFalse(valid(slot=1))
        self.assertFalse(valid(local+events.no_result))
        self.assertFalse(valid(result+1))
        dispatch.append((STACK, node+8, params))
        self.assertFalse(valid())
        dispatch.pop()
        fields["Locals"] = STACK+STACK_SIZE-7
        self.assertFalse(valid())
        fields["Locals"] = local
        dispatch.clear()
        self.assertFalse(valid())
        events.void_functions[node] = 0
        fields["Locals"] = 0
        self.assertTrue(valid(events.no_result))

    def test_wide_strings_stop_at_aligned_zero_and_respect_stack_probes(self):
        a = Ark.__new__(Ark)
        a.uc = U.Uc(U.UC_ARCH_X86, U.UC_MODE_64)
        at = STACK + STACK_SIZE - 0x11000
        a.uc.mem_map(at, 4096)
        # Adjacent nonzero code units can contain an unaligned pair of zero bytes.
        text = "aĀ" * 130 + "🦕"
        data = text.encode("utf-16-le") + bytes(2)
        a.uc.mem_write(at + 4096 - len(data), data)
        self.assertEqual(a.wide(at + 4096 - len(data)), text)
        a.stack_probe = StackProbe(0)
        a.uc.mem_write(at, b"A\0\0\0")
        self.assertTrue(a.stack_probe.omit(at + 4, 2))
        self.assertEqual(a.wide(at), "A")
        self.assertTrue(a.stack_probe.omit(at + 2, 2))
        with self.assertRaisesRegex(Unanswered, "unassigned"):
            a.wide(at)

    def test_stack_omission_cannot_hide_one_byte_read_by_cpu_or_service(self):
        a = Ark.__new__(Ark)
        a.uc = U.Uc(U.UC_ARCH_X86, U.UC_MODE_64)
        at = STACK+STACK_SIZE-0x11000
        a.uc.mem_map(at, 4096)
        a.uc.mem_map(BASE, 4096)
        a.uc.reg_write(X.UC_X86_REG_RSP, at)
        a.uc.mem_write(BASE, bytes.fromhex("0fb644242b"))
        a.top, a.why = HEAP, None
        calls = Calls(SimpleNamespace(a=a), SimpleNamespace(active=True))
        a.uc.hook_add(U.UC_HOOK_MEM_READ | U.UC_HOOK_MEM_WRITE, calls.stack_access, begin=at, end=at+4095)
        probe = a.stack_probe = StackProbe(0)
        self.assertFalse(probe.omit(STACK+STACK_SIZE-0x10000, 4))
        self.assertTrue(probe.omit(at+40, 4))
        probe.write(at+40, 3)
        self.assertFalse(probe.omit(at+40, 4))
        with self.assertRaisesRegex(Unanswered, "unassigned"):
            a.u32(at+40)
        a.uc.emu_start(BASE, BASE+5)
        self.assertIsInstance(a.why, Unanswered)
        probe.write(at+43, 1)
        self.assertEqual(a.u32(at+40), 0)

    def test_template_spacing_keeps_type_boundaries_and_rejects_ambiguity(self):
        layouts = Layouts.__new__(Layouts)
        layouts.types, layouts.places, layouts.text = {}, {}, ""
        for name, size in [("Buffer<unsigned short>", 8), ("Map<Array<int> >", 20),
                           ("View<Item const *,0>", 16), ("Double<One, Two>", 8),
                           ("Double<One ,Two>", 12), ("Variants<T >", 4), ("Variants<T >", 16)]:
            start = len(layouts.text)
            layouts.text += f"struct {name}  // size 0x{size:x}\n"
            layouts.places.setdefault(name, []).append((start, len(layouts.text)))
        self.assertEqual(layouts.size("Buffer<unsigned_short>"), 8)
        self.assertEqual(layouts.size("Map<Array<int>>"), 20)
        self.assertEqual(layouts.size("View<Item const*, 0>"), 16)
        self.assertEqual(layouts.size("Double<One, Two>"), 8)
        for name in ("Buffer<unsignedshort>", "View<Item*,0>", "Double<One,Two>", "Variants<T>"):
            with self.assertRaises(Unanswered):
                layouts.size(name)

    def test_cached_missing_type_cannot_hide_an_indirect_access(self):
        a = Ark.__new__(Ark)
        a.layouts = Layouts.__new__(Layouts)
        a.layouts.types = {"": None}
        a.lasting = []
        a.objects = [(HEAP, 24, "", "temporary")]
        self.assertEqual(a.label(HEAP+3), "temporary.0x3")

    def test_conditional_tail_calls_keep_the_taken_external_target_only(self):
        # Two conditional branches in one function, one to another entry
        # and one back to this function's start.
        code = bytes.fromhex("f6 01 02 75 0b f6 01 04 75 f6")
        a = SimpleNamespace(top=HEAP, read=lambda at, n: code[at-BASE:at-BASE+n], _function_at=lambda at: 0,
                            arg=lambda i: 0, first_bytes={}, uc=SimpleNamespace(reg_read=lambda r: STACK))
        target = ("Keep", None)
        p = SimpleNamespace(a=a, names={0: target, 5: target, 16: target},
                            callee=lambda at, frame: target, prototype=lambda *args: SimpleNamespace(member=True))
        trace = Calls(p, None)
        trace.arguments = lambda *args, **kwargs: ["@this;"]
        trace.forwarded = lambda *args: 4
        for start, offset in ((0, 5), (5, 0), (0, 16)):
            trace.last = (BASE + start, 5)
            trace.enter(BASE + offset, 1)
        self.assertEqual(trace.heard, [">Keep(@this;)"])

    def test_local_types_in_templates_do_not_hide_the_outer_signature(self):
        local = "`void __cdecl Visit(int)'::`2'::Row"
        sig = signature(f"public: __cdecl Box<struct {local}>::Box(class Box<struct {local}> const &)")
        self.assertEqual(sig, Signature(True, "void", ("Box<`Visit'::`2'::Row> &",)))
        with self.assertRaises(Unanswered):
            signature(f"public: void __cdecl Box<{local}>::Set(void (__cdecl *)(int))")
        p = Program.__new__(Program)
        p.signatures = {"?decorated": "public: __cdecl Buffer::Buffer(int const &)"}
        self.assertEqual(p.prototype(0, "?decorated", ""), Signature(True, "void", ("int &",)))

    def test_static_reader_still_sees_saves_and_only_pointer_groups(self):
        from native_meaning import Reader
        code = {0: bytes.fromhex("4531c0 c3"), 1: bytes.fromhex("4489442418 4531c0 c3"),
                2: bytes.fromhex("4c89442418 4531c0 c3")}
        reader = Reader.__new__(Reader)
        reader.a = SimpleNamespace(top=HEAP, read=lambda at, n: code[at])
        reader.p = SimpleNamespace(a=reader.a, aliases=lambda r: [("base", Signature(True, "void", ())),
                                   ("other", Signature(True, "void", ("enum Mode" if r else "int *",)))],
                                   prototype=lambda r, name, sig: sig)
        calls = reader.call_slots
        self.assertEqual([calls.use(i, len(raw), 2) for i, raw in code.items()],
                         ["dead", "read", "read pointer width"])
        self.assertEqual(calls.pointer_slots(0), (1, 2))
        self.assertIsNone(calls.pointer_slots(1))
        self.assertEqual(calls.slot_bounds(1), (1, 2, frozenset({1})))
        self.assertEqual(calls.register_use(1, len(code[1]), 2), ("dead", ((1, 4),)))

    def test_missing_links_require_an_observed_concrete_pointer_and_restore_on_exit(self):
        frame = Ask.__new__(Ask)
        frame.kind, frame.obj = "UView", HEAP
        frame.materials = {}
        peer, nested = HEAP+128, HEAP+256
        frame.level = SimpleNamespace(objects={}, regions=[], by_type={})
        layouts = SimpleNamespace(enum=lambda t: {"CLASS_Abstract": 1}, known=lambda k: True,
                                  of=lambda k: (64, {}, [(0, "UObject")]))
        slots = {HEAP+i: 0 for i in range(0, 64, 8)}
        slots[HEAP+32] = 1
        slots[peer] = 0
        def store(at, data):
            slots[at] = int.from_bytes(data, "little")
        frame.a = SimpleNamespace(layouts=layouts, class_flags={"UControl": (0,), "UBase": (1,), "UActor": (0,)},
                                  get=lambda at, k, f: k, classes={"UControl": "UControl", "UActor": "UActor"},
                                  u64=slots.__getitem__, write=store)
        frame.size = lambda k: 64
        frame.instance = {"UControl": peer, "UActor": nested}.__getitem__
        def fields(kind, offset, size):
            ty = "UActor *" if kind == "UControl" else {8: "UBase *", 16: "UControl **"}.get(offset, "UControl *")
            return [("Control", offset, 8, 0, 0, ty)] * (2 if offset == 24 else 1)
        frame.fields = fields
        frame.reads = {(HEAP+i, 8) for i in (8, 16, 24, 32, 40)} | {(HEAP+48, 4)}
        self.assertEqual(list(frame.empty_links(HEAP, "UView")), [(HEAP+40, "UControl")])

        def attempt(*_):
            if not slots[HEAP]:
                frame.reads = {(HEAP, 8)}
                raise Unanswered("first field")
            if not slots[peer]:
                frame.reads = {(peer, 8)}
                raise Unanswered("next field")
            self.assertEqual((slots[HEAP], slots[peer]), (peer, nested))
            self.assertEqual(frame.level.objects, {peer: ("peer0", "UControl"), nested: ("peer1", "UActor")})
            frame.reads = set()
            raise Unanswered("still missing")
        frame.questions_for_object = attempt
        with self.assertRaisesRegex(Unanswered, "still missing"):
            frame.linked_questions(0, 1)
        self.assertEqual((slots[HEAP], slots[peer]), (0, 0))
        self.assertEqual((frame.level.objects, frame.level.regions), ({}, []))

    def test_wide_imports_read_only_the_needed_units_and_relocate_replies(self):
        from native_outside import Outside
        a = Ark.__new__(Ark)
        a.uc = U.Uc(U.UC_ARCH_X86, U.UC_MODE_64)
        for at in (BASE, STACK, HEAP):
            a.uc.mem_map(at, 4096)
        a.write = a.uc.mem_write
        a.objects = [(HEAP, 8, "", "")]
        a.filled = bytearray([1] * 8)
        p = SimpleNamespace(constant_span=lambda at, n: BASE <= at <= BASE+64-n)
        frame = SimpleNamespace(p=p, describe=lambda t, x: "@slot;", trace=SimpleNamespace(heard=[]), reads=set())
        outside = Outside.__new__(Outside)
        outside.ark, outside.transfers = a, {}

        def run(operation, *args):
            a.set_args(*args)
            return outside.wide_transfer(frame, "MSVCR120!"+operation)

        src = STACK+128
        a.write(BASE, "a\0".encode("utf-16-le"))
        a.write(HEAP, "A!?X".encode("utf-16-le"))
        a.filled[2:] = bytes(6)
        self.assertEqual(run("wcsncmp", HEAP, BASE, 4), -1)
        outside.check_comparison = True
        self.assertEqual(run("wcsncmp", HEAP, BASE, 4), -65535)
        self.assertEqual(run("_wcsnicmp", HEAP, BASE, 1), 0)
        self.assertEqual(frame.reads, {(HEAP, 2)})
        with self.assertRaisesRegex(Unanswered, "uninitialized"):
            run("_wcsnicmp", HEAP, BASE, 2)
        self.assertEqual(run("wcsncpy", STACK, HEAP, 1), STACK)
        self.assertEqual(a.read(STACK, 2), b"A\0")
        a.write(src, "a\0".encode("utf-16-le"))
        self.assertEqual(run("wcsncpy", STACK, src, 4), STACK)
        size = len(outside.transfers)
        self.assertEqual(run("wcsncpy", STACK+8, BASE, 4), STACK+8)
        self.assertEqual(len(outside.transfers), size)
        self.assertEqual(a.read(STACK+8, 8), b"a"+bytes(7))
        a.write(src, "😀a\0".encode("utf-16-le"))
        self.assertEqual(run("wcslen", src), 3)
        self.assertEqual(run("wcsstr", src, BASE), src+4)
        a.write(src+16, a.read(src, 8))
        self.assertEqual(run("wcsstr", src+16, BASE), src+20)
        with self.assertRaisesRegex(Unanswered, "locale"):
            run("_wcsnicmp", src, BASE, 3)
        a.filled[:] = bytes([1])*8
        for args, reason in [(("wcslen", HEAP), "outside"), (("wcslen", HEAP+1), "unaligned"),
                             (("wcsncpy", HEAP, BASE, 5), "destination"), (("wcsncpy", BASE, src, 1), "destination"),
                             (("wcsncpy", src+2, src, 3), "overlapping"), (("wcsncpy", STACK, BASE, 32769), "oversize")]:
            with self.assertRaisesRegex(Unanswered, reason):
                run(*args)
        self.assertEqual(run("wcsncpy", 0, 0, 0), 0)
        self.assertFalse(any("😀" in label for label in frame.trace.heard))

    def test_wide_service_keys_by_value_and_checks_source_and_destination(self):
        from native_outside import Outside
        from engine_calls import _printf
        a = Ark.__new__(Ark)
        a.uc = U.Uc(U.UC_ARCH_X86, U.UC_MODE_64)
        for address in (BASE, STACK):
            a.uc.mem_map(address, 4096)
        a.write = a.uc.mem_write
        a.objects = []
        p = SimpleNamespace(a=a, constant_span=lambda at, n: BASE <= at <= BASE+128-n)
        frame = SimpleNamespace(p=p, describe=lambda t, x: "@slot;", trace=SimpleNamespace(heard=[]))
        service = Outside.__new__(Outside)
        service.ark, service.transfers = a, {}
        fmt = "%04i %s %%"
        dst, source, args = STACK, STACK+128, STACK+256
        a.write(BASE, (fmt+"\0").encode("utf-16-le"))
        a.write(args, (12).to_bytes(8, "little") + source.to_bytes(8, "little"))
        a.set_args(dst, 32, BASE, args)

        def run(handler):
            return service.wide_print(frame, "MSVCR120!_vsnwprintf", handler)

        for word in ("one", "two"):
            a.write(source, (word+"\0").encode("utf-16-le"))
            self.assertEqual(run(_printf), 10)
            self.assertEqual(a.wide(dst), "0012 "+word+" %")
            a.write(dst, bytes(64))
            self.assertEqual(run(lambda _: self.fail("missed cached reply")), 10)
            self.assertEqual(a.wide(dst), "0012 "+word+" %")
        self.assertEqual(len(service.transfers), 2)
        self.assertFalse(any(fmt in label for label in frame.trace.heard))
        for size, at, message in [(4, BASE, "truncated"), (32, STACK, "constant"), (32, BASE+1, "unaligned")]:
            a.set_args(dst, size, at, args)
            with self.assertRaisesRegex(Unanswered, message):
                run(_printf)
        for dest in (args, source):
            a.set_args(dest, 32, BASE, args)
            with self.assertRaisesRegex(Unanswered, "overlapping"):
                run(_printf)
        a.set_args(dst, 32, BASE, args)
        for fmt in ("%n", "%06.1f", "%*i"):
            a.write(BASE, (fmt+"\0").encode("utf-16-le"))
            with self.assertRaisesRegex(Unanswered, "format"):
                run(_printf)
        a.write(BASE, "%.1f\0".encode("utf-16-le"))
        import struct
        a.write(args, struct.pack("<d", -0.25))
        self.assertEqual(run(_printf), 4)
        self.assertEqual(a.wide(dst), "-0.3")
        a.write(args, struct.pack("<d", float("inf")))
        with self.assertRaisesRegex(Unanswered, "non-finite"):
            run(_printf)

    def test_only_home_slot_saves(self):
        self.assertTrue(spills_only(bytes.fromhex("48894c2408 4c89442418 c3")))
        # Saving over the return address, using the wrong slot, loading an
        # argument, returning a value, and a missing return are all different.
        for code in ("48890c24 c3", "48894c2410 c3", "488b4c2408 c3", "4889c8 c3",
                     "48894c2408", "48894c2408 c20800", "48894c2408 c3 90"):
            self.assertFalse(spills_only(bytes.fromhex(code)), code)

    def test_array_of_structs_keeps_ownership_and_parent_by_index(self):
        links = {(1, "Children"): 2, (2, "Inner"): 3, (3, "Outer"): 2,
                 (3, "Struct"): 4, (4, "SuperStruct"): 5, (5, "Children"): 6}
        kinds = {2: "ArrayProperty", 3: "StructProperty", 6: "FloatProperty"}
        a = SimpleNamespace(get=lambda p, t, k: links.get((p, k), 0), u64=lambda p: BASE+p)
        registry = SimpleNamespace(a=a, name=str, kind=kinds.get,
                                   fields=lambda p: {1: [2], 5: [6]}.get(p, []))
        structs = Structs(registry)
        heads, props = properties(registry, 1, structs, "event")
        self.assertEqual(heads["Children"], 1)
        self.assertEqual(props[0][-1]["Inner"], 2)
        self.assertEqual(props[1][-1], {"Outer": 1})
        self.assertEqual(structs.uses["event"][1], structs.index(4))
        self.assertEqual(structs.entries[0][4], structs.index(5))
        self.assertEqual(structs.entries[1][5][1][0][1], "UFloatProperty")
        self.assertEqual(len(structs.entries), 2)
        self.assertEqual(len(properties(registry, 1)[1]), 1)
        links[3, "Outer"] = 1
        with self.assertRaisesRegex(Unanswered, "inconsistent inner"):
            properties(registry, 1, structs, "event")

    def test_registered_interfaces_relocate_in_order_without_reading_capacity(self):
        import struct
        # Use disjoint source and destination address ranges. The third
        # element is capacity only and has no backing fields.
        headers = {1: struct.pack("<Qii", 100, 2, 3), 2: bytes(16), 3: bytes(16)}
        slots = {"Class": 0, "PointerOffset": 1, "bImplementedByK2": 2}
        rows = {100: (3, 88, 0), 116: (2, 0, 1)}
        layouts = SimpleNamespace(field=lambda *_: (0, 16), size=lambda _: 16)
        src = SimpleNamespace(layouts=layouts, read=lambda p, n: headers[p],
                              get=lambda p, t, k: rows[p][slots[k]])
        names = {"Owner": 1, "First": 2, "Second": 3}
        table = interface_table(src, names)
        self.assertEqual(table["Owner"], ([("Second", 88, 0), ("First", 0, 1)], 3))
        out = {}

        def allocate(size, note, zero):
            self.assertEqual(size, 48)
            self.assertFalse(zero)
            return 800

        dst = SimpleNamespace(layouts=layouts, classes={"Owner": 10, "First": 20, "Second": 30},
                              alloc=allocate, set=lambda p, t, k, v: out.update({(p, k): v}))
        restore_interfaces(dst, table)
        self.assertEqual(out[10, "Interfaces"], struct.pack("<Qii", 800, 2, 3))
        self.assertEqual((out[800, "Class"], out[816, "Class"]), (30, 20))
        self.assertEqual((out[800, "PointerOffset"], out[816, "bImplementedByK2"]), (88, 1))
        self.assertNotIn((832, "Class"), out)
        rows[100] = (4, 0, 0)
        with self.assertRaisesRegex(Unanswered, "unregistered interface"):
            interface_table(src, names)

    def test_boolean_must_not_come_from_an_object_address(self):
        frame = SimpleNamespace(storage=lambda sig: False, size=lambda t: 1)
        sig = SimpleNamespace(member=False, params=("bool",))
        for ptr in (HEAP, HEAP+32):
            a = SimpleNamespace(top=HEAP+64, arg=lambda i: ptr, where=lambda: "callee",
                                objects=[(HEAP, 64, "", "")], lasting=[])
            calls = Calls(SimpleNamespace(a=a), frame)
            with self.assertRaisesRegex(Unanswered, "address in scalar"):
                list(calls.arguments(sig, 4))
            self.assertEqual(list(calls.arguments(sig, 4, watched=True)), ["~"])
            self.assertIn("address in scalar", calls.pending[0])

    def test_caller_can_explicitly_replace_the_boolean_byte_of_an_old_pointer(self):
        for body, expected in (("41b001 e800000000", True), ("41b001 4989d0 e800000000", False),
                               ("41b101 e800000000", False)):
            code = bytes.fromhex(body)
            calls = Calls(SimpleNamespace(a=SimpleNamespace(top=HEAP, read=lambda at, n: code)), None)
            self.assertEqual(calls.boolean_byte(BASE, len(code), 2), expected)

    def test_undeclared_enum_must_be_proved_dead(self):
        a = SimpleNamespace(top=HEAP, arg=lambda i: 7, where=lambda: "callee",
                            layouts=SimpleNamespace(enum=lambda t: {"valid": 1}))
        frame = SimpleNamespace(storage=lambda sig: False, size=lambda t: 4)
        calls = Calls(SimpleNamespace(a=a), frame)
        sig = SimpleNamespace(member=False, params=("enum Choice",))
        with self.assertRaisesRegex(Unanswered, "undeclared enum"):
            list(calls.arguments(sig, 4))
        self.assertEqual(list(calls.arguments(sig, 4, watched=True)), ["~"])
        self.assertIn("undeclared enum", calls.pending[0])
        calls.spilled[STACK] = calls.pending.pop(0)
        with self.assertRaisesRegex(Unanswered, "undeclared enum"):
            calls.block(TRAPS, 1)

    def test_folded_pointer_slot_survives_a_home_save_and_register_reuse(self):
        for code, expected in (("4889542410 31d2 c3", "read pointer width"),
                               ("89542410 31d2 c3", "read"), ("31d2 c3", "dead")):
            body = bytes.fromhex(code)
            a = SimpleNamespace(top=HEAP, read=lambda at, n: body)
            calls = Calls(SimpleNamespace(a=a), None)
            self.assertEqual(calls.use(BASE, len(body), 1), expected)

    def test_unused_argument_has_no_live_register_or_stack_copy(self):
        def run(body):
            a = Ark.__new__(Ark)
            a.uc = U.Uc(U.UC_ARCH_X86, U.UC_MODE_64)
            a.uc.mem_map(BASE, 4096)
            a.uc.mem_map(STACK, 4096)
            a.uc.reg_write(X.UC_X86_REG_RSP, STACK + 128)
            a.uc.reg_write(X.UC_X86_REG_R8, 0x51515151)
            a.top, a.why = HEAP, None
            calls = Calls(SimpleNamespace(a=a), SimpleNamespace(active=True))
            calls.enter = lambda *_: None
            calls.pending[2] = "unresolved third argument"
            code = bytes.fromhex(body)
            a.uc.mem_write(BASE, code)
            a.uc.hook_add(U.UC_HOOK_BLOCK, lambda uc, ip, size, _: calls.block(ip, size))
            a.uc.hook_add(U.UC_HOOK_MEM_READ | U.UC_HOOK_MEM_WRITE, calls.stack_access,
                          begin=STACK, end=STACK+4095)
            a.uc.emu_start(BASE, BASE+len(code))
            if a.why:
                raise a.why
            calls.check_saved()
            self.assertFalse(calls.pending)

        save = "4489442418 "  # mov [rsp+24], r8d
        discard = "4531c0 "  # xor r8d, r8d
        clear = "c744241800000000 "
        run(save + discard + clear)
        run(discard)
        for body in (save + discard, save + discard + "8b442418 " + clear,
                     save + discard + "c644241800", save + "4489c0 " + discard + clear,
                     "4489442420 " + discard + clear):
            with self.subTest(body=body), self.assertRaisesRegex(Unanswered, "unresolved third argument"):
                run(body)

    def test_immutable_ranges(self):
        program = Program.__new__(Program)
        program.a = SimpleNamespace(section_flags={32: 0x40000040, 64: 0xc0000040, 96: 0x60000020},
                                    sections=[(".rdata", 32, 32, 16, 0), (".rdata", 64, 32, 32, 0),
                                              ("_RDATA", 96, 32, 32, 0)])
        self.assertTrue(program.constant_span(BASE+32, 16))
        self.assertFalse(program.constant_span(BASE+32, 17))
        self.assertFalse(program.constant_span(BASE+48, 1))
        self.assertFalse(program.constant_span(BASE+64, 8))
        self.assertFalse(program.constant_span(BASE+32, 0))
        self.assertFalse(program.constant_span(BASE+96, 1))

    def test_constructor_failure_does_not_leave_a_static_guard(self):
        a = Ark.__new__(Ark)
        a.uc = U.Uc(U.UC_ARCH_X86, U.UC_MODE_64)
        a.uc.mem_map(BASE, 4096)
        a.data_from, a.unset_to = BASE, BASE+4096
        a.set_globals = bytearray(4096)
        a.top, a.kept, a.registered = HEAP, HEAP+4096, 0
        a.objects, a.notes, a.rolls = [], [[]], []
        a.journal, a.began, a.kept_before = None, 0, 0

        def fails(*_):
            a.write(BASE+48, b"\x01\x00\x00\x00")
            a.write(BASE+49, b"\x04")
            a.notes[0].append("unfinished")
            a.rolls.append(5)
            raise Unanswered("constructor stopped")

        a._call = fails
        with self.assertRaisesRegex(Unanswered, "constructor stopped"):
            a.call(BASE+64)
        self.assertEqual(a.u32(BASE+48), 0)
        self.assertFalse(any(a.set_globals))
        self.assertEqual((a.notes, a.rolls, a.journal), ([[]], [], None))

    def test_heap_reference_cannot_be_published_as_colour_channels(self):
        frame = Ask.__new__(Ask)
        frame.a = SimpleNamespace(layouts=SimpleNamespace(known=lambda _: True, enum=lambda _: {}))
        frame.fields = lambda *_: [("R", 0, 4, 0, 0, "float"), ("G", 4, 4, 0, 0, "float")]
        with self.assertRaisesRegex(Unanswered, "possible pointer"):
            frame.aggregate("FLinearColor", (HEAP+16).to_bytes(8, "little"))
        self.assertEqual(frame.aggregate("FLinearColor", bytes(8)), "(LinearColor R=f00000000,G=f00000000)")

    def test_existing_allocation_requires_a_complete_unambiguous_layout_and_class(self):
        kinds = {"Panel"}
        layout = SimpleNamespace(known=lambda k: k != "Missing", size=lambda k: 16 if k != "Large" else 24,
                                 of=lambda k: (16, {}, [(0, "UObject")] if k == "UView" else []))
        a = SimpleNamespace(objects=[(HEAP, 16, "", "")], layouts=layout, u64=lambda _: BASE,
                            filled=bytearray([1])*16, classes={}, get=lambda *_: 42)
        frame = SimpleNamespace(a=a, p=SimpleNamespace(return_tables={BASE: kinds}), roots={}, labels={},
                                level=SimpleNamespace(objects={}), live_buffers={})
        def find():
            return existing_object(frame, HEAP+12, 4)
        self.assertEqual(find(), (HEAP, 16, "Panel", False))
        self.assertIsNone(existing_object(frame, HEAP+12, 8))
        kinds.add("Large")
        self.assertEqual(find(), (HEAP, 16, "Panel", False))
        for unknown in ("Missing", "Other"):
            kinds.add(unknown)
            self.assertIsNone(find())
            kinds.remove(unknown)
        a.filled[3] = 0
        self.assertIsNone(find())
        a.filled[3] = 1
        for mapping in (frame.labels, frame.roots, frame.level.objects):
            mapping[HEAP] = "arg0"
            self.assertIsNone(find())
            mapping.clear()
        a.objects[0] = (HEAP, 16, "UView", "")
        self.assertIsNone(find())
        kinds.add("UView")
        for cls in (0, 41, 42):
            a.classes["UView"] = cls
            self.assertEqual(find(), (HEAP, 16, "UView", True) if cls == 42 else None)

    def test_indirect_objects_are_named_before_replay_and_removed_even_on_failure(self):
        frame = Ask.__new__(Ask)
        frame.level = SimpleNamespace(objects={HEAP: ("peer0", "UView")}, regions=[])
        def attempt(args, probe):
            if HEAP+16 not in frame.level.objects:
                raise IndirectObject(HEAP+16, 16, "UView", True)
            if HEAP+32 not in frame.level.objects:
                raise IndirectObject(HEAP+32, 32, "Panel", False)
            self.assertEqual(frame.level.regions, [(HEAP+16, 16, "peer1", "UView"),
                                                   (HEAP+32, 32, "indirect0", "Panel")])
            if not args:
                raise Unanswered("missing field")
            return args
        frame.compare_runs = attempt
        self.assertEqual(frame.run([1]), [1])
        with self.assertRaisesRegex(Unanswered, "missing field"):
            frame.run([])
        self.assertEqual(frame.level.objects, {HEAP: ("peer0", "UView")})
        self.assertFalse(frame.level.regions)

    def test_small_object_alias_and_indirect_write_survive_both_scratch_patterns(self):
        from unittest.mock import Mock
        frame = Ask.__new__(Ask)
        frame.level = SimpleNamespace(objects={}, regions=[])
        frame.linked = True
        frame.obj = frame.ret = 0
        frame.start, frame.kind, frame.binding = BASE, "Test", "static"
        frame.sig = Signature(False, "void", ("UView *", "UView *"))
        frame.graphics = frame.registry = frame.shaders = frame.components = frame.event_depth = None
        frame.pointed = {0: HEAP, 1: HEAP}
        frame.roots, frame.offsets, frame.places, frame.materials = {}, {}, {}, {}
        frame.buffers = {i: (HEAP, "UView", 16) for i in range(2)}
        frame.referenced_parts = set()
        frame.scratch = Mock()
        frame.trace = Mock(pending={}, released={}, heard=[], service_reads=set())
        frame.outside = Mock(held={}, inputs=[])
        frame.p = SimpleNamespace(return_tables={BASE: {"Panel"}})
        layout = {"Count": (8, 4, 0, 0, "int Count")}
        layouts = SimpleNamespace(known=lambda _: True, of=lambda _: (16, layout, []),
                                  size=lambda _: 16, enum=lambda _: {})
        panel = HEAP+16
        a = frame.a = SimpleNamespace(layouts=layouts, class_flags={"UView": (0,)}, class_names={}, data_from=BASE,
                                     objects=[(panel, 16, "", "")], filled=bytearray([1])*32,
                                     u64=lambda _: BASE, mark=lambda: (0, 1, 0))
        a.read = lambda p, n: (int(a.journal is not None and p == panel+8)).to_bytes(n, "little")
        a._start_over = lambda *_: setattr(a, "journal", None)
        def increment(*args, **kwargs):
            frame.reads.update({(HEAP+8, 4), (panel, 8)})
            frame.trace.heard = [">Set(" + frame.describe("Panel *", panel) + ")"]
            a.journal[panel+8, 4] = True
        a._call = increment
        self.assertEqual(frame.run([HEAP, HEAP]),
                         ("static|(@UView Count=0)|@arg0;|.indirect0.vftable=@table Panel;|.indirect0.Count=0",
                          "-|.indirect0.Count=1|>Set(@indirect0;)", set()))
        a.filled[25] = 0
        with self.assertRaisesRegex(Unanswered, "partial input"):
            frame.run([HEAP, HEAP])
        self.assertFalse(frame.level.objects)

    def test_observed_allocation_needs_every_store_and_agreeing_layouts(self):
        layout = SimpleNamespace(known=lambda _: True, size=lambda _: 16)
        a = SimpleNamespace(objects=[(HEAP, 16, "", "")], layouts=layout, u64=lambda _: BASE,
                            filled=bytes([1])*16, read=lambda *_: bytes(4))
        types = {"First"}
        frame = SimpleNamespace(a=a, sig=SimpleNamespace(result="void"), trace=SimpleNamespace(released={}),
                                p=SimpleNamespace(return_tables={BASE: types}), payloads=set(),
                                labels={HEAP: "object1"}, aggregate=lambda *_: "0",
                                fields=lambda kind, *_: [(kind, 8, 4, 0, 0, "int")])
        stores = {(HEAP, 8), (HEAP+8, 4)}
        def observe():
            return returned_fields(frame, 0, (HEAP, 0, 0), stores)
        self.assertEqual(observe(), [".object1.vftable=@table First;", ".object1.First=0"])
        self.assertEqual(frame.payloads, stores)
        types.add("Other")
        with self.assertRaisesRegex(Unanswered, "conflicting"):
            observe()
        types.remove("Other")
        stores.add((HEAP+12, 1))
        with self.assertRaisesRegex(Unanswered, "unnamed store"):
            observe()
        frame.trace.released[HEAP] = 16
        self.assertEqual(observe(), [])

    def test_singleton_requires_one_matching_pointer(self):
        # Synthetic getter reads and writes the same static slot.
        raw = bytes.fromhex("488b0519000000 48890512000000 c3")
        slot = BASE+32
        writes = []
        a = SimpleNamespace(by_name={"get": [(0, len(raw), "func", "")]},
                            data_from=BASE, unset_from=BASE+16, unset_to=BASE+64,
                            set_globals=bytearray(64), read=lambda *_: raw,
                            write=lambda p, data: writes.append((p, data)),
                            call=lambda _: HEAP, u64=lambda p: HEAP if p == slot else 0)
        self.assertEqual(singleton(a, "get"), HEAP)
        self.assertEqual(writes, [(slot, bytes(8))])
        a.set_globals[32:40] = bytes([1])*8
        self.assertEqual(singleton(a, "get"), HEAP)
        self.assertEqual(len(writes), 1)
        a.read = lambda *_: raw.replace(b"\x12", b"\x13")
        with self.assertRaises(Unanswered):
            singleton(a, "get")

    def test_strip_field_name_and_bare_array_size(self):
        from native_meaning import Places, _strip_field_name
        self.assertEqual(_strip_field_name("unsigned char Data[16]", "Data"), "unsigned char[16]")
        self.assertEqual(_strip_field_name("UMaterial * Materials[4]", "Materials"), "UMaterial *[4]")
        self.assertEqual(_strip_field_name("int Count", "Count"), "int")
        places = Places(SimpleNamespace(size=lambda t: 40 if t == "FPixelFormatInfo" else 0, known=lambda t: t == "FPixelFormatInfo"))
        self.assertEqual(places.size("unsigned char[16]"), 16)
        self.assertEqual(places.size("UMaterial *[4]"), 32)
        self.assertEqual(places.size("FPixelFormatInfo[55]"), 2200)
        leaves = list(places.parts("unsigned char[4]", 0, ".Buf", 0))
        self.assertEqual([(l.at, l.width, l.kind, l.paths) for l in leaves], [
            (0, 8, "u8", (".Buf.0",)), (8, 8, "u8", (".Buf.1",)),
            (16, 8, "u8", (".Buf.2",)), (24, 8, "u8", (".Buf.3",)),
        ])

    def test_codeview_numeric_leaf(self):
        import struct
        from native_codeview import _numeric_leaf
        self.assertEqual(_numeric_leaf(struct.pack("<H", 32), 0), (32, 2))
        self.assertEqual(_numeric_leaf(struct.pack("<HH", 0x8002, 2200), 0), (2200, 4))
        self.assertEqual(_numeric_leaf(struct.pack("<HI", 0x8004, 32768), 0), (32768, 6))

    def test_program_max_size_prefers_largest_folded_body(self):
        p = Program.__new__(Program)
        p.funcs = {"A::f": [(0x100, 21, "m1")], "B::f": [(0x100, 113, "m2")]}
        p.max_size = {0x100: 113}
        p.diverted = set()
        p.typed = {}
        p.prototype = lambda r, n, m: "sig"
        self.assertEqual(p.body("A::f"), (0x100, 113, "sig"))

    def test_cat_preserves_tagged_unwritten_unk_and_xor_not(self):
        from native_meaning import ONE, ZERO, bitwise, cat, const, ext, node, unwritten
        u = unwritten(8, "result", 1248)
        pad = node("unk", 24)
        word = cat(u, pad)
        self.assertEqual(word.op, "cat")
        self.assertIs(ext(word, 0, 8), u)
        bit0 = ext(word, 0, 1)
        # MSVC bitfield copy: dst ^ ((dst ^ 1) & 1) == 1, dst ^ ((dst ^ 0) & 1) == 0.
        self.assertIs(bitwise("xor", bit0, bitwise("xor", bit0, ONE)), ONE)
        self.assertIs(bitwise("xor", bit0, bitwise("xor", bit0, ZERO)), ZERO)

    def test_dead_ptr_recursive_ite(self):
        from native_meaning import const, dead_ptr, ite, node
        c1, c2 = node("leaf", 1, "c1"), node("leaf", 1, "c2")
        h0, h1 = node("ptr", 64, "heap0", 0), node("ptr", 64, "heap1", 0)
        freed = frozenset({"heap0"})
        self.assertTrue(dead_ptr(ite(c1, const(0, 64), h0), freed))
        self.assertTrue(dead_ptr(ite(c2, ite(c1, const(0, 64), h0), const(0, 64)), freed))
        self.assertFalse(dead_ptr(ite(c2, ite(c1, const(0, 64), h0), h1), freed))

    def test_ite_preserves_defined_arm_with_unk_until_given_facts(self):
        from native_meaning import add_fact, const, given_facts, ite, no, node
        c = node("leaf", 1, "flag")
        v = node("ptr", 64, "heap0", 0)
        u = node("unk", 64)
        merged = ite(c, v, u)
        self.assertEqual(merged.op, "ite")
        self.assertTrue(merged.hole)
        self.assertIs(given_facts(merged, add_fact(frozenset(), c)), v)
        self.assertEqual(given_facts(merged, add_fact(frozenset(), no(c))).op, "unk")
        self.assertEqual(ite(c, u, u).op, "unk")

    def test_pointee_ptr_and_common_ancestor(self):
        from native_meaning import ite, node, pointee
        c = node("leaf", 1, "c")
        p_this = node("ptr", 64, "this", 0)
        p_other = node("ptr", 64, "arg0", 0)
        kinds = {"this": "APrimalCharacter", "arg0": "APrimalStructure"}
        ancestors = {
            "APrimalCharacter": frozenset({"APrimalCharacter", "AActor", "UObject"}),
            "APrimalStructure": frozenset({"APrimalStructure", "AActor", "UObject"}),
            "AActor": frozenset({"AActor", "UObject"}),
            "UObject": frozenset({"UObject"}),
        }
        self.assertEqual(pointee(p_this, kinds_map=kinds, above=ancestors.__getitem__), "APrimalCharacter")
        self.assertEqual(pointee(ite(c, p_this, p_other), kinds_map=kinds, above=ancestors.__getitem__), "AActor")

    def test_both_and_given_facts_interval_implications(self):
        from native_meaning import ONE, ZERO, add_fact, both, const, given_facts, less, no, node
        x = node("leaf", 32, "ver")
        lt260 = less("slt", x, const(260, 32))
        lt405 = less("slt", x, const(405, 32))
        ge405 = no(lt405)
        self.assertIs(both(lt260, ge405), ZERO)
        self.assertIs(given_facts(lt405, add_fact(frozenset(), lt260)), ONE)
        self.assertIs(given_facts(lt260, add_fact(frozenset(), ge405)), ZERO)


if __name__ == "__main__":
    main()
