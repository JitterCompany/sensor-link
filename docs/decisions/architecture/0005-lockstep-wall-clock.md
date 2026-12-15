# ADR-0005: Wall clock from a fast counter in lockstep with the RTC

## Status
**Current Status**: Accepted

**Date**: 2026-12-14

## Context
`CombinedTime` interpolates an accurate clock (an RTC) with a fast timer. It estimates the
rate between the two from RTC reads, and it jumps to the RTC when the two differ by more
than a limit. On a board in the field that gave time that went back:

- An RTC with 1/256 s resolution gives a poor rate estimate. The slope got stuck about 2.8%
  off, and the output dropped back by almost the limit (100 ms) every 3.5 s.
- Every `timestamp_us()` read the RTC, which costs a register loop and a calendar conversion.

On many boards both clocks come from the same oscillator: the RTC from a 32.768 kHz crystal,
and the timer from a PLL that is locked to that crystal. Then the rate between them is a
fixed ratio, set by the clock tree and the RTC calibration. It does not need estimating.

## Decision
Add `LockstepTime<WC, FC>` in `drivers::time::lockstep`. It computes the wall time from the
fast counter with the known rate. The wall clock only gives the anchor.

```text
wall = wall_anchor + (ticks - ticks_anchor) * rate * (1 + trim)
```

### Sources
- `TickSource`: a monotonic counter that never stops.
- `LockstepSource`: an `AdjustableTimestampSource` with three more methods.
  - `anchor()`: the wall time and the fast ticks at one instant, taken on an edge of the wall
    clock. It may busy-wait for one wall clock tick. It returns `Busy` while the clock settles.
  - `rate()`: wall microseconds per fast tick under the current calibration, as a ratio.
  - `step()`: like `step_us`, and reports the step the clock made after its own rounding.

The hardware knows the clock tree and the calibration register. This crate does the
arithmetic and the policy.

### The segment
- A segment is an anchor, a rate and a trim. `timestamp_us()` reads the segment and the fast
  counter. It does not read the wall clock.
- The math is integer. The rate is kept as microseconds per tick with 32 fractional bits,
  which is a resolution of 0.23 ppb. The trim is in ppb.

| Event | New segment |
|---|---|
| Boot, `set_us()`, a step that the clock reports as `Reset` | A new anchor |
| `calibrate()` with another rate | Starts at the current output. Continuous. |
| A step that the clock reports as `Shifted` | The anchor moves by the reported step |
| Periodic check | See below |

- Without an anchor, `timestamp_us()` returns the wall clock, at its resolution. That
  happens before the first anchor and while the wall clock settles after `set_us()`.

### Periodic check
- The firmware calls `poll()` about once a second from a low priority task. `poll()` takes
  an anchor when there is none, and runs the check when one is due (`CheckPolicy`).
- The check compares the output with a new anchor. A residual below `max_residual_us` is
  absorbed: the trim is set to remove it by the next check. A rate error that `rate()`
  does not model leaves a constant residual of that error times the check interval (#97).
  The trim is capped at `max_trim_ppb`, so the output never goes back.
- A larger residual means the clocks lost lockstep. The output jumps to the wall clock and
  a warning is logged. The jump needs two anchors that agree: a single bad anchor (a
  preempted read) only defers the check to the next poll.
- Starting values on the first board: 64 s (two cycles of the RTC calibration), 1 ms, 100 ppm.

### Concurrency
- Readers never block. They see a whole segment, through `DoubleBuffer`.
- Writers are short. When one preempts another, the loser marks the segment stale and the
  next `poll()` takes a new anchor.
- An anchor takes up to one wall clock tick. A write that is based on an anchor is dropped
  when `set_us()`, `step_us()` or `calibrate()` finished in that time: the adjust wins and
  the next `poll()` tries again.
- A trim starts at the moment of the write, not at the anchor. Readers already saw the old
  slope up to then.

## Consequences
- The output is monotonic, apart from `set_us()`, steps and a lost lockstep.
- `timestamp_us()` is a buffer read, a counter read and one multiplication.
- A rate change through `calibrate()` no longer shows up as an error between the clocks.
- A wrong rate constant shows up as a re-anchor warning at every check.
- A reader that holds the previous segment while a new one starts can be a fraction of a
  microsecond off. Segments are continuous, so nothing larger.
- The firmware needs one more periodic task.
- `CombinedTime` stays for clocks that are not in lockstep. Firmware with lockstep clocks
  should move to `LockstepTime`.

## Alternatives Considered

1. **Fix the slope estimator in `CombinedTime`**.
   - *Pros*: a small change.
   - *Cons*: it still estimates a rate that is known, still reads the RTC on every call, and
     the deviation limit still allows a jump.

2. **The rate model without the periodic check**.
   - *Pros*: simpler, no task.
   - *Cons*: a few ppb of residual adds up, and a lost lock goes unnoticed.

3. **Return the applied step from `step_us`** instead of a second method.
   - *Pros*: one method.
   - *Cons*: breaks every `AdjustableTimestampSource` implementer again, right after ADR-0004.

## Links
- ADR-0004: Wall clock offset correction
