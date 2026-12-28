//! RTS that the module always sees deasserted, also with flow control off in the host.
#![cfg(feature = "test-mono")]

#[path = "support/dead_rts.rs"]
mod dead_rts;

use dead_rts::{ends_without_flow_control, Rts};

#[tokio::test(start_paused = true)]
async fn broken_rts_ends_without_flow_control() {
    ends_without_flow_control(Rts::Broken).await;
}
