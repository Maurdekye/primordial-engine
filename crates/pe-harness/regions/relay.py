"""The lines between the players of a session: a UDP relay on this machine that delays, loses, limits, counts and cuts.

Every player M listens at a port of its own and advertises the relay's port for M. What player D sends there goes on to M
from a socket of the pair's own, so M's answers come back the same way. It's a process of its own, since a relay that waits
for the driver's work would add delays nobody asked for.

    relay.py <listen: JSON {name: port}> <front: JSON {name: port}> <seed>

It reads one JSON command a line and answers "counts" with one JSON line:
    {"line": [a, b], "delay_ms": [lo, hi], "loss": 0.0025, "mbit": 20}    both directions between a and b; left out: none
    {"cut": [a, b]} and {"join": [a, b]}                                  nothing passes between them, until it's joined
    {"counts": true}                                                      {"a>b": [packets, bytes, lost], ...} so far
A sender it doesn't know counts as "port N". No cut, delay or loss applies to that one, so a session must have none.
It ends when its input closes.
"""
import heapq
import json
import queue
import random
import select
import socket
import sys
import threading
import time

HOST = "127.0.0.1"
# What a limited line holds before it drops: a quarter of a second at its rate, at least this many bytes.
QUEUE_S, QUEUE_LEAST = 0.25, 64 * 1024


def udp(port=0):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 20)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 1 << 20)
    s.bind((HOST, port))
    s.setblocking(False)
    return s


class Relay:
    def __init__(self, listen, front, seed):
        self.listen = listen
        self.name_at = {p: n for n, p in listen.items()}
        self.fronts = {udp(p): n for n, p in front.items()}
        self.rng = random.Random(seed)
        self.lines, self.cuts = {}, set()
        self.towards, self.backwards = {}, {}
        self.counts, self.free_at, self.last_due = {}, {}, {}
        self.waiting, self.order = [], 0

    def command(self, c):
        if "line" in c:
            self.lines[frozenset(c["line"])] = c
        elif "cut" in c:
            self.cuts.add(frozenset(c["cut"]))
        elif "join" in c:
            self.cuts.discard(frozenset(c["join"]))
        elif "counts" in c:
            print(json.dumps(self.counts), flush=True)

    def send(self, now, a, b, out, data, to):
        pair, way = frozenset((a, b)), f"{a}>{b}"
        line, n = self.lines.get(pair, {}), self.counts.setdefault(way, [0, 0, 0])
        if pair in self.cuts or self.rng.random() < line.get("loss", 0):
            n[2] += 1
            return
        due = now
        if line.get("mbit"):
            rate = line["mbit"] * 1e6 / 8
            free = max(now, self.free_at.get(way, 0))
            if (free - now) * rate > max(QUEUE_S * rate, QUEUE_LEAST):
                n[2] += 1
                return
            due = self.free_at[way] = free + len(data) / rate
        n[0] += 1
        n[1] += len(data)
        if line.get("delay_ms"):
            due += self.rng.uniform(*line["delay_ms"]) / 1000
        if due <= now:
            self.pass_on(out, data, to)
            return
        # In order in each direction: a transport reads swapped packets as loss.
        due = self.last_due[way] = max(due, self.last_due.get(way, 0))
        self.order += 1
        heapq.heappush(self.waiting, (due, self.order, out, data, to))

    @staticmethod
    def pass_on(out, data, to):
        try:
            out.sendto(data, to)
        except OSError:
            pass

    def received(self, now, s, data, src):
        if s in self.fronts:
            b = self.fronts[s]
            a = self.name_at.get(src[1], f"port {src[1]}")
            out = self.towards.get((src, b))
            if out is None:
                out = self.towards[(src, b)] = udp()
                self.backwards[out] = (b, s, src, a)
            self.send(now, a, b, out, data, (HOST, self.listen[b]))
        else:
            who = self.name_at.get(src[1])
            b, front, src, a = self.backwards[s]
            if who != b and frozenset((who, a)) in self.cuts:
                # Somebody who learned this address from `b` tries it themselves: no way around the cut.
                self.counts.setdefault(f"{who}>{a}", [0, 0, 0])[2] += 1
                return
            self.send(now, b, a, front, data, src)

    def run(self, commands):
        while True:
            try:
                while True:
                    c = commands.get_nowait()
                    if c is None:
                        return
                    self.command(c)
            except queue.Empty:
                pass
            now = time.monotonic()
            while self.waiting and self.waiting[0][0] <= now:
                _, _, out, data, to = heapq.heappop(self.waiting)
                self.pass_on(out, data, to)
            wait = min(0.02, max(0.0, self.waiting[0][0] - now)) if self.waiting else 0.02
            for s in select.select([*self.fronts, *self.backwards], [], [], wait)[0]:
                for _ in range(64):
                    try:
                        data, src = s.recvfrom(65535)
                    except ConnectionResetError:
                        continue  # Windows tells a receiver that a port it sent to is closed.
                    except OSError:
                        break
                    self.received(time.monotonic(), s, data, src)


def main():
    commands = queue.Queue()

    def read():
        for l in sys.stdin:
            commands.put(json.loads(l))
        commands.put(None)

    relay = Relay(json.loads(sys.argv[1]), json.loads(sys.argv[2]), int(sys.argv[3]))
    threading.Thread(target=read, daemon=True).start()
    print("ready", flush=True)
    relay.run(commands)


if __name__ == "__main__":
    main()
