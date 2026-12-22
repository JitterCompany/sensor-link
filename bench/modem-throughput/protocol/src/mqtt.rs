//! An MQTT 3.1.1 publisher that keeps several messages in flight.
//!
//! Each payload starts with a big-endian `u32` that counts the messages, so the
//! server sees what is missing. The rest is [`pattern`].

use embedded_io_async::{Read, Write};

use crate::{
    pattern,
    stream::{Error, read_exact},
};

const CONNACK: [u8; 4] = [0x20, 2, 0, 0];
const DISCONNECT: [u8; 2] = [0xE0, 0];
const COUNTER_LEN: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QoS {
    AtMostOnce,
    AtLeastOnce,
}

#[derive(Debug, Clone, Copy)]
pub struct Publishes<'t> {
    pub topic: &'t str,
    pub qos: QoS,
    pub payload_len: usize,
    /// Messages without an answer before the client waits. Ignored for QoS 0.
    pub window: u16,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Published {
    pub messages: u32,
    pub payload_bytes: u64,
}

/// Room a packet needs next to its topic and payload
pub const PACKET_OVERHEAD: usize = 9;

pub async fn connect<IO: Read + Write>(
    io: &mut IO,
    client_id: &str,
) -> Result<(), Error<IO::Error>> {
    // Protocol level 4, clean session, no keep-alive
    const HEADER: [u8; 10] = [0, 4, b'M', b'Q', b'T', b'T', 4, 0x02, 0, 0];
    let id_len = u8::try_from(client_id.len()).map_err(|_| Error::Malformed)?;
    let remaining = HEADER.len() as u8 + 2 + id_len;
    if remaining > 127 {
        return Err(Error::Malformed);
    }
    io.write_all(&[0x10, remaining]).await?;
    io.write_all(&HEADER).await?;
    io.write_all(&[0, id_len]).await?;
    io.write_all(client_id.as_bytes()).await?;
    io.flush().await?;

    let mut answer = [0; 4];
    read_exact(io, &mut answer).await?;
    // Byte 2 only says whether the broker kept a session.
    if (answer[0], answer[1], answer[3]) == (CONNACK[0], CONNACK[1], CONNACK[3]) {
        Ok(())
    } else {
        Err(Error::Malformed)
    }
}

pub async fn disconnect<IO: Write>(io: &mut IO) -> Result<(), Error<IO::Error>> {
    io.write_all(&DISCONNECT).await?;
    io.flush().await?;
    Ok(())
}

/// Publishes for as long as `more` says so, at least one message, and returns once
/// the broker has everything. A QoS 0 run ends with one QoS 1 message for that:
/// its answer means that all bytes before it arrived.
///
/// `packet` must hold the payload, the topic and [`PACKET_OVERHEAD`].
pub async fn publish<IO: Read + Write>(
    io: &mut IO,
    publishes: Publishes<'_>,
    packet: &mut [u8],
    mut more: impl FnMut() -> bool,
) -> Result<Published, Error<IO::Error>> {
    let mut template = Packet::new(publishes, packet).ok_or(Error::Malformed)?;
    let mut acks = Acks::default();
    let mut messages = 0;
    loop {
        let last = !more();
        if last && publishes.qos == QoS::AtMostOnce {
            let confirmed = Publishes {
                qos: QoS::AtLeastOnce,
                ..publishes
            };
            template = Packet::new(confirmed, packet_of(template)).ok_or(Error::Malformed)?;
        }
        io.write_all(template.number(messages)).await?;
        messages += 1;
        if last || publishes.qos == QoS::AtLeastOnce {
            acks.outstanding += 1;
        }
        if last {
            break;
        }
        if acks.outstanding >= publishes.window.max(1) {
            io.flush().await?;
            acks.wait(io).await?;
        }
    }
    io.flush().await?;
    if publishes.qos == QoS::AtMostOnce {
        acks.next = packet_id(messages - 1);
    }
    while acks.outstanding > 0 {
        acks.wait(io).await?;
    }
    Ok(Published {
        messages,
        payload_bytes: u64::from(messages) * publishes.payload_len as u64,
    })
}

