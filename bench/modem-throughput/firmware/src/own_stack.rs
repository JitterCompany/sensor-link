//! The runs over the modem's own TCP/IP stack, without PPP.
//!
//! The `tcp-*` runs use a transparent connection: the UART carries the bytes of one
//! socket, so the clients are those of the runs over PPP. The `at-*` runs use the HTTP
//! and MQTT clients inside the modem.

use core::fmt::Write as _;

use embassy_time::{Instant, Timer, with_timeout};
use heapless::String;
use log::warn;
use modem_throughput_protocol::native;
use static_cell::ConstStaticCell;

use crate::{
    config,
    modem::{Modem, ModemError},
    suite::{
        CONNECT_TIMEOUT, Counters, KB, Measured, PACKET_LEN, RUN_LIMIT, RunError, TOPIC, Workload,
        qos1, report, run_id, selected, work,
    },
};

enum Kind {
    Transparent { workload: Workload, tls: bool },
    HttpPosts { len: usize },
    Mqtt { len: usize, window: u16 },
}

const fn plain(workload: Workload) -> Kind {
    Kind::Transparent {
        workload,
        tls: false,
    }
}

const fn tls(workload: Workload) -> Kind {
    Kind::Transparent {
        workload,
        tls: true,
    }
}

const RUNS: &[(&str, Kind)] = &[
    ("tcp-raw", plain(Workload::RawUpload)),
    ("tcp-raw-tls", tls(Workload::RawUpload)),
    ("tcp-http-stream", plain(Workload::HttpStream)),
    ("tcp-https-stream", tls(Workload::HttpStream)),
    ("tcp-mqtt1-4k-w16", plain(qos1(4 * KB, 16))),
    ("tcp-mqtts1-4k-w16", tls(qos1(4 * KB, 16))),
    ("at-http-10k", Kind::HttpPosts { len: 10 * KB }),
    ("at-http-100k", Kind::HttpPosts { len: 100 * KB }),
    ("at-mqtt1-1k-w1", Kind::Mqtt { len: KB, window: 1 }),
    ("at-mqtt1-1k-w5", Kind::Mqtt { len: KB, window: 5 }),
    (
        "at-mqtt1-4k-w5",
        Kind::Mqtt {
            len: 4 * KB,
            window: 5,
        },
    ),
];

pub async fn run_all(
    modem: &mut Modem,
    server: &str,
    baudrate: u32,
    session: u32,
) -> Result<(), ModemError> {
    static PACKET: ConstStaticCell<[u8; PACKET_LEN]> = ConstStaticCell::new([0; PACKET_LEN]);
    let packet = PACKET.take();
    if !RUNS.iter().any(|(name, _)| selected(name)) {
        return Ok(());
    }
    modem.start_stack().await?;
    for round in 1..=config::ROUNDS {
        for (name, kind) in RUNS.iter().filter(|(name, _)| selected(name)) {
            let id = run_id(session, round, name);
            let before = Counters::now();
            let result = match kind {
                Kind::Transparent { workload, tls } => {
                    transparent(modem, server, *workload, *tls, &id, packet).await
                }
                Kind::HttpPosts { len } => limited(http_posts(modem, server, &id, *len)).await,
                Kind::Mqtt { len, window } => {
                    let result = limited(mqtt(modem, server, &id, *len, *window)).await;
                    if result.is_err() {
                        // The next run needs the connection number.
                        let _ = modem.command("AT+QMTCLOSE=0").await;
                    }
                    result
                }
            };
            report(name, round, result, &before, baudrate);
            Timer::after_secs(1).await;
        }
    }
    Ok(())
}

async fn limited(
    run: impl Future<Output = Result<Measured, RunError>>,
) -> Result<Measured, RunError> {
    with_timeout(RUN_LIMIT, run)
        .await
        .unwrap_or(Err(RunError::Timeout))
}

async fn transparent(
    modem: &mut Modem,
    server: &str,
    workload: Workload,
    tls: bool,
    id: &str,
    packet: &mut [u8],
) -> Result<Measured, RunError> {
    let (plain_port, tls_port) = workload.ports();
    let port = if tls { tls_port } else { plain_port };
    let opened = modem.open_socket(server, port, tls).await;
    let result = match opened {
        Ok(uart) => limited(work(uart, workload, id, packet)).await,
        Err(error) => Err(RunError::protocol(error)),
    };
    if let Err(error) = modem.close_socket(tls).await {
        warn!("close: {error:?}");
    }
    result
}

async fn http_posts(
    modem: &mut Modem,
    server: &str,
    id: &str,
    len: usize,
) -> Result<Measured, RunError> {
    let (port, _) = config::HTTP_PORTS;
    let mut url = String::<192>::new();
    write!(url, "http://{server}:{port}/upload/{id}").map_err(RunError::protocol)?;
    let at = modem.at();
    native::set_url(at, &url)
        .await
        .map_err(RunError::protocol)?;
    let start = Instant::now();
    let mut bytes = 0;
    while start.elapsed() < config::RUN_TIME {
        let status = native::post(at, len).await.map_err(RunError::protocol)?;
        if status != 200 {
            return Err(RunError::protocol(status));
        }
        bytes += len as u64;
    }
    Ok(Measured {
        bytes,
        time: start.elapsed(),
        server: None,
    })
}

async fn mqtt(
    modem: &mut Modem,
    server: &str,
    id: &str,
    len: usize,
    window: u16,
) -> Result<Measured, RunError> {
    let (port, _) = config::MQTT_PORTS;
    let at = modem.at();
    with_timeout(CONNECT_TIMEOUT, native::mqtt_connect(at, server, port, id))
        .await
        .map_err(|_| RunError::Timeout)?
        .map_err(RunError::protocol)?;
    let start = Instant::now();
    let more = || start.elapsed() < config::RUN_TIME;
    let published = native::mqtt_publish(at, TOPIC, len, window, more)
        .await
        .map_err(RunError::protocol)?;
    let time = start.elapsed();
    native::mqtt_disconnect(at)
        .await
        .map_err(RunError::protocol)?;
    Ok(Measured {
        bytes: published.payload_bytes,
        time,
        server: None,
    })
}
