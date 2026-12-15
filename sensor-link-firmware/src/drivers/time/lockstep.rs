//! Wall clock computed from a fast tick counter that runs in lockstep with the wall clock
//!
//! Both clocks come from the same oscillator, so the rate between them is known and
//! is not estimated. The wall clock only gives the anchor. See ADR-0005.

use core::sync::atomic::{AtomicBool, Ordering};

use super::{AdjustableTimestampSource, CalError, Error, TimestampSource};
use crate::{
    logic::time_adjust::{DriftError, TempErrorEstimate, TotalDriftError},
    sync::{BufferVersion, DoubleBuffer},
};

/// A monotonic tick counter that never stops and never steps
pub trait TickSource {
    fn ticks(&self) -> u64;
}

/// Wall clock microseconds per fast tick, as the ratio `num / den`
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rate {
    pub num: u64,
    pub den: u64,
}

/// The wall time and the fast ticks at one instant
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub wall_us: i64,
    pub ticks: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorError {
    /// The wall clock is settling (a pending shift, a preempted read). Try again soon.
    Busy,

    /// The wall clock has no usable time
    Time(Error),
}

/// What a step did to the wall clock
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// The clock moved by exactly this many microseconds and kept running
    Shifted(i64),

    /// The clock was set: the old anchor is void
    Reset,
}

/// A wall clock that runs in lockstep with a [TickSource]
pub trait LockstepSource: AdjustableTimestampSource {
    /// Wall time and fast ticks at the same instant, taken on an edge of the wall clock
    ///
    /// May busy-wait for one wall clock tick.
    fn anchor(&self, fast: &dyn TickSource) -> Result<Anchor, AnchorError>;

    /// Wall time per fast tick under the current calibration
    fn rate(&self) -> Rate;

    /// Like `step_us`, and reports the step the clock made after its own rounding
    fn step(&self, delta_us: i64) -> Result<Step, Error>;
}

/// When to check the output against the wall clock, and how to correct it
#[derive(Clone, Copy, Debug)]
pub struct CheckPolicy {
    /// Fast ticks between two checks
    pub interval_ticks: u64,

    /// A residual below this is absorbed through the rate trim. A larger one means the
    /// clocks lost lockstep: the output jumps to the wall clock.
    pub max_residual_us: u32,

    /// Cap on the rate trim. Keep it far below 1e9 ppb, so that time never goes back.
    pub max_trim_ppb: u32,
}

/// Outcome of [LockstepTime::poll]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Poll {
    /// No check was due
    Idle,

    /// The wall clock is settling, two anchors disagreed, or the clock was adjusted
    /// while the anchor was taken. The output is not affected. The next poll tries again.
    Deferred,

    /// No anchor yet: the output has the resolution of the wall clock. Poll again soon.
    Unanchored(AnchorError),

    /// A new anchor was taken after boot or after the time was set
    Anchored,

    /// The output was `residual_us` ahead of the wall clock. `trim_ppb` removes that
    /// before the next check.
    Trimmed { residual_us: i64, trim_ppb: i32 },

    /// The clocks lost lockstep. The output jumped back by `residual_us`.
    Reanchored { residual_us: i64 },
}

const FRAC_BITS: u32 = 32;
const PPB: i128 = 1_000_000_000;

/// A stretch of time in which the output is a linear function of the fast clock
#[derive(Clone, Copy, Debug)]
struct Segment {
    ticks_anchor: u64,
    wall_anchor_us: i64,
    /// Fraction of a microsecond at the anchor, so a new segment loses no time to rounding
    wall_anchor_frac: u32,
    /// Wall microseconds per tick including the trim, with [FRAC_BITS] fractional bits
    scale: u64,
    rate: Rate,
    trim_ppb: i32,
    checked_ticks: u64,
}

