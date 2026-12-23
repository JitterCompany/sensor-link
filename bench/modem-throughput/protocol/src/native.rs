//! The HTTP and MQTT clients inside a Quectel modem, driven by AT commands.
//!
//! These follow the EG91xN HTTP(S) and MQTT manuals. Each function uses connection 0
//! and leaves timeouts to the caller.

use core::fmt::{self, Write as _};

use embedded_io_async::{Read, Write};
use heapless::String;

use crate::{
    at::{At, AtError, Event, Line, is_error},
    mqtt::{Published, packet_id, write_payload},
    pattern,
};

const COMMAND_LEN: usize = 256;
/// Seconds the modem waits for the body, and then for the server
const HTTP_SECONDS: u32 = 60;

/// Sets the URL for the requests after this.
pub async fn set_url<IO: Read + Write>(
    at: &mut At<IO>,
    url: &str,
) -> Result<(), AtError<IO::Error>> {
    at.connect(&command(format_args!("AT+QHTTPURL={},10", url.len())))
        .await?;
    at.io().write_all(url.as_bytes()).await?;
    at.io().flush().await?;
    wait_ok(at).await
}

/// One POST of `len` bytes of [`pattern`]. Returns the HTTP status.
pub async fn post<IO: Read + Write>(
    at: &mut At<IO>,
    len: usize,
) -> Result<u16, AtError<IO::Error>> {
    at.connect(&command(format_args!(
        "AT+QHTTPPOST={len},{HTTP_SECONDS},{HTTP_SECONDS}"
    )))
    .await?;
    let mut left = len;
    while left > 0 {
        let part = left.min(pattern::BLOCK_LEN);
        at.io().write_all(&pattern::BLOCK[..part]).await?;
        left -= part;
    }
    at.io().flush().await?;
    wait_ok(at).await?;

    // `+QHTTPPOST: <err>[,<status>[,<length>]]`
    let line = at.wait_line("+QHTTPPOST:").await?;
    let answer = (fields(&line).next(), fields(&line).nth(1));
    match answer {
        (Some(0), Some(status)) => Ok(status),
        _ => Err(AtError::Refused(line)),
    }
}

/// With `tls`, over SSL context 1.
pub async fn mqtt_connect<IO: Read + Write>(
    at: &mut At<IO>,
    host: &str,
    port: u16,
    tls: bool,
    client_id: &str,
) -> Result<(), AtError<IO::Error>> {
    // The default is MQTT 3.1.
    at.command("AT+QMTCFG=\"version\",0,4").await?;
    // The modem keeps this for the next connection, so plain needs it as well.
    at.command(if tls {
        "AT+QMTCFG=\"ssl\",0,1,1"
    } else {
        "AT+QMTCFG=\"ssl\",0,0"
    })
    .await?;
    at.command(&command(format_args!("AT+QMTOPEN=0,\"{host}\",{port}")))
        .await?;
    succeeded(at.wait_line("+QMTOPEN:").await?)?;
    at.command(&command(format_args!("AT+QMTCONN=0,\"{client_id}\"")))
        .await?;
    succeeded(at.wait_line("+QMTCONN:").await?)
}

pub async fn mqtt_disconnect<IO: Read + Write>(at: &mut At<IO>) -> Result<(), AtError<IO::Error>> {
    at.command("AT+QMTDISC=0").await?;
    succeeded(at.wait_line("+QMTDISC:").await?)
}

