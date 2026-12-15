#!/usr/bin/env python3
"""Convert the default avatar's GLB into pe-render's skinned avatar blob, PEA1 (render.md 8.5).

    python -I scripts/avatar_pea.py <the avatar's .glb> crates/pe-render/data/avatar/fox.pea [--check]

The GLB holds one skinned mesh, one skeleton and its palettes as KHR_materials_variants: each primitive is one
material slot, with one material per variant (palette). So the blob holds one mesh and one skeleton, and each vertex
its primitive's slot. A material gives its base colour, emissive, roughness and metalness factors; textures are
refused, and KHR_materials_specular is not read (the engine's shading has one dielectric reflectance). Like world-model's courtyard converter, this does no float arithmetic: every number is copied
bit for bit from the GLB, so the output is the same bytes on every machine. --check converts again and compares with
the file instead of writing it.

PEA1, little-endian:
    b"PEA1", u32 version (3)
    u32 joints; per joint: u16 parent (0xFFFF: none), u8 name length, name (UTF-8),
        rest translation f32x3, rotation f32x4 (x, y, z, w), scale f32x3, inverse bind f32x16 (column-major)
    u32 vertices; per vertex: position f32x3, normal f32x3, joints u8x4, weights f32x4, slot u8, 3 zero bytes
    u32 indices; u16 each (triangles)
    u32 slots; per slot: u8 name length, name (its material, "Mantle")
    u32 palettes; per palette: u8 name length, name, then per slot its material: base colour, linear RGBA f32x4;
        emissive, linear RGB f32x3; roughness f32; metalness f32
    u32 clips; per clip: u8 name length, name, f32 duration (its last key's time), u8 looping,
        u32 tracks; per track: u16 joint, u8 channel (0 translation, 1 rotation, 2 scale), u8 interpolation (0 step,
            1 linear), u32 keys, times f32 x keys, values f32 x (3 or 4) x keys
        u32 events; per event: f32 time (the key's time, copied), u32 id (1 left foot down, 2 left up, 3 right down,
            4 right up; from the clip's extras "contacts")

The joints are named as the engine's rig reads them (VRM 1.0's humanoid names: "hips", "leftUpperArm"), mapped from
the asset's ("Hips", "UpperArm.L"; its thumb's Proximal, Intermediate and Distal are VRM's Metacarpal, Proximal and
Distal; "Tail.01" is "tail1"). Any other joint (the mantle's) keeps the asset's name.
"""

CHANNELS = {"translation": (0, 3), "rotation": (1, 4), "scale": (2, 3)}
CONTACTS = {"left_down_frame": 1, "left_up_frame": 2, "right_down_frame": 3, "right_up_frame": 4}
import json
import struct
import sys
from pathlib import Path

# The asset's humanoid joints and their VRM 1.0 names; a side's ".L" / ".R" becomes "left" / "right" before them.
CENTRE = {"Hips": "hips", "Spine": "spine", "Chest": "chest", "UpperChest": "upperChest", "Neck": "neck", "Head": "head"}
SIDED = ["Ear", "Shoulder", "UpperArm", "LowerArm", "Hand", "UpperLeg", "LowerLeg", "Foot", "Toes"] + [
    f"{d}{k}" for d in ("Index", "Middle", "Ring", "Little") for k in ("Proximal", "Intermediate", "Distal")
]
THUMB = {"ThumbProximal": "ThumbMetacarpal", "ThumbIntermediate": "ThumbProximal", "ThumbDistal": "ThumbDistal"}


def vrm_name(name):
    """The engine's name for one of the asset's joints."""
    if name in CENTRE:
        return CENTRE[name]
    stem, dot, side = name.rpartition(".")
    if dot and side in ("L", "R") and (stem in SIDED or stem in THUMB):
        return ("left" if side == "L" else "right") + THUMB.get(stem, stem)
    if stem == "Tail" and side.isdigit():
        return f"tail{int(side)}"
    return name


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


def name_bytes(s):
    b = s.encode("utf-8")
    assert len(b) < 256
    return struct.pack("<B", len(b)) + b