impl Segment {
    fn anchored(anchor: Anchor, rate: Rate) -> Self {
        Self {
            ticks_anchor: anchor.ticks,
            wall_anchor_us: anchor.wall_us,
            wall_anchor_frac: 0,
            scale: scale(rate, 0),
            rate,
            trim_ppb: 0,
            checked_ticks: anchor.ticks,
        }
    }

    /// Output in microseconds with [FRAC_BITS] fractional bits. `ticks` may lie before the anchor.
    fn wall_fixed(&self, ticks: u64) -> i128 {
        let elapsed = i128::from(ticks) - i128::from(self.ticks_anchor);
        (i128::from(self.wall_anchor_us) << FRAC_BITS)
            + i128::from(self.wall_anchor_frac)
            + elapsed * i128::from(self.scale)
    }

    fn wall_us(&self, ticks: u64) -> i64 {
        (self.wall_fixed(ticks) >> FRAC_BITS) as i64
    }

    /// The segment that continues this one from `ticks` on with another rate or trim
    fn continued(&self, ticks: u64, rate: Rate, trim_ppb: i32) -> Self {
        let wall = self.wall_fixed(ticks);
        Self {
            ticks_anchor: ticks,
            wall_anchor_us: (wall >> FRAC_BITS) as i64,
            wall_anchor_frac: wall as u32,
            scale: scale(rate, trim_ppb),
            rate,
            trim_ppb,
            checked_ticks: self.checked_ticks,
        }
    }
}

fn scale(rate: Rate, trim_ppb: i32) -> u64 {
    let num = i128::from(rate.num) * (PPB + i128::from(trim_ppb));
    let den = i128::from(rate.den.max(1)) * PPB;
    u64::try_from((num << FRAC_BITS) / den).unwrap_or(u64::MAX)
}

/// Timekeeping with the accuracy of a wall clock and the resolution of a fast tick counter
///
/// `timestamp_us()` only reads the fast clock. Call [Self::poll] about once a second
/// from a low priority task: it takes the anchors and runs the periodic check.
pub struct LockstepTime<WC, FC> {
    wall: WC,
    fast: FC,
    policy: CheckPolicy,
    segment: DoubleBuffer<Option<Segment>>,
    /// A writer lost the race for `segment`: the next poll takes a new anchor
    stale: AtomicBool,
}