/// QoS 1 messages for as long as `more` says so, at least one. Sends the next one
/// while up to `window` wait for the broker.
pub async fn mqtt_publish<IO: Read + Write>(
    at: &mut At<IO>,
    topic: &str,
    payload_len: usize,
    window: u16,
    mut more: impl FnMut() -> bool,
) -> Result<Published, AtError<IO::Error>> {
    let mut waiting = 0;
    let mut messages = 0;
    loop {
        let last = !more();
        let id = packet_id(messages);
        at.send(&command(format_args!(
            "AT+QMTPUBEX=0,{id},1,0,\"{topic}\",{payload_len}"
        )))
        .await?;
        waiting += 1;
        while let Event::Line(line) = at.event().await? {
            waiting -= delivered(line)?;
        }
        write_payload(at.io(), messages, payload_len).await?;
        at.io().flush().await?;
        messages += 1;
        loop {
            match at.event().await? {
                Event::Line(line) if line == "OK" => break,
                Event::Line(line) => waiting -= delivered(line)?,
                Event::Prompt => {}
            }
        }

        let allowed = if last { 0 } else { window.max(1) - 1 };
        while waiting > allowed {
            if let Event::Line(line) = at.event().await? {
                waiting -= delivered(line)?;
            }
        }
        if last {
            return Ok(Published {
                messages,
                payload_bytes: u64::from(messages) * payload_len as u64,
            });
        }
    }
}

/// How many messages a line reports as delivered: `+QMTPUBEX: <client>,<id>,<result>`
fn delivered<E>(line: Line) -> Result<u16, AtError<E>> {
    if is_error(&line) || line.starts_with("+QMTSTAT:") {
        return Err(AtError::Refused(line));
    }
    if !line.starts_with("+QMTPUBEX:") {
        return Ok(0);
    }
    let result = fields(&line).nth(2);
    match result {
        Some(0) => Ok(1),
        // The modem sends it again.
        Some(1) => Ok(0),
        _ => Err(AtError::Refused(line)),
    }
}

/// For answers of the form `+NAME: <client>,<result>[,<code>]`: 0 is success.
fn succeeded<E>(line: Line) -> Result<(), AtError<E>> {
    let values = line.split_once(':').map_or("", |(_, values)| values);
    let mut results = values.split(',').skip(1).map(str::trim).peekable();
    if results.peek().is_some() && results.all(|result| result == "0") {
        Ok(())
    } else {
        Err(AtError::Refused(line))
    }
}

/// The numbers after the `:`, up to the first field that is not one
fn fields(line: &str) -> impl Iterator<Item = u16> + '_ {
    let values = line.split_once(':').map_or("", |(_, values)| values);
    values
        .split(',')
        .map_while(|field| field.trim().parse().ok())
}

async fn wait_ok<IO: Read + Write>(at: &mut At<IO>) -> Result<(), AtError<IO::Error>> {
    loop {
        match at.event().await? {
            Event::Line(line) if line == "OK" => return Ok(()),
            Event::Line(line) if is_error(&line) => return Err(AtError::Refused(line)),
            Event::Line(_) | Event::Prompt => {}
        }
    }
}

fn command(text: fmt::Arguments<'_>) -> String<COMMAND_LEN> {
    let mut command = String::new();
    // The modem refuses a command that is cut off.
    let _ = command.write_fmt(text);
    command
}

#[cfg(test)]
mod tests {
    use embedded_io_adapters::tokio_1::FromTokio;
    use tokio::io::{
        AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex,
    };

    use super::*;
    use crate::mqtt::is_message;

    struct FakeModem(BufReader<DuplexStream>);

    impl FakeModem {
        async fn command(&mut self) -> std::string::String {
            let mut command = Vec::new();
            self.0.read_until(b'\r', &mut command).await.unwrap();
            command.pop();
            std::string::String::from_utf8(command).unwrap()
        }

        async fn data(&mut self, len: usize) -> Vec<u8> {
            let mut data = vec![0; len];
            self.0.read_exact(&mut data).await.unwrap();
            data
        }

        async fn say(&mut self, text: &str) {
            self.0.write_all(text.as_bytes()).await.unwrap();
        }
    }

    fn pair() -> (At<FromTokio<DuplexStream>>, FakeModem) {
        let (client, modem) = duplex(1 << 16);
        (
            At::new(FromTokio::new(client)),
            FakeModem(BufReader::new(modem)),
        )
    }

