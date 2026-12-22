//! The runs over PPP, and what all runs share: the workloads and the report.

use core::{fmt::Write as _, net::Ipv4Addr, sync::atomic::Ordering};

use embassy_net::{
    IpAddress, Stack,
    dns::DnsQueryType,
    tcp::{ConnectError, TcpSocket},
};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{ErrorType, Read, Write};
use embedded_tls::{
    Aes128GcmSha256, CryptoRngCore, TLS_RECORD_OVERHEAD, TlsConfig, TlsConnection, TlsContext,
    TlsError, UnsecureProvider,
};
use heapless::String;
use log::{info, warn};
use modem_throughput_protocol::{
    http::HttpClient,
    mqtt::{self, PACKET_OVERHEAD, Publishes, QoS},
    raw,
    summary::Summary,
};
use static_cell::ConstStaticCell;

use crate::{
    board::{RX_BYTES, RX_ERRORS, TX_BYTES},
    config, load,
    modem::BITS_PER_BYTE,
};

pub const KB: usize = 1024;
const TCP_BUFFER_LEN: usize = 64 * KB;
/// Room for the largest record a server may send
const RECORD_RX_LEN: usize = 16 * KB + 256;
/// embedded-tls fills this up to the overhead. More than 16 KB in one record is an
/// error for the server.
const RECORD_TX_LEN: usize = 16 * KB + TLS_RECORD_OVERHEAD;
pub const TOPIC: &str = "bench/throughput";
pub const PACKET_LEN: usize = 16 * KB + TOPIC.len() + PACKET_OVERHEAD;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The run time, and time for data that is still on its way
pub const RUN_LIMIT: Duration =
    Duration::from_ticks(config::RUN_TIME.as_ticks() + Duration::from_secs(30).as_ticks());
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy)]
pub enum Workload {
    RawUpload,
    RawDownload { bytes: u32 },
    HttpStream,
    HttpPosts { len: usize },
    HttpGet { bytes: u32 },
    Mqtt { qos: QoS, len: usize, window: u16 },
}

struct Run {
    name: &'static str,
    workload: Workload,
    tls: bool,
    /// TCP send buffer
    tx_buffer: usize,
}

const fn run(name: &'static str, workload: Workload) -> Run {
    Run {
        name,
        workload,
        tls: false,
        tx_buffer: TCP_BUFFER_LEN,
    }
}

const fn tls(name: &'static str, workload: Workload) -> Run {
    Run {
        tls: true,
        ..run(name, workload)
    }
}

const fn raw(name: &'static str, tx_buffer: usize) -> Run {
    Run {
        tx_buffer,
        ..run(name, Workload::RawUpload)
    }
}

pub const fn qos0(len: usize) -> Workload {
    Workload::Mqtt {
        qos: QoS::AtMostOnce,
        len,
        window: 1,
    }
}

pub const fn qos1(len: usize, window: u16) -> Workload {
    Workload::Mqtt {
        qos: QoS::AtLeastOnce,
        len,
        window,
    }
}

impl Workload {
    /// The ports of the test server for this: plain, TLS
    pub fn ports(self) -> (u16, u16) {
        match self {
            Self::RawUpload | Self::RawDownload { .. } => config::RAW_PORTS,
            Self::HttpStream | Self::HttpPosts { .. } | Self::HttpGet { .. } => config::HTTP_PORTS,
            Self::Mqtt { .. } => config::MQTT_PORTS,
        }
    }
}

const DOWNLOAD_BYTES: u32 = 2_000_000;

