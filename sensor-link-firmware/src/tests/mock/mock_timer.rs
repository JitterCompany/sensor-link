use crate::drivers::time::{AdjustableTimestampSource, Error, TimestampSource};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct State {
    micros: i64,
    error: Option<Error>,
}

#[derive(Clone)]
pub struct MockTimer {
    state: Arc<Mutex<State>>,
}

impl Default for MockTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl MockTimer {
    pub fn new() -> Self {
        let state: Arc<Mutex<State>> = Arc::new(Mutex::new(State {
            // Dummy date: 15 march 2023 17:27:14.567890
            micros: 1_678_901_234_567_890,
            error: None,
        }));
        MockTimer { state }
    }

    /// Set a specified error
    ///
    /// The MockTimer will keep returning this error untill unset via clear_error()
    #[allow(unused)]
    pub fn set_error(&mut self, error: Error) {
        self.state.lock().unwrap().error = Some(error);
    }

    /// Clear error (if any was set)
    ///
    /// The MockTimer is forced to keep returning Ok() untill an error is set via set_error()
    #[allow(unused)]
    pub fn clear_error(&mut self) {
        self.state.lock().unwrap().error = None;
    }

    /// Reset the clock time to a specific timestamp_micros
    ///
    /// Note: this does not clear any errors. Use `clear_error()` for that.
    #[allow(unused)]
    pub fn set_time_micros(&mut self, micros: i64) {
        self.state.lock().unwrap().micros = micros;
    }

    /// Increment the clock time by a given amount of time
    pub fn inc_time_micros(&mut self, dt_us: i64) {
        let mut state = self.state.lock().unwrap();
        state.micros = state.micros.wrapping_add(dt_us);
    }
}

impl TimestampSource for MockTimer {
    fn timestamp_us(&self) -> Result<i64, Error> {
        let state = self.state.lock().unwrap();
        if let Some(err) = state.error {
            Err(err)
        } else {
            Ok(state.micros)
        }
    }
}

impl AdjustableTimestampSource for MockTimer {
    fn step_us(&self, delta_us: i64) -> Result<(), Error> {
        self.timestamp_us()?;
        let mut state = self.state.lock().unwrap();
        state.micros = state.micros.wrapping_add(delta_us);
        Ok(())
    }

    fn set_us(&self, time_us: i64) -> Result<(), Error> {
        self.state.lock().unwrap().micros = time_us;
        self.timestamp_us().map(|_| ())
    }
}
