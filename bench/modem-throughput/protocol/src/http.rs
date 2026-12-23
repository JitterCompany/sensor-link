//! An HTTP/1.1 client that does uploads and downloads on one connection.
//!
//! `POST /upload/<run>` is answered with a [`Summary`] of that request.
//! `GET /download/<bytes>` returns that many bytes.

use core::fmt::{self, Write as _};

use embedded_io_async::{Read, Write};
use heapless::String;

use crate::{
    pattern,
    stream::{Error, read_line, skip},
    summary::Summary,
};

const REQUEST_LEN: usize = 256;

/// `1000\r\n` + block + `\r\n`
const CHUNK_LEN: usize = 6 + pattern::BLOCK_LEN + 2;

pub struct HttpClient<'h, IO> {
    io: IO,
    host: &'h str,
}

impl<'h, IO: Read + Write> HttpClient<'h, IO> {
    pub fn new(io: IO, host: &'h str) -> Self {
        Self { io, host }
    }

    /// One request with a chunked body, for as long as `more` says so.
    pub async fn post_stream(
        &mut self,
        run: &str,
        mut more: impl FnMut() -> bool,
    ) -> Result<Summary, Error<IO::Error>> {
        let host = self.host;
        self.head(format_args!(
            "POST /upload/{run} HTTP/1.1\r\nHost: {host}\r\nTransfer-Encoding: chunked\r\n\r\n"
        ))
        .await?;

        let mut chunk = [0; CHUNK_LEN];
        chunk[..6].copy_from_slice(b"1000\r\n");
        chunk[6..CHUNK_LEN - 2].copy_from_slice(&pattern::BLOCK);
        chunk[CHUNK_LEN - 2..].copy_from_slice(b"\r\n");
        while more() {
            self.io.write_all(&chunk).await?;
        }
        self.io.write_all(b"0\r\n\r\n").await?;
        self.io.flush().await?;
        self.summary().await
    }

    /// One request with a body of `len` bytes
    pub async fn post(&mut self, run: &str, len: usize) -> Result<Summary, Error<IO::Error>> {
        let host = self.host;
        self.head(format_args!(
            "POST /upload/{run} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {len}\r\n\r\n"
        ))
        .await?;
        let mut left = len;
        while left > 0 {
            let part = left.min(pattern::BLOCK_LEN);
            self.io.write_all(&pattern::BLOCK[..part]).await?;
            left -= part;
        }
        self.io.flush().await?;
        self.summary().await
    }

    pub async fn get(&mut self, bytes: u32) -> Result<(), Error<IO::Error>> {
        let host = self.host;
        self.head(format_args!(
            "GET /download/{bytes} HTTP/1.1\r\nHost: {host}\r\n\r\n"
        ))
        .await?;
        self.io.flush().await?;
        let len = self.response().await?;
        if len != u64::from(bytes) {
            return Err(Error::Malformed);
        }
        skip(&mut self.io, len).await
    }

    async fn head(&mut self, head: fmt::Arguments<'_>) -> Result<(), Error<IO::Error>> {
        let mut request = String::<REQUEST_LEN>::new();
        request.write_fmt(head).map_err(|_| Error::Malformed)?;
        self.io.write_all(request.as_bytes()).await?;
        Ok(())
    }

    async fn summary(&mut self) -> Result<Summary, Error<IO::Error>> {
        self.response().await?;
        read_line(&mut self.io)
            .await?
            .parse()
            .map_err(|_| Error::Malformed)
    }

    /// Reads the head of a response and returns the length of its body.
    async fn response(&mut self) -> Result<u64, Error<IO::Error>> {
        let status = read_line(&mut self.io).await?;
        let status = status
            .strip_prefix("HTTP/1.1 ")
            .and_then(|rest| rest.get(..3))
            .and_then(|code| code.parse().ok())
            .ok_or(Error::Malformed)?;
        let mut len = None;
        loop {
            let line = read_line(&mut self.io).await?;
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                len = value.trim().parse().ok();
            }
        }
        match status {
            200 => len.ok_or(Error::Malformed),
            other => Err(Error::Status(other)),
        }
    }
}