const RUNS: &[Run] = &[
    raw("raw-4k", 4 * KB),
    raw("raw-8k", 8 * KB),
    raw("raw-16k", 16 * KB),
    raw("raw-32k", 32 * KB),
    raw("raw-64k", 64 * KB),
    run(
        "raw-down",
        Workload::RawDownload {
            bytes: DOWNLOAD_BYTES,
        },
    ),
    tls("raw-tls", Workload::RawUpload),
    run("http-stream", Workload::HttpStream),
    run("http-1k", Workload::HttpPosts { len: KB }),
    run("http-10k", Workload::HttpPosts { len: 10 * KB }),
    run("http-100k", Workload::HttpPosts { len: 100 * KB }),
    run(
        "http-down",
        Workload::HttpGet {
            bytes: DOWNLOAD_BYTES,
        },
    ),
    tls("https-stream", Workload::HttpStream),
    tls("https-1k", Workload::HttpPosts { len: KB }),
    tls("https-10k", Workload::HttpPosts { len: 10 * KB }),
    tls("https-100k", Workload::HttpPosts { len: 100 * KB }),
    run("mqtt0-256", qos0(256)),
    run("mqtt0-1k", qos0(KB)),
    run("mqtt0-4k", qos0(4 * KB)),
    run("mqtt0-16k", qos0(16 * KB)),
    run("mqtt1-1k-w1", qos1(KB, 1)),
    run("mqtt1-1k-w4", qos1(KB, 4)),
    run("mqtt1-1k-w16", qos1(KB, 16)),
    run("mqtt1-1k-w64", qos1(KB, 64)),
    run("mqtt1-256-w64", qos1(256, 64)),
    run("mqtt1-4k-w16", qos1(4 * KB, 16)),
    run("mqtt1-16k-w4", qos1(16 * KB, 4)),
    tls("mqtts0-4k", qos0(4 * KB)),
    tls("mqtts1-1k-w16", qos1(KB, 16)),
    tls("mqtts1-4k-w16", qos1(4 * KB, 16)),
];

struct Buffers {
    tcp_rx: [u8; TCP_BUFFER_LEN],
    tcp_tx: [u8; TCP_BUFFER_LEN],
    record_rx: [u8; RECORD_RX_LEN],
    record_tx: [u8; RECORD_TX_LEN],
    packet: [u8; PACKET_LEN],
}

static BUFFERS: ConstStaticCell<Buffers> = ConstStaticCell::new(Buffers {
    tcp_rx: [0; TCP_BUFFER_LEN],
    tcp_tx: [0; TCP_BUFFER_LEN],
    record_rx: [0; RECORD_RX_LEN],
    record_tx: [0; RECORD_TX_LEN],
    packet: [0; PACKET_LEN],
});

#[derive(Debug)]
#[expect(dead_code, reason = "the fields are for the log")]
pub enum RunError {
    Connect(ConnectError),
    Tls(TlsError),
    /// The protocol error as text: its type depends on the stream
    Protocol(String<64>),
    Timeout,
}

impl RunError {
    pub fn protocol(error: impl core::fmt::Debug) -> Self {
        let mut text = String::new();
        // Cut off when it is too long
        let _ = write!(text, "{error:?}");
        Self::Protocol(text)
    }
}

/// What the device measured in one run
pub struct Measured {
    /// Payload that the server confirmed
    pub bytes: u64,
    pub time: Duration,
    /// What the server counted, if its answer said so
    pub server: Option<Summary>,
}

/// Names one run on the server. `session` must differ between boots.
pub fn run_id(session: u32, round: u64, name: &str) -> String<48> {
    let mut id = String::new();
    // Cut off when it is too long
    let _ = write!(id, "{session:08x}-{round}-{name}");
    id
}

pub fn selected(name: &str) -> bool {
    config::ONLY
        .split(',')
        .any(|prefix| name.starts_with(prefix))
}

pub async fn run_all(
    stack: Stack<'static>,
    server: &str,
    baudrate: u32,
    session: u32,
    mut rng: impl CryptoRngCore,
) {
    if !RUNS.iter().any(|run| selected(run.name)) {
        return;
    }
    let Some(address) = resolve(stack, server).await else {
        warn!("no address for the server");
        return;
    };
    let buffers = BUFFERS.take();
    for round in 1..=config::ROUNDS {
        for run in RUNS.iter().filter(|run| selected(run.name)) {
            let id = run_id(session, round, run.name);
            let before = Counters::now();
            let result = run_one(stack, address, run, &id, buffers, &mut rng).await;
            report(run.name, round, result, &before, baudrate);
            // The link empties, so the next run starts clean.
            Timer::after_secs(1).await;
        }
    }
}

