#!/usr/bin/env python3
"""Convert the default avatar's seven palette GLBs into pe-render's skinned avatar blob, PEA1 (render.md 8.5).

    python -I scripts/avatar_pea.py <glb folder> crates/pe-render/data/avatar/fox.pea [--check]

The seven GLBs (default-avatar-<palette>.glb) share one skeleton and one set of vertices; they differ in their
materials' colours and, in Chalk, in which material a few faces use (its collar's inside is the lining, the mantle
elsewhere; the avatar's notes.md). So the blob holds one mesh and one skeleton, and each vertex a slot: the
material it has in each of the seven palettes, matched by its exact bytes (position, normal, joints, weights). Like world-model's courtyard
converter, this does no float arithmetic: every number is copied bit for bit from the GLB, so the output is the same
bytes on every machine. --check converts again and compares with the file instead of writing it.

PEA1, little-endian:
    b"PEA1", u32 version (2)
    u32 joints; per joint: u16 parent (0xFFFF: none), u8 name length, name (UTF-8),
        rest translation f32x3, rotation f32x4 (x, y, z, w), scale f32x3, inverse bind f32x16 (column-major)
    u32 vertices; per vertex: position f32x3, normal f32x3, joints u8x4, weights f32x4, slot u8, 3 zero bytes
    u32 indices; u16 each (triangles)
    u32 slots; per slot: u8 name length, name (its materials, "Mantle" or "Mantle/chalk:Lining")
    u32 palettes; per palette: u8 name length, name, then per slot its base colour, linear RGBA f32x4
    u32 clips; per clip: u8 name length, name, f32 duration (its last key's time), u8 looping,
        u32 tracks; per track: u16 joint, u8 channel (0 translation, 1 rotation, 2 scale), u8 interpolation (0 step,
            1 linear), u32 keys, times f32 x keys, values f32 x (3 or 4) x keys
        u32 events; per event: f32 time (the key's time, copied), u32 id (1 left foot down, 2 left up, 3 right down,
            4 right up; from the clip's extras "contacts")

The animations must be the same in all seven files (checked byte for byte).
"""

CHANNELS = {"translation": (0, 3), "rotation": (1, 4), "scale": (2, 3)}
CONTACTS = {"left_down_frame": 1, "left_up_frame": 2, "right_down_frame": 3, "right_up_frame": 4}
import json
import struct
import sys
from pathlib import Path

PALETTES = ["lapis", "chalk", "ember", "cypress", "lagoon", "amethyst", "sunstone"]


def load(path):
    b = path.read_bytes()
    magic, _ver, _total = struct.unpack_from("<4sII", b, 0)
    assert magic == b"glTF", path
    jlen, jtype = struct.unpack_from("<II", b, 12)
    assert jtype == 0x4E4F534A
    j = json.loads(b[20 : 20 + jlen])
    blen, btype = struct.unpack_from("<II", b, 20 + jlen)
    assert btype == 0x004E4942
    return j, b[28 + jlen : 28 + jlen + blen]


def view(j, binary, accessor):
    """The raw bytes of an accessor (tightly packed only), and its count."""
    a = j["accessors"][accessor]
    bv = j["bufferViews"][a["bufferView"]]
    comp = {5121: 1, 5123: 2, 5125: 4, 5126: 4}[a["componentType"]]
    n = {"SCALAR": 1, "VEC3": 3, "VEC4": 4, "MAT4": 16}[a["type"]]
    assert bv.get("byteStride", comp * n) == comp * n, "interleaved buffers are not supported"
    start = bv.get("byteOffset", 0) + a.get("byteOffset", 0)
    return binary[start : start + a["count"] * comp * n], a["count"], a["componentType"]


def f32s(raw):
    return [raw[i : i + 4] for i in range(0, len(raw), 4)]


