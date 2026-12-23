"""Tests of assetscan.py's public stems: what lies beside one of our own names in a program file is still scanned.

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


def scan(data):
    """assetscan's exit code and output for a kit whose program file holds `data`."""
    with tempfile.TemporaryDirectory() as d:
        kit = os.path.join(d, "kit.zip")
        with zipfile.ZipFile(kit, "w") as z:
            z.writestr("kit/pe-app", b"\0" * 16 + data + b"\0" * 16)
        r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "assetscan.py"), "--no-terms",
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


if __name__ == "__main__":
    unittest.main()
