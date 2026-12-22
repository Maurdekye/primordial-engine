#!/usr/bin/env python3
"""Make the fox's eyes able to shut, in its GLB: four joints and the clip that shuts them (render.md 8.5).

    python -I scripts/fox_eyes.py <the fox's animated .glb> <the .glb whose eyes shut>

An eye is a hole in the face with four corners: an inner and an outer one, which stay put, and an upper and a lower
one between them. Shutting it moves the upper and the lower corner together until they all but meet, and the fur, the
socket's walls and the eye's own corners, which share those points, go along. No face and no vertex is added, and the
bind pose isn't touched: only weights change, from the head to the joints EyelidUpper.L, EyelidLower.L, EyelidUpper.R
and EyelidLower.R under it, last in the skin's list. The clip "eyes_shut" (1 s, not looping) moves those: its first
key is the bind pose, its last is shut. Everything else in the GLB is copied.
"""

import json
import math
import struct
import sys
from pathlib import Path

# The left eye's corners that move, metres in the bind pose: the hole's (upper, lower), and the eye's own behind them.
RIM = ((0.0333, 1.60617, 0.063825), (0.05217, 1.593405, 0.042365))
EYE = (
    ((0.033948, 1.59988, 0.06216), (0.03959, 1.603673, 0.05661)),
    ((0.05217, 1.59729, 0.04144), (0.04736, 1.5947, 0.046065)),
)
# The hole's corners that stay.
INNER, OUTER = (0.022015, 1.58286, 0.0777), (0.06993, 1.62134, 0.024605)
# Where the upper and the lower corner meet, mm from the middle of the line between the two that stay: along it
# (outwards), up, and out of the head. Below the line, so a shut eye's line sags as a sleeper's does.
MEET = (0.0, -5.0, 1.0)
# What is left between them, mm: the socket's dark wall shows through it as the line of the shut eye. 0 is no line.
LINE = 2.0
# How far the eye's own corners go for the hole's 1. They pass each other just before shut, so the eye turns its back
# and nothing of it shows through the line.
EYE_WEIGHT = 0.75


def add(a, b):
    return [x + y for x, y in zip(a, b)]


def sub(a, b):
    return [x - y for x, y in zip(a, b)]


def mul(a, k):
    return [x * k for x in a]


def dot(a, b):
    return sum(x * y for x, y in zip(a, b))


def cross(a, b):
    return [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]


def unit(a):
    return mul(a, 1 / math.sqrt(dot(a, a)))


def turn(q, v):
    """v turned by the quaternion q (x, y, z, w)."""
    t = mul(cross(q[:3], v), 2)
    return add(add(v, mul(t, q[3])), cross(q[:3], t))


def qmul(a, b):
    v = add(add(mul(b[:3], a[3]), mul(a[:3], b[3])), cross(a[:3], b[:3]))
    return v + [a[3] * b[3] - dot(a[:3], b[:3])]


def load(path):
    b = path.read_bytes()
    assert struct.unpack_from("<4s", b, 0)[0] == b"glTF", path
    jlen = struct.unpack_from("<I", b, 12)[0]
    j = json.loads(b[20 : 20 + jlen])
    start = 28 + jlen
    views = []
    for v in j["bufferViews"]:
        assert "byteStride" not in v
        at = start + v.get("byteOffset", 0)
        views.append(b[at : at + v["byteLength"]])
    return j, views


