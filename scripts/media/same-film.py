#!/usr/bin/env python3
"""Whether films that were cleaned (pe-world's private::film) are still the same films.

Usage:  same-film.py <folder> [ffmpeg]

For every `clean-<name>` in the folder it decodes <name> and itself with ffmpeg and compares every picture and every sound
that comes out, with its time. Prints a line for each, and what ffprobe still finds written in it. Exit code 1 if one differs.
"""
import pathlib
import re
import subprocess
import sys


def out(*args):
    return subprocess.run([str(a) for a in args], capture_output=True, text=True, errors="replace")


def decoded(ffmpeg, film):
    # Pictures and sound only: the other tracks are what goes.
    r = out(ffmpeg, "-v", "error", "-i", film, "-map", "0:v?", "-map", "0:a?", "-f", "framemd5", "-")
    lines = [x for x in r.stdout.splitlines() if not x.startswith("#software")]
    return lines, re.sub(r"0x[0-9a-f]+", "", r.stderr.replace(str(film), ""))


def main():
    folder = pathlib.Path(sys.argv[1])
    ffmpeg = sys.argv[2] if len(sys.argv) > 2 else "ffmpeg"
    ffprobe = re.sub(r"ffmpeg(\.exe)?$", r"ffprobe\1", ffmpeg)
    films = sorted(folder.glob("clean-*"))
    differ = 0
    for clean in films:
        film = clean.with_name(clean.name.removeprefix("clean-"))
        (a, said), (b, says) = decoded(ffmpeg, film), decoded(ffmpeg, clean)
        frames = sum(not x.startswith("#") for x in a)
        same = a == b and said == says and frames > 0 and film.stat().st_size == clean.stat().st_size
        differ += not same
        print(f"{'same' if same else 'DIFFERENT'}  {film.name}: {frames} pictures and pieces of sound")
        tags = out(ffprobe, "-v", "error", "-show_entries", "format_tags:stream_tags:chapter_tags", "-of", "flat", clean)
        for line in tags.stdout.splitlines():
            print("    " + line)
    if not films:
        print("no clean-* there")
    return 1 if differ or not films else 0


if __name__ == "__main__":
    sys.exit(main())
