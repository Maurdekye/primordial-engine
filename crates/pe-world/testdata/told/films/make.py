#!/usr/bin/env python3
"""Makes the films beside this file with ffmpeg: short, and each says SECRET where a phone, a camera or a program says who
made it. `src/private/film.rs` tests that nothing of that is left.

Usage:  make.py [ffmpeg]
"""
import pathlib
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).parent
FFMPEG = sys.argv[1] if len(sys.argv) > 1 else "ffmpeg"
SEEN = ["-f", "lavfi", "-i", "testsrc2=size=64x48:rate=10:duration=0.8"]
HEARD = ["-f", "lavfi", "-i", "sine=frequency=440:duration=0.8:sample_rate=16000"]
H264 = ["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p"]
AAC = ["-c:a", "aac", "-b:a", "24k"]
WHEN = ["-metadata", "creation_time=2025-12-24T18:01:02Z"]
APPLE = "com.apple.quicktime."


def says(**words):
    return [x for k, v in words.items() for x in ("-metadata", f"{k}={v}")]


def make(name, *args):
    # In this folder and by its name alone, so that no path of whoever runs this is in it.
    subprocess.run([FFMPEG, "-v", "error", "-y", *args, name], check=True, cwd=HERE)


# An Android phone's: the place in `udta`, and the whole description before the pictures.
make("android.mp4", *SEEN, *HEARD, *H264, *AAC, *WHEN, "-movflags", "+faststart",
     *says(location="+52.5200+013.4050/", title="Holiday", comment="SECRET words", artist="Somebody"))
# An iPhone's: names and words of Apple's own.
make("iphone.mov", *SEEN, *HEARD, *H264, *AAC, *WHEN, "-movflags", "use_metadata_tags",
     *says(**{APPLE + "make": "SECRET make", APPLE + "model": "SECRET phone", APPLE + "title": "Holiday",
              APPLE + "location.ISO6709": "+52.5200+013.4050/"}))
# A camera's, with the time of day beside the pictures.
make("timecode.mov", *SEEN, *H264, *WHEN, "-timecode", "18:01:02:03", *says(reel_name="SECRET reel"))
# A recording of the screen, written in pieces.
make("pieces.mp4", *SEEN, *HEARD, *H264, *AAC, *WHEN, "-g", "4", "-movflags", "frag_keyframe+empty_moov",
     *says(comment="SECRET words"))
# What somebody attaches has the name of their folder: ffmpeg cuts a name at a slash alone, so on Windows all of it goes in.
ATTACHED = "SECRET notes.py"
(HERE / ATTACHED).write_text("SECRET words that nobody runs")
# The same in the two other kinds. Each part of the first has a sum in front.
MKV = says(title="Holiday", comment="SECRET words", LOCATION="+52.5200+013.4050/", artist="Somebody")
make("words.mkv", *SEEN, *HEARD, *H264, *AAC, *WHEN, *MKV, "-metadata:s:t", "mimetype=text/x-python", "-attach", ATTACHED)
(HERE / ATTACHED).unlink()
make("words.webm", *SEEN, "-c:v", "libvpx-vp9", "-b:v", "50k", *WHEN, *MKV)
with tempfile.TemporaryDirectory() as tmp:
    # Subtitles that somebody speaks, and a drone's.
    for name, line in [("talk.mp4", "The GPS says left."), ("drone.mp4", "GPS(13.4050,52.5200,18) SECRET")]:
        srt = pathlib.Path(tmp) / "words.srt"
        srt.write_text("".join(f"{n}\n00:00:00,{n}00 --> 00:00:00,{n}90\n{line if n > 1 or name != 'talk.mp4' else 'Where?'}\n\n"
                               for n in range(1, 4)))
        make(name, *SEEN, "-i", str(srt), *H264, *WHEN, "-c:s", "mov_text")
    # A song with a cover, as a phone's recorder and a shop write it.
    cover = pathlib.Path(tmp) / "cover.jpg"
    subprocess.run([FFMPEG, "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=32x32:duration=0.1", "-frames:v", "1",
                    str(cover)], check=True)
    make("song.m4a", *HEARD, "-i", str(cover), "-map", "0:a", "-map", "1:v", *AAC, "-c:v", "copy",
         "-disposition:v", "attached_pic", *WHEN,
         *says(title="The Song", album="The Album", artist="Somebody", track="3/9", comment="SECRET words",
               date="2025-12-24", copyright="SECRET owner"))
    make("song.mp3", *HEARD, "-i", str(cover), "-map", "0:a", "-map", "1:v", "-c:a", "libmp3lame", "-b:a", "16k", "-c:v", "copy",
         "-id3v2_version", "4", "-write_id3v1", "1",
         *says(title="The Song", album="The Album", artist="Somebody", track="3/9", comment="SECRET words",
               date="2025-12-24", copyright="SECRET owner"))
