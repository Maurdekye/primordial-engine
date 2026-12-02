#!/usr/bin/env python3
"""The home courtyard's converter: a glTF binary (GLB) becomes pe-world's courtyard data (world-model.md 3.2).

    python -I scripts/home_glb.py <model.glb> [--out <dir>] [--check]

It writes, into `--out` (default crates/pe-world/src/preset/courtyard):
  <mesh>.<material>.pemesh
                         one mesh v1 blob (`PEM1`) per primitive of each mesh: the primitive's positions with exactly
                         equal positions merged into one index (-0 read as +0), then its triangles in the order written.
                         Merging is lossless and keeps a split seam from colliding as a sharp edge (3.2's import step).
  pond_water.basin_*.pemesh
                         the pond's basin, which the model lacks (@coordinator-opus with @fable-reviewer): inner walls
                         from the water's edge down to a floor at BASIN_FLOOR_Y, made from the kerb's inner wall and
                         the water's outline with their y bytes swapped for the basin's, so still no arithmetic. The
                         water surface is drawn and never collides; the basin's floor and walls collide.
  model.glb              a copy of the source, so `--check` can rerun from the repository alone.
  pieces.rs              the generated table: each node's name, translation and rotation, each mesh's parts (its
                         blob and its material's base colour), every f32 written as its bits.

No arithmetic touches a coordinate: the converter copies the GLB's f32 bytes, so its output is the same on every
machine. `--check` writes nothing; it exits 1 if any output differs from what is on disk. Standard library only.

The model must be: triangles only (mode 4), indexed, POSITION as float VEC3, one material per primitive, nodes with a
mesh and no children, no scale, translation and rotation only.
"""

import argparse
import json
import os
import struct
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_OUT = os.path.join(HERE, "..", "crates", "pe-world", "src", "preset", "courtyard")
# The basin floor's y, m: 0.15 m under the water (y -0.12), so a player climbs 0.27 m out onto the kerb (y 0), under the
# mover's 0.3 m step-up (pe-physics `PLAYER.ride`, preset/course.rs STEP_HEIGHTS).
BASIN_FLOOR_Y = -0.27
WATER = ("pond_water", "water")
KERB_WALL = ("pond_kerb", "wall")
COMPONENT = {5121: ("B", 1), 5123: ("H", 2), 5125: ("I", 4), 5126: ("f", 4)}


def fail(msg):
    print(f"home_glb: {msg}", file=sys.stderr)
    sys.exit(2)


def read_glb(data):
    magic, version, length = struct.unpack_from("<4sII", data, 0)
    if magic != b"glTF" or version != 2 or length != len(data):
        fail("not a glTF 2 binary")
    jlen, jtype = struct.unpack_from("<I4s", data, 12)
    if jtype != b"JSON":
        fail("the first chunk is not JSON")
    gltf = json.loads(data[20 : 20 + jlen])
    at = 20 + jlen
    blen, btype = struct.unpack_from("<I4s", data, at)
    if btype != b"BIN\0":
        fail("the second chunk is not BIN")
    return gltf, data[at + 8 : at + 8 + blen]


def accessor(gltf, binary, index, want_type):
    a = gltf["accessors"][index]
    if a["type"] != want_type or a.get("sparse"):
        fail(f"accessor {index}: type {a['type']}, wanted {want_type}")
    fmt, size = COMPONENT[a["componentType"]]
    n = {"SCALAR": 1, "VEC3": 3}[want_type]
    view = gltf["bufferViews"][a["bufferView"]]
    start = view.get("byteOffset", 0) + a.get("byteOffset", 0)
    stride = view.get("byteStride", size * n)
    out = []
    for i in range(a["count"]):
        at = start + i * stride
        out.append(binary[at : at + size * n] if want_type == "VEC3" else struct.unpack_from("<" + fmt, binary, at)[0])
    if want_type == "VEC3" and a["componentType"] != 5126:
        fail(f"accessor {index}: positions must be float")
    return out


def no_negative_zero(p):
    """The position's 12 bytes with each -0.0 read as +0.0, as 3.2's closedness test reads them."""
    return b"".join(b"\0\0\0\0" if p[k : k + 4] == b"\0\0\0\x80" else p[k : k + 4] for k in (0, 4, 8))


def pem1(positions, indices):
    if len(indices) % 3:
        fail("an index count that is not a multiple of 3")
    merged, first = [], {}
    remap = []
    for p in positions:
        key = no_negative_zero(p)
        if key not in first:
            first[key] = len(merged)
            merged.append(key)
        remap.append(first[key])
    tris = [remap[i] for i in indices]
    return encode(merged, tris), merged, tris


