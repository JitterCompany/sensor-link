//! The server side of the modem throughput bench.
//!
//! It counts and checks what arrives, on three protocols: raw TCP, HTTP and MQTT.
//! The protocols are described in `modem_throughput_protocol`.

mod http;
mod mqtt;
mod raw;
mod tls;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use modem_throughput_protocol::summary::Summary;
use tokio::io::{AsyncRead, AsyncWrite};

pub use tls::tls_acceptor;

/// The server is public, so what a stranger can make it remember has a limit.
const MAX_RUNS: usize = 10_000;

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Raw,
    Http,
    Mqtt,
}

/// The totals per run, shared by all connections
#[derive(Default)]
pub struct Server {
    runs: Mutex<HashMap<String, Summary>>,
}

impl Server {
    /// Serves one connection until it closes.
    pub async fn serve(self: Arc<Self>, protocol: Protocol, io: impl Stream) -> anyhow::Result<()> {
        match protocol {
            Protocol::Raw => raw::serve(&self, io).await,
            Protocol::Http => http::serve(self, io).await,
            Protocol::Mqtt => mqtt::serve(&self, io).await,
        }
    }

    pub fn summary(&self, run: &str) -> Summary {
        let runs = self.runs.lock().unwrap();
        runs.get(run).copied().unwrap_or_default()
    }

    /// Adds a part of a run, such as one HTTP request. Times add up too.
    fn add(&self, run: &str, part: Summary) {
        let mut runs = self.runs.lock().unwrap();
        if runs.len() >= MAX_RUNS {
            runs.clear();
        }
        let total = runs.entry(run.to_owned()).or_default();
        total.bytes += part.bytes;
        total.bad += part.bad;
        total.micros += part.micros;
    }
}

/// Counts what arrives and times it from the first byte to the last.
#[derive(Default)]
struct Meter {
    bytes: u64,
    bad: u32,
    first: Option<Instant>,
    last: Option<Instant>,
}

impl Meter {
    fn count(&mut self, bytes: usize, good: bool) {
        let now = Instant::now();
        self.first.get_or_insert(now);
        self.last = Some(now);
        self.bytes += bytes as u64;
        self.bad += u32::from(!good);
    }

    fn summary(&self) -> Summary {
        let time = self.first.zip(self.last).map(|(first, last)| last - first);
        Summary {
            bytes: self.bytes,
            bad: self.bad,
            micros: time.map_or(0, |time| time.as_micros() as u64),
        }
    }
}