    #[tokio::test]
    async fn posts_the_pattern() {
        let (mut at, mut modem) = pair();
        let modem = async {
            assert_eq!(modem.command().await, "AT+QHTTPURL=8,10");
            modem.say("\r\nCONNECT\r\n").await;
            assert_eq!(modem.data(8).await, b"http://x");
            modem.say("\r\nOK\r\n").await;
            assert_eq!(modem.command().await, "AT+QHTTPPOST=5000,60,60");
            modem.say("\r\nCONNECT\r\n").await;
            let body = modem.data(5000).await;
            assert!(body.iter().copied().eq(pattern::bytes().take(5000)));
            modem.say("\r\nOK\r\n\r\n+QHTTPPOST: 0,200,12\r\n").await;
        };
        let client = async {
            set_url(&mut at, "http://x").await.unwrap();
            assert_eq!(post(&mut at, 5000).await.unwrap(), 200);
        };
        tokio::join!(modem, client);
    }

    #[tokio::test]
    async fn connects_with_and_without_tls() {
        for (tls, ssl) in [(true, "0,1,1"), (false, "0,0")] {
            let (mut at, mut modem) = pair();
            let modem = async {
                assert_eq!(modem.command().await, "AT+QMTCFG=\"version\",0,4");
                modem.say("\r\nOK\r\n").await;
                assert_eq!(modem.command().await, format!("AT+QMTCFG=\"ssl\",{ssl}"));
                modem.say("\r\nOK\r\n").await;
                assert_eq!(modem.command().await, "AT+QMTOPEN=0,\"h\",1");
                modem.say("\r\nOK\r\n\r\n+QMTOPEN: 0,0\r\n").await;
                assert_eq!(modem.command().await, "AT+QMTCONN=0,\"c\"");
                modem.say("\r\nOK\r\n\r\n+QMTCONN: 0,0,0\r\n").await;
            };
            let client = mqtt_connect(&mut at, "h", 1, tls, "c");
            let ((), connected) = tokio::join!(modem, client);
            connected.unwrap();
        }
    }

    #[test]
    fn only_zero_results_are_success() {
        let check = |line| succeeded::<()>(Line::try_from(line).unwrap());
        for line in ["+QMTOPEN: 0,0", "+QMTDISC: 0,0", "+QMTCONN: 0,0,0"] {
            assert!(check(line).is_ok(), "{line}");
        }
        for line in [
            "+QMTOPEN: 0,-1",
            "+QMTDISC: 0,-1",
            "+QMTOPEN: 0,3",
            "+QMTCONN: 0,0,5",
            "+QMTOPEN: 0",
            "+QMTOPEN: 0,",
            "+QMTOPEN",
        ] {
            assert!(check(line).is_err(), "{line}");
        }
    }

    /// Results arrive late, before the prompt, and before the `OK`.
    #[tokio::test]
    async fn publishes_while_results_come_in() {
        let (mut at, mut modem) = pair();
        let modem = async {
            for n in 0..3 {
                let id = n + 1;
                assert_eq!(
                    modem.command().await,
                    format!("AT+QMTPUBEX=0,{id},1,0,\"t\",100")
                );
                if n == 2 {
                    modem.say("\r\n+QMTPUBEX: 0,2,0\r\n").await;
                }
                modem.say("\r\n> ").await;
                assert!(is_message(&modem.data(100).await, n));
                if n == 1 {
                    modem.say("\r\n+QMTPUBEX: 0,1,0\r\n").await;
                }
                modem.say("\r\nOK\r\n").await;
            }
            modem
                .say("\r\n+QMTPUBEX: 0,3,1\r\n\r\n+QMTPUBEX: 0,3,0\r\n")
                .await;
        };
        let mut left = 2;
        let more = || {
            let more = left > 0;
            left -= 1;
            more
        };
        let client = mqtt_publish(&mut at, "t", 100, 2, more);
        let ((), published) = tokio::join!(modem, client);
        assert_eq!(published.unwrap().messages, 3);
    }

    #[tokio::test]
    async fn a_lost_connection_is_an_error() {
        let (mut at, mut modem) = pair();
        modem.say("\r\n+QMTSTAT: 0,1\r\n").await;
        let error = mqtt_publish(&mut at, "t", 100, 1, || true).await;
        assert!(matches!(error, Err(AtError::Refused(_))));
    }
}