def vertex_keys(j, binary, prim):
    """Each vertex of a primitive as its bytes: position f32x3, normal f32x3, joints u8x4, weights f32x4."""
    at = prim["attributes"]
    pos, n, _ = view(j, binary, at["POSITION"])
    nor, _, _ = view(j, binary, at["NORMAL"])
    jnt, _, jt = view(j, binary, at["JOINTS_0"])
    wgt, _, wt = view(j, binary, at["WEIGHTS_0"])
    assert jt == 5121 and wt == 5126, "joints u8, weights f32"
    return [
        bytes(pos[v * 12 : v * 12 + 12] + nor[v * 12 : v * 12 + 12] + jnt[v * 4 : v * 4 + 4] + wgt[v * 16 : v * 16 + 16])
        for v in range(n)
    ]


def triangles(j, binary, prim):
    """Each triangle of a primitive: its key (its three vertices' bytes, sorted) and its corners (vertex indices)."""
    keys = vertex_keys(j, binary, prim)
    ind, count, it = view(j, binary, prim["indices"])
    assert it == 5123
    ii = struct.unpack(f"<{count}H", ind)
    return [(tuple(sorted(keys[v] for v in ii[t : t + 3])), ii[t : t + 3]) for t in range(0, count, 3)]


def name_bytes(s):
    b = s.encode("utf-8")
    assert len(b) < 256
    return struct.pack("<B", len(b)) + b


