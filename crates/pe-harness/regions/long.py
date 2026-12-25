"""long.py <pe-app> <folder> [--minutes 62] [--world home|mercaz] [--range 2] [--ports 28800]
One long session with two real games, without a window: W opens the world and stays put, B joins after a
minute, walks through it, moves things now and then and comes back, over and over. Every 30 s, for each game: private memory, how far back
settling is, the ticks' length, and what its data folder holds. In the home, which is saved: at the end both quit, the home is opened once
more, as it is and then without a range, and what it holds is compared with what was there before.
Written as it goes: <folder>/every-30-s.csv, <folder>/said.txt (what the script says); at the end <folder>/end.json."""
import argparse, csv, json, math, os, re, shutil, statistics, sys, threading, time, traceback
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import psutil
import cases
from build import STEP, WALK, box, hangs, position, offset
from session import Failed, Refused, Session, until

a = argparse.ArgumentParser(); a.add_argument("exe"); a.add_argument("out"); a.add_argument("--minutes", type=float, default=62)
a.add_argument("--world", default="home"); a.add_argument("--range", type=int, default=2); a.add_argument("--ports", type=int, default=28800)
a.add_argument("--far", type=float); a.add_argument("--alone", type=float, default=60); a = a.parse_args()
# On a machine of its own: at the ordinary priority.
HOME = a.world == "home"
# Where the walk goes: in the home on the flat ground outside the court, in The Mercaz along its free street. (x, first z, last z, metres between two stops)
X, Z0, Z1, EVERY = (250.0, 0.0, -400.0, 50.0) if HOME else (1.0, 0.0, 100.0, 25.0)
if a.far: Z1 = Z0 + math.copysign(a.far, Z1 - Z0)
MINE = {"console.txt", "ticks.txt", "agent.json"}
# From then on nothing the player does far away reaches the file (@domain-eng: rerun_status().lost). The game says it once for each earlier frame, and not when it's over.
LOST = "couldn't be stepped again"
PHASES = ("tick_ms", "cpu_ms", "ingest_ms", "inputs_ms", "agree_ms", "advance_ms", "drive_ms", "roots_ms", "finalize_ms", "events_ms", "diverge_ms", "publish_ms", "disk_ms")
over = threading.Event()


def files(p):
    """What the game's folder holds, in MB by its topmost parts, without what this script and the trace put there."""
    by = {}
    for at, _, names in os.walk(p.home):
        for n in names:
            if n in MINE or n.startswith(("steps-", "ticks-", "settling")): continue
            try: size = os.path.getsize(os.path.join(at, n))
            except OSError: continue
            part = "/".join(os.path.relpath(os.path.join(at, n), p.home).replace("\\", "/").split("/")[:2])
            by[part] = by.get(part, 0) + size
    return {k: round(v / 1e6, 2) for k, v in by.items()}


FETCHED = {}  # What each game's exchange had brought in last.


class Ticks:
    """The ticks a game wrote since the last question."""
    def __init__(self, p): self.f, self.at, self.rest, self.before = os.path.join(p.home, "ticks.txt"), 0, "", {}
    def new(self):
        try:
            with open(self.f, encoding="utf-8", errors="replace") as f:
                if os.path.getsize(self.f) < self.at: self.at, self.rest, self.before = 0, "", {}  # A game that starts again begins the file anew.
                f.seek(self.at); text = self.rest + f.read(); self.at = f.tell()
        except OSError: return []
        whole, _, self.rest = text.rpartition("\n")
        # The line of a whole second has the sum of its ticks under the same name.
        got = [dict(re.findall(r"(\w+)=([\d.]+)", l)) for l in whole.split("\n") if l.startswith("long ")]
        # u_look and n_look and the like count from the game's start on (microseconds, times): here what is this tick's.
        for t in got:
            now = {k: int(v) for k, v in t.items() if k.startswith(("u_", "n_"))}
            t["parts"] = {k: v - self.before.get(k, 0) for k, v in now.items() if v > self.before.get(k, 0)}; self.before = now
        return got


