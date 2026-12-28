//! RTS that the module sees deasserted while the host has flow control on.
#![cfg(feature = "test-mono")]

#[path = "support/dead_rts.rs"]
mod dead_rts;

use dead_rts::{ends_without_flow_control, Rts};

#[tokio::test(start_paused = true)]
async fn dead_rts_ends_without_flow_control() {
    ends_without_flow_control(Rts::DeadWhenOn).await;
}
