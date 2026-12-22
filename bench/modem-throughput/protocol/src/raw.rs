//! Plain bytes over a stream: the ceiling for everything on top.
//!
//! The client sends one line, `UP <run>`, `DOWN <bytes>` or `STAT <run>`. An upload
//! is a row of [`pattern::BLOCK`]s whose first byte is [`MORE`] or [`LAST`]. The
//! server answers an upload and `STAT` with a [`Summary`] line.

use embedded_io_async::{Read, Write};

use crate::{
    pattern,
    stream::{Error, read_line, skip},
    summary::Summary,
};

pub const MORE: u8 = 0;
pub const LAST: u8 = 1;

/// Uploads for as long as `more` says so, at least one block.
pub async fn upload<IO: Read + Write>(
    io: &mut IO,
    run: &str,
    mut more: impl FnMut() -> bool,
) -> Result<Summary, Error<IO::Error>> {
    request(io, &["UP ", run]).await?;
    let mut block = pattern::BLOCK;
    loop {
        let last = !more();
        block[0] = if last { LAST } else { MORE };
        io.write_all(&block).await?;
        if last {
            break;
        }
    }
    io.flush().await?;
    summary(io).await
}

pub async fn download<IO: Read + Write>(io: &mut IO, bytes: u32) -> Result<(), Error<IO::Error>> {
    let mut digits = heapless::String::<10>::new();
    let _ = core::fmt::write(&mut digits, format_args!("{bytes}"));
    request(io, &["DOWN ", &digits]).await?;
    io.flush().await?;
    skip(io, bytes.into()).await
}

/// What the server received in `run`, on whichever port that was
pub async fn stat<IO: Read + Write>(io: &mut IO, run: &str) -> Result<Summary, Error<IO::Error>> {
    request(io, &["STAT ", run]).await?;
    io.flush().await?;
    summary(io).await
}

async fn request<IO: Write>(io: &mut IO, words: &[&str]) -> Result<(), Error<IO::Error>> {
    for word in words {
        io.write_all(word.as_bytes()).await?;
    }
    io.write_all(b"\n").await?;
    Ok(())
}

async fn summary<IO: Read>(io: &mut IO) -> Result<Summary, Error<IO::Error>> {
    read_line(io).await?.parse().map_err(|_| Error::Malformed)
}
