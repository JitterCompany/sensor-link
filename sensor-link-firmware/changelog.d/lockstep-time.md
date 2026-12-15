- Time: `drivers::time::lockstep::LockstepTime` computes the wall clock from a fast tick
  counter with a known rate, for boards where the RTC and the timer share an oscillator.
  The wall clock implements `LockstepSource` (`anchor`, `rate`, `step`) and only gives the
  anchor. Call `poll()` about once a second: it runs a periodic check that trims small
  errors and re-anchors when the clocks lose lockstep. The output does not go back, apart
  from explicit steps. See ADR-0005.
- `CombinedTime` is for clocks that are not in lockstep. With lockstep clocks its rate
  estimate can get stuck and make time jump back: use `LockstepTime` there.
