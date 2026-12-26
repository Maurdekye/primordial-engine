"""Pictures that say where and when they were taken, by whom and with what, all of it made up: tests/private.rs and pe-app's
media.rs. Every word begins with SECRET, and the place's seconds are 617/50. `python make.py` in this folder; it takes Pillow
12 with AVIF."""

import io
import struct

from PIL import Image, ImageCms, PngImagePlugin

W, H = 48, 32
im = Image.new("RGB", (W, H))
im.putdata([(x * 5, y * 7, (x * y) % 200) for y in range(H) for x in range(W)])
turned = [im.transpose(1), im.transpose(0)]
exif = Image.Exif()
exif[0x112] = 6
exif[0x10F], exif[0x131], exif[0x13B], exif[0x132] = "SECRETmaker", "SECRETprogram", "SECRETname", "SECRETdate"
place = exif.get_ifd(0x8825)
place[1], place[2], place[3], place[4] = "N", (48.0, 51.0, 12.34), "E", (2.0, 17.0, 12.34)
exif = exif.tobytes()
xmp = b"<x:xmpmeta xmlns:x='adobe:ns:meta/'>SECRETxmp</x:xmpmeta>"
icc = ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB")).tobytes()
texts = PngImagePlugin.PngInfo()
texts.add_text("Author", "SECRETauthor")
texts.add_text("Comment", "SECRETcomment", zip=True)
texts.add_itxt("XML:com.adobe.xmp", "SECRETxmp")


def saved(kind, i=im, **more):
    b = io.BytesIO()
    i.save(b, kind, **more)
    return b.getvalue()


def segment(code, data):
    return bytes([0xFF, code]) + struct.pack(">H", len(data) + 2) + data


def write(name, b):
    with open(name, "wb") as f:
        f.write(b)


moves = dict(save_all=True, append_images=turned, duration=70, loop=0)
# A phone's: with an album program's notes, a second picture named in its head and lying behind it, and more behind that.
jpg = saved("JPEG", exif=exif, icc_profile=icc, comment=b"SECRETcomment", xmp=xmp)
jpg = jpg[:2] + segment(0xED, b"Photoshop 3.0\0SECRETalbum") + segment(0xE2, b"MPF\0SECRETsecond") + jpg[2:]
write("photo.jpg", jpg + saved("JPEG", exif=exif) + b"SECRETfilm")
write("progressive.jpg", saved("JPEG", progressive=True, exif=exif, restart_marker_blocks=2, comment=b"SECRETcomment"))
write("photo.png", saved("PNG", exif=exif, icc_profile=icc, pnginfo=texts) + b"SECRETmore")
write("photo.webp", saved("WEBP", exif=exif, icc_profile=icc, xmp=xmp))
write("moving.webp", saved("WEBP", exif=exif, xmp=xmp, lossless=True, **moves))
write("moving.gif", saved("GIF", comment=b"SECRETcomment", **moves) + b"SECRETmore")
write("photo.avif", saved("AVIF", exif=exif, xmp=xmp) + b"SECRETfilm")
