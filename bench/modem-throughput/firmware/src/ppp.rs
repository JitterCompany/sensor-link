//! The modem UART as the PPP runner wants it.

use core::ops::Range;

use embassy_stm32::usart;
use embedded_io_async::{BufRead, ErrorType, Read, Write};

use crate::board::ModemUart;

const FILL_LEN: usize = 1024;
/// A UART error loses bytes once, and TCP sends them again. More in a row than this
/// means that the link is gone.
const MAX_READ_ERRORS: u32 = 16;

pub struct PppPort<'a> {
    uart: &'a mut ModemUart,
    fill: [u8; FILL_LEN],
    /// The bytes of `fill` that are not consumed yet
    pending: Range<usize>,
}

impl<'a> PppPort<'a> {
    pub fn new(uart: &'a mut ModemUart) -> Self {
        Self {
            uart,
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
            match self.uart.read(&mut self.fill).await {
                Ok(n) => self.pending = 0..n,
                Err(error) => {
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
        self.uart.write(buf).await
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}
