"""Export The Mercaz's model into pe-world's preset/mercaz/city.bin (read by preset/mercaz.rs). Run in Blender 5.1:

    blender -b mercaz.blend --python scripts/mercaz_export.py -- mercaz-unity-manifest.json city.bin

The model and its manifest (lamps, flights, materials) are the team's grid-city asset; both are only read. The result is
committed, so nobody needs the model to build the game.

The city's frame: Blender (x, y, z) -> (x - 106, z, 106 - y), metres, y up, the road at y 0.
"""
import collections, json, math, struct, sys

import bpy
from mathutils import Matrix, Quaternion, Vector

MANIFEST, OUT = sys.argv[sys.argv.index("--") + 1 :]
CENTRE = 106.0
# The architecture is one mesh in the model. It is cut into its buildings, so that each is one object: a triangle is the
# building's whose sidewalk its 28 m square of the street grid lies under. A bridge is halved over the road.
PITCH = 28.0
EDGE = 6.0
WHOLE = {"Mercaz_Architecture"}
# Drawn, never solid.
SOFT = {"GC_lamp_glow", "GC_lamp_glow_soft", "GC_foliage_dark", "GC_foliage_mid"}


def turn(v):
    return Vector((v[0], v[2], -v[1]))


def place(v):
    return Vector((v[0] - CENTRE, v[2], CENTRE - v[1]))


