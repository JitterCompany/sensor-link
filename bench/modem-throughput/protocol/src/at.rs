//! A small AT command client.

use core::fmt::Write as _;

use embedded_io_async::{Read, Write};
use heapless::String;

/// Longest line kept. A longer one is cut off.
const LINE_LEN: usize = 256;
/// Longest reply kept, over all its lines. Lines that no longer fit are dropped.
const REPLY_LEN: usize = 1024;

pub type Line = String<LINE_LEN>;
/// The lines of a reply without the final result code, each ended by `\n`.
pub type Reply = String<REPLY_LEN>;

#[derive(Debug, PartialEq)]
#[expect(clippy::large_enum_variant, reason = "no allocator to box the line")]
pub enum AtError<E> {
    /// The modem answered with `ERROR` or a line like it
    Refused(Line),
    Io(E),
    /// The stream ended
    Closed,
}

impl<E> From<E> for AtError<E> {
    fn from(error: E) -> Self {
        Self::Io(error)
    }
}

#[expect(clippy::large_enum_variant, reason = "no allocator to box the line")]
pub enum Event {
    /// The `>` that asks for data
    Prompt,
    /// A line that is not empty
    Line(Line),
}

/// Reads byte by byte, so nothing after a `CONNECT` or `>` is lost when the
/// stream changes to data.
///
/// There are no timeouts here. A caller that drops a command early should
/// [`drain`](Self::drain) before the next one, or it can get the late reply.
pub struct At<IO> {
    io: IO,
}

impl<IO: Read + Write> At<IO> {
    pub fn new(io: IO) -> Self {
        Self { io }
    }

    pub fn into_inner(self) -> IO {
        self.io
    }

    pub fn io(&mut self) -> &mut IO {
        &mut self.io
    }

    pub async fn command(&mut self, command: &str) -> Result<Reply, AtError<IO::Error>> {
        self.send(command).await?;
        let mut reply = Reply::new();
        loop {
            let line = self.line().await?;
            match ResultCode::of(&line) {
                Some(ResultCode::Ok) => return Ok(reply),
                Some(ResultCode::Error) => return Err(AtError::Refused(line)),
                None if line.as_str() == command => {}
                None => {
                    let _ = writeln!(reply, "{line}");
                }
            }
        }
    }

    pub async fn send(&mut self, command: &str) -> Result<(), AtError<IO::Error>> {
        self.io.write_all(command.as_bytes()).await?;
        self.io.write_all(b"\r").await?;
        self.io.flush().await?;
        Ok(())
    }

    /// The next line that starts with `prefix`. Drops the lines before it.
    pub async fn wait_line(&mut self, prefix: &str) -> Result<Line, AtError<IO::Error>> {
        loop {
            let line = self.line().await?;
            if line.starts_with(prefix) {
                return Ok(line);
            }
        }
    }

    /// Waits for the `>` that asks for data, or for the modem to refuse.
    pub async fn wait_prompt(&mut self) -> Result<(), AtError<IO::Error>> {
        loop {
            match self.event().await? {
                Event::Prompt => return Ok(()),
                Event::Line(line) if is_error(&line) => return Err(AtError::Refused(line)),
                Event::Line(_) => {}
            }
        }
    }

    /// A command that answers `CONNECT` and changes the stream to data. The next
    /// byte in the stream is the first one of the data.
    ///
    /// An `OK` only means that the modem tries. When that fails it says so in a line
    /// with the name of the command, such as `+QSSLOPEN: 0,<error>`.
    pub async fn connect(&mut self, command: &str) -> Result<(), AtError<IO::Error>> {
        let name = command.trim_start_matches("AT").split('=').next();
        let failure = |line: &Line| {
            let rest = name.and_then(|name| line.strip_prefix(name));
            is_error(line) || rest.is_some_and(|rest| rest.starts_with(':'))
        };
        self.send(command).await?;
        loop {
            match self.event().await? {
                Event::Line(line) if line.starts_with("CONNECT") => break,
                Event::Line(line) if failure(&line) => return Err(AtError::Refused(line)),
                Event::Line(_) | Event::Prompt => {}
            }
        }
        // The line ended at its `\r`.
        self.byte().await?;
        Ok(())
    }

    /// Throws away what comes in. Never returns `Ok`: run it with a timeout.
    pub async fn drain(&mut self) -> Result<core::convert::Infallible, AtError<IO::Error>> {
        loop {
            self.byte().await?;
        }
    }

