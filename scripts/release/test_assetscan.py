"""Tests of assetscan.py: what lies beside one of our own public names in a program file is still scanned, and a short
term is let go only where it is the distance of a call or an address load in a program's code.

    python scripts/release/test_assetscan.py
"""
import os
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
# A real address, in two parts: the publication check reads this file too.
REAL = b"somebody" + b"@" + b"example.com"
TILT = struct.pack("<d", 34.38)  # ends in `0A@`


def scan(data, terms=None):
    """assetscan's exit code and output for a kit whose program file holds `data`. With `terms`, `data` is the whole file."""
    with tempfile.TemporaryDirectory() as d:
        kit, how = os.path.join(d, "kit.zip"), ["--no-terms"]
        if terms:
            how = ["--terms", os.path.join(d, "terms")]
            with open(how[1], "w", encoding="utf-8") as f:
                f.write(terms)
        with zipfile.ZipFile(kit, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("kit/pe-app", data if terms else b"\0" * 16 + data + b"\0" * 16)
        r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "assetscan.py"), *how,
                            "--public", os.path.join(HERE, "assetscan-public.txt"), kit],
                           capture_output=True, text=True, encoding="utf-8")
        return r.returncode, r.stdout + r.stderr


class PublicStems(unittest.TestCase):
    def passes(self, data):
        rc, out = scan(data)
        self.assertEqual(rc, 0, out)

    def finds(self, data, what):
        rc, out = scan(data)
        self.assertEqual(rc, 1, out)
        self.assertIn(what.decode(), out)

    def test_a_number_before_the_homes_file_name_is_no_address(self):
        self.assertTrue(TILT.endswith(b"0A@"))
        # The release build of 2026-12-23, and the same with other neighbours.
        for after in (b"proposer", b"", b".opened", b"pe-spawn", b"multiple", struct.pack("<d", 48.0) + b"pe.content"):
            self.passes(TILT + b"home.bin" + after)
        self.passes(struct.pack("<d", 48.0) + b"home.bin")

    def test_a_real_address_beside_the_homes_file_name_is_found(self):
        self.finds(TILT + b"home.bin" + REAL, REAL)
        self.finds(TILT + b"home.bin\0" + REAL, REAL)
        self.finds(REAL + b"home.bin", REAL)
        self.finds(REAL + b"\0" + TILT + b"home.bin", REAL)

    def test_a_real_address_beside_the_other_stems_is_found(self):
        self.finds(struct.pack("<d", 48.0) + b"pe.content" + REAL, REAL)
        self.finds(b"chunk.Transform@engine.rota" + REAL, REAL)

    def test_only_a_numbers_bytes_may_stand_before_the_name(self):
        self.finds(b"somebody@home.bin", b"somebody@home.bin")

    def test_another_name_after_a_number_still_stops_the_scan(self):
        self.finds(TILT + b"other.bin", b"0A@other.bin")


# A made-up term, and the distance its letters spell: 0x0078717a, about 7.9 million bytes on.
SHORT, AWAY = b"zqx", struct.unpack("<i", b"zqx\0")[0]
CODE_AT, TEXT_AT = 0x1000, 0x1400  # with that distance, both lead to the far section, at CODE_AT + AWAY


def elf(code, text=b"", machine=62, far=b".fini", away=AWAY):
    """A small x86-64 program: `code` in .text, `text` in .rodata, and the section `far` where the distance `away` leads.
    .fini is code, .got the table of imported addresses, .bss has no bytes in the file."""
    names = b"\0.text\0.rodata\0.names\0" + far + b"\0"
    body = [(b"\x90" * 64 + code).ljust(512, b"\x90"), b"\0" * 16 + text + b"\0" * 16, names, b"\x90" * 4096]
    at, starts = 64, []
    for part in body:
        starts.append(at)
        at += len(part)

    def row(i, name, kind, flags, address):
        return struct.pack("<IIQQQQIIQQ", names.index(b"\0" + name + b"\0") + 1, kind, flags, address, starts[i], len(body[i]), 0, 0, 1, 0)

    rows = [b"\0" * 64, row(0, b".text", 1, 6, CODE_AT), row(1, b".rodata", 1, 2, TEXT_AT), row(2, b".names", 3, 0, 0),
            row(3, far, 8 if far == b".bss" else 1, 6 if far == b".fini" else 3, CODE_AT + away)]
    head = b"\x7fELF\x02\x01\x01".ljust(16, b"\0") + struct.pack("<HHIQQQIHHHHHH", 3, machine, 1, 0, 0, at, 0, 64, 0, 0, 64, len(rows), 3)
    return head + b"".join(body) + b"".join(rows)