def watch(s, table):
    told = {}
    ticks, cpu = {n: Ticks(s[n]) for n in s.names}, {}
    while not over.wait(30 - (s.now() % 30)):
        for n in s.names:
            p = s[n]
            if not p.running(): continue
            row = {"at_s": round(s.now()), "who": n}
            try:
                q = psutil.Process(p.process.pid); row["private_mb"] = round((getattr(q.memory_info(), 'private', 0) or q.memory_full_info().uss) / 1e6); row["handles"] = q.num_handles() if os.name == 'nt' else q.num_fds()
                t = sum(q.cpu_times()[:2]); was = cpu.get(n, (q.pid, s.now() - 30, 0)); row["cpu_percent"] = round(100 * (t - was[2]) / max(s.now() - was[1], 1)) if was[0] == q.pid else ""
                cpu[n] = (q.pid, s.now(), t)
            except psutil.Error as e: row["why"] = str(e)
            try:
                i = p.info(); row["frame"], row["settled_frame"] = i["frame"], i.get("settled_frame")
                row["settled_s_ago"] = round((i["frame"] - (i.get("settled_frame") or 0)) / i["tick_hz"], 1)
            except (Refused, KeyError) as e: row["why"] = str(e)[:200]
            all_ticks = ticks[n].new(); ms = [float(t["tick_ms"]) for t in all_ticks]
            if ms: row["phases"] = json.dumps({k: round(sum(float(t.get(k, 0)) for t in all_ticks)) for k in PHASES} | {"stepped": sum(int(t.get("stepped", 0)) for t in all_ticks), "resim": sum(int(t.get("resim", 0)) for t in all_ticks)})
            if any(t["parts"] for t in all_ticks): row["parts"] = json.dumps({k: sum(t["parts"].get(k, 0) for t in all_ticks) for k in all_ticks[-1] if k.startswith(("u_", "n_"))})
            # What the exchange brought in since the game's start, and how many seconds everybody's last word is behind (g_right).
            if all_ticks and "x_fetched" in all_ticks[-1]:
                l = all_ticks[-1]; right = int(l.get("g_right", 0))
                row["exchange"] = json.dumps({**{k[2:]: int(v) for k, v in l.items() if k.startswith("x_")}, "right_s_ago": round((int(l["frame"]) - right) / 60, 1) if right else None}); FETCHED[n] = row["exchange"]
            for t in sorted((t for t in all_ticks if float(t["tick_ms"]) >= 50), key=lambda t: -float(t["tick_ms"]))[:6]:
                slow.write(f"{row['at_s']} {n} " + " ".join(f"{k}={t[k]}" for k in (*PHASES, "stepped", "resim", "rollbacks", "frame", "lag") if t.get(k) not in (None, "0", "0.0")) + "".join(f" {k}={v}" for k, v in t["parts"].items() if k[0] == "n" or v >= 500) + "\n"); slow.flush()
            if ms: row.update(ticks=len(ms), tick_median_ms=round(statistics.median(ms), 2), tick_longest_ms=round(max(ms), 1), ticks_over_1s=sum(m > 1000 for m in ms))
            lost = [(t, l) for t, l in p.lines if LOST in l]; row["lost"] = len(lost)
            if len(lost) > told.get(n, 0): s.say(f"{n} has lost an action: " + "; ".join(f"at {t:.0f} s: {l[:200]}" for t, l in lost[told.get(n, 0):][:4])); told[n] = len(lost)
            row["files_mb"] = round(sum((f := files(p)).values()), 2); row["files"] = json.dumps(f)
            try: row["z"] = round(position(p.body())[2])
            except (Refused, KeyError): row["z"] = "no body"
            table.writerow(row); out.flush()


def at_now(p):
    try: return position(p.body())
    except (Refused, KeyError): return None


class Stuck(Exception): pass


STANDS = {}  # Where each player stood when they last didn't get where they walked to, and how often in a row that was the same place.


