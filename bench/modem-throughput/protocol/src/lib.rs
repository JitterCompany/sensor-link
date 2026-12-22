//! What the throughput bench firmware says to the modem and to the test server.
//!
//! Everything works on any `embedded-io-async` stream, so the same code runs over
//! PPP, over the modem's transparent TCP mode, and on a PC against the test server.
//!
//! The clients call `flush` when they are about to wait for an answer. A stream
//! should then send what it holds, but not wait for the TCP acknowledgement.
#![cfg_attr(not(test), no_std)]
#![expect(
    clippy::result_large_err,
    reason = "an error holds the line of the modem, and there is no allocator to box it"
)]

pub mod at;
pub mod http;
pub mod mqtt;
pub mod native;
pub mod pattern;
pub mod raw;
mod stream;
pub mod summary;

pub use stream::Error;