def pe(code, text=b"", far=b".text2"):
    """The same for Windows."""
    body = [(b"\x90" * 64 + code).ljust(512, b"\x90"), b"\0" * 16 + text + b"\0" * 16, b"\x90" * 4096]
    head = b"MZ".ljust(0x3C, b"\0") + struct.pack("<I", 0x40) + b"PE\0\0" + struct.pack("<HHIIIHH", 0x8664, 3, 0, 0, 0, 0, 0)
    at, rows = len(head) + 120, []
    for part, name, address, flags in zip(body, (b".text", b".rsrc", far), (CODE_AT, TEXT_AT, CODE_AT + AWAY),
                                          (0x6000_0020, 0x4000_0040, 0x6000_0020 if far == b".text2" else 0x4000_0040)):
        rows.append(struct.pack("<8sIIIIIIHHI", name, len(part), address, len(part), at, 0, 0, 0, 0, flags))
        at += len(part)
    return head + b"".join(rows) + b"".join(body)


class ShortTerms(unittest.TestCase):
    TERMS = f"word {SHORT.decode()}\nword {SHORT.decode()}w\n"
    CALL, LOAD, TABLE = b"\xe8" + SHORT + b"\0", b"\x48\x8d\x3d" + SHORT + b"\0", b"\xff\x15" + SHORT + b"\0"

    def let_go(self, program, n=1):
        rc, out = scan(program, self.TERMS)
        self.assertEqual(rc, 0, out)
        self.assertIn(f"by chance in the machine code (not a failure): {n} in kit/pe-app", out)

    def stops(self, program):
        rc, out = scan(program, self.TERMS)
        self.assertEqual(rc, 1, out)
        self.assertIn("term #", out)

    def test_the_distance_of_a_call_or_a_load_is_let_go(self):
        self.let_go(elf(self.CALL))
        self.let_go(pe(self.CALL))
        self.let_go(elf(self.LOAD + b"\x90" + b"\x4c\x8d\x15" + SHORT + b"\0"), 2)
        self.let_go(elf(self.TABLE, far=b".got"))
        self.let_go(pe(self.TABLE, far=b".rdata"))

    def test_real_text_stops_the_scan(self):
        self.stops(elf(b"", b" our " + SHORT + b" sale "))
        self.stops(pe(b"", b" our " + SHORT + b" sale "))
        self.stops(elf(self.CALL, SHORT))  # beside one by chance
        self.stops(elf(b"", self.CALL))  # the bytes of a call, but not in code
        self.stops(pe(b"", self.CALL))
        self.stops(b"\0" * 64 + self.CALL + b"\0" * 64)  # no program at all

    def test_letters_in_code_that_are_no_distance_stop_the_scan(self):
        self.stops(elf(b"\x90" + SHORT + b"\0"))
        self.stops(elf(b"\xb8" + SHORT + b"\0"))  # loaded as a value, as a comparison with a short text is
        self.stops(elf(b"\xe8" + b"\0" * 4 + SHORT + b"\0"))  # after a call's distance
        self.stops(elf(b"some-text\x48\x8d\x3d" + b"-" + SHORT))

    def test_a_distance_that_leads_nowhere_stops_the_scan(self):
        self.stops(elf(b"\x48\x8d\x3d" + SHORT + b"\x7f"))
        self.stops(elf(self.TABLE))  # into code, not the imported addresses
        self.stops(elf(self.CALL, far=b".bss"))  # a call to where no code is
        self.stops(pe(self.CALL, far=b".rdata"))

    def test_a_longer_term_and_another_machine_stop_the_scan(self):
        self.stops(elf(b"\x48\x8d\x3d" + SHORT + b"w", away=struct.unpack("<i", SHORT + b"w")[0]))
        self.stops(elf(self.CALL, machine=183))


if __name__ == "__main__":
    unittest.main()