def go(s, p, z):
    """Walks along the way to this z; a walk goes by the clock, so whoever is late walks the rest. Who doesn't move at all twice in a row is
    stuck, and the run is over: on 2026-12-26 a friend stood at one spot for 100 of 107 minutes, and everything else looked good (13b)."""
    began_at = at_now(p)
    for _ in range(5):
        at = at_now(p)
        if not at:
            began = s.now(); s.say(f"{p.name} has no body"); at = until(f"{p.name} has a body again", 180, lambda: at_now(p)); s.say(f"{p.name} has a body again after {s.now() - began:.0f} s, at {[round(v) for v in at]}")
        across, along = X - at[0], z - at[2]
        if abs(along) < 2 and abs(across) < 2: STANDS.pop(p.name, None); return True
        does = [f"body walk {1 if across > 0 else -1} 0 {abs(across) / WALK:.2f}"] if abs(across) > 0.3 else []
        if along > 0: does.append("body turn 180 1")
        p.play("right rest 0.5", *does, f"body walk 0 1 {abs(along) / WALK:.2f}", "body wait 1"); time.sleep((abs(across) + abs(along)) / WALK + 3)
    if (at := at_now(p)) and abs(z - at[2]) < 3: STANDS.pop(p.name, None); return True
    at = at_now(p); s.say(f"{p.name} didn't get to z = {z:g}, but to {at}")
    STANDS[p.name] = STANDS.get(p.name, 0) + 1 if at and began_at and math.dist(at, began_at) < 0.5 else 0
    if STANDS[p.name] >= 2: raise Stuck(f"{p.name} is stuck at {[round(v, 2) for v in at]}: didn't move while walking to {STANDS[p.name]} places, five times each")
    return False


def there(p, ids):
    return {o["id"]: position(o) for i in range(0, len(ids), 10) for o in p.query({"ids": ids[i:i + 10]})}


