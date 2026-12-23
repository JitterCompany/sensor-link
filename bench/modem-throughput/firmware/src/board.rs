//! The board: clocks, the modem slot and its UART.
//!
//! Fits a host with an STM32L4R7 and an SL modem slot (mPCIe) at 3.3 V.

use core::sync::atomic::{AtomicU32, Ordering};

use embassy_executor::InterruptExecutor;
use embassy_stm32::{
    Config, Peri, bind_interrupts, dma,
    gpio::{Level, Output, Pull, Speed},
    interrupt,
    interrupt::{InterruptExt, Priority},
    mode::Async,
    peripherals::{DMA1_CH1, DMA1_CH2, PB10, PB11, PB13, PB14, RNG, USART3},
    rcc::{
        LsConfig, LseConfig, LseDrive, LseMode, MSIRange, Pll, PllMul, PllPreDiv, PllRDiv,
        PllSource, RtcClockSource, Sysclk,
    },
    rng,
    time::Hertz,
    usart::{self, RingBufferedUartRx, Uart, UartTx},
};
use embassy_sync::{
    blocking_mutex::raw::CriticalSectionRawMutex,
    zerocopy_channel::{Channel, Receiver, Sender},
};
use embassy_time::Timer;
use embedded_io_async::{ErrorType, Read, Write};
use log::warn;
use static_cell::{ConstStaticCell, StaticCell};

bind_interrupts!(pub struct Irqs {
    RNG => rng::InterruptHandler<RNG>;
    USART3 => usart::InterruptHandler<USART3>;
    DMA1_CHANNEL1 => dma::InterruptHandler<DMA1_CH1>;
    DMA1_CHANNEL2 => dma::InterruptHandler<DMA1_CH2>;
});

/// What went over the modem UART since boot
pub static TX_BYTES: AtomicU32 = AtomicU32::new(0);
pub static RX_BYTES: AtomicU32 = AtomicU32::new(0);
pub static RX_ERRORS: AtomicU32 = AtomicU32::new(0);

/// 55 ms at 3000000 baud
const RX_RING_LEN: usize = 16 * 1024;
static RX_RING: ConstStaticCell<[u8; RX_RING_LEN]> = ConstStaticCell::new([0; RX_RING_LEN]);

/// 72 MHz from the MSI, which the 32 kHz crystal keeps accurate.
///
/// This divides to exactly 3000000 baud, and 80 MHz is 1.2% off. The chip can do
/// 120 MHz, but embassy-stm32 does not switch on the voltage boost that needs.
pub fn config() -> Config {
    let mut config = Config::default();
    config.rcc.msi = Some(MSIRange::RANGE4M);
    config.rcc.pll = Some(Pll {
        source: PllSource::MSI,
        prediv: PllPreDiv::DIV1,
        mul: PllMul::MUL36,
        divp: None,
        divq: None,
        divr: Some(PllRDiv::DIV2),
    });
    config.rcc.sys = Sysclk::PLL1_R;
    // Another drive level than the board's own firmware uses resets the backup
    // domain, with the clock and the registers in it.
    config.rcc.ls = LsConfig {
        rtc: RtcClockSource::LSE,
        lsi: false,
        lse: Some(LseConfig {
            frequency: Hertz(32_768),
            mode: LseMode::Oscillator(LseDrive::MediumLow),
        }),
    };
    config
}

/// The pins of the slot's UART. The host's RX and TX are crossed.
pub struct SlotPins {
    pub usart: Peri<'static, USART3>,
    pub from_modem: Peri<'static, PB10>,
    pub to_modem: Peri<'static, PB11>,
    pub rts: Peri<'static, PB14>,
    pub cts: Peri<'static, PB13>,
    pub tx_dma: Peri<'static, DMA1_CH2>,
    pub rx_dma: Peri<'static, DMA1_CH1>,
}

/// The slot's supply and `~PERST`
pub struct SlotPower {
    pub supply: Output<'static>,
    pub perst: Output<'static>,
}

impl SlotPower {
    /// A slot must stay off for 2 s before it is powered again.
    pub async fn power_on(&mut self) {
        self.supply.set_low();
        self.perst.set_low();
        Timer::after_secs(2).await;
        self.supply.set_high();
        self.perst.set_high();
        // The module's supply must be up before the UART drives a pin high.
        Timer::after_millis(2).await;
    }

    /// Only after the module has shut down
    pub fn power_off(&mut self) {
        self.supply.set_low();
        self.perst.set_low();
    }
}

