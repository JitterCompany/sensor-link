//! PPP on the modem UART, with a queue of frames so that it can read while it writes.

use core::sync::atomic::Ordering;

use embassy_stm32::{
    mode::Async,
    usart::{self, RingBufferedUartRx, UartTx},
};
use embassy_sync::{
    blocking_mutex::raw::NoopRawMutex,
    zerocopy_channel::{Receiver, Sender},
};
use embedded_io_async::{BufRead, ErrorType, Read, Write};

use crate::board::{RX_BYTES, RX_ERRORS, TX_BYTES};

/// The PPP runner escapes a packet into a buffer of this size.
const FRAME_LEN: usize = 2048;
const FILL_LEN: usize = 1024;
/// A UART error loses bytes once, and TCP sends them again. More in a row than this
/// means that the link is gone.
const MAX_READ_ERRORS: u32 = 16;

pub struct Frame {
    len: usize,
    data: [u8; FRAME_LEN],
}

impl Frame {
    pub const EMPTY: Self = Self {
        len: 0,
        data: [0; FRAME_LEN],
    };
}

/// What the PPP runner reads from and writes to
pub struct PppPort<'a> {
    rx: &'a mut RingBufferedUartRx<'static>,
    frames: Sender<'a, NoopRawMutex, Frame>,
    fill: [u8; FILL_LEN],
    /// The bytes of `fill` that are not consumed yet
    pending: core::ops::Range<usize>,
}

impl<'a> PppPort<'a> {
    pub fn new(
        rx: &'a mut RingBufferedUartRx<'static>,
        frames: Sender<'a, NoopRawMutex, Frame>,
    ) -> Self {
        Self {
            rx,
            frames,
            fill: [0; FILL_LEN],
            pending: 0..0,
        }
    }
}

impl ErrorType for PppPort<'_> {
    type Error = usart::Error;
}

impl Read for PppPort<'_> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        let available = self.fill_buf().await?;
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for PppPort<'_> {
    async fn fill_buf(&mut self) -> Result<&[u8], Self::Error> {
        let mut errors = 0;
        // The PPP runner drops this future to send a packet, so `pending` may only
        // change once the bytes are there.
        while self.pending.is_empty() {
            match self.rx.read(&mut self.fill).await {
                Ok(n) => {
                    RX_BYTES.fetch_add(n as u32, Ordering::Relaxed);
                    self.pending = 0..n;
                }
                Err(error) => {
                    RX_ERRORS.fetch_add(1, Ordering::Relaxed);
                    errors += 1;
                    if errors > MAX_READ_ERRORS {
                        return Err(error);
                    }
                }
            }
        }
        Ok(&self.fill[self.pending.clone()])
    }

    fn consume(&mut self, amount: usize) {
        self.pending.start = (self.pending.start + amount).min(self.pending.end);
    }
}

impl Write for PppPort<'_> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        let frame = self.frames.send().await;
        let n = buf.len().min(FRAME_LEN);
        frame.data[..n].copy_from_slice(&buf[..n]);
        frame.len = n;
        self.frames.send_done();
        Ok(n)
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Sends the queued frames. Only ends when the UART fails.
pub async fn transmit(
    tx: &mut UartTx<'static, Async>,
    mut frames: Receiver<'_, NoopRawMutex, Frame>,
) -> usart::Error {
    loop {
        let frame = frames.receive().await;
        if let Err(error) = tx.write(&frame.data[..frame.len]).await {
            return error;
        }
        TX_BYTES.fetch_add(frame.len as u32, Ordering::Relaxed);
        frames.receive_done();
    }
}
