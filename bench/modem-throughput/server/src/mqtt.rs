use anyhow::{Context, bail};
use bytes::BytesMut;
use modem_throughput_protocol::mqtt::is_message;
use rumqttc::mqttbytes::{
    Error, QoS,
    v4::{ConnAck, ConnectReturnCode, Packet, PubAck},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{Meter, Server, Stream};

const MAX_PACKET_LEN: usize = 256 * 1024;

/// A broker that only counts: the client id names the run.
pub async fn serve(server: &Server, mut io: impl Stream) -> anyhow::Result<()> {
    let mut received = BytesMut::new();
    let Some(Packet::Connect(connect)) = next(&mut io, &mut received).await? else {
        bail!("the first packet is not a CONNECT");
    };
    let mut answers = BytesMut::new();
    ConnAck::new(ConnectReturnCode::Success, false).write(&mut answers)?;
    io.write_all(&answers).await?;

    let mut meter = Meter::default();
    let mut expected = 0;
    // A run also counts when the connection breaks.
    let result = count(&mut io, &mut received, &mut meter, &mut expected).await;
    let summary = meter.summary();
    println!("mqtt {:?} {summary}", connect.client_id);
    server.add(&connect.client_id, summary);
    result
}

async fn count(
    io: &mut impl Stream,
    received: &mut BytesMut,
    meter: &mut Meter,
    expected: &mut u32,
) -> anyhow::Result<()> {
    let mut answers = BytesMut::new();
    while let Some(packet) = next(io, received).await? {
        match packet {
            Packet::Publish(publish) => {
                meter.count(
                    publish.payload.len(),
                    is_message(&publish.payload, *expected),
                );
                *expected += 1;
                if publish.qos != QoS::AtMostOnce {
                    PubAck::new(publish.pkid).write(&mut answers)?;
                }
            }
            Packet::Disconnect => return Ok(()),
            other => bail!("unexpected {other:?}"),
        }
        // Like a real broker: one write for all that came in together.
        if received.is_empty() && !answers.is_empty() {
            io.write_all(&answers).await?;
            answers.clear();
        }
    }
    Ok(())
}

/// The next packet, or `None` when the client closed the connection
async fn next(io: &mut impl Stream, received: &mut BytesMut) -> anyhow::Result<Option<Packet>> {
    loop {
        match Packet::read(received, MAX_PACKET_LEN) {
            Ok(packet) => return Ok(Some(packet)),
            Err(Error::InsufficientBytes(_)) => {}
            Err(error) => return Err(error).context("bad MQTT packet"),
        }
        if io.read_buf(received).await? == 0 {
            return Ok(None);
        }
    }
}
