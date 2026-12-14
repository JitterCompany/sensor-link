- Time sync: `ClockErrorEstimate::plan_offset` estimates the wall clock offset from the
  midpoint of the latency bound and returns an `OffsetAction` per `OffsetPolicy`: ignore it
  inside a 100 ms dead band, slew at 200 ppm through `drift_estimate()` up to 10 s, step
  above that. Steps and slews are tracked, so the drift estimator no longer learns them
  as drift. End a slew with `finish_slew`. See ADR-0004.
- Breaking: `AdjustableTimestampSource::adjust_us(target, limit)` and `time::adjust_us` are
  replaced by `step_us(delta)` and `set_us(time)`. The caller decides with `plan_offset`.
- Demo RTC: the drift correction is written to CALR with the right sign.
