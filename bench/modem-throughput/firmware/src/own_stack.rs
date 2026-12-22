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
    HttpPosts { len: usize, tls: bool },
    Mqtt { len: usize, window: u16, tls: bool },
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

const fn at_http(len: usize, tls: bool) -> Kind {
    Kind::HttpPosts { len, tls }
}

const fn at_mqtt(len: usize, window: u16, tls: bool) -> Kind {
    Kind::Mqtt { len, window, tls }
}

const RUNS: &[(&str, Kind)] = &[
    ("tcp-raw", plain(Workload::RawUpload)),
    ("tcp-raw-tls", tls(Workload::RawUpload)),
    ("tcp-http-stream", plain(Workload::HttpStream)),
    ("tcp-https-stream", tls(Workload::HttpStream)),
    ("tcp-mqtt1-4k-w16", plain(qos1(4 * KB, 16))),
    ("tcp-mqtts1-4k-w16", tls(qos1(4 * KB, 16))),
    ("at-http-10k", at_http(10 * KB, false)),
    ("at-http-100k", at_http(100 * KB, false)),
    ("at-https-100k", at_http(100 * KB, true)),
    ("at-mqtt1-1k-w1", at_mqtt(KB, 1, false)),
    ("at-mqtt1-1k-w5", at_mqtt(KB, 5, false)),
    ("at-mqtt1-4k-w1", at_mqtt(4 * KB, 1, false)),
    ("at-mqtt1-4k-w5", at_mqtt(4 * KB, 5, false)),
    ("at-mqtts1-1k-w1", at_mqtt(KB, 1, true)),
    ("at-mqtts1-1k-w5", at_mqtt(KB, 5, true)),
    ("at-mqtts1-1500-w1", at_mqtt(1500, 1, true)),
    ("at-mqtts1-2k-w1", at_mqtt(2 * KB, 1, true)),
    ("at-mqtts1-4k-w1", at_mqtt(4 * KB, 1, true)),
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
                Kind::HttpPosts { len, tls } => {
                    limited(http_posts(modem, server, &id, *len, *tls)).await
                }
                Kind::Mqtt { len, window, tls } => {
                    let result = limited(mqtt(modem, server, &id, *len, *window, *tls)).await;
                    if result.is_err() {
                        modem.fill_message(*len).await;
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
    modem.stop_stack().await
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
    tls: bool,
) -> Result<Measured, RunError> {
    let (plain_port, tls_port) = config::HTTP_PORTS;
    let (scheme, port) = if tls {
        ("https", tls_port)
    } else {
        ("http", plain_port)
    };
    let mut url = String::<192>::new();
    write!(url, "{scheme}://{server}:{port}/upload/{id}").map_err(RunError::protocol)?;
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
    tls: bool,
) -> Result<Measured, RunError> {
    let (plain_port, tls_port) = config::MQTT_PORTS;
    let port = if tls { tls_port } else { plain_port };
    let at = modem.at();
    let connected = native::mqtt_connect(at, server, port, tls, id);
    with_timeout(CONNECT_TIMEOUT, connected)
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