async fn resolve(stack: Stack<'static>, server: &str) -> Option<Ipv4Addr> {
    if let Ok(address) = server.parse() {
        return Some(address);
    }
    let addresses = stack.dns_query(server, DnsQueryType::A).await.ok()?;
    let IpAddress::Ipv4(address) = *addresses.first()?;
    Some(address)
}

/// A TCP socket whose `flush` does not wait for the acknowledgement. The one of
/// embassy-net does, which costs a round trip per message.
struct Stream<'s>(TcpSocket<'s>);

impl ErrorType for Stream<'_> {
    type Error = embassy_net::tcp::Error;
}

impl Read for Stream<'_> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.0.read(buf).await
    }
}

impl Write for Stream<'_> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.0.write(buf).await
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

async fn run_one(
    stack: Stack<'static>,
    address: Ipv4Addr,
    run: &Run,
    id: &str,
    buffers: &mut Buffers,
    rng: &mut impl CryptoRngCore,
) -> Result<Measured, RunError> {
    let (plain_port, tls_port) = run.workload.ports();
    let port = if run.tls { tls_port } else { plain_port };

    let mut socket = TcpSocket::new(
        stack,
        &mut buffers.tcp_rx,
        &mut buffers.tcp_tx[..run.tx_buffer],
    );
    // Nagle holds a short write back until everything before it is acknowledged.
    socket.set_nagle_enabled(false);
    socket.set_timeout(Some(CONNECT_TIMEOUT));
    socket
        .connect((address, port))
        .await
        .map_err(RunError::Connect)?;
    let mut stream = Stream(socket);

    let (result, mut socket) = if run.tls {
        let mut tls = TlsConnection::<_, Aes128GcmSha256>::new(
            stream,
            &mut buffers.record_rx,
            &mut buffers.record_tx,
        );
        // Without a check of the certificate: only the speed matters.
        let config = TlsConfig::new().with_server_name("modem-throughput");
        let provider = UnsecureProvider::new::<Aes128GcmSha256>(&mut *rng);
        with_timeout(
            CONNECT_TIMEOUT,
            tls.open(TlsContext::new(&config, provider)),
        )
        .await
        .map_err(|_| RunError::Timeout)?
        .map_err(RunError::Tls)?;
        let result = with_timeout(
            RUN_LIMIT,
            work(&mut tls, run.workload, id, &mut buffers.packet),
        )
        .await;
        let (Ok(stream) | Err((stream, _))) = tls.close().await;
        (result, stream.0)
    } else {
        let result = with_timeout(
            RUN_LIMIT,
            work(&mut stream, run.workload, id, &mut buffers.packet),
        )
        .await;
        (result, stream.0)
    };
    socket.close();
    let _ = with_timeout(CLOSE_TIMEOUT, socket.flush()).await;
    result.unwrap_or(Err(RunError::Timeout))
}

