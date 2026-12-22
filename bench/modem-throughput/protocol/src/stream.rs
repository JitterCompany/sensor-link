//! Small helpers on a byte stream.

use embedded_io_async::{Read, ReadExactError};
use heapless::String;

/// Longest line in an answer of the server, HTTP headers included
const LINE_LEN: usize = 256;

#[derive(Debug, PartialEq)]
pub enum Error<E> {
    Io(E),
    /// The stream ended too early
    Closed,
    /// The other side said something this client does not understand
    Malformed,
    /// An HTTP status other than 200
    Status(u16),
}

impl<E> From<E> for Error<E> {
    fn from(error: E) -> Self {
        Self::Io(error)
    }
}

pub(crate) async fn read_exact<IO: Read>(
    io: &mut IO,
    buf: &mut [u8],
) -> Result<(), Error<IO::Error>> {
    io.read_exact(buf).await.map_err(|error| match error {
        ReadExactError::UnexpectedEof => Error::Closed,
        ReadExactError::Other(error) => Error::Io(error),
    })
}

/// A line without its `\n` or `\r\n`
pub(crate) async fn read_line<IO: Read>(io: &mut IO) -> Result<String<LINE_LEN>, Error<IO::Error>> {
    let mut line = String::new();
    loop {
        let mut byte = [0];
        read_exact(io, &mut byte).await?;
        match byte[0] {
            b'\n' => return Ok(line),
            b'\r' => {}
            byte => line.push(char::from(byte)).map_err(|_| Error::Malformed)?,
        }
    }
}

/// Reads and drops `len` bytes.
pub(crate) async fn skip<IO: Read>(io: &mut IO, len: u64) -> Result<(), Error<IO::Error>> {
    let mut buf = [0; 2048];
    let mut left = len;
    while left > 0 {
        let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        match io.read(&mut buf[..want]).await? {
            0 => return Err(Error::Closed),
            n => left -= n as u64,
        }
    }
    Ok(())
}