/// Packet ids follow the message counter. 0 is not allowed.
pub(crate) fn packet_id(message: u32) -> u16 {
    (message % u32::from(u16::MAX)) as u16 + 1
}

struct Acks {
    outstanding: u16,
    /// The packet id the next answer must have: brokers answer in order.
    next: u16,
}

impl Default for Acks {
    fn default() -> Self {
        Self {
            outstanding: 0,
            next: packet_id(0),
        }
    }
}

impl Acks {
    async fn wait<IO: Read>(&mut self, io: &mut IO) -> Result<(), Error<IO::Error>> {
        let mut answer = [0; 4];
        read_exact(io, &mut answer).await?;
        let [high, low] = self.next.to_be_bytes();
        if answer != [0x40, 2, high, low] {
            return Err(Error::Malformed);
        }
        self.outstanding -= 1;
        self.next = self.next % u16::MAX + 1;
        Ok(())
    }
}

/// A PUBLISH packet that is built once. Only its numbers change per message.
struct Packet<'b> {
    buf: &'b mut [u8],
    len: usize,
    /// Where the packet id is. QoS 0 has none.
    id_at: Option<usize>,
    counter_at: usize,
}

fn packet_of(packet: Packet<'_>) -> &mut [u8] {
    packet.buf
}

impl<'b> Packet<'b> {
    /// `None` if it does not fit in `buf` or the payload has no room for the counter.
    fn new(publishes: Publishes<'_>, buf: &'b mut [u8]) -> Option<Self> {
        let topic = publishes.topic.as_bytes();
        let topic_len = u16::try_from(topic.len()).ok()?;
        let (flags, id_len) = match publishes.qos {
            QoS::AtMostOnce => (0x30, 0),
            QoS::AtLeastOnce => (0x32, 2),
        };
        if publishes.payload_len < COUNTER_LEN
            || buf.len() < publishes.payload_len + topic.len() + PACKET_OVERHEAD
        {
            return None;
        }

        buf[0] = flags;
        let mut at = 1;
        let mut remaining = 2 + topic.len() + id_len + publishes.payload_len;
        loop {
            let more = remaining > 127;
            buf[at] = (remaining % 128) as u8 | if more { 0x80 } else { 0 };
            remaining /= 128;
            at += 1;
            if !more {
                break;
            }
        }
        buf[at..at + 2].copy_from_slice(&topic_len.to_be_bytes());
        at += 2;
        buf[at..at + topic.len()].copy_from_slice(topic);
        at += topic.len();
        let id_at = (id_len > 0).then_some(at);
        at += id_len;

        let len = at + publishes.payload_len;
        for (to, from) in buf[at + COUNTER_LEN..len].iter_mut().zip(pattern::bytes()) {
            *to = from;
        }
        Some(Self {
            buf,
            len,
            id_at,
            counter_at: at,
        })
    }

    fn number(&mut self, message: u32) -> &[u8] {
        if let Some(at) = self.id_at {
            self.buf[at..at + 2].copy_from_slice(&packet_id(message).to_be_bytes());
        }
        let counter = self.counter_at..self.counter_at + COUNTER_LEN;
        self.buf[counter].copy_from_slice(&message.to_be_bytes());
        &self.buf[..self.len]
    }
}

/// Writes the payload of message number `message`.
pub(crate) async fn write_payload<IO: Write>(
    io: &mut IO,
    message: u32,
    len: usize,
) -> Result<(), IO::Error> {
    io.write_all(&message.to_be_bytes()).await?;
    let mut left = len.saturating_sub(COUNTER_LEN);
    while left > 0 {
        let part = left.min(pattern::BLOCK_LEN);
        io.write_all(&pattern::BLOCK[..part]).await?;
        left -= part;
    }
    Ok(())
}

/// Whether `payload` is message number `expected` of a run
pub fn is_message(payload: &[u8], expected: u32) -> bool {
    match payload.split_at_checked(COUNTER_LEN) {
        Some((counter, rest)) => {
            counter == expected.to_be_bytes()
                && rest.iter().copied().eq(pattern::bytes().take(rest.len()))
        }
        None => false,
    }
}