def pem1(tris):
    """Triangles of three (x, y, z) each: equal positions merged, -0 as +0, triangles with two equal corners left out."""
    at, out, idx = {}, [], []
    for t in tris:
        ks = [struct.pack("<3f", *((0.0 if struct.pack("<f", c) == b"\0\0\0\x80" else c) for c in p)) for p in t]
        if len(set(ks)) < 3:
            continue
        for k in ks:
            if k not in at:
                at[k] = len(out)
                out.append(k)
            idx.append(at[k])
    return b"PEM1" + struct.pack("<I", len(out)) + b"".join(out) + struct.pack("<I", len(idx) // 3) + struct.pack(f"<{len(idx)}I", *idx), len(idx) // 3


names = sorted({m.name for m in bpy.data.materials if m.name.startswith("GC_")})
mani = json.load(open(MANIFEST))
mats = {m["name"]: m for m in mani["materials"]}
used, meshes, mesh_of, pieces = [], [], {}, []


def material(n):
    if n not in used:
        used.append(n)
    return used.index(n)


def add_mesh(key, by_mat):
    if key in mesh_of:
        return mesh_of[key]
    # Drawn, one part a material; solid, the solid materials' triangles in one mesh.
    parts = [(material(m), *pem1(tris)) for m, tris in sorted(by_mat.items())]
    solid, n = pem1([t for m, ts in sorted(by_mat.items()) if m not in SOFT for t in ts])
    mesh_of[key] = len(meshes)
    meshes.append((solid if n else b"", [p for p in parts if p[2]]))
    return mesh_of[key]


def square(p):
    return math.floor((p.x + CENTRE + EDGE) / PITCH), math.floor((CENTRE - p.z + EDGE) / PITCH)


under = {}
for o in bpy.data.objects:
    if o.name.startswith("Sidewalk_P"):
        o.data.calc_loop_triangles()
        for t in o.data.loop_triangles:
            c = sum((place(o.matrix_world @ o.data.vertices[v].co) for v in t.vertices), Vector()) / 3
            if t.normal.z > 0.5:
                under.setdefault(square(c), collections.Counter())[f"Building {o.name[10:]}"] += t.area


def building(p):
    k = square(p)
    return under[k].most_common(1)[0][0] if k in under else f"Court {k[0] + 1}-{k[1] + 1}"


glow = []
obs = [o for o in bpy.data.objects if o.type == "MESH" and not o.hide_render and not any(c.name in ("ScaleFigure", "glTF_not_exported") for c in o.users_collection)]
for o in sorted(obs, key=lambda o: o.name):
    me = o.data
    me.calc_loop_triangles()
    loc, rot, scale = o.matrix_world.decompose()
    slots = [m.name for m in me.materials]
    if o.name in WHOLE or rot.angle < 1e-6 and loc.length < 1e-6:
        # Modelled in the city's frame: cut into blocks, or put about its own middle.
        cells = collections.defaultdict(lambda: collections.defaultdict(list))
        for t in me.loop_triangles:
            ps = [place(o.matrix_world @ me.vertices[v].co) for v in t.vertices]
            c = (ps[0] + ps[1] + ps[2]) / 3
            cell = building(c) if o.name in WHOLE else None
            cells[cell][slots[t.material_index]].append(ps)
        for cell, by in sorted(cells.items(), key=lambda kv: kv[0] or ""):
            pts = [p for ts in by.values() for t in ts for p in t]
            lo = [min(p[k] for p in pts) for k in range(3)]
            hi = [max(p[k] for p in pts) for k in range(3)]
            at = Vector((round((lo[0] + hi[0]) / 2, 2), round(lo[1], 2), round((lo[2] + hi[2]) / 2, 2)))
            by = {m: [[p - at for p in t] for t in ts] for m, ts in by.items()}
            name = o.name if cell is None else cell
            pieces.append([name, add_mesh((name,), by), at, Quaternion(), cell])
    else:
        s = scale.x
        assert abs(scale.y - s) < 1e-4 and abs(scale.z - s) < 1e-4, o.name
        by = collections.defaultdict(list)
        for t in me.loop_triangles:
            by[slots[t.material_index]].append([turn(me.vertices[v].co * s) for v in t.vertices])
        q = Quaternion((rot.w, rot.x, rot.z, -rot.y))
        pieces.append([o.name, add_mesh((me.name, round(s, 4)), by), place(loc), q, None])
    p = pieces[-1]
    for ts in (by.get(m) for m in SOFT if "glow" in m):
        for t in ts or ():
            glow.append((len(pieces) - 1, p[2] + p[3] @ ((t[0] + t[1] + t[2]) / 3)))

# Every piece belongs to the block it stands on: its building's, or an open court's. A block is one object in the world,
# about its own middle.
group_of = ["City ground" if p[0].startswith(("CityGround", "GroundPlatform")) else p[4] or building(p[2]) for p in pieces]
groups = sorted(set(group_of), key=lambda g: (g != "City ground", g))
middle = {}
for g in groups:
    at = [p[2] for p, h in zip(pieces, group_of) if h == g]
    middle[g] = Vector((round(sum(a.x for a in at) / len(at), 1), 0, round(sum(a.z for a in at) / len(at), 1))) if g != "City ground" else Vector()
for p in pieces:
    if p[4]:
        p[0] = "Walls"
lights, loose = [], 0
for l in mani["lights"]:
    if l["type"] != "POINT":
        continue
    x, y, z = l["pos_unity"]
    at = Vector((-x, y, z))
    d, k = min(((g - at).length, k) for k, g in glow)
    loose += d > 1.0
    local = pieces[k][3].inverted() @ (at - pieces[k][2])
    lights.append((l["name"], k, local, l["color_linear"], l["energy_blender"], l["collection"].rsplit("_", 1)[-1]))

flights = []
for f in mani["flights"]:
    foot, top = (Vector((-p[0], p[1], p[2])) for p in (f["foot_unity"], f["top_unity"]))
    flights.append((f["name"], foot, top))


def text(s):
    b = s.encode()
    return struct.pack("<B", len(b)) + b


out = [b"PECITY1\0", struct.pack("<I", len(used))]
for n in used:
    m = mats[n]
    out += [text(n[3:]), struct.pack("<3f", *m["base_linear"]), struct.pack("<3f", *(c * m["emission_strength"] for c in m["emission_linear"])), struct.pack("<f", m["roughness"])]
out.append(struct.pack("<I", len(meshes)))
for solid, parts in meshes:
    out += [struct.pack("<I", len(solid)), solid, struct.pack("<I", len(parts))]
    for m, blob, _ in parts:
        out += [struct.pack("<BI", m, len(blob)), blob]
out.append(struct.pack("<I", len(groups)))
for g in groups:
    out += [text(g), struct.pack("<3f", *middle[g])]
out.append(struct.pack("<I", len(pieces)))
for (name, mesh, at, q, _), g in zip(pieces, group_of):
    at = at - middle[g]
    out += [struct.pack("<B", groups.index(g)), text(name), struct.pack("<I3f4f", mesh, *at, q.x, q.y, q.z, q.w)]
out.append(struct.pack("<I", len(lights)))
for _, k, at, col, watts, kind in lights:
    out += [text(kind), struct.pack("<I3f3ff", k, *at, *col, watts)]
out.append(struct.pack("<I", len(flights)))
for name, foot, top in flights:
    out += [text(name), struct.pack("<6f", *foot, *top)]
data = b"".join(out)
open(OUT, "wb").write(data)
import zlib

print("INFO_ bytes", len(data), "deflated", len(zlib.compress(data, 9)), "materials", len(used), "meshes", len(meshes), "pieces", len(pieces), "parts", sum(len(meshes[p[1]][1]) for p in pieces), "tris", sum(x[2] for p in pieces for x in meshes[p[1]][1]), "lights", len(lights), "loose", loose, "flights", len(flights))
print("INFO_ groups", [(g, group_of.count(g), middle[g][:]) for g in groups])