    pub async fn event(&mut self) -> Result<Event, AtError<IO::Error>> {
        let mut line = Line::new();
        loop {
            match self.byte().await? {
                b'>' if line.is_empty() => return Ok(Event::Prompt),
                // A space follows the prompt.
                b'\r' | b'\n' | b' ' if line.is_empty() => {}
                b'\r' | b'\n' => return Ok(Event::Line(line)),
                byte => push(&mut line, byte),
            }
        }
    }

    async fn line(&mut self) -> Result<Line, AtError<IO::Error>> {
        loop {
            if let Event::Line(line) = self.event().await? {
                return Ok(line);
            }
        }
    }

    async fn byte(&mut self) -> Result<u8, AtError<IO::Error>> {
        let mut byte = [0];
        match self.io.read(&mut byte).await? {
            0 => Err(AtError::Closed),
            _ => Ok(byte[0]),
        }
    }
}

fn push(line: &mut Line, byte: u8) {
    let _ = line.push(if byte.is_ascii() { byte as char } else { '?' });
}

/// Whether the modem says that a command failed
pub fn is_error(line: &str) -> bool {
    match ResultCode::of(line) {
        Some(ResultCode::Error) => true,
        Some(ResultCode::Ok) | None => false,
    }
}

#[derive(Clone, Copy)]
enum ResultCode {
    Ok,
    Error,
}

impl ResultCode {
    fn of(line: &str) -> Option<Self> {
        const ERRORS: [&str; 5] = ["ERROR", "+CME ERROR", "+CMS ERROR", "NO CARRIER", "BUSY"];
        if line == "OK" {
            Some(Self::Ok)
        } else if ERRORS.iter().any(|error| line.starts_with(error)) {
            Some(Self::Error)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use embedded_io_adapters::tokio_1::FromTokio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

    use super::*;

    /// A modem that gives `answer`, and the client talking to it
    async fn modem(answer: &str) -> (At<FromTokio<DuplexStream>>, DuplexStream) {
        let (client, mut modem) = duplex(4096);
        modem.write_all(answer.as_bytes()).await.unwrap();
        (At::new(FromTokio::new(client)), modem)
    }

    #[tokio::test]
    async fn reply_without_echo_and_result() {
        let (mut at, mut modem) =
            modem("AT+IPR=?\r\r\n+IPR: (4800,9600),(115200)\r\n\r\nOK\r\n").await;
        let reply = at.command("AT+IPR=?").await.unwrap();
        assert_eq!(reply, "+IPR: (4800,9600),(115200)\n");

        let mut sent = [0; 9];
        modem.read_exact(&mut sent).await.unwrap();
        assert_eq!(&sent, b"AT+IPR=?\r");
    }

    #[tokio::test]
    async fn refused_with_the_reason() {
        let (mut at, _modem) = modem("\r\n+CME ERROR: 58\r\n").await;
        let AtError::Refused(line) = at.command("AT+NOPE").await.unwrap_err() else {
            panic!("must be refused");
        };
        assert_eq!(line, "+CME ERROR: 58");
    }

    #[tokio::test]
    async fn connect_leaves_only_data() {
        let (mut at, _modem) = modem("\r\nOK\r\n\r\nCONNECT 150000000\r\ndata").await;
        at.connect("ATD*99#").await.unwrap();
        let mut data = [0; 4];
        at.io().read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"data");
    }

    #[tokio::test]
    async fn ok_is_not_connected() {
        let (mut at, _modem) = modem("\r\nOK\r\n\r\n+QSSLOPEN: 0,566\r\n").await;
        let AtError::Refused(line) = at.connect("AT+QSSLOPEN=1,1,0").await.unwrap_err() else {
            panic!("must be refused");
        };
        assert_eq!(line, "+QSSLOPEN: 0,566");
    }

    #[tokio::test]
    async fn prompt_or_refusal() {
        let (mut at, _modem) = modem("\r\n> ").await;
        assert!(at.wait_prompt().await.is_ok());

        let (mut at, _modem) = modem("\r\nERROR\r\n").await;
        assert!(at.wait_prompt().await.is_err());
    }

    #[tokio::test]
    async fn waits_for_a_line() {
        let (mut at, _modem) = modem("\r\n+OTHER: 1\r\n\r\n+QIOPEN: 0,0\r\n").await;
        assert_eq!(at.wait_line("+QIOPEN").await.unwrap(), "+QIOPEN: 0,0");
    }
}
