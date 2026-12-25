"""What the cases build, do and look at in a world, in terms of `session.Player`. Everything that's built goes under /Plane, the
root of the world's own things."""
import math
import time

from session import Failed, cell_at, each, offset, position, until

GROUND = {"kind": 0}
BOX, SPHERE = 1, 2  # pe-world's shape_kind
STEP = 0.2  # A box of a tower is this wide and high.
WALK = 5.0  # A player at full stick, in m/s.


def solid(kind, size, body):
    """The components of a thing that's solid and drawn in the same shape: a box by its half extents, or a sphere by its radius."""
    return {"Body": body, "Collider": {"kind": kind, "size": size}, "Renderer": {"mesh": {BOX: "box", SPHERE: "sphere"}[kind], "size": size}}


def ground(p, name, at, half, **body):
    """Fixed ground whose top is at `at`."""
    return p.make({"op": "create", "as": "$g", "name": name, "parent": "/Plane", "components": {
        "Transform": {"position": offset((at[0], at[1] - half[1], at[2]))},
        **solid(BOX, list(half), {**GROUND, **body})}}, label=name)["$g"]


def box(ref, name, at, half=STEP / 2, parent="/Plane", density=300.0, **body):
    """The operation that creates a loose box."""
    return {"op": "create", "as": ref, "name": name, "parent": parent, "components": {
        "Transform": {"position": offset(at)},
        **solid(BOX, [half] * 3 if isinstance(half, float) else list(half),
                {"kind": 2, "grabbable": True, "friction": 0.6, "density": density, **body})}}


def tower(p, name, at, boxes=10):
    """A stack that stands by itself; its boxes from the bottom up."""
    got = p.make(*[box(f"$b{i}", f"{name} {i}", (at[0], at[1] + STEP / 2 + i * STEP, at[2])) for i in range(boxes)], label=name)
    return [got[f"$b{i}"] for i in range(boxes)]


def takes_out(p, name, places, half=STEP / 2, density=300.0):
    """Loose boxes that stand by themselves at the top of the world, as what a player takes out in a world without a place for
    spawned things; their ids. Such a box is a copy of the empty thing that marks where players arrive, since no other edit an
    agent has makes one there."""
    parts = solid(BOX, [half] * 3, {"kind": 2, "grabbable": True, "friction": 0.6, "density": density})
    marker = next(o["id"] for o in p.query(fields=("Name",)) if o.get("name") == "Arrival")
    ops = []
    for i, at in enumerate(places):
        ops += [{"op": "duplicate", "id": marker, "as": f"$b{i}"},
                {"op": "set", "id": f"$b{i}", "field": "Name.text", "value": f"{name} {i}"},
                {"op": "set", "id": f"$b{i}", "field": "Transform.position", "value": offset(at)},
                *({"op": "add", "id": f"$b{i}", "component": c, "fields": f} for c, f in parts.items())]
    got = p.make(*ops, label=name)
    return [got[f"$b{i}"] for i in range(len(places))]


def topple(p, boxes):
    """Takes the lowest box away and moves the next one half out from under the rest. That leaves 2 cm between the middle of the
    rest and the edge it would have to stand on, and in a lively world something may have pushed the rest by more than that
    before. So it goes by where the boxes above are now, not by where the box itself is. Gives back by how many metres their
    middle was off to the side, and infinity if one of them no longer stood above; more than 1 cm is printed, too."""
    at = {o["id"]: position(o) for o in p.query({"ids": boxes[1:]})}
    x, y, z = at[boxes[1]]
    above = [q for i, q in at.items() if i != boxes[1] and q[1] > y and math.dist((q[0], q[2]), (x, z)) < STEP]
    middle = [sum(q[k] for q in above) / len(above) for k in (0, 2)] if above else [x, z]
    off = max(abs(middle[0] - x), abs(middle[1] - z))
    if off > 0.01 or len(above) < len(boxes) - 2:
        p.session.say(f"a tower wasn't straight before {p.name} toppled it: {len(above)} of {len(boxes) - 2} boxes above the "
                      f"lowest, their middle {off:.3f} m off")
    x = middle[0]
    p.make({"op": "delete", "id": boxes[0]},
           {"op": "set", "id": boxes[1], "field": "Transform.position", "value": offset((x + 0.6 * STEP, y, z))}, label="topple")
    return off if len(above) == len(boxes) - 2 else math.inf


def lying(p, boxes):
    """How many of a tower's boxes lie on the ground, whose top is at height 0, or on one that lies there. What fell through
    the ground doesn't count. In a standing tower that's the second box, so a fallen one needs more than that."""
    places = [p.place_of(b) for b in boxes]
    return sum(1 for at in places if at and 0 < at[1] < 1.6 * STEP)


def mark(p, number, at):
    """A small fixed box that nobody touches: a trace of what somebody did, to look for afterwards."""
    name = f"Mark {p.name} {number}"
    p.make({"op": "create", "as": "$m", "name": name, "parent": "/Plane", "components": {
        "Transform": {"position": offset(at)}, **solid(BOX, [0.05] * 3, GROUND)}}, label=name)
    p.session.marked[name] = at


def marks(p):
    return sorted(o["name"] for o in p.query({"name_like": "mark "}, fields=("Name",)))