impl<WC, FC> LockstepTime<WC, FC>
where
    WC: LockstepSource,
    FC: TickSource,
{
    /// Takes the first anchor if the wall clock has a time, which may busy-wait for one tick
    pub fn new(wall: WC, fast: FC, policy: CheckPolicy) -> Self {
        let time = Self {
            wall,
            fast,
            policy,
            segment: DoubleBuffer::new(None),
            stale: AtomicBool::new(false),
        };
        time.reanchor(time.segment.version());
        time
    }

    /// The wall clock, for reads. Adjust it through this type, or the output loses track.
    pub fn wall(&self) -> &WC {
        &self.wall
    }

    /// Runs what is due: a first anchor, or the periodic check against the wall clock
    ///
    /// May busy-wait for one wall clock tick. Never call it from a context that
    /// `timestamp_us()` callers cannot preempt for that long.
    pub fn poll(&self) -> Poll {
        if self.stale.swap(false, Ordering::Relaxed) {
            self.write(|segment| *segment = None);
        }
        let version = self.segment.version();
        let Some(segment) = self.segment.read() else {
            return self.reanchor(version);
        };
        let since_check = self.fast.ticks().saturating_sub(segment.checked_ticks);
        if since_check < self.policy.interval_ticks {
            return Poll::Idle;
        }
        self.check(&segment, version)
    }

    /// `version` is from before the caller found the output without a valid anchor
    fn reanchor(&self, version: BufferVersion) -> Poll {
        match self.wall.anchor(&self.fast) {
            Ok(anchor) => self.write_if_unchanged(version, |slot| {
                *slot = Some(Segment::anchored(anchor, self.wall.rate()));
                Poll::Anchored
            }),
            Err(error) => Poll::Unanchored(error),
        }
    }

    /// An anchor for the check. One that is far from `segment` must be confirmed by a
    /// second one: a single bad anchor must not make the output jump.
    fn checked_anchor(&self, segment: &Segment) -> Result<Anchor, AnchorError> {
        let limit = u64::from(self.policy.max_residual_us);
        let residual_us = |anchor: &Anchor| segment.wall_us(anchor.ticks) - anchor.wall_us;

        let first = self.wall.anchor(&self.fast)?;
        if residual_us(&first).unsigned_abs() < limit {
            return Ok(first);
        }
        let second = self.wall.anchor(&self.fast)?;
        if (residual_us(&first) - residual_us(&second)).unsigned_abs() < limit / 2 {
            Ok(second)
        } else {
            Err(AnchorError::Busy)
        }
    }

    /// `version` is from before `segment` was read
    fn check(&self, segment: &Segment, version: BufferVersion) -> Poll {
        let anchor = match self.checked_anchor(segment) {
            Ok(anchor) => anchor,
            Err(AnchorError::Busy) => return Poll::Deferred,
            Err(error) => {
                return self.write_if_unchanged(version, |slot| {
                    *slot = None;
                    Poll::Unanchored(error)
                });
            }
        };
        let policy = self.policy;
        let result = self.write_if_unchanged(version, |slot| {
            let rate = self.wall.rate();
            let Some(segment) = slot else {
                *slot = Some(Segment::anchored(anchor, rate));
                return Poll::Anchored;
            };
            let residual_us = segment.wall_us(anchor.ticks) - anchor.wall_us;
            if residual_us.unsigned_abs() >= u64::from(policy.max_residual_us) {
                *slot = Some(Segment::anchored(anchor, rate));
                return Poll::Reanchored { residual_us };
            }
            let interval_us = i128::from(policy.interval_ticks.max(1)) * i128::from(rate.num)
                / i128::from(rate.den.max(1));
            let max_trim = i128::from(policy.max_trim_ppb);
            let trim_ppb = (-i128::from(residual_us) * PPB / interval_us.max(1))
                .clamp(-max_trim, max_trim) as i32;
            // The new slope starts now: readers already saw the old one up to here
            let mut next = segment.continued(self.fast.ticks(), rate, trim_ppb);
            next.checked_ticks = anchor.ticks;
            *slot = Some(next);
            Poll::Trimmed {
                residual_us,
                trim_ppb,
            }
        });
        if let Poll::Reanchored { residual_us } = result {
            log::warn!("Wall clock lost lockstep: output was {residual_us} us ahead, re-anchored");
        }
        result
    }

    /// Writers are short and rare. If one preempts another, the loser asks for a new anchor.
    fn write(&self, update: impl FnOnce(&mut Option<Segment>)) {
        match self.segment.try_write() {
            Some(mut segment) => update(&mut segment),
            None => self.stale.store(true, Ordering::Relaxed),
        }
    }

    /// For a write that is based on an anchor: the anchor takes a while, and an adjust
    /// that finished in that time must win. No other write can finish while the lock
    /// is held, so the version check has no window.
    fn write_if_unchanged(
        &self,
        mut version: BufferVersion,
        update: impl FnOnce(&mut Option<Segment>) -> Poll,
    ) -> Poll {
        let Some(mut slot) = self.segment.try_write() else {
            self.stale.store(true, Ordering::Relaxed);
            return Poll::Deferred;
        };
        if self.segment.new_data_available_since(&mut version) {
            return Poll::Deferred;
        }
        update(&mut slot)
    }
}

impl<WC, FC> TimestampSource for LockstepTime<WC, FC>
where
    WC: LockstepSource,
    FC: TickSource,
{
    fn timestamp_us(&self) -> Result<i64, Error> {
        match self.segment.read() {
            Some(segment) => Ok(segment.wall_us(self.fast.ticks())),
            None => self.wall.timestamp_us(),
        }
    }
}