pub fn slot_power(
    supply: Peri<'static, impl embassy_stm32::gpio::Pin>,
    perst: Peri<'static, impl embassy_stm32::gpio::Pin>,
) -> SlotPower {
    SlotPower {
        supply: Output::new(supply, Level::Low, Speed::Low),
        perst: Output::new(perst, Level::Low, Speed::Low),
    }
}

/// The most that goes to the UART in one piece. A whole PPP frame fits.
const FRAME_LEN: usize = 2048;
/// 24 full frames take 120 ms at 3000000 baud. The CPU needs about half of that to
/// encrypt the largest TLS record, and nothing refills the queue meanwhile.
const FRAMES: usize = 24;

struct Frame {
    len: usize,
    data: [u8; FRAME_LEN],
}

type FrameMutex = CriticalSectionRawMutex;

/// Above the tasks in thread mode, so they cannot hold up the UART.
static SENDER: InterruptExecutor = InterruptExecutor::new();

#[interrupt]
unsafe fn UART5() {
    // SAFETY: this is the interrupt that `SENDER` was started with.
    unsafe { SENDER.on_interrupt() }
}

#[embassy_executor::task]
async fn send_frames(
    mut tx: UartTx<'static, Async>,
    mut frames: Receiver<'static, FrameMutex, Frame>,
) {
    loop {
        let frame = frames.receive().await;
        if let Err(error) = tx.write(&frame.data[..frame.len]).await {
            warn!("UART write: {error:?}");
        }
        TX_BYTES.fetch_add(frame.len as u32, Ordering::Relaxed);
        frames.receive_done();
    }
}

/// Both directions of the modem UART
///
/// A write only waits for room in a queue.
pub struct ModemUart {
    frames: Sender<'static, FrameMutex, Frame>,
    rx: RingBufferedUartRx<'static>,
}

impl ModemUart {
    /// Takes the pins, so call this with the slot powered.
    pub fn new(pins: SlotPins, baudrate: u32) -> Self {
        static QUEUE: ConstStaticCell<[Frame; FRAMES]> = ConstStaticCell::new(
            [const {
                Frame {
                    len: 0,
                    data: [0; FRAME_LEN],
                }
            }; FRAMES],
        );
        static CHANNEL: StaticCell<Channel<'static, FrameMutex, Frame>> = StaticCell::new();

        let mut config = usart::Config::default();
        config.baudrate = baudrate;
        config.swap_rx_tx = true;
        // Reads as "clear to send" with no card in the slot.
        config.cts_pull = Pull::Down;
        let uart = Uart::new_with_rtscts(
            pins.usart,
            pins.to_modem,
            pins.from_modem,
            pins.rts,
            pins.cts,
            pins.tx_dma,
            pins.rx_dma,
            Irqs,
            config,
        )
        .expect("the baud rate fits the clock");
        let (tx, rx) = uart.split();
        let (frames_in, frames_out) = CHANNEL.init(Channel::new(QUEUE.take())).split();
        interrupt::UART5.set_priority(Priority::P6);
        SENDER
            .start(interrupt::UART5)
            .spawn(send_frames(tx, frames_out).expect("spawned once"));
        Self {
            frames: frames_in,
            rx: rx.into_ring_buffered(RX_RING.take()),
        }
    }

    /// For both directions. [`flush`](Write::flush) first.
    pub fn set_baudrate(&mut self, baudrate: u32) {
        self.rx
            .set_baudrate(baudrate)
            .expect("the baud rate fits the clock");
    }
}

impl ErrorType for ModemUart {
    type Error = usart::Error;
}

impl Read for ModemUart {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        let result = self.rx.read(buf).await;
        match result {
            Ok(n) => RX_BYTES.fetch_add(n as u32, Ordering::Relaxed),
            Err(_) => RX_ERRORS.fetch_add(1, Ordering::Relaxed),
        };
        result
    }
}

impl Write for ModemUart {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        let frame = self.frames.send().await;
        let n = buf.len().min(FRAME_LEN);
        frame.data[..n].copy_from_slice(&buf[..n]);
        frame.len = n;
        self.frames.send_done();
        Ok(n)
    }

    /// Waits until everything is on the line.
    async fn flush(&mut self) -> Result<(), Self::Error> {
        while !self.frames.is_empty() {
            Timer::after_micros(100).await;
        }
        // DMA is done two bytes before the line is.
        Timer::after_micros(200).await;
        Ok(())
    }
}