def convert(path):
    j, binary = load(path)
    variants = [v["name"] for v in j["extensions"]["KHR_materials_variants"]["variants"]]
    nodes = j["nodes"]
    parent = {c: i for i, n in enumerate(nodes) for c in n.get("children", [])}
    assert len(j["skins"]) == 1 and len(j["meshes"]) == 1, "one skin, one mesh"
    skin = j["skins"][0]
    joints = skin["joints"]
    index = {node: k for k, node in enumerate(joints)}
    ibm, count, _ = view(j, binary, skin["inverseBindMatrices"])
    assert count == len(joints)
    names = [vrm_name(nodes[node]["name"]) for node in joints]
    assert len(set(names)) == len(names), "two joints map to one name"
    out = bytearray(b"PEA1" + struct.pack("<I", 3))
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
        out += name_bytes(names[k])
        for key, default in (("translation", [0, 0, 0]), ("rotation", [0, 0, 0, 1]), ("scale", [1, 1, 1])):
            # json floats are f64 parses of the exporter's f32 text; struct packs them back to the f32 written.
            out += struct.pack(f"<{len(default)}f", *n.get(key, default))
        out += ibm[k * 64 : (k + 1) * 64]
    # The mesh node must be untransformed, at the root: the skin's inverse binds already place every vertex.
    mesh_nodes = [i for i, n in enumerate(nodes) if "mesh" in n]
    assert len(mesh_nodes) == 1 and "skin" in nodes[mesh_nodes[0]], "one skinned mesh node"
    m = mesh_nodes[0]
    while m is not None:
        assert not any(key in nodes[m] for key in ("translation", "rotation", "scale", "matrix")), nodes[m]
        m = parent.get(m)
    verts = bytearray()
    idx = bytearray()
    slots = []  # per slot (primitive): its material in each variant
    base = 0
    for prim in j["meshes"][0]["primitives"]:
        assert prim.get("mode", 4) == 4
        by_variant = {}
        for mapping in prim["extensions"]["KHR_materials_variants"]["mappings"]:
            for v in mapping["variants"]:
                assert v not in by_variant, "a variant mapped twice"
                by_variant[v] = mapping["material"]
        assert sorted(by_variant) == list(range(len(variants))), "a material for every variant"
        assert prim["material"] == by_variant[0], "the default material is the first variant's"
        slot = len(slots)
        slots.append([by_variant[v] for v in range(len(variants))])
        keys = vertex_keys(j, binary, prim)
        ind, n, it = view(j, binary, prim["indices"])
        assert it == 5123
        for v in keys:
            verts += v + struct.pack("<B3x", slot)
        for i in struct.unpack(f"<{n}H", ind):
            assert i < len(keys) and base + i < 65536
            idx += struct.pack("<H", base + i)
        base += len(keys)
    out += struct.pack("<I", base) + verts
    out += struct.pack("<I", len(idx) // 2) + idx
    assert len(slots) < 256
    mats = j["materials"]
    out += struct.pack("<I", len(slots))
    for slot in slots:
        # "Lapis | Mantle": the variant, then the slot.
        kinds = set()
        for v, mi in enumerate(slot):
            variant, sep, kind = mats[mi]["name"].partition(" | ")
            assert sep and variant == variants[v], mats[mi]["name"]
            kinds.add(kind)
        assert len(kinds) == 1, f"one material kind per slot: {kinds}"
        out += name_bytes(kinds.pop())
    out += struct.pack("<I", len(variants))
    for v, name in enumerate(variants):
        out += name_bytes(name.lower())
        for slot in slots:
            mat = mats[slot[v]]
            assert not any(k.endswith("Texture") for k in mat) and not any(
                k.endswith("Texture") for k in mat.get("pbrMetallicRoughness", {})
            ), f"{mat['name']}: textures are not supported"
            pbr = mat.get("pbrMetallicRoughness", {})
            out += struct.pack("<4f", *pbr.get("baseColorFactor", [1, 1, 1, 1]))
            emissive = mat.get("emissiveFactor", [0, 0, 0])
            strength = mat.get("extensions", {}).get("KHR_materials_emissive_strength", {}).get("emissiveStrength", 1)
            # No arithmetic: a strength other than 1 would need a multiply, so it is refused rather than rounded.
            assert strength == 1, f"{mat['name']}: emissive strength {strength}"
            out += struct.pack("<3f", *emissive)
            out += struct.pack("<2f", pbr.get("roughnessFactor", 1), pbr.get("metallicFactor", 1))
    out += clips(j, binary, index)
    return bytes(out)


def clips(j, binary, index):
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