def each_alone(s, check, sides):
    """That a cut really cuts: just before it's mended, each side has marks of its own and none of the other's. `sides`: the
    names on each side, of whom all that make marks made them since the cut."""
    for side in sides:
        for n in side:
            whose = {m.split()[1] for m in marks(s[n])}
            # With a range, whoever is far away has none at all.
            check(f"while they're apart, {n} has only the marks of its own side", (whose or s.range) and whose <= {*side}, sorted(whose))


def all_marks(made):
    """The names of all marks, from how many each player made."""
    return sorted(f"Mark {n} {i + 1}" for n, many in made.items() for i in range(many))


def grab(p):
    """Closes the right hand on the nearest thing it can reach and lifts it."""
    p.play("right reach first 0.8", "right wait 0.2", "right close", "right wait 0.4", "right lift 0.3 0.6")


def held_after(s, p, thing, names, within=10):
    """How long after `p`'s hand closed on a thing the world of each of `names` says that `p` holds it, in seconds. In a world
    that doesn't say so in time it's `within`."""
    me, since = member(p), len(p.lines)
    grab(p)
    closed = until(f"{p.name}'s hand closes", 10, lambda: p.said("right Close", since), every=0.02)
    took = {}

    def watch(n):
        took[n] = within
        while s.now() - closed < within:
            if holder(s[n], thing) == me:
                took[n] = round(s.now() - closed, 2)
                return
            time.sleep(0.05)

    each(names, watch)
    return took


def member(p):
    return p.info()["me"]["member"]


def holder(p, object_id):
    """The member who holds it, by this player's world."""
    by = (p.object(object_id) or {}).get("held_by")
    return by.get("member") if isinstance(by, dict) else by


def walk(p, metres):
    """Walks straight on; how long that takes."""
    p.play("right rest 0.5", f"body walk 0 1 {metres / WALK:.2f}", "body wait 1")
    return metres / WALK


def soon(seconds, ask):
    """Whether it's true within that time."""
    try:
        until("it", seconds, ask)
        return True
    except Failed:
        return False


def rest(s):
    """Everybody stands still with empty hands."""
    for n in s.names:
        if s[n].running():
            s[n].play("right open", "left open", "right rest 0.5", "left rest 0.5", "body wait 1")


def arrive(s, name, at, within=120):
    """The player starts its game and joins at this place."""
    s.arrive_at(at)
    s.join(name, within=within)
    s.places.append(at)


def again(s, name, at):
    """The player leaves and joins again at another place."""
    s[name].quit()
    arrive(s, name, at)


def look(s, check, at, do):
    """Does `do` with the name of every player who has the place at `at`. With a range, whoever goes there at the end looks, too."""
    there = s.who_has(at)
    if s.range:
        check(f"somebody has the place at {at}", there)
    for n in there:
        do(n)
    s.looks.append((at, do, False))


def look_at_end(s, at, do):
    """The same, but only once everybody has the same world."""
    s.looks.append((at, do, True))


def marks_there(p):
    """The names of the marks that this player has to have: with a range, those in the cells it has whole."""
    has = p.has()
    return {name for name, at in p.session.marked.items() if has is None or cell_at(at) in has}


def slide(p, name, foot, length, angle):
    """A straight slide that comes down to `foot` against the walking direction; where its upper end is."""
    y, z = length * math.sin(angle), length * math.cos(angle)
    p.make({"op": "create", "as": "$s", "name": name, "parent": "/Plane", "components": {
        "Transform": {"position": offset((foot[0], foot[1] + y / 2, foot[2] + z / 2)),
                      "rotation_quat": [math.sin(-angle / 2), 0, 0, math.cos(angle / 2)]},
        **solid(BOX, [3, 0.2, length / 2], GROUND)}}, label=name)
    return foot[0], foot[1] + y, foot[2] + z


def heap(p, at, things, wide=5, high=4, long_box=STEP, group=200, before=None):
    """Boxes that touch in all directions, `wide` across and `high` up, along -z from `at`; how long the heap is. Each box is
    `long_box` long. In groups of at most 200, since only so many things fit on a page of a query. `before` is called with each
    group's middle first."""
    long, per = things // (wide * high), group // (wide * high)
    for k in range(0, long, per):
        if before:
            before(at[2] - (k + per / 2) * long_box)
        part = p.make({"op": "create", "as": "$p", "name": f"Heap {k // per}", "parent": "/Plane", "components": {
            "Transform": {"position": offset((at[0], at[1], at[2] - k * long_box))}}}, label="heap")["$p"]
        p.make(*[box(f"$b{i}-{j}-{h}", "Box", (at[0] + (i - (wide - 1) / 2) * STEP, at[1] + STEP / 2 + h * STEP, at[2] - (k + j) * long_box),
                     half=(STEP / 2, STEP / 2, long_box / 2), parent=part) for j in range(min(per, long - k)) for i in range(wide) for h in range(high)], label="heap")
    return long * long_box


def fastest_fall(p, body, floor, look):
    """Watches a player fall until `floor`, with `look` asked each time; the highest speed, and what it said. A change that comes late
    moves the body down at once: that's no speed, and nothing here falls at 300 m/s."""
    best, before, said = 0.0, None, []
    for _ in range(400):
        now, y = time.monotonic(), p.place_of(body)[1]
        if before is None:
            before = (now, y)
        elif now - before[0] >= 0.25:
            speed = (before[1] - y) / (now - before[0])
            best = max(best, speed) if speed < 300 else best
            said.append(look())
            before = (now, y)
        if y < floor:
            break
        time.sleep(0.05)
    return best, said


def place(o):
    return position(o) if o else None
