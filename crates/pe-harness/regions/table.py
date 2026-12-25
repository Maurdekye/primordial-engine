"""What regions must achieve, as one table: each row's limit, the figure of the given game, and whether it was measured.

    python table.py <pe-app> [--range 1] [--against <another pe-app>] [--out <folder>] [--rounds 3] [row ...]

Made on the game before regions first, so that it can be shown later what they gained. The figures of a game without them are
expected to miss most limits. Rows that can't be measured yet say so, and why. With `--range 1` each player has only what's near,
as in `cases.py`, and so whoever stands at a place builds what's there.

Times come from the game's own trace of its frames (PE_TICK_TRACE). They only count on a machine that does nothing else, and the
table says how busy it was.
"""
import argparse
import json
import os
import statistics
import sys
import time

from build import again, arrive, ground, mark, marks, marks_there, soon, topple, tower
from session import Failed, Session, position

ROWS = {}
STIR = ["right reach pile 0.5", "right close", "right swing 1.4 0.4 0 0.5", "right swing -1.4 0 0 1.0", "right open", "right wait 0.3"]
# 2 km apart, and each within reach of W, who stands in the middle and lays the ground for both.
HERE, THERE = (1000, 0, 0), (-1000, 0, 0)


def row(name, what, limit):
    def keep(measure):
        ROWS[name] = (what, limit, measure)
        return measure
    return keep


class Unmeasured(Exception):
    """Why a row has no figure."""


class Run:
    """What a row may ask for: a session of the game, and how often to repeat a time."""

    def __init__(self, exe, out, rounds, against=None, range=0):
        self.exe, self.out, self.rounds, self.against, self.range, self.sessions = exe, out, rounds, against, range, 0

    def session(self, players="WAB", exe=None, **how):
        self.sessions += 1
        how.setdefault("range", self.range)
        return Session(exe or self.exe, os.path.join(self.out, f"session-{self.sessions}"), players, later=players[1:], **how)


# The frames of a stretch, from the game's trace

def frames(p, since, seconds):
    """Each frame's time in ms, and whether earlier frames were worked out again in it, in the seconds after `since` (Unix time).
    A game ticks up to twice a frame, so a frame is what ran in its sixtieth of a second."""
    n = int(seconds * 60)
    took, again = [0.0] * n, [False] * n
    with open(os.path.join(p.home, "ticks.txt"), encoding="utf-8") as f:
        opened = float(f.readline().split("Unix time ")[1].split(":")[0])
        for l in f:
            if not l.startswith("long ") or not l.endswith("\n"):
                continue
            t = dict(x.split("=", 1) for x in l.split()[1:])
            i = int((opened + float(t["t"]) - since) * 60)
            if 0 <= i < n:
                took[i] += float(t["tick_ms"])
                again[i] = again[i] or t["rollback_to"] != "-"
    if not any(took):
        raise Failed(f"{p.name}'s trace has nothing of this stretch")
    return took, again


def figures(p, since, seconds):
    took, again = frames(p, since, seconds)
    back = [t for t, a in zip(took, again) if a]
    return {"average frame": statistics.mean(took), "longest frame": max(took), "average with a rollback": statistics.mean(back) if back else 0.0}


def falling(s, falls):
    """A's tower of 60 boxes falls, and with it whatever `falls` does at the same moment; A's frames in the 5 s after it."""
    boxes = [b for k in range(6) for b in tower(s["A"], f"Mine {k}", (1002 + 0.21 * k, 0, -2))]
    time.sleep(2)
    since = time.time()
    s["A"].play(*STIR * 3)
    topple(s["A"], boxes[:10])
    falls()
    time.sleep(5.5)
    got = figures(s["A"], since, 5)
    s["A"].make(*[{"op": "delete", "id": b} for b in boxes[1:]], label="cleared")
    time.sleep(1)
    return got