pub async fn work<IO: Read + Write>(
    io: &mut IO,
    workload: Workload,
    id: &str,
    packet: &mut [u8],
) -> Result<Measured, RunError> {
    if let Workload::Mqtt { .. } = workload {
        mqtt::connect(io, id).await.map_err(RunError::protocol)?;
    }
    let start = Instant::now();
    let more = || start.elapsed() < config::RUN_TIME;
    let (bytes, server) = match workload {
        Workload::RawUpload => {
            let summary = raw::upload(io, id, more)
                .await
                .map_err(RunError::protocol)?;
            (summary.bytes, Some(summary))
        }
        Workload::RawDownload { bytes } => {
            raw::download(io, bytes).await.map_err(RunError::protocol)?;
            (bytes.into(), None)
        }
        Workload::HttpStream => {
            let mut http = HttpClient::new(&mut *io, "modem-throughput");
            let summary = http
                .post_stream(id, more)
                .await
                .map_err(RunError::protocol)?;
            (summary.bytes, Some(summary))
        }
        Workload::HttpPosts { len } => {
            let mut http = HttpClient::new(&mut *io, "modem-throughput");
            let mut total = Summary::default();
            while more() {
                let summary = http.post(id, len).await.map_err(RunError::protocol)?;
                total.bytes += summary.bytes;
                total.bad += summary.bad;
                total.micros += summary.micros;
            }
            (total.bytes, Some(total))
        }
        Workload::HttpGet { bytes } => {
            let mut http = HttpClient::new(&mut *io, "modem-throughput");
            http.get(bytes).await.map_err(RunError::protocol)?;
            (bytes.into(), None)
        }
        Workload::Mqtt { qos, len, window } => {
            let publishes = Publishes {
                topic: TOPIC,
                qos,
                payload_len: len,
                window,
            };
            let published = mqtt::publish(io, publishes, packet, more)
                .await
                .map_err(RunError::protocol)?;
            (published.payload_bytes, None)
        }
    };
    let time = start.elapsed();
    if let Workload::Mqtt { .. } = workload {
        mqtt::disconnect(io).await.map_err(RunError::protocol)?;
    }
    Ok(Measured {
        bytes,
        time,
        server,
    })
}

pub struct Counters {
    at: Instant,
    tx_bytes: u32,
    rx_bytes: u32,
    rx_errors: u32,
    idle_micros: u32,
}

impl Counters {
    pub fn now() -> Self {
        Self {
            at: Instant::now(),
            tx_bytes: TX_BYTES.load(Ordering::Relaxed),
            rx_bytes: RX_BYTES.load(Ordering::Relaxed),
            rx_errors: RX_ERRORS.load(Ordering::Relaxed),
            idle_micros: load::idle_micros(),
        }
    }

    fn since(&self) -> Use {
        let now = Self::now();
        let micros = (now.at - self.at).as_micros() as f32;
        Use {
            tx_bytes: now.tx_bytes.wrapping_sub(self.tx_bytes),
            rx_bytes: now.rx_bytes.wrapping_sub(self.rx_bytes),
            rx_errors: now.rx_errors.wrapping_sub(self.rx_errors),
            cpu_percent: 100.0
                - 100.0 * now.idle_micros.wrapping_sub(self.idle_micros) as f32 / micros,
        }
    }
}

/// UART and CPU use in one run, its connection setup included
struct Use {
    tx_bytes: u32,
    rx_bytes: u32,
    rx_errors: u32,
    cpu_percent: f32,
}

/// One line per run, for `scripts/report.py`
pub fn report(
    name: &str,
    round: u64,
    result: Result<Measured, RunError>,
    before: &Counters,
    baudrate: u32,
) {
    let Use {
        tx_bytes,
        rx_bytes,
        rx_errors,
        cpu_percent,
    } = before.since();
    match result {
        Ok(Measured {
            bytes,
            time,
            server,
        }) => {
            let seconds = time.as_micros() as f32 / 1e6;
            let line_bytes = seconds * baudrate as f32 / BITS_PER_BYTE as f32;
            let busiest = tx_bytes.max(rx_bytes);
            let bad = server.map_or(0, |server| server.bad);
            info!(
                "RUN name={name} round={round} bytes={bytes} secs={seconds:.2} kBps={:.2} \
                 line={:.1} cpu={cpu_percent:.1} bad={bad} uart_tx={tx_bytes} uart_rx={rx_bytes} \
                 rx_errors={rx_errors}",
                bytes as f32 / seconds / 1000.0,
                100.0 * busiest as f32 / line_bytes,
            );
        }
        Err(error) => warn!(
            "RUN name={name} round={round} error={error:?} uart_tx={tx_bytes} uart_rx={rx_bytes} \
             rx_errors={rx_errors}"
        ),
    }
}
