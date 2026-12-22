#!/usr/bin/env python3
"""Turn a log of the bench firmware into a table: the median of all rounds per run.

Usage: report.py LOG [--server SERVER_LOG]

With the output of the test server it also compares the byte counts of both sides.
"""

import argparse
import re
from collections import defaultdict
from pathlib import Path
from statistics import median

SERVER_LINE = re.compile(r'^(?:raw|http|mqtt)\s+"[0-9a-f]{8}-(\d+)-([^"]+)" (\d+) (\d+) \d+$')


def runs(log):
    """The fields of each run, in order. A debugger that attaches makes the log repeat."""
    unique = {}
    for line in log.splitlines():
        _, found, fields = line.partition(" RUN ")
        if found:
            run = dict(re.findall(r"(\w+)=(\S+)", fields))
            unique[run["name"], run["round"]] = run
    return unique.values()


def server_totals(log):
    """(round, name) -> [payload bytes, bad blocks or messages]"""
    totals = defaultdict(lambda: [0, 0])
    for line in log.splitlines():
        if match := SERVER_LINE.match(line):
            round_, name, count, bad = match.groups()
            totals[round_, name][0] += int(count)
            totals[round_, name][1] += int(bad)
    return totals


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("log", type=Path)
    parser.add_argument("--server", type=Path, help="output of the test server")
    args = parser.parse_args()

    by_name = defaultdict(list)
    for run in runs(args.log.read_text(errors="replace")):
        by_name[run["name"]].append(run)

    print("| Run | kB/s | Lowest | Highest | UART in use | CPU | Failed |")
    print("|---|---:|---:|---:|---:|---:|---:|")
    for name, all_runs in by_name.items():
        good = [run for run in all_runs if "error" not in run]
        failed = f"{len(all_runs) - len(good)} of {len(all_runs)}"
        if not good:
            print(f"| {name} | | | | | | {failed} |")
            continue
        rates = [float(run["kBps"]) for run in good]
        line = median(float(run["line"]) for run in good)
        cpu = median(float(run["cpu"]) for run in good)
        print(
            f"| {name} | {median(rates):.1f} | {min(rates):.1f} | {max(rates):.1f} "
            f"| {line:.0f}% | {cpu:.0f}% | {failed} |"
        )

    for name, all_runs in by_name.items():
        for run in all_runs:
            on_the_wire = max(int(run["uart_tx"]), int(run["uart_rx"]))
            if "error" not in run and on_the_wire < int(run["bytes"]):
                print(
                    f"\n{name} round {run['round']} is invalid: {run['bytes']} payload bytes, "
                    f"but only {on_the_wire} over the UART"
                )

    if args.server:
        totals = server_totals(args.server.read_text(errors="replace"))
        differences = 0
        for name, all_runs in by_name.items():
            for run in all_runs:
                if "error" in run or name.endswith("-down"):
                    continue
                count, bad = totals.get((run["round"], name), [0, 0])
                if count != int(run["bytes"]) or bad:
                    differences += 1
                    print(
                        f"\n{name} round {run['round']}: the device says {run['bytes']} bytes, "
                        f"the server {count}, {bad} bad"
                    )
        if not differences:
            print("\nThe server counted the same bytes in every run, all with the right content.")


if __name__ == "__main__":
    main()