def towers(p, name, at, many):
    """That many towers of 10 boxes in rows 1 m apart, 5 to a change."""
    out = []
    for k in range(many):
        out.append(tower(p, f"{name} {k}", (at[0] + k % 10, at[1], at[2] - k // 10)))
    return out


def more_than(alone, beside):
    """By how much each figure is higher, from the middle of the rounds."""
    middle = {k: [statistics.median(r[k] for r in rounds) for rounds in (alone, beside)] for k in alone[0]}
    if none := [k for k, (a, _) in middle.items() if not a]:
        raise Unmeasured(f"nothing to compare with: alone there was no {', '.join(none)}")
    over = {k: 100 * (b / a - 1) for k, (a, b) in middle.items()}
    text = "; ".join(f"{k} {over[k]:+.0f} % ({a:.1f} to {b:.1f} ms)" for k, (a, b) in middle.items())
    return text, max(over.values())


@row("beside", "My tower falls beside 100 resting towers", "at most 10 % more than alone")
def beside(run):
    alone, among = [], []
    with run.session("WA") as s:
        ground(s["W"], "Ground", HERE, (30, 0.5, 30))
        arrive(s, "A", HERE)
        falling(s, lambda: None)  # The first one is slower than all others, whatever stands beside it.
        for _ in range(run.rounds):
            # In turns, so that what a session gathers over time falls on both.
            alone.append(falling(s, lambda: None))
            builder = s["A" if s.range else "W"]
            resting = towers(builder, "Resting", (995, 0, -8), 100)
            time.sleep(8)
            among.append(falling(s, lambda: None))
            for t in resting:
                builder.make(*[{"op": "delete", "id": b} for b in t], label="cleared")
            time.sleep(3)
    text, worst = more_than(alone, among)
    return text, worst <= 10


@row("far falls", "The same with 40 towers falling around another player 2 km away", "at most 10 % more: average, longest and rollback")
def far_falls(run):
    alone, among = [], []
    with run.session() as s:
        for at in (HERE, THERE):
            ground(s["W"], "Ground", at, (30, 0.5, 30))
        arrive(s, "A", HERE)
        arrive(s, "B", THERE)
        s["B"].play(*STIR * 200)
        falling(s, lambda: None)
        for _ in range(run.rounds):
            alone.append(falling(s, lambda: None))
            theirs = towers(s["B"], "Theirs", (THERE[0] - 5, 0, -8), 40)
            time.sleep(3)
            among.append(falling(s, lambda: [topple(s["B"], t) for t in theirs]))
            for t in theirs:
                s["B"].make(*[{"op": "delete", "id": b} for b in t[1:]], label="cleared")
            time.sleep(1)
    text, worst = more_than(alone, among)
    return text, worst <= 10


@row("far silence", "A cut-off player 2 km away", "my changes go on settling")
def far_silence(run, seconds=30):
    with run.session() as s:
        for at in (HERE, THERE):
            ground(s["W"], "Ground", at, (12, 0.5, 12))
        arrive(s, "A", HERE)
        arrive(s, "B", THERE)
        time.sleep(2)
        s.cut("B")
        time.sleep(1)
        before, made, settled = s["A"].info()["settled_frame"], 0, 0
        for k in range(seconds):
            mark(s["A"], k, (995 + 0.2 * k, 0.05, -5))
            made += 1
            frame = s["A"].info()["frame"]
            time.sleep(1)
            settled += s["A"].info()["settled_frame"] > frame
        went = s["A"].info()["settled_frame"] - before
    return f"{settled} of {made} changes settled within a second; settling went on for {went / 60:.1f} of {seconds} s", settled == made


@row("far traffic", "Upload and download caused by a far player, for the game itself", "at most 1 kB/s each")
def far_traffic(run, seconds=30):
    with run.session() as s:
        def rate():
            """All that A sends and receives in kB/s: what comes from B may come by way of W."""
            before = s.bytes_of("A")
            time.sleep(seconds)
            return [(b - a) / seconds / 1000 for a, b in zip(before, s.bytes_of("A"))]

        for at in (HERE, THERE):
            ground(s["W"], "Ground", at, (12, 0.5, 12))
        arrive(s, "A", HERE)
        if s.range:
            arrive(s, "B", THERE)
        towers(s["B" if s.range else "W"], "Theirs", (THERE[0] - 3, 0, -2), 3)
        if s.range:
            s["B"].quit()
        time.sleep(5)
        without = rate()
        arrive(s, "B", THERE)
        time.sleep(5)
        s["B"].play(*["body walk 0 0.5 1", "body turn 90 0.5", "right swing 1 0 0 0.5", "right swing -1 0 0 0.5"] * seconds)
        up, down = [b - a for a, b in zip(without, rate())]
    return f"up {up:.1f} kB/s, down {down:.1f} kB/s more on all lines than without the far player, who walks and moves a hand", \
           max(up, down) <= 1


@row("far storing", "The same for storing what happens there", "at most 10 kB/s per far player, always behind the game's own traffic")
def far_storing(run, seconds=30):
    """What W, whose PC stores everything, gets and sends only for that, while B builds and topples far away."""
    if not run.range:
        raise Unmeasured("without a range everybody has everything, so nothing is sent only to be stored")
    with run.session("WB") as s:
        def stored():
            about = (s["W"].call("session_info", cells=True).get("parts") or {}).get("traffic") or []
            return sum(m[way]["messages"]["stored"] for m in about for way in ("sent", "received"))

        ground(s["W"], "Ground", THERE, (12, 0.5, 12))
        arrive(s, "B", THERE)
        time.sleep(5)
        before, began = stored(), s.now()
        s["B"].play(*["body walk 0 0.5 1", "body turn 90 0.5", *STIR] * seconds)
        for k in range(seconds // 6):
            boxes = tower(s["B"], f"Theirs {k}", (THERE[0] - 4 + k, 0, -6))
            time.sleep(3)
            topple(s["B"], boxes)
            time.sleep(3)
        time.sleep(2)
        rate = (stored() - before) / (s.now() - began) / 1000
    if not rate:
        raise Unmeasured("the game counted nothing as sent only to be stored, although B changed things far from W")
    return f"{rate:.1f} kB/s. Whether it always waits behind the game's own traffic isn't shown by this", rate <= 10


@row("entering", "Entering a world of a million things", "playing after about 2 s at 20 Mbit/s if the surroundings hold 500 things")
def entering(run, many=(500, 4000)):
    took = {}

    def fill(p, at, things):
        for k in range(0, things // 10):
            tower(p, f"Thing {at[0]} {k}", (at[0] - 15 + 0.6 * (k // 20), 0, at[2] - 4 - 0.5 * (k % 20)))

    for things in many:
        with run.session("WBA" if run.range else "WA") as s:
            for at in (HERE, THERE):
                ground(s["W"], "Ground", at, (30, 0.5, 30))
            if s.range:
                # 500 things are around whoever comes, and the others far away.
                if things > many[0]:
                    arrive(s, "B", THERE)
                    fill(s["B"], THERE, things - many[0])
                    s["B"].quit()
                arrive(s, "B", HERE)
                fill(s["B"], HERE, many[0])
            else:
                fill(s["W"], HERE, things)
            time.sleep(8)
            # All of A's lines together carry 20 Mbit/s.
            for n in s.names[:-1]:
                s.line_between(n, "A", delay_ms=[16, 24], loss=0.0025, mbit=20 / (len(s.names) - 1))
            s.arrive_at(HERE)
            began = s.now()
            s.join("A")
            up = next(t for t, l in s["A"].lines if "joining" in l)
            mark(s["A"], 1, (1003, 0.05, 1))
            took[things] = (s.now() - up, sum(s.bytes_of("A")) / 1e6, up - began)
    text = "; ".join(f"with {n} things {t:.1f} s and {mb:.1f} MB" for n, (t, mb, _) in took.items())
    if run.range:
        return f"{text}, until the first change of one's own. {many[0]} of them are near, the others 2 km away", max(t for t, _, _ in took.values()) <= 2
    raise_at = max(many)
    return f"{text}, until the first change of one's own. All of it is loaded, so it grows with the world: a million things can't be " \
           f"played today, and {raise_at} is the most measured", False


@row("returning", "After a two-minute dropout in which somebody walked in here", "caught up within 30 s on a PC that isn't overloaded")
def returning(run, gone=120, far=150.0):
    with run.session() as s:
        ground(s["W"], "Road", (1000, 0, -far / 2), (8, 0.5, far / 2 + 12))
        arrive(s, "A", (1000, 0, -far))
        arrive(s, "B", (1000, 0, -far + 1))
        theirs = tower(s["B"], "Tower", (1003, 0, -far + 3))
        again(s, "B", (1000, 0, 0))
        time.sleep(12)
        s.cut("B")
        began, made = s.now(), {"A": 0, "B": 0}
        s["B"].play("body wait 60", f"body walk 0 1 {(far - 2) / 5:.1f}", "body wait 1")
        while s.now() - began < gone:
            for i, n in enumerate("AB"):
                made[n] += 1
                z = position(s[n].body())[2]
                mark(s[n], made[n], (996 + 8 * i, 0.05, z - 0.2 * (made[n] % 10)))
            if 105 < s.now() - began < 111:
                topple(s["B"], theirs)
            time.sleep(6)
        s.mend("B")
        frame = max(s[n].info()["frame"] for n in "WAB")
        back = s.now()
        there = soon(180, lambda: all(marks_there(s[n]) <= {*marks(s[n])} for n in "WAB"))
        acts = s.now() - back
        level = soon(180, lambda: all(caught_up(s[n]) for n in "WAB") and not s.out_of_step(frame))
        all_of_it = s.now() - back
    if not there or not level:
        return f"not caught up {all_of_it:.0f} s after the return", False
    return f"everybody has all changes after {acts:.0f} s, and settles again and is in step after {all_of_it:.0f} s", all_of_it <= 30


def caught_up(p):
    i = p.info()
    return i["frame"] - i.get("settled_frame", 0) < 60


@row("kept logs", "Kept logs, while somebody is silent", "no more disk per PC than today, about 114 MB per player-hour")
def kept_logs(run, seconds=90):
    with run.session() as s:
        for at in (HERE, THERE):
            ground(s["W"], "Ground", at, (12, 0.5, 12))
        arrive(s, "A", HERE)
        arrive(s, "B", THERE)
        towers(s["A"], "Mine", (998, 0, -2), 3)
        time.sleep(3)
        s.cut("B")
        s["A"].play(*["body walk 0 0.5 1", "body turn 90 0.5", *STIR] * seconds)
        time.sleep(30)
        before = disk(s["A"])
        time.sleep(seconds)
        grew = (disk(s["A"]) - before) / 1e6
    # Two players act in A's world, W and A, and W only stands there.
    return f"{grew * 3600 / seconds:.0f} MB per hour on one PC, with one player busy, one at rest and one silent", grew * 3600 / seconds <= 2 * 114


def disk(p):
    """What its log takes on disk; the trace and the console are only written for these runs."""
    return sum(os.path.getsize(os.path.join(d, f)) for d, _, files in os.walk(os.path.join(p.home, "spill")) for f in files)


@row("long ship", "A ship a kilometre long, in range of many players", "no limit yet: the cost at 8 and 50 players")
def long_ship(run):
    raise Unmeasured("8 players are the most a session holds, and that many games on one PC say little about the time of one of them")


@row("small world", "A small world where everyone is near everyone", "the same result as today, bit for bit, and at most 2 % slower")
def small_world(run):
    def average(exe):
        with run.session("WAB", exe=exe, range=0 if exe == run.against else run.range) as s:
            for n in "AB":
                s.join(n)
            towers(s["W"], "Tower", (-4, 0, -3), 8)
            time.sleep(3)
            for n in "WAB":
                s[n].play(*STIR * 10)
            since = time.time()
            time.sleep(20.5)
            return figures(s["A"], since, 20)["average frame"]

    now, before = [], []
    for _ in range(run.rounds):
        now.append(average(run.exe))
        if run.against:
            before.append(average(run.against))
    middle = statistics.median(now)
    if not before:
        return f"average frame {middle:.2f} ms. That's the figure to compare with (--against)", None
    slower = 100 * (middle / statistics.median(before) - 1)
    return f"average frame {middle:.2f} ms, {slower:+.1f} % against the other game. That the result is the same to the bit is for tests " \
           "that step both on the same actions, not for a session in real time", slower <= 2


def busy(seconds=3):
    """How much of the processor is in use, in percent, or None where that can't be read."""
    def times():
        if os.name == "nt":
            import ctypes
            idle, kernel, user = (ctypes.c_uint64() for _ in range(3))
            ctypes.windll.kernel32.GetSystemTimes(*map(ctypes.byref, (idle, kernel, user)))
            return idle.value, kernel.value + user.value  # Windows counts the idle time as the kernel's.
        with open("/proc/stat", encoding="utf-8") as f:
            t = [int(x) for x in f.readline().split()[1:9]]
        return t[3] + t[4], sum(t)

    try:
        idle, everything = times()
        time.sleep(seconds)
        idle, everything = (b - a for a, b in zip((idle, everything), times()))
        return 100 * (1 - idle / everything)
    except (OSError, AttributeError):
        return None


def main():
    a = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    a.add_argument("exe")
    a.add_argument("rows", nargs="*", help=f"of {', '.join(ROWS)}; none: all of them")
    a.add_argument("--against", help="another game, to compare a small world's time with")
    a.add_argument("--rounds", type=int, default=3, help="how often each time is taken; the middle one counts")
    a.add_argument("--range", type=int, default=0, help="how many cells on every side of a player's own are there for them; 0: the whole world")
    a.add_argument("--out", default="regions-table")
    o = a.parse_intermixed_args()
    if unknown := [r for r in o.rows if r not in ROWS]:
        a.error(f"no row {unknown}; there are {list(ROWS)}")
    os.makedirs(o.out, exist_ok=True)
    run, results, load = Run(o.exe, o.out, o.rounds, o.against, o.range), [], busy()
    before = f"Before the runs this PC was {'busy to an unknown degree' if load is None else f'{load:.0f} % busy'}."
    print(before, flush=True)
    for name in o.rows or ROWS:
        what, limit, measure = ROWS[name]
        print(f"{name}: {what}", flush=True)
        try:
            figure, holds = measure(run)
            result = "no limit to compare with" if holds is None else "holds" if holds else "doesn't hold"
        except Unmeasured as e:
            figure, result = str(e), "not measured"
        except Exception as e:
            figure, result = f"{type(e).__name__}: {e}", "failed"
        results.append({"row": name, "what": what, "limit": limit, "figure": figure, "result": result})
        print(f"  {result}: {figure}", flush=True)
    lines = ["| What | Limit | Figure | |", "|---|---|---|---|"]
    lines += [f"| {r['what']} | {r['limit']} | {r['figure']} | {r['result']} |" for r in results]
    lines += ["", before]
    with open(os.path.join(o.out, "table.md"), "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")
    with open(os.path.join(o.out, "table.json"), "w", encoding="utf-8") as f:
        json.dump({"busy_before_percent": load, "rows": results}, f, indent=1)
    print("\n".join(lines))
    sys.exit(1 if any(r["result"] == "failed" for r in results) else 0)


if __name__ == "__main__":
    main()
