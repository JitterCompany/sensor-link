//! embassy-time driver on top of [`crate::monotonic_time`].
//!
//! embassy-net and embassy-net-ppp take the time and their timers from
//! embassy-time. A firmware host runs RTIC, not an embassy executor, so the
//! backend task wakes the timers itself, see [`run`]. Std hosts use the driver
//! of embassy-time's `std` feature instead.

use core::{cell::RefCell, task::Waker};

use embassy_sync::{
    blocking_mutex::{raw::CriticalSectionRawMutex, Mutex},
    signal::Signal,
};
use embassy_time_driver::Driver;
use embassy_time_queue_utils::Queue;

use crate::{
    monotonic_time::{delay_us, now},
    utils::select::select2,
};

struct MonotonicDriver {
    queue: Mutex<CriticalSectionRawMutex, RefCell<Queue>>,
    /// The earliest deadline changed, so [`run`] must look at the queue again.
    rescheduled: Signal<CriticalSectionRawMutex, ()>,
}

impl Driver for MonotonicDriver {
    /// Ticks are microseconds (`tick-hz-1_000_000`).
    fn now(&self) -> u64 {
        now().micros_since_init()
    }

    fn schedule_wake(&self, at: u64, waker: &Waker) {
        let changed = self
            .queue
            .lock(|queue| queue.borrow_mut().schedule_wake(at, waker));
        if changed {
            self.rescheduled.signal(());
        }
    }
}

embassy_time_driver::time_driver_impl!(static DRIVER: MonotonicDriver = MonotonicDriver {
    queue: Mutex::new(RefCell::new(Queue::new())),
    rescheduled: Signal::new(),
});

/// Wakes embassy-time timers when they are due. Never completes.
pub(crate) async fn run() -> ! {
    loop {
        let now = DRIVER.now();
        let next = DRIVER
            .queue
            .lock(|queue| queue.borrow_mut().next_expiration(now));
        if next == u64::MAX {
            DRIVER.rescheduled.wait().await;
        } else {
            select2(
                delay_us(next.saturating_sub(now)),
                DRIVER.rescheduled.wait(),
            )
            .await;
        }
    }
}