def encode(merged, tris):
    out = b"PEM1" + struct.pack("<I", len(merged)) + b"".join(merged)
    return out + struct.pack("<I", len(tris) // 3) + struct.pack(f"<{len(tris)}I", *tris)


def with_y(merged, mapping):
    """The positions with each y whose bytes are a key of `mapping` replaced by that value's bytes."""
    out = []
    for p in merged:
        y = p[4:8]
        if y not in mapping:
            fail(f"a basin source position with an unexpected y {struct.unpack('<f', y)[0]}")
        out.append(p[:4] + mapping[y] + p[8:])
    return out


def bits(x):
    return f"f32::from_bits(0x{struct.unpack('<I', struct.pack('<f', x))[0]:08x})"


def ident(name):
    if not name or not all(c.isalnum() or c == "_" for c in name):
        fail(f"a name that is not a plain identifier: {name!r}")
    return name


def convert(data):
    gltf, binary = read_glb(data)
    files = {}
    materials = [m.get("name", f"material{k}") for k, m in enumerate(gltf.get("materials", []))]
    colours = [m.get("pbrMetallicRoughness", {}).get("baseColorFactor", [1, 1, 1, 1]) for m in gltf["materials"]]
    mesh_rs, total_stored, kept = [], 0, {}
    for m in gltf["meshes"]:
        name = ident(m["name"])
        parts = []
        for p in m["primitives"]:
            if p.get("mode", 4) != 4 or "indices" not in p or "material" not in p:
                fail(f"mesh {name}: a primitive that is not indexed triangles with a material")
            material = ident(materials[p["material"]].removeprefix("HD_").lower())
            positions = accessor(gltf, binary, p["attributes"]["POSITION"], "VEC3")
            indices = accessor(gltf, binary, p["indices"], "SCALAR")
            blob, merged, tris = pem1(positions, indices)
            kept[(name, material)] = (merged, tris)
            total_stored += len(tris) // 3
            file = f"{name}.{material}.pemesh"
            if file in files:
                fail(f"two primitives of {name} share the material {material}")
            files[file] = blob
            rgba = ", ".join(bits(c) for c in colours[p["material"]])
            collides = "false" if (name, material) == WATER else "true"
            parts.append(
                f'        Part {{ material: "{material}", colour: [{rgba}], collides: {collides}, '
                f'blob: include_bytes!("{file}") }},'
            )
        mesh_rs.append((name, parts))
    # The pond's basin, on the water's piece: the kerb's inner wall moved down a level (its top, y 0, to the water's
    # y; its foot, the water's y, to the floor's), and the water's outline at the floor's y.
    f32 = lambda y: struct.pack("<f", y)
    water_y, top_y, floor_y = f32(-0.12), f32(0.0), f32(BASIN_FLOOR_Y)
    if WATER not in kept or KERB_WALL not in kept:
        fail("the model has no pond_water water or pond_kerb wall to make the basin from")
    wall, wall_tris = kept[KERB_WALL]
    floor, floor_tris = kept[WATER]
    basin = [
        ("basin_wall", encode(with_y(wall, {top_y: water_y, water_y: floor_y}), wall_tris), len(wall_tris) // 3),
        ("basin_floor", encode(with_y(floor, {water_y: floor_y}), floor_tris), len(floor_tris) // 3),
    ]
    water_parts = dict(mesh_rs)[WATER[0]]
    wall_colour = colours[[m.get("name") for m in gltf["materials"]].index("HD_wall")]
    for material, blob, n in basin:
        file = f"{WATER[0]}.{material}.pemesh"
        files[file] = blob
        total_stored += n
        rgba = ", ".join(bits(c) for c in wall_colour)
        water_parts.append(
            f'        Part {{ material: "{material}", colour: [{rgba}], collides: true, blob: include_bytes!("{file}") }},'
        )
    pieces_rs = []
    for node in gltf["nodes"]:
        if "mesh" not in node or node.get("children") or "scale" in node or "matrix" in node:
            fail(f"node {node.get('name')}: wants a mesh, no children, no scale and no matrix")
        t = node.get("translation", [0.0, 0.0, 0.0])
        r = node.get("rotation", [0.0, 0.0, 0.0, 1.0])
        pieces_rs.append(
            f'    Piece {{ name: "{ident(node["name"])}", mesh: {node["mesh"]}, '
            f"at: [{', '.join(bits(c) for c in t)}], rot: [{', '.join(bits(c) for c in r)}] }},"
        )
    rs = [
        "// @generated by scripts/home_glb.py from model.glb beside it. Do not edit: rerun the converter.",
        "",
        "use super::{Part, Piece};",
        "",
        f"/// The model's meshes ({len(mesh_rs)}), each its parts, one per primitive, by the GLB's mesh index.",
        f"pub const MESHES: [(&str, &[Part]); {len(mesh_rs)}] = [",
    ]
    for name, parts in mesh_rs:
        rs.append(f'    ("{name}", &[')
        rs.extend("    " + line for line in parts)
        rs.append("    ]),")
    rs += ["];", "", f"/// The model's pieces ({len(pieces_rs)}), in the GLB's node order.", f"pub const PIECES: [Piece; {len(pieces_rs)}] = ["]
    rs += pieces_rs
    rs += ["];", "", "/// The pond basin floor's y, m, in the water piece's frame (scripts/home_glb.py `BASIN_FLOOR_Y`).",
           f"pub const BASIN_FLOOR_Y: f32 = {bits(BASIN_FLOOR_Y)};", ""]
    files["pieces.rs"] = "\n".join(rs).encode()
    files["model.glb"] = data
    return files, total_stored


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("glb")
    ap.add_argument("--out", default=DEFAULT_OUT)
    ap.add_argument("--check", action="store_true")
    args = ap.parse_args()
    with open(args.glb, "rb") as f:
        data = f.read()
    files, stored = convert(data)
    differ = []
    for name, blob in sorted(files.items()):
        path = os.path.join(args.out, name)
        old = open(path, "rb").read() if os.path.exists(path) else None
        if old != blob:
            differ.append(name)
            if not args.check:
                os.makedirs(args.out, exist_ok=True)
                with open(path, "wb") as f:
                    f.write(blob)
    stale = sorted(set(n for n in os.listdir(args.out) if n.endswith(".pemesh")) - set(files)) if os.path.isdir(args.out) else []
    print(f"home_glb: {len(files) - 2} blobs, {stored} triangles stored; {len(differ)} differ, {len(stale)} stale")
    for n in differ + stale:
        print(f"  {'differs' if n in differ else 'stale'}: {n}")
    if args.check and (differ or stale):
        sys.exit(1)


if __name__ == "__main__":
    main()
