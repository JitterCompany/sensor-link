# ADR-0004: Wall clock offset correction: slew small offsets, step large ones

## Status
**Current Status**: Proposed

**Date**: 2026-12-14

## Context
`ClockErrorEstimate` corrected the clock frequency (drift), but not its offset. Firmware
called `time::adjust_us(target, limit)`, which jumped the clock once the offset passed a
limit and ignored it below. A jump makes timestamps repeat, skip or go backwards, which
breaks the time series of a measurement in progress.

Since ADR-0003 the latency of every time sync is measured: the true time lies in
`[time, time + bound]`. Some facts that shaped the design:

- Load mostly delays the request leg, so the midpoint of the bound can be late. The sample
  with the smallest bound is the most trustworthy (ADR-0003, consequences).
- `AdjustableTimestampSource::calibrate` is absolute. Firmware calls it on every temperature
  update and every drift update, so a frequency change added outside the estimate would be
  overwritten.
- A typical RTC calibration (the STM32 smooth calibration, CALR) spans ±487 ppm. Crystal
  drift can use up to about 200 ppm of that.
- The drift estimator took every wall clock timestamp (`Timestamp::OffsetAdjusted`) as
  drift-corrected time. Any offset correction would be learned as drift and fought.

## Decision
`ClockErrorEstimate` owns the offset policy and the bookkeeping. The firmware applies what it
decides.

### Policy
`plan_offset` estimates the offset and returns an `OffsetAction`, following an `OffsetPolicy`:

| Offset | `OffsetPolicy::SLEW` | `OffsetPolicy::STEP` |
|---|---|---|
| up to 100 ms (dead band) | `None` | `None` |
| 100 ms to 10 s | `Slew` at 200 ppm | `Step` |
| above 10 s | `Step` | `Step` |

- Firmware uses `SLEW` while a measurement runs and `STEP` otherwise.
- An offset estimate is uncertain by half a round trip, tens of ms on a typical cellular
  link. The dead band keeps that jitter from triggering corrections.
- At 200 ppm, 1 s takes about 83 minutes and 10 s about 14 hours. Together with crystal drift
  that still fits a ±487 ppm calibration range.
- Above 10 s, waiting for a slew costs more than a single jump. This happens after a long
  outage, or when the clock was never set.

### Offset estimate
- The estimate is the midpoint of the latency bound, `NetworkTime::midpoint_us`.
- The last 4 network times are kept, as offsets from drift-corrected time. The one with the
  smallest uncertainty is used: half its bound, plus the drift uncertainty times its age.
- A running slew counts as applied, up to its planned end or up to now if it overran. A new
  sync only replans when the remaining error leaves the dead band.

### Slew through the drift estimate
- `drift_estimate()` returns the drift minus the slew rate. Every existing `calibrate()` call
  keeps the slew, and nothing outside the estimator has to remember it.
- The slew runs until the firmware calls `finish_slew`, at the planned end. That call returns
  `SlewProgress::Remaining` when a timer on another clock fired early.

### Bookkeeping
- The estimator tracks the offset applied on top of drift correction:
  `wall = drift_corrected + applied(drift_corrected)`, with steps (`offset_stepped`) and slews.
- `Timestamp::OffsetAdjusted` converts back through that, so the drift estimator sees neither
  steps nor slews.

### API
- `adjust_us(target, limit)` is replaced by `step_us(delta)` and `set_us(time)`. The clock
  only executes; the policy lives in the estimator, where it can be tested on the host.
- `step_us` is relative, so processing delay between the sync and the step does not add error.
  `set_us` is for a clock without a valid time.

### Firmware duties
- Calibrate once after `update_network_time` and `plan_offset` together. A second calibration
  right after may fail as busy.
- Schedule `finish_slew` at the slew's end.
- Write the calibration at boot, also without stored calibration data. An RTC keeps its
  calibration across a reset, including a slew that was running.

## Consequences
- Timestamps stay monotonic during a measurement unless the clock is more than 10 s off.
- Host tests simulate weeks: an RTC with a crystal error and calibration quantized to
  0.954 ppm, syncs every 15 minutes with random latency. A slew converges without steps, the
  drift estimate ends at the true crystal error, and latency jitter causes no action.
- A 10 s offset takes about 14 hours to remove while measuring.
- Calibration hardware truncates the rate, so a long slew can be a few ms off. The next sync
  corrects it.
- A clock that interpolates the RTC with a faster timer sees a 200 ppm rate change when a slew
  starts or ends. It has to follow that change.
- Breaking for every `AdjustableTimestampSource` implementer and every caller of `adjust_us`.

### Known limitation
After `set_us` on a running estimator, the kept offset samples and the applied offset still
refer to the old wall time. The next `plan_offset` can then step by the size of that jump.
This only happens when the clock loses its time while the firmware runs. The estimator needs
a way to be told that the clock was set: #94.

## Alternatives Considered

1. **Slew in software**, as an offset on top of the RTC that changes slowly.
   - *Pros*: no calibration headroom needed, easy to test.
   - *Cons*: lost at reboot, and eventually it has to be folded into the RTC with a step.

2. **Always step, with a larger limit while measuring**: the previous behaviour.
   - *Pros*: simple.
   - *Cons*: every correction is a discontinuity in the data.

3. **Never step**.
   - *Pros*: always monotonic.
   - *Cons*: an offset of minutes after a long outage would take days to remove.

4. **Average all samples** instead of using the one with the smallest bound.
   - *Pros*: less noise when latency is symmetric.
   - *Cons*: latency is not symmetric under load, so a mean is biased late.

## Links
- ADR-0003: Time sync: the device asks, the server echoes