def convert(folder):
    docs = {p: load(folder / f"default-avatar-{p}.glb") for p in PALETTES}
    j, binary = docs[PALETTES[0]]
    for p in PALETTES[1:]:
        for key in ("nodes", "skins"):
            assert docs[p][0][key] == j[key], f"{p}: its {key} differ from {PALETTES[0]}'s"
    # Each palette's material per triangle, by its three vertices' bytes (a triangle is unique; a vertex is not).
    material_of = {}
    for p in PALETTES:
        jp, bp = docs[p]
        names = [m["name"].split("_", 1)[1] for m in jp["materials"]]
        seen = {}
        for prim in jp["meshes"][0]["primitives"]:
            for key, _ in triangles(jp, bp, prim):
                assert key not in seen, f"{p}: a triangle twice"
                seen[key] = prim["material"]
        material_of[p] = (seen, names)
        assert seen.keys() == material_of[PALETTES[0]][0].keys(), f"{p}: its triangles differ from {PALETTES[0]}'s"
    nodes = j["nodes"]
    parent = {c: i for i, n in enumerate(nodes) for c in n.get("children", [])}
    skin = j["skins"][0]
    joints = skin["joints"]
    index = {node: k for k, node in enumerate(joints)}
    ibm, count, _ = view(j, binary, skin["inverseBindMatrices"])
    assert count == len(joints)
    out = bytearray(b"PEA1" + struct.pack("<I", 2))
    out += struct.pack("<I", len(joints))
    for k, node in enumerate(joints):
        n = nodes[node]
        assert "matrix" not in n, "joint transforms must be TRS"
        p = parent.get(node)
        if p in index:
            assert index[p] < k, "joints must come parent first"
            out += struct.pack("<H", index[p])
        else:
            # A root joint: every ancestor must be an identity transform (the Armature node), so dropping it is exact.
            while p is not None:
                assert not any(key in nodes[p] for key in ("translation", "rotation", "scale", "matrix")), nodes[p]
                p = parent.get(p)
            out += struct.pack("<H", 0xFFFF)
        out += name_bytes(n["name"])
        for key, default in (("translation", [0, 0, 0]), ("rotation", [0, 0, 0, 1]), ("scale", [1, 1, 1])):
            # json floats are f64 parses of the exporter's f32 text; struct packs them back to the f32 written.
            out += struct.pack(f"<{len(default)}f", *n.get(key, default))
        out += ibm[k * 64 : (k + 1) * 64]
    mesh = j["meshes"][0]
    verts = bytearray()
    idx = bytearray()
    slots = []
    base = 0
    # One output vertex per (primitive, vertex, slot): a vertex whose triangles have different slots is duplicated.
    emitted = {}
    for pi, prim in enumerate(mesh["primitives"]):
        assert prim.get("mode", 4) == 4
        keys = vertex_keys(j, binary, prim)
        for key, corners in triangles(j, binary, prim):
            slot = tuple(material_of[p][0][key] for p in PALETTES)
            if slot not in slots:
                slots.append(slot)
            for v in corners:
                at = emitted.get((pi, v, slot))
                if at is None:
                    at = emitted[(pi, v, slot)] = base
                    base += 1
                    verts += keys[v] + struct.pack("<B3x", slots.index(slot))
                assert at < 65536
                idx += struct.pack("<H", at)
    out += struct.pack("<I", base) + verts
    out += struct.pack("<I", len(idx) // 2) + idx
    assert len(slots) < 256
    out += struct.pack("<I", len(slots))
    for slot in slots:
        first = material_of[PALETTES[0]][1][slot[0]]
        odd = [f"{p}:{material_of[p][1][m]}" for p, m in zip(PALETTES, slot) if material_of[p][1][m] != first]
        out += name_bytes("/".join([first] + odd))
    out += struct.pack("<I", len(PALETTES))
    for p in PALETTES:
        out += name_bytes(p)
        mats = docs[p][0]["materials"]
        for m in (mats[s[PALETTES.index(p)]] for s in slots):
            out += struct.pack("<4f", *m["pbrMetallicRoughness"].get("baseColorFactor", [1, 1, 1, 1]))
    out += clips(docs, index)
    return bytes(out)


def animation_bytes(j, binary):
    """The animations as a comparable value: their JSON with each sampler's key bytes in place of accessor numbers."""
    out = []
    for a in j.get("animations", []):
        samplers = [(s["interpolation"], view(j, binary, s["input"])[0], view(j, binary, s["output"])[0]) for s in a["samplers"]]
        out.append((a["name"], json.dumps(a.get("extras"), sort_keys=True), [(c["target"], samplers[c["sampler"]]) for c in a["channels"]]))
    return out


def clips(docs, index):
    j, binary = docs[PALETTES[0]]
    first = animation_bytes(j, binary)
    for p in PALETTES[1:]:
        assert animation_bytes(*docs[p]) == first, f"{p}: its animations differ from {PALETTES[0]}'s"
    anims = j.get("animations", [])
    out = bytearray(struct.pack("<I", len(anims)))
    for a in anims:
        extras = a.get("extras", {})
        tracks = bytearray()
        last = None
        key_times = b""
        for c in a["channels"]:
            t = c["target"]
            assert t["node"] in index, f"{a['name']}: a channel on a node that is not a joint"
            channel, width = CHANNELS[t["path"]]
            smp = a["samplers"][c["sampler"]]
            times, n, tt = view(j, binary, smp["input"])
            values, vn, vt = view(j, binary, smp["output"])
            assert tt == 5126 and vt == 5126 and vn == n, "float keys, one value per time"
            interp = {"STEP": 0, "LINEAR": 1}[smp["interpolation"]]
            tracks += struct.pack("<HBBI", index[t["node"]], channel, interp, n) + times + values
            assert len(values) == 4 * width * n
            if last is None or struct.unpack("<f", times[-4:])[0] > struct.unpack("<f", last)[0]:
                last = times[-4:]
            if len(times) > len(key_times):
                key_times = times
        out += name_bytes(a["name"]) + last + struct.pack("<B", 1 if extras.get("loop") else 0)
        out += struct.pack("<I", len(a["channels"])) + tracks
        events = sorted((frame, CONTACTS[k]) for k, frame in extras.get("contacts", {}).items())
        out += struct.pack("<I", len(events))
        for frame, ident in events:
            # The event's time is its key's time, copied from the track with the most keys (one per frame).
            assert len(key_times) // 4 > frame, f"{a['name']}: a contact past the keys"
            out += key_times[4 * frame : 4 * frame + 4] + struct.pack("<I", ident)
    return out


def main():
    args = [a for a in sys.argv[1:] if a != "--check"]
    if len(args) != 2:
        sys.exit(__doc__)
    data = convert(Path(args[0]))
    dest = Path(args[1])
    if "--check" in sys.argv:
        same = dest.exists() and dest.read_bytes() == data
        print("avatar_pea: " + ("PASS, the blob matches" if same else "FAIL, the blob differs"))
        sys.exit(0 if same else 1)
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_bytes(data)
    print(f"avatar_pea: wrote {dest} ({len(data)} bytes)")


if __name__ == "__main__":
    main()
