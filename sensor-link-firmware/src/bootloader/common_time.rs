use crate::{
    drivers::time::{self, AdjustableTimestampSource, TimestampSource},
    monotonic_time,
};

// 1us timestamp wrapper around RTIC Mono
pub struct FastClock {
    t_0: monotonic_time::MonotonicInstant,
}
impl TimestampSource for FastClock {
    fn timestamp_us(&self) -> Result<i64, time::Error> {
        Ok(monotonic_time::now().micros_since(&self.t_0) as i64)
    }
}
impl Default for FastClock {
    fn default() -> Self {
        Self::new()
    }
}

impl FastClock {
    pub fn new() -> Self {
        FastClock {
            t_0: monotonic_time::now(),
        }
    }
}

impl AdjustableTimestampSource for FastClock {
    /// Dummy implementation
    fn step_us(&self, _delta_us: i64) -> Result<(), time::Error> {
        Ok(())
    }

    /// Dummy implementation
    fn set_us(&self, _time_us: i64) -> Result<(), time::Error> {
        Ok(())
    }
}
