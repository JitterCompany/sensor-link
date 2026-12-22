use std::{net::IpAddr, sync::Arc, time::Duration};

use anyhow::Context;
use clap::Parser;
use modem_throughput_server::{Protocol, Server, tls_acceptor};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::timeout,
};
use tokio_rustls::TlsAcceptor;

/// Longer than any run
const CONNECTION_TIME: Duration = Duration::from_secs(15 * 60);
const MAX_CONNECTIONS: usize = 32;

/// Counts and checks what the modem throughput bench firmware sends.
#[derive(Parser)]
struct Args {
    /// Address to listen on
    #[arg(long, default_value = "127.0.0.1")]
    listen: IpAddr,
    #[arg(long, default_value_t = 5001)]
    raw_port: u16,
    #[arg(long, default_value_t = 5002)]
    raw_tls_port: u16,
    #[arg(long, default_value_t = 8080)]
    http_port: u16,
    #[arg(long, default_value_t = 8443)]
    https_port: u16,
    #[arg(long, default_value_t = 1883)]
    mqtt_port: u16,
    #[arg(long, default_value_t = 8883)]
    mqtts_port: u16,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let server = Arc::new(Server::default());
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let tls = tls_acceptor()?;

    let mut listeners = tokio::task::JoinSet::new();
    for (protocol, port, tls) in [
        (Protocol::Raw, args.raw_port, None),
        (Protocol::Raw, args.raw_tls_port, Some(&tls)),
        (Protocol::Http, args.http_port, None),
        (Protocol::Http, args.https_port, Some(&tls)),
        (Protocol::Mqtt, args.mqtt_port, None),
        (Protocol::Mqtt, args.mqtts_port, Some(&tls)),
    ] {
        let listener = TcpListener::bind((args.listen, port))
            .await
            .with_context(|| format!("port {port}"))?;
        let kind = if tls.is_some() { " over TLS" } else { "" };
        println!("{protocol:?}{kind} on {}:{port}", args.listen);
        listeners.spawn(accept(
            listener,
            protocol,
            tls.cloned(),
            server.clone(),
            connections.clone(),
        ));
    }
    match listeners.join_next().await {
        Some(result) => result?,
        None => Ok(()),
    }
}

async fn accept(
    listener: TcpListener,
    protocol: Protocol,
    tls: Option<TlsAcceptor>,
    server: Arc<Server>,
    connections: Arc<Semaphore>,
) -> anyhow::Result<()> {
    loop {
        let (stream, peer) = listener.accept().await?;
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            eprintln!("{peer}: too many connections");
            continue;
        };
        let (server, tls) = (server.clone(), tls.clone());
        tokio::spawn(async move {
            let _permit = permit;
            match timeout(CONNECTION_TIME, connection(stream, protocol, tls, server)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => eprintln!("{peer}: {protocol:?}: {error:#}"),
                Err(_) => eprintln!("{peer}: {protocol:?}: open for too long"),
            }
        });
    }
}

async fn connection(
    stream: TcpStream,
    protocol: Protocol,
    tls: Option<TlsAcceptor>,
    server: Arc<Server>,
) -> anyhow::Result<()> {
    stream.set_nodelay(true)?;
    match tls {
        Some(tls) => server.serve(protocol, tls.accept(stream).await?).await,
        None => server.serve(protocol, stream).await,
    }
}
