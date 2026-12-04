#!/usr/bin/env python3
"""Per-phase current and timing of the EG915N measurement runs.

Usage: python3 analyse.py cycle1 cycle2 cycle3   (reads NAME.log and NAME-psu.csv here)
Current deltas are against phase `off` (module supply off, rest of the board on).
"""

import csv
import os
import re
import statistics
import sys
from datetime import datetime

RUNS = os.path.dirname(os.path.abspath(__file__))
LINE = re.compile(r"^(\S+) (.*)$")
FW = re.compile(r"^fw ([0-9.]+) (.) (.*)$")
BIN = 0.5


def ts(text):
    return datetime.fromisoformat(text).timestamp()


def load(name):
    host, fw = [], []
    for raw in open(os.path.join(RUNS, name + ".log"), encoding="utf-8"):
        m = LINE.match(raw.rstrip("\n"))
        if not m:
            continue
        t, rest = ts(m.group(1)), m.group(2)
        host.append((t, rest))
        if f := FW.search(rest):
            fw.append((float(f.group(1)), t, f.group(2), f.group(3)))
    psu = [(ts(r["time"]), float(r["voltage"]), float(r["current"]))
           for r in csv.DictReader(open(os.path.join(RUNS, name + "-psu.csv")))]
    return host, fw, psu


def phase_times(host):
    return {rest[len("host# phase "):]: t for t, rest in host if rest.startswith("host# phase ")}


def window(psu, start, end):
    return [i for t, _, i in psu if start <= t < end]


def stats(values, base):
    if not values:
        return "-"
    mean = statistics.mean(values) - base
    peak = max(values) - base
    return f"{mean * 1000:7.1f} {peak * 1000:7.1f}"


def first(fw, tag, pattern, after=0.0):
    rx = re.compile(pattern)
    for ms, t, g, text in fw:
        if ms >= after and g == tag and rx.search(text):
            return ms, t
    return None


def analyse(name):
    host, fw, psu = load(name)
    ph = phase_times(host)
    rate = (len(psu) - 1) / (psu[-1][0] - psu[0][0])
    volts = statistics.mean(v for _, v, _ in psu)
    print(f"## {name}: {len(psu)} PSU samples, {rate:.1f} S/s, {volts:.3f} V mean")

    off = window(psu, ph["off"] + 1, ph["before_press"])
    base = statistics.mean(off)
    print(f"off (baseline)           mean {base * 1000:.1f} mA, max {max(off) * 1000:.1f} mA, n={len(off)}")

    press = first(fw, "#", r"pwrkey press")
    rdy = first(fw, "<", r"^RDY$", press[0])
    ok = first(fw, "<", r"^OK$", press[0])
    st_on = first(fw, "S", r"module=on", press[0])
    print(f"press -> STATUS on {st_on[0] - press[0]:7.0f} ms")
    print(f"press -> RDY       {rdy[0] - press[0]:7.0f} ms")
    print(f"press -> first OK  {ok[0] - press[0]:7.0f} ms  (AT polled every 250 ms)")

    print("phase                    mean-d  max-d  [mA, delta to off]")
    print(f"before press             {stats(window(psu, ph['before_press'] + 1, ph['press']), base)}")
    print(f"booting (press..RDY)     {stats(window(psu, press[1], rdy[1]), base)}")
    if "idle" in ph:
        print(f"idle after RDY (2 s on)  {stats(window(psu, ph['idle'] + 2, ph['cfun4_send']), base)}")
    if "cfun4" in ph:
        print(f"after AT+CFUN=4 (1 s on) {stats(window(psu, ph['cfun4'] + 1, ph['qpowd']), base)}")

    qp = first(fw, ">", r"^AT\+QPOWD$")
    if qp:
        pd = first(fw, "<", r"^POWERED DOWN$", qp[0])
        st_off = first(fw, "S", r"module=off", pd[0])
        print(f"QPOWD -> POWERED DOWN {pd[0] - qp[0]:7.0f} ms")
        print(f"QPOWD -> STATUS off   {st_off[0] - qp[0]:7.0f} ms (URC -> STATUS {st_off[0] - pd[0]:.0f} ms)")
        tail = window(psu, pd[1] + 6, ph["tail_end"])
        print(f"after POWERED DOWN (6 s on) {stats(tail, base)}")
        level = statistics.mean(tail) + 0.002
        bins = []
        start = pd[1]
        while start + BIN <= ph["tail_end"]:
            values = window(psu, start, start + BIN)
            if values:
                bins.append((start + BIN - pd[1], statistics.mean(values)))
            start += BIN
        print("bins after URC [mA, delta to off]: "
              + " ".join(f"{(i - base) * 1000:.0f}" for _, i in bins))
        settled = next((end - BIN for end, i in bins if i <= level), None)
        if settled is not None:
            print(f"current raised after URC for {settled:.1f} s "
                  f"({BIN} s bins > tail mean + 2 mA, up to the first one below)")
        later = [g for _, t, g, text in fw if t > st_off[1] and "module=on" in text]
        print(f"module stays off with PWRKEY released: {'NO' if later else 'yes'}")
    print()


for n in sys.argv[1:]:
    analyse(n)