impl<WC, FC> AdjustableTimestampSource for LockstepTime<WC, FC>
where
    WC: LockstepSource,
    FC: TickSource,
{
    fn step_us(&self, delta_us: i64) -> Result<(), Error> {
        match self.wall.step(delta_us)? {
            Step::Shifted(applied_us) => self.write(|slot| {
                if let Some(segment) = slot {
                    segment.wall_anchor_us += applied_us;
                }
            }),
            Step::Reset => {
                self.write(|segment| *segment = None);
                self.reanchor(self.segment.version());
            }
        }
        Ok(())
    }

    fn set_us(&self, time_us: i64) -> Result<(), Error> {
        self.write(|segment| *segment = None);
        self.wall.set_us(time_us)?;
        self.reanchor(self.segment.version());
        Ok(())
    }

    fn calibrate(&self, correction: &TotalDriftError) -> Result<(), CalError> {
        self.wall.calibrate(correction)?;
        let rate = self.wall.rate();
        self.write(|slot| {
            if let Some(segment) = slot {
                if segment.rate != rate {
                    *segment = segment.continued(self.fast.ticks(), rate, segment.trim_ppb);
                }
            }
        });
        Ok(())
    }

    fn initial_accuracy(&self) -> DriftError {
        self.wall.initial_accuracy()
    }

    #[inline]
    fn temp_correction(&self, temp_celsius: f32) -> TempErrorEstimate {
        self.wall.temp_correction(temp_celsius)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;

    const TICK_US: i128 = 1_000_000;
    const WALL_TICKS_PER_SEC: i128 = 256;
    const NOMINAL: Rate = Rate {
        num: 15625,
        den: 15616,
    };
    const POLICY: CheckPolicy = CheckPolicy {
        interval_ticks: 64_000_000,
        max_residual_us: 1_000,
        max_trim_ppb: 100_000,
    };

    /// A fast counter and a wall clock with 1/256 s resolution on one oscillator
    struct Sim {
        ticks: u64,
        /// True wall time in microseconds, with 32 fractional bits
        wall: i128,
        rate: Rate,
        /// Rate error that `rate` does not model
        hidden_ppb: i64,
        known: bool,
        busy: bool,
        /// The next anchors report their ticks this much too late
        late_anchors: Vec<u64>,
        /// Runs once, right after the next anchor is taken: a task that preempts the caller
        after_anchor: Option<Box<dyn FnOnce()>>,
    }

    impl Sim {
        fn advance(&mut self, ticks: u64) {
            let num =
                i128::from(ticks) * i128::from(self.rate.num) * (PPB + i128::from(self.hidden_ppb));
            self.wall += (num << 32) / (i128::from(self.rate.den) * PPB);
            self.ticks += ticks;
        }

        fn exact_us(&self) -> i64 {
            (self.wall >> 32) as i64
        }

        /// The time a read of the wall clock returns: the last edge
        fn edge_us(&self) -> i64 {
            let wall_ticks = (self.wall * WALL_TICKS_PER_SEC / TICK_US) >> 32;
            (wall_ticks * TICK_US / WALL_TICKS_PER_SEC) as i64
        }
    }

    #[derive(Clone)]
    struct SimClock(Rc<RefCell<Sim>>);

    impl SimClock {
        fn new() -> Self {
            Self(Rc::new(RefCell::new(Sim {
                ticks: 5_000_123,
                wall: 1_678_901_234_567_890_i128 << 32,
                rate: NOMINAL,
                hidden_ppb: 0,
                known: true,
                busy: false,
                late_anchors: Vec::new(),
                after_anchor: None,
            })))
        }

        fn preempt_after_anchor(&self, task: impl FnOnce() + 'static) {
            self.0.borrow_mut().after_anchor = Some(Box::new(task));
        }

        fn advance(&self, ticks: u64) {
            self.0.borrow_mut().advance(ticks);
        }

        fn exact_us(&self) -> i64 {
            self.0.borrow().exact_us()
        }
    }

    impl TickSource for SimClock {
        fn ticks(&self) -> u64 {
            self.0.borrow().ticks
        }
    }

    impl TimestampSource for SimClock {
        fn timestamp_us(&self) -> Result<i64, Error> {
            let sim = self.0.borrow();
            if sim.known {
                Ok(sim.edge_us())
            } else {
                Err(Error::TimeUnknown)
            }
        }
    }

    impl AdjustableTimestampSource for SimClock {
        fn step_us(&self, delta_us: i64) -> Result<(), Error> {
            self.step(delta_us).map(|_| ())
        }

        fn set_us(&self, time_us: i64) -> Result<(), Error> {
            let mut sim = self.0.borrow_mut();
            sim.wall = i128::from(time_us) << 32;
            sim.known = true;
            Ok(())
        }

        /// Maps the error to a rate the way a calibration register would, in whole ppm
        fn calibrate(&self, correction: &TotalDriftError) -> Result<(), CalError> {
            let ppm = u64::try_from(1_000_000 - correction.error_ppb / 1000).unwrap();
            self.0.borrow_mut().rate = Rate {
                num: NOMINAL.num * ppm,
                den: NOMINAL.den * 1_000_000,
            };
            Ok(())
        }
    }

    impl LockstepSource for SimClock {
        fn anchor(&self, _fast: &dyn TickSource) -> Result<Anchor, AnchorError> {
            let mut sim = self.0.borrow_mut();
            if !sim.known {
                return Err(AnchorError::Time(Error::TimeUnknown));
            }
            if sim.busy {
                return Err(AnchorError::Busy);
            }
            let start = sim.edge_us();
            while sim.edge_us() == start {
                sim.advance(1);
            }
            let late = sim.late_anchors.pop().unwrap_or(0);
            let anchor = Anchor {
                wall_us: sim.edge_us(),
                ticks: sim.ticks + late,
            };
            let task = sim.after_anchor.take();
            drop(sim);
            if let Some(task) = task {
                task();
            }
            Ok(anchor)
        }

        fn rate(&self) -> Rate {
            self.0.borrow().rate
        }

        fn step(&self, delta_us: i64) -> Result<Step, Error> {
            let mut sim = self.0.borrow_mut();
            if !sim.known {
                return Err(Error::TimeUnknown);
            }
            if delta_us.abs() >= 1_000_000 {
                sim.wall += i128::from(delta_us) << 32;
                return Ok(Step::Reset);
            }
            let wall_ticks = i128::from(delta_us) * WALL_TICKS_PER_SEC / TICK_US;
            sim.wall += (wall_ticks << 32) * TICK_US / WALL_TICKS_PER_SEC;
            Ok(Step::Shifted(
                (wall_ticks * TICK_US / WALL_TICKS_PER_SEC) as i64,
            ))
        }
    }

    fn clock(sim: &SimClock) -> LockstepTime<SimClock, SimClock> {
        LockstepTime::new(sim.clone(), sim.clone(), POLICY)
    }

    fn error_us(time: &LockstepTime<SimClock, SimClock>, sim: &SimClock) -> i64 {
        time.timestamp_us().unwrap() - sim.exact_us()
    }

    /// Runs for `seconds`, polls once a second and reads every 10 ms.
    /// Returns the largest distance to the true wall time. Panics if time goes back.
    fn run(time: &LockstepTime<SimClock, SimClock>, sim: &SimClock, seconds: u32) -> i64 {
        let mut worst = 0;
        let mut previous = time.timestamp_us().unwrap();
        for _ in 0..seconds {
            for _ in 0..100 {
                sim.advance(10_000);
                let now = time.timestamp_us().unwrap();
                assert!(now >= previous, "time went back: {previous} -> {now}");
                previous = now;
                worst = worst.max((now - sim.exact_us()).abs());
            }
            time.poll();
        }
        worst
    }

    #[test]
    fn follows_the_known_rate() {
        let sim = SimClock::new();
        let time = clock(&sim);

        let worst = run(&time, &sim, 3600);
        assert!(worst <= 2, "error {worst} us");

        // 1 s of fast ticks is 1 s plus 576 us of wall time
        let start = time.timestamp_us().unwrap();
        sim.advance(1_000_000);
        assert_eq!(time.timestamp_us().unwrap() - start, 1_000_576);
    }

    #[test]
    fn calibration_changes_keep_the_output_continuous() {
        let sim = SimClock::new();
        let time = clock(&sim);

        let mut worst = 0;
        for error_ppb in [100_000, -400_000, 0, 250_000, -37_000] {
            let correction = TotalDriftError {
                error_ppb,
                uncertainty_ppb: 0,
            };
            let before = time.timestamp_us().unwrap();
            time.calibrate(&correction).unwrap();
            assert_eq!(time.timestamp_us().unwrap(), before);
            worst = worst.max(run(&time, &sim, 300));
        }
        assert!(worst <= 2, "error {worst} us");
    }

    #[test]
    fn a_small_rate_error_is_trimmed_away() {
        let sim = SimClock::new();
        sim.0.borrow_mut().hidden_ppb = 500;
        let time = clock(&sim);

        // 500 ppb is 32 us per check interval. Untrimmed it would be 1.8 ms an hour.
        let worst = run(&time, &sim, 3600);
        assert!(worst <= 40, "error {worst} us");
    }

    #[test]
    fn the_check_trims_and_reports() {
        let sim = SimClock::new();
        sim.0.borrow_mut().hidden_ppb = -2_000;
        let time = clock(&sim);

        sim.advance(POLICY.interval_ticks - 10_000);
        assert_eq!(time.poll(), Poll::Idle);
        sim.advance(10_000);
        let Poll::Trimmed {
            residual_us,
            trim_ppb,
        } = time.poll()
        else {
            panic!("expected a trim");
        };
        assert!((127..=129).contains(&residual_us), "residual {residual_us}");
        assert!((-2_020..=-1_980).contains(&trim_ppb), "trim {trim_ppb}");
    }

    #[test]
    fn the_trim_is_capped() {
        let sim = SimClock::new();
        let time = clock(&sim);
        sim.0.borrow_mut().wall -= 900_i128 << 32;

        sim.advance(POLICY.interval_ticks);
        let Poll::Trimmed { trim_ppb, .. } = time.poll() else {
            panic!("expected a trim");
        };
        assert!((-14_070..=-14_030).contains(&trim_ppb), "trim {trim_ppb}");

        let capped = LockstepTime::new(
            sim.clone(),
            sim.clone(),
            CheckPolicy {
                max_trim_ppb: 5_000,
                ..POLICY
            },
        );
        sim.0.borrow_mut().wall -= 900_i128 << 32;
        sim.advance(POLICY.interval_ticks);
        let Poll::Trimmed { trim_ppb, .. } = capped.poll() else {
            panic!("expected a trim");
        };
        assert_eq!(trim_ppb, -5_000);
        run(&capped, &sim, 600);
    }

    #[test]
    fn lost_lockstep_reanchors() {
        let sim = SimClock::new();
        let time = clock(&sim);
        run(&time, &sim, 10);

        sim.0.borrow_mut().wall -= 5_000_i128 << 32;
        sim.advance(POLICY.interval_ticks);
        let Poll::Reanchored { residual_us } = time.poll() else {
            panic!("expected a re-anchor");
        };
        assert!(
            (4_999..=5_001).contains(&residual_us),
            "residual {residual_us}"
        );
        assert!((time.timestamp_us().unwrap() - sim.exact_us()).abs() <= 1);
    }

    #[test]
    fn a_single_bad_anchor_does_not_move_the_output() {
        let sim = SimClock::new();
        let time = clock(&sim);
        run(&time, &sim, 10);

        // Something preempted the anchor read: it reports ticks 1.5 ms after the edge
        sim.0.borrow_mut().late_anchors = vec![1_500];
        sim.advance(POLICY.interval_ticks);
        assert_eq!(time.poll(), Poll::Deferred);
        assert!((time.timestamp_us().unwrap() - sim.exact_us()).abs() <= 2);

        sim.advance(1_000_000);
        assert!(matches!(time.poll(), Poll::Trimmed { .. }));
        assert!(run(&time, &sim, 300) <= 2);
    }

    #[test]
    fn a_short_step_moves_the_output_by_the_applied_shift() {
        let sim = SimClock::new();
        let time = clock(&sim);
        run(&time, &sim, 10);

        // 100 ms is 25.6 wall clock ticks: the clock applies 25
        let before = time.timestamp_us().unwrap();
        time.step_us(100_000).unwrap();
        assert_eq!(time.timestamp_us().unwrap() - before, 97_656);
        time.step_us(-100_000).unwrap();
        assert!((time.timestamp_us().unwrap() - before).abs() <= 1);

        assert!(run(&time, &sim, 300) <= 2);
    }

    #[test]
    fn a_long_step_and_a_set_take_a_new_anchor() {
        let sim = SimClock::new();
        let time = clock(&sim);
        run(&time, &sim, 10);

        time.step_us(-3_000_000).unwrap();
        assert!((time.timestamp_us().unwrap() - sim.exact_us()).abs() <= 1);

        time.set_us(1_800_000_000_000_000).unwrap();
        let now = time.timestamp_us().unwrap();
        assert!((now - sim.exact_us()).abs() <= 1);
        assert!((0..4_000).contains(&(now - 1_800_000_000_000_000)));
    }

    #[test]
    fn without_an_anchor_the_wall_clock_answers() {
        let sim = SimClock::new();
        sim.0.borrow_mut().known = false;
        let time = clock(&sim);
        assert_eq!(time.timestamp_us(), Err(Error::TimeUnknown));
        assert_eq!(
            time.poll(),
            Poll::Unanchored(AnchorError::Time(Error::TimeUnknown))
        );

        // The clock is set, but it cannot give an anchor yet
        sim.0.borrow_mut().busy = true;
        time.set_us(1_800_000_000_000_000).unwrap();
        sim.advance(10_000);
        assert_eq!(time.poll(), Poll::Unanchored(AnchorError::Busy));
        assert_eq!(time.timestamp_us(), sim.timestamp_us());

        sim.0.borrow_mut().busy = false;
        let coarse = time.timestamp_us().unwrap();
        assert_eq!(time.poll(), Poll::Anchored);
        assert!(time.timestamp_us().unwrap() >= coarse);
        assert!(run(&time, &sim, 60) <= 2);
    }

    #[test]
    fn a_busy_wall_clock_defers_the_check() {
        let sim = SimClock::new();
        let time = clock(&sim);

        sim.0.borrow_mut().busy = true;
        sim.advance(POLICY.interval_ticks);
        assert_eq!(time.poll(), Poll::Deferred);
        assert!((time.timestamp_us().unwrap() - sim.exact_us()).abs() <= 2);

        sim.0.borrow_mut().busy = false;
        assert!(matches!(time.poll(), Poll::Trimmed { .. }));
    }

    #[test]
    fn a_missed_poll_does_not_overflow() {
        let sim = SimClock::new();
        let time = clock(&sim);

        // 10 years without a poll. The scale has a resolution of 0.23 ppb.
        sim.advance(10 * 365 * 86_400 * 1_000_000);
        assert!((time.timestamp_us().unwrap() - sim.exact_us()).abs() <= 100_000);
    }

    #[test]
    fn a_set_during_the_check_wins() {
        let sim = SimClock::new();
        let time = Rc::new(clock(&sim));
        sim.advance(POLICY.interval_ticks);

        let task_time = time.clone();
        sim.preempt_after_anchor(move || task_time.set_us(1_800_000_000_000_000).unwrap());
        assert_eq!(time.poll(), Poll::Deferred);
        assert!(error_us(&time, &sim).abs() <= 2);

        let worst = run(&time, &sim, 200);
        assert!(worst <= 2, "error {worst} us");
    }

    #[test]
    fn a_step_during_the_check_wins() {
        let sim = SimClock::new();
        let time = Rc::new(clock(&sim));
        sim.advance(POLICY.interval_ticks);

        let task_time = time.clone();
        sim.preempt_after_anchor(move || task_time.step_us(100_000).unwrap());
        assert_eq!(time.poll(), Poll::Deferred);
        assert!(error_us(&time, &sim).abs() <= 2);

        // The next poll runs the check again, and has nothing to correct
        let Poll::Trimmed { residual_us, .. } = time.poll() else {
            panic!("expected a trim");
        };
        assert!(residual_us.abs() <= 2, "residual {residual_us}");
    }

    #[test]
    fn a_calibration_during_the_check_wins() {
        let sim = SimClock::new();
        let time = Rc::new(clock(&sim));
        sim.advance(POLICY.interval_ticks);

        let task_time = time.clone();
        sim.preempt_after_anchor(move || {
            let correction = TotalDriftError {
                error_ppb: 250_000,
                uncertainty_ppb: 0,
            };
            task_time.calibrate(&correction).unwrap();
        });
        assert_eq!(time.poll(), Poll::Deferred);

        let worst = run(&time, &sim, 200);
        assert!(worst <= 2, "error {worst} us");
    }

    #[test]
    fn a_set_during_the_first_anchor_wins() {
        let sim = SimClock::new();
        sim.0.borrow_mut().known = false;
        let time = Rc::new(clock(&sim));
        sim.0.borrow_mut().known = true;

        let task_time = time.clone();
        sim.preempt_after_anchor(move || task_time.set_us(1_800_000_000_000_000).unwrap());
        assert_eq!(time.poll(), Poll::Deferred);
        assert!(error_us(&time, &sim).abs() <= 2);
    }

    #[test]
    fn a_reset_step_drops_the_old_anchor() {
        let sim = SimClock::new();
        let time = clock(&sim);

        sim.0.borrow_mut().busy = true;
        time.step_us(5_000_000).unwrap();
        let wall_tick_us = (TICK_US / WALL_TICKS_PER_SEC) as i64;
        assert!(error_us(&time, &sim).abs() <= wall_tick_us);

        sim.0.borrow_mut().busy = false;
        assert_eq!(time.poll(), Poll::Anchored);
        assert!(error_us(&time, &sim).abs() <= 2);
    }

    #[test]
    fn a_trim_never_takes_back_what_readers_saw() {
        let sim = SimClock::new();
        let time = Rc::new(clock(&sim));
        sim.0.borrow_mut().wall -= 900_i128 << 32;
        sim.advance(POLICY.interval_ticks);

        // The poll task is preempted for 1 s between its anchor and its write
        let seen = Rc::new(RefCell::new(0));
        let (task_time, task_sim, task_seen) = (time.clone(), sim.clone(), seen.clone());
        sim.preempt_after_anchor(move || {
            task_sim.advance(1_000_000);
            *task_seen.borrow_mut() = task_time.timestamp_us().unwrap();
        });
        let Poll::Trimmed { trim_ppb, .. } = time.poll() else {
            panic!("expected a trim");
        };
        assert!(trim_ppb < -10_000, "trim {trim_ppb}");
        assert!(time.timestamp_us().unwrap() >= *seen.borrow());
    }
}
