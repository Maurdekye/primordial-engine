"""E1 replay-cost harness: turn a folder (or files) of resolve_cost JSON lines into a markdown table.

Usage: python -I scripts/iter_bench_resolve_table.py <dir-or-jsonl>...

One row per member per run. Every figure names its JSON file and line, so a figure quoted elsewhere can be traced
(spec diverge-eng/resolve-e1-harness-spec.md 1). Pure stdlib.
"""

import json
import sys
from pathlib import Path


def lines(args):
    for a in args:
        p = Path(a)
        files = sorted(p.glob("*.jsonl")) if p.is_dir() else [p]
        for f in files:
            for n, text in enumerate(f.read_text(encoding="utf-8").splitlines(), 1):
                if text.strip():
                    yield f.name, n, json.loads(text)


def fmt(x, digits=1):
    if x is None:
        return "-"
    if isinstance(x, float):
        return f"{x:.{digits}f}"
    return str(x)


def main(args):
    if not args:
        print(__doc__)
        return 2
    head = [
        "source", "scene", "mix", "win", "member", "track", "replays/s", "re-sim/s", "deepest",
        "before p50/p95", "roots in replays ms", "scans in replays ms", "unread", "tick p50/p95/p99 ms",
        ">11.1 ms", ">16.7 ms",
    ]
    print("| " + " | ".join(head) + " |")
    print("|" + "---|" * len(head))
    for name, n, r in lines(args):
        for m in r["per_member"]:
            c = m.get("replay_costs") or {}
            t = m["tick_ms"]
            bp = c.get("before_per_replay") or {}
            row = [
                f"{name}:{n}", r["scene"], r["mix"], str(r.get("window_ms", r.get("window"))), str(m["member"]), m["track"],
                fmt(c.get("replays_per_s")), fmt(m["resimulated_per_s"]), str(m["deepest_rollback"]),
                f"{bp.get('p50', '-')}/{bp.get('p95', '-')}", fmt(c.get("root_replayed_ms")),
                fmt(c.get("scan_replayed_ms")), fmt(c.get("unread_share"), 2),
                f"{t['p50']:.2f}/{t['p95']:.2f}/{t['p99']:.2f}", str(m["ticks_over_11_1_ms"]),
                str(m["ticks_over_16_7_ms"]),
            ]
            print("| " + " | ".join(row) + " |")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
