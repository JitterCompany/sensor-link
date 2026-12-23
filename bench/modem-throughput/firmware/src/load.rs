//! How busy the CPU is.

use core::sync::atomic::{AtomicU32, Ordering};

use embassy_executor::raw::Executor;
use embassy_time::Instant;

static IDLE_MICROS: AtomicU32 = AtomicU32::new(0);

/// Time asleep since boot, which wraps after 71 minutes. Interrupt handlers count
/// as sleep.
pub fn idle_micros() -> u32 {
    IDLE_MICROS.load(Ordering::Relaxed)
}

/// Like the thread executor of embassy, with a clock around the sleep
pub fn run(executor: &'static Executor) -> ! {
    loop {
        // SAFETY: the only call, from thread mode.
        unsafe { executor.poll() };
        let start = Instant::now();
        cortex_m::asm::wfe();
        IDLE_MICROS.fetch_add(start.elapsed().as_micros() as u32, Ordering::Relaxed);
    }
}