def save(path, j, views):
    out = bytearray()
    for v, raw in zip(j["bufferViews"], views):
        out += b"\0" * (-len(out) % 4)
        v["byteOffset"], v["byteLength"] = len(out), len(raw)
        out += raw
    out += b"\0" * (-len(out) % 4)
    j["buffers"] = [{"byteLength": len(out)}]
    text = json.dumps(j, separators=(",", ":")).encode()
    text += b" " * (-len(text) % 4)
    total = 28 + len(text) + len(out)
    path.write_bytes(
        struct.pack("<4sII", b"glTF", 2, total)
        + struct.pack("<II", len(text), 0x4E4F534A) + text
        + struct.pack("<II", len(out), 0x004E4942) + bytes(out)
    )


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    j, views = load(Path(sys.argv[1]))
    nodes, acc, skin = j["nodes"], j["accessors"], j["skins"][0]
    assert not any(n["name"].startswith("Eyelid") for n in nodes), "its eyes shut already"

    # The head in the bind pose: its turn and place, down from the root (the scales are 1 to a rounding).
    head = next(i for i, n in enumerate(nodes) if n["name"] == "Head")
    parent = {c: i for i, n in enumerate(nodes) for c in n.get("children", [])}
    turned, place, node = [0.0, 0.0, 0.0, 1.0], [0.0] * 3, head
    while node is not None:
        n = nodes[node]
        assert all(abs(s - 1) < 1e-5 for s in n.get("scale", [1])), n["name"]
        q = n.get("rotation", [0, 0, 0, 1])
        turned, place = qmul(q, turned), add(turn(q, place), n.get("translation", [0, 0, 0]))
        node = parent.get(node)
    back = [-turned[0], -turned[1], -turned[2], turned[3]]
    head_joint = skin["joints"].index(head)

    def accessor(raw, kind, comp, count, **more):
        j["bufferViews"].append({"buffer": 0, "byteLength": len(raw)})
        views.append(raw)
        acc.append({"bufferView": len(views) - 1, "componentType": comp, "count": count, "type": kind, **more})
        return len(acc) - 1


    # The left eye's frame, and the place each lid's corner of the hole goes to.
    middle = mul(add(INNER, OUTER), 0.5)
    along = unit(sub(OUTER, INNER))
    towards = unit(cross(sub(RIM[0], RIM[1]), along))
    out = towards if towards[2] > 0 else mul(towards, -1)
    up = cross(out, along)
    up = up if up[1] > 0 else mul(up, -1)
    shut = []
    for rim, side in zip(RIM, (1, -1)):
        to = middle
        for axis, x in zip((along, up, out), (MEET[0], MEET[1] + side * LINE / 2, MEET[2])):
            to = add(to, mul(axis, x / 1000))
        shut.append(sub(to, rim))

    def accessor(raw, kind, count, **more):
        j["bufferViews"].append({"buffer": 0, "byteLength": len(raw)})
        views.append(raw)
        acc.append({"bufferView": len(views) - 1, "componentType": 5126, "count": count, "type": kind, **more})
        return len(acc) - 1

    binds = views[acc[skin["inverseBindMatrices"]]["bufferView"]]
    times = accessor(struct.pack("<2f", 0, 1), "SCALAR", 2, min=[0], max=[1])
    clip = {"name": "eyes_shut", "channels": [], "samplers": [], "extras": {"loop": False, "duration_s": 1.0}}
    moved = []
    for side, mirror in (("L", 1), ("R", -1)):
        flip = lambda v: [v[0] * mirror, v[1], v[2]]
        for name, rim, eye, by in zip(("EyelidUpper", "EyelidLower"), RIM, EYE, shut):
            # In the bind pose the joint stands at the hole's corner, unturned, so its inverse bind is a translation.
            joint, at = len(skin["joints"]), flip(rim)
            rest = turn(back, sub(at, place))
            nodes.append({"name": f"{name}.{side}", "translation": rest, "rotation": back})
            nodes[head]["children"].append(len(nodes) - 1)
            skin["joints"].append(len(nodes) - 1)
            binds += struct.pack("<16f", 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, *mul(at, -1), 1)
            keys = accessor(struct.pack("<6f", *rest, *add(rest, turn(back, flip(by)))), "VEC3", 2)
            clip["samplers"].append({"input": times, "output": keys, "interpolation": "LINEAR"})
            clip["channels"].append(
                {"sampler": len(clip["samplers"]) - 1, "target": {"node": len(nodes) - 1, "path": "translation"}}
            )
            moved += [(at, joint, 1.0)] + [(flip(p), joint, EYE_WEIGHT) for p in eye]
    views[acc[skin["inverseBindMatrices"]]["bufferView"]] = binds
    acc[skin["inverseBindMatrices"]]["count"] = len(skin["joints"])

    # Every vertex at one of those points is the head's alone, and becomes its joint's by the weight.
    found = [0] * len(moved)
    for prim in j["meshes"][0]["primitives"]:
        at = {k: acc[i]["bufferView"] for k, i in prim["attributes"].items()}
        joints, weights = bytearray(views[at["JOINTS_0"]]), bytearray(views[at["WEIGHTS_0"]])
        assert acc[prim["attributes"]["JOINTS_0"]]["componentType"] == 5121
        assert acc[prim["attributes"]["WEIGHTS_0"]]["componentType"] == 5126
        for v, p in enumerate(struct.iter_unpack("<3f", views[at["POSITION"]])):
            for k, (q, joint, w) in enumerate(moved):
                if math.dist(p, q) < 2e-5:
                    old = zip(struct.unpack_from("<4B", joints, 4 * v), struct.unpack_from("<4f", weights, 16 * v))
                    assert [x for x in old if x[1]] == [(head_joint, 1.0)], "the head's alone"
                    struct.pack_into("<4B", joints, 4 * v, joint, head_joint if w < 1 else 0, 0, 0)
                    struct.pack_into("<4f", weights, 16 * v, w, 1 - w, 0, 0)
                    found[k] += 1
        views[at["JOINTS_0"]], views[at["WEIGHTS_0"]] = bytes(joints), bytes(weights)
    assert all(found), "a corner of the eye isn't where it was"
    j["animations"].append(clip)
    save(Path(sys.argv[2]), j, views)
    print(f"fox_eyes: wrote {sys.argv[2]}, {sum(found)} vertices moved to the eyelids' joints")


if __name__ == "__main__":
    main()