def play(s):
    w, b = s["W"], s["B"]
    stops, places, moved, trouble = {}, {}, {}, 0
    def stack(p, name, z):
        ops = [box(f"$b{i}", f"{name} {i}", (X + 3, STEP / 2 + 0.01 + i * STEP, z), parent=hangs(p)) for i in range(10)]
        got = p.make(*ops, label=name); ids = [got.get(f"$b{i}") for i in range(10)]
        if all(ids): return ids
        # A game that is slow just then says neither what it made nor that it refused. Then its world says it.
        s.say(f"{p.name}'s game didn't say what it made of {name}: {got}")
        def made():
            here = {o["name"]: o["id"] for o in p.query({"name_like": name.lower() + " "}, fields=("Name",))}
            return len(here) == 10 and here
        here = until(f"{name} is there", 60, made)
        for n, i in here.items(): s.made.things[i] = (n, None, p.name, s.now())
        return [here[f"{name} {i}"] for i in range(10)]
    s.hanger(); mine = stack(w, "Stack W", Z0 - 6 if HOME else Z0 + 6); began = s.now()
    time.sleep(max(0, a.alone - (s.now() - began))); s.join("B", within=300); start = s.now()
    zs = [Z0 + (1 if Z1 > Z0 else -1) * EVERY * k for k in range(1, int(abs(Z1 - Z0) / EVERY) + 1)]
    lap = 0
    last = False
    while not last:
        # The last round only looks, so everything has lain still for a while when both quit.
        last = lap > 0 and s.now() - start > 60 * a.minutes; lap += 1
        for k, z in [*enumerate(zs), *reversed([*enumerate(zs)][:-1])]:
            try:
                if not b.running(): s.say(f"B's game ended with {b.process.returncode}; it joins again"); s.join("B", within=300)
                go(s, b, z)
                if k not in stops: stops[k] = stack(b, f"Stack {k}", z); time.sleep(3)
                elif (lap + k) % 2 and not last:
                    # The topmost box that hasn't been moved, or from the eleventh time on an earlier one, is let fall beside the stack.
                    n = moved.get(k, 0); moved[k] = n + 1; which = stops[k][9 - n % 10]
                    b.make({"op": "set", "id": which, "field": "Transform.position", "value": offset((X + 4 + 0.5 * (n % 4), 1.5, z + 0.5 * (n // 4 % 4)))}, label="moves a box"); time.sleep(4)
                places.update(there(b, stops[k]))
                if k == len(zs) - 1 and not last:
                    # While B is farthest away: this one B can only have from W, by fetching it.
                    w.make({"op": "set", "id": mine[(lap + 5) % 10], "field": "Transform.position", "value": offset((X + 7, 1.5, (Z0 - 6 if HOME else Z0 + 6) + 0.4 * (lap % 8)))}, label="W moves a box while B is far away")
            except Stuck: raise
            except Exception as e:
                trouble += 1; s.say(f"at the stop z = {z:g}: {type(e).__name__}: {str(e)[:400]}"); time.sleep(5)
        go(s, b, Z0)
        if last: break
        try:
            w.make({"op": "set", "id": mine[lap % 10], "field": "Transform.position", "value": offset((X + 5, 1.5, (Z0 - 6 if HOME else Z0 + 6) + 0.4 * (lap % 8)))}, label="W moves a box")
        except Exception as e: trouble += 1; s.say(f"W: {str(e)[:300]}")
        s.say(f"round {lap} ended, {trouble} times something was refused or missing so far")
    time.sleep(5); places.update(there(w, mine))
    want = [*mine, *(i for v in stops.values() for i in v)]
    in_games = {n: there(s[n], want) for n in s.names}
    for n, has in in_games.items():
        off = [s.made.things[i][0] for i in want if i in has and i in places and math.dist(has[i], places[i]) > 0.05]
        s.say(f"{n}'s game has {len(has)} of {len(want)} boxes, {len(off)} of them elsewhere than B last saw them: {off[:12]}")
    return {"rounds": lap, "trouble": trouble, "made": len(want), "seen": len(places), "places": places, "in_games": in_games, "names": {i: s.made.things[i][0] for i in want}}


def quit_of(s, n):
    """How long the game takes to end. Nobody is killed before ten minutes, since it may be writing."""
    p, began = s[n], s.now()
    if not p.running(): return f"had ended with {p.process.returncode}"
    p.tell("quit")
    try: p.process.wait(600)
    except Exception: p.process.kill(); return "killed after 600 s"
    s.say(f"{n}'s game ended with {p.process.returncode} after {s.now() - began:.1f} s"); return {"code": p.process.returncode, "seconds": round(s.now() - began, 1)}


def compare(s, end, what):
    """What of it is in W's world now."""
    ids = list(end["names"]); time.sleep(10); got = there(s["W"], ids); before = end["places"]; end["in_games"][what] = got
    gone = [end["names"][i] for i in ids if i not in got]
    off = {end["names"][i]: round(math.dist(got[i], before[i]), 2) for i in got if i in before and math.dist(got[i], before[i]) > 0.05}
    s.say(f"{what}: {len(got)} of {len(ids)} things are there, {len(off)} of them elsewhere than last seen; missing: {gone[:12]}; elsewhere: {dict(list(off.items())[:12])}")
    return {"there": len(got), "of": len(ids), "missing": gone, "elsewhere": off}


def sum_up(s):
    end["faults"] = [f"{n} at {t:.1f} s: {l[:300]}" for n in s.names for t, l in s[n].lines if cases.FAULT.search(l) and not cases.HARMLESS.search(l)][:40]
    s.say(f"faults on the consoles: {end['faults'][:5]}")
    # Places that differ between the players, which the game finds by itself from piece 7 on (@world-chunks).
    end["mistakes"] = [f"{n} at {t:.1f} s: {l[:300]}" for n in s.names for t, l in s[n].lines if l.startswith("mistake:")]
    reads = sum(any(x in l for x in ("couldn't be fetched from the file", "can't be read", "couldn't be read")) for n in s.names for _, l in s[n].lines)
    s.say(f"reads from the home's file that failed: {reads}{'' if not reads else ', NOT AS IT SHOULD BE from 53dcdc898 on'}")
    s.say(f"places that differed between the players: {len(end['mistakes'])} lines, the first: {end['mistakes'][:4]}")
    # Up to where the players' statements had settled, about once a second, by each game's own word, and whom that waits for.
    with open(os.path.join(a.out, "settling.csv"), "w", encoding="utf-8", newline="") as f:
        rows = csv.writer(f); rows.writerow(["who", "start", "at_s", "behind_s", "frame", "waits_for"])
        for n in s.names:
            for k, stated in enumerate(s[n].settling()):
                rows.writerows([n, k, f"{t:.0f}", f"{b:.1f}", frame, waits] for t, b, frame, waits in stated)
                if stated: s.say(f"what the players state, {n}, start {k + 1}: settled at most {max(b for _, b, _, _ in stated):.0f} s behind, in the end {stated[-1][1]:.0f} s, waiting for {stated[-1][3]}")
    if "in_games" in end:
        # Every box: where B saw it last, where each game had it as both quit, and where the saved home has it.
        by = {"last seen": end["places"], **end["in_games"]}; at = lambda p: " ".join(f"{v:.2f}" for v in p) if p else "-"
        with open(os.path.join(a.out, "boxes.csv"), "w", encoding="utf-8", newline="") as f:
            boxes = csv.writer(f); boxes.writerow(["box", *by]); boxes.writerows([name, *(at(w.get(i)) for w in by.values())] for i, name in end["names"].items())


end = {}
os.makedirs(a.out, exist_ok=True)
s = Session(a.exe, os.path.join(a.out, "games"), "WB", later="B", preset="home" if HOME else "mercaz", range=a.range, base=a.ports)
out = open(os.path.join(a.out, "every-30-s.csv"), "w", encoding="utf-8", newline="")
said = open(os.path.join(a.out, "said.txt"), "w", encoding="utf-8"); say = s.say
slow = open(os.path.join(a.out, "long-ticks.txt"), "w", encoding="utf-8")  # The longest ticks of each 30 s, with where their time went.
s.say = lambda t: (say(t), said.write(f"{s.now():7.1f} {t}\n"), said.flush())
table = csv.DictWriter(out, ["at_s", "who", "z", "private_mb", "settled_s_ago", "ticks", "tick_median_ms", "tick_longest_ms", "ticks_over_1s", "lost", "files_mb", "cpu_percent", "handles", "frame", "settled_frame", "files", "phases", "parts", "exchange", "why"]); table.writeheader()
with s:
    eye = threading.Thread(target=watch, args=(s, table), daemon=True)
    try:
        if HOME:
            # A new home is there as a whole and private; the arrival spot lies outside, on the flat ground.
            cases.reopens(s, private="false", range=a.range); s.hanger(); s.arrive_at((X, 0, Z0)); time.sleep(3); cases.reopens(s)
            s.say(f"W stands at {[round(v, 1) for v in s['W'].place_of(s['W'].body()['id'])]}")
        eye.start(); end = play(s)
        s.say(f"before quitting: {end['seen']} of {end['made']} things seen")
        for n in s.names:
            x = json.loads(FETCHED.get(n, "{}"))
            # A word without places that was turned down says only what the one before said (@engine-architect).
            bad = x.get("turned_down", 0) - x.get("without_places", 0); good = x.get("fetched", 0) > 0 and bad <= x["fetched"] / 100
            s.say(f"{n}'s exchange, {'as it should be' if good else 'NOT AS IT SHOULD BE (nothing fetched, or answers with places turned down)'}, {bad} with places turned down: {x}")
        over.set(); eye.join(60); end["quit_B"] = quit_of(s, "B"); end["quit_W"] = quit_of(s, "W"); end["files_W"], end["files_B"] = files(s["W"]), files(s["B"])
        if HOME:
            shutil.copytree(s["W"].home, os.path.join(a.out, "W-as-it-was-left"), ignore=shutil.ignore_patterns("ticks*.txt"))
            s["W"].start(); until("W opens the home again", 300, lambda: s._up(s["W"])); end["again_near"] = compare(s, end, f"opened again with a range of {a.range}, before walking")
            cases.reopens(s, range=0); s.range = 0; end["again_all"] = compare(s, end, "opened again without a range")
    except Exception as e:
        end["why"] = f"{type(e).__name__}: {e}"; s.say(end["why"]); traceback.print_exc()
    over.set()
    # Whatever goes wrong in here, what was written until then is printed all the same (2026-12-26: half an hour was lost for a wrong name).
    try: sum_up(s)
    except Exception as e: end["why"] = f"summing up: {type(e).__name__}: {e}"; traceback.print_exc()
    try: json.dump(end, open(os.path.join(a.out, "end.json"), "w", encoding="utf-8"), indent=1)
    except Exception: traceback.print_exc()
    for n in s.names:
        try: s[n].quit()
        except Exception as e: s.say(str(e))
print("ENDED", "badly: " + end["why"] if end.get("why") else "as planned")

for name in ("every-30-s.csv", "said.txt", "boxes.csv", "settling.csv", "long-ticks.txt", "end.json"):
    at = os.path.join(a.out, name)
    if os.path.exists(at):
        print(f"LONG FILE {name}", flush=True)
        for line in open(at, encoding="utf-8", errors="replace"): print("LONG|" + line.rstrip()[:4000])
for n in ("W", "B"):
    at = os.path.join(a.out, "games", n, "console.txt")
    print(f"LONG CONSOLE {n} {at}", flush=True)
    if os.path.exists(at):
        last, times = None, 0
        for line in open(at, encoding="utf-8", errors="replace"):
            t = line.rstrip()[:600]
            if "status:" in t or "gui:" in t: continue
            print(f"LONG{n}|" + t)
# Whatever broke it off or was stuck: the test is red, with everything printed above.
sys.stdout.flush(); sys.exit(1 if end.get("why") else 0)
