//! The firmware's clients against the real server, over a local TCP connection.

use std::{sync::Arc, time::Duration};

use embedded_io_adapters::tokio_1::FromTokio;
use embedded_tls::{
    Aes128GcmSha256, TLS_RECORD_OVERHEAD, TlsConfig, TlsConnection, TlsContext, UnsecureProvider,
};
use modem_throughput_protocol::{
    Error,
    http::HttpClient,
    mqtt::{self, PACKET_OVERHEAD, Publishes, QoS},
    pattern::BLOCK_LEN,
    raw,
};
use modem_throughput_server::{Protocol, Server, tls_acceptor};
use tokio::{
    net::{TcpListener, TcpStream},
    time::sleep,
};

type Client = FromTokio<TcpStream>;

async fn connect(server: &Arc<Server>, protocol: Protocol) -> Client {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = server.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        server.serve(protocol, stream).await.unwrap();
    });
    FromTokio::new(TcpStream::connect(address).await.unwrap())
}

/// True for the first `n` calls
fn times(n: u32) -> impl FnMut() -> bool {
    let mut left = n;
    move || {
        let more = left > 0;
        left = left.saturating_sub(1);
        more
    }
}

#[tokio::test]
async fn raw_upload_download_and_totals() {
    let server = Arc::new(Server::default());
    let mut io = connect(&server, Protocol::Raw).await;

    let summary = raw::upload(&mut io, "a", times(99)).await.unwrap();
    assert_eq!((summary.bytes, summary.bad), (100 * BLOCK_LEN as u64, 0));
    raw::upload(&mut io, "a", times(0)).await.unwrap();
    raw::download(&mut io, 100_001).await.unwrap();
    let total = raw::stat(&mut io, "a").await.unwrap();
    assert_eq!((total.bytes, total.bad), (101 * BLOCK_LEN as u64, 0));
}

#[tokio::test]
async fn http_requests_on_one_connection() {
    let server = Arc::new(Server::default());
    let io = connect(&server, Protocol::Http).await;
    let mut client = HttpClient::new(io, "localhost");

    let stream = client.post_stream("b", times(50)).await.unwrap();
    assert_eq!((stream.bytes, stream.bad), (50 * BLOCK_LEN as u64, 0));
    for len in [1, 1000, BLOCK_LEN, 100_000] {
        let post = client.post("b", len).await.unwrap();
        assert_eq!((post.bytes, post.bad), (len as u64, 0));
    }
    client.get(70_000).await.unwrap();
    assert_eq!(
        server.summary("b").bytes,
        50 * 4096 + 1 + 1000 + 4096 + 100_000
    );
}

#[tokio::test]
async fn http_error_status() {
    let server = Arc::new(Server::default());
    let io = connect(&server, Protocol::Http).await;
    let mut client = HttpClient::new(io, "localhost");
    // A run name with a space makes the request line invalid.
    let error = client.post("no good", 0).await.unwrap_err();
    assert!(matches!(error, Error::Status(400)));
}

#[tokio::test]
async fn mqtt_every_message_arrives_in_order() {
    let server = Arc::new(Server::default());
    let mut packet = vec![0; 16 * 1024 + 64 + PACKET_OVERHEAD];
    for (qos, payload_len, window) in [
        (QoS::AtLeastOnce, 256, 1),
        (QoS::AtLeastOnce, 1024, 64),
        (QoS::AtLeastOnce, 16 * 1024, 4),
        (QoS::AtMostOnce, 100, 1),
        (QoS::AtMostOnce, 4096, 1),
    ] {
        let run = format!("{qos:?}-{payload_len}-{window}");
        let mut io = connect(&server, Protocol::Mqtt).await;
        mqtt::connect(&mut io, &run).await.unwrap();
        let publishes = Publishes {
            topic: "bench/throughput",
            qos,
            payload_len,
            window,
        };
        let published = mqtt::publish(&mut io, publishes, &mut packet, times(299))
            .await
            .unwrap();
        assert_eq!(published.messages, 300, "{run}");
        mqtt::disconnect(&mut io).await.unwrap();

        // The server books the run when it sees the DISCONNECT.
        while server.summary(&run).bytes == 0 {
            sleep(Duration::from_millis(1)).await;
        }
        let summary = server.summary(&run);
        assert_eq!(
            (summary.bytes, summary.bad),
            (published.payload_bytes, 0),
            "{run}"
        );
    }
}

/// More messages than there are packet ids
#[tokio::test]
async fn mqtt_packet_ids_wrap() {
    let server = Arc::new(Server::default());
    let mut io = connect(&server, Protocol::Mqtt).await;
    mqtt::connect(&mut io, "wrap").await.unwrap();
    let publishes = Publishes {
        topic: "t",
        qos: QoS::AtLeastOnce,
        payload_len: 4,
        window: 64,
    };
    let mut packet = [0; 32];
    let published = mqtt::publish(&mut io, publishes, &mut packet, times(70_000))
        .await
        .unwrap();
    assert_eq!(published.messages, 70_001);
}

/// The TLS client of the firmware, set up as there
#[tokio::test]
async fn all_protocols_over_tls() {
    let server = Arc::new(Server::default());
    for protocol in [Protocol::Raw, Protocol::Http, Protocol::Mqtt] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (acceptor, served) = (tls_acceptor().unwrap(), server.clone());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let stream = acceptor.accept(stream).await.unwrap();
            let _ = served.serve(protocol, stream).await;
        });

        let socket = FromTokio::new(TcpStream::connect(address).await.unwrap());
        let (mut record_rx, mut record_tx) =
            (vec![0; 16_640], vec![0; 16_384 + TLS_RECORD_OVERHEAD]);
        let mut tls: TlsConnection<_, Aes128GcmSha256> =
            TlsConnection::new(socket, &mut record_rx, &mut record_tx);
        let config = TlsConfig::new().with_server_name("modem-throughput");
        let provider = UnsecureProvider::new::<Aes128GcmSha256>(rand_core::OsRng);
        tls.open(TlsContext::new(&config, provider)).await.unwrap();

        let bytes = match protocol {
            Protocol::Raw => raw::upload(&mut tls, "tls", times(99)).await.unwrap().bytes,
            Protocol::Http => {
                let mut client = HttpClient::new(&mut tls, "localhost");
                client.post_stream("tls", times(100)).await.unwrap().bytes
            }
            Protocol::Mqtt => {
                mqtt::connect(&mut tls, "tls").await.unwrap();
                let publishes = Publishes {
                    topic: "t",
                    qos: QoS::AtLeastOnce,
                    payload_len: BLOCK_LEN,
                    window: 16,
                };
                let mut packet = vec![0; BLOCK_LEN + 64];
                mqtt::publish(&mut tls, publishes, &mut packet, times(99))
                    .await
                    .unwrap()
                    .payload_bytes
            }
        };
        assert_eq!(bytes, 100 * BLOCK_LEN as u64, "{protocol:?}");
    }
}
