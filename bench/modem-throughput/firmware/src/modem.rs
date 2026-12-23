//! From power-on to an attached modem, and what the module says it can do.

use core::fmt::Write as _;

use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::Write as _;
use heapless::String;
use log::{info, warn};
use modem_throughput_protocol::at::{At, AtError, Reply};

use crate::{board::ModemUart, config};

/// 8N1
pub const BITS_PER_BYTE: u32 = 10;

/// Fastest first. A module refuses a rate that it does not have: an EC21 goes up to
/// 3000000, an EG915N up to 1000000 (its AT manual says 921600).
const FAST_BAUDRATES: [u32; 3] = [3_000_000, 1_000_000, 921_600];
/// A module starts at the rate stored in it, or at its default.
const PROBE_BAUDRATES: [u32; 4] = [921_600, 115_200, 3_000_000, 1_000_000];

const BOOT_TIMEOUT: Duration = Duration::from_secs(25);
const ATTACH_TIMEOUT: Duration = Duration::from_secs(90);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// The module says OK to a new rate at once, but can still use the old one for more
/// than a second.
const RATE_CHANGE_TIMEOUT: Duration = Duration::from_secs(6);
/// The TCP/IP manual allows 150 s, but on an attached module it takes seconds.
const ACTIVATE_TIMEOUT: Duration = Duration::from_secs(30);
/// The TCP/IP manual
const DEACTIVATE_TIMEOUT: Duration = Duration::from_secs(40);
const SOCKET_TIMEOUT: Duration = Duration::from_secs(30);
/// The EG91xN AT manual: cut the supply after this, `POWERED DOWN` or not
const POWER_DOWN_TIMEOUT: Duration = Duration::from_secs(65);

/// Test forms of the commands whose limits decide what a benchmark can do, and the
/// state of the network
const FACTS: [&str; 18] = [
    "ATI",
    "AT+IPR=?",
    "AT+IFC=?",
    "AT+QMTPUB=?",
    "AT+QMTPUBEX=?",
    "AT+QMTCFG=?",
    "AT+QHTTPPOST=?",
    "AT+QHTTPPOSTFILE=?",
    "AT+QHTTPPUT=?",
    "AT+QHTTPCFG=?",
    "AT+QHTTPCFG?",
    "AT+QIOPEN=?",
    "AT+QISEND=?",
    "AT+QICFG=?",
    "AT+QSSLOPEN=?",
    "AT+QSSLSEND=?",
    "AT+COPS?",
    "AT+QNWINFO",
];

#[derive(Debug)]
#[expect(dead_code, reason = "the fields are for the log")]
#[expect(clippy::large_enum_variant, reason = "no allocator to box the line")]
pub enum ModemError {
    /// Silent at every baud rate
    NoAnswer,
    Timeout,
    NotAttached,
    At(AtError<embassy_stm32::usart::Error>),
}

pub struct Modem {
    at: At<ModemUart>,
}

impl Modem {
    pub fn new(uart: ModemUart) -> Self {
        Self { at: At::new(uart) }
    }

    /// Runs `command` and drops a late reply, so the next command cannot get it.
    pub async fn command(&mut self, command: &str) -> Result<Reply, ModemError> {
        match with_timeout(COMMAND_TIMEOUT, self.at.command(command)).await {
            Ok(result) => result.map_err(ModemError::At),
            Err(_) => {
                self.drain().await;
                Err(ModemError::Timeout)
            }
        }
    }

    async fn drain(&mut self) {
        let _ = with_timeout(Duration::from_millis(100), self.at.drain()).await;
    }

    /// Finds the module after power-on, turns on flow control and goes to the fastest
    /// baud rate that works. Returns that rate.
    ///
    /// Nothing is stored in the module, so another host still finds it.
    pub async fn start(&mut self) -> Result<u32, ModemError> {
        let mut current = self.find_baudrate().await?;
        info!("modem answers at {current} baud");
        self.command("ATE0").await?;
        self.command("AT+IFC=2,2").await?;
        let allowed = |rate: &u32| *rate <= config::MAX_BAUDRATE;
        for rate in FAST_BAUDRATES.into_iter().filter(allowed) {
            if rate == current {
                break;
            }
            let mut command = String::<24>::new();
            let _ = write!(command, "AT+IPR={rate}");
            if self.command(&command).await.is_err() {
                continue;
            }
            self.at.io().set_baudrate(rate);
            let changed = Instant::now();
            let mut works = false;
            while !works && changed.elapsed() < RATE_CHANGE_TIMEOUT {
                works = self.answers().await;
            }
            if works {
                info!("{rate} baud after {} ms", changed.elapsed().as_millis());
                current = rate;
                break;
            }
            warn!("no answer at {rate} baud");
            current = self.find_baudrate().await?;
        }
        info!("modem at {current} baud, RTS/CTS on");
        Ok(current)
    }

    async fn find_baudrate(&mut self) -> Result<u32, ModemError> {
        let deadline = Instant::now() + BOOT_TIMEOUT;
        while Instant::now() < deadline {
            for rate in PROBE_BAUDRATES {
                self.at.io().set_baudrate(rate);
                if self.answers().await {
                    return Ok(rate);
                }
            }
        }
        Err(ModemError::NoAnswer)
    }

    /// The first command after a rate change can get lost, so this tries twice.
    async fn answers(&mut self) -> bool {
        for _ in 0..2 {
            let answer = with_timeout(Duration::from_millis(300), self.at.command("AT")).await;
            if let Ok(Ok(_)) = answer {
                return true;
            }
            self.drain().await;
        }
        false
    }

    /// Waits for the network, and logs each change on the way.
    pub async fn attach(&mut self) -> Result<(), ModemError> {
        let deadline = Instant::now() + ATTACH_TIMEOUT;
        let mut last = String::<64>::new();
        while Instant::now() < deadline {
            let mut state = String::<64>::new();
            // Cut off when it is too long
            let _ = match self.command("AT+CEREG?").await {
                Ok(reply) => {
                    if reply.contains(",1") || reply.contains(",5") {
                        return Ok(());
                    }
                    write!(state, "{}", reply.trim())
                }
                Err(error) => write!(state, "{error:?}"),
            };
            if state != last {
                info!("not attached yet: {state}");
                last = state;
            }
            Timer::after_secs(1).await;
        }
        Err(ModemError::NotAttached)
    }

    /// Signal and cell, as the modem reports them
    pub async fn log_signal(&mut self) {
        for command in ["AT+CSQ", "AT+QNWINFO", "AT+QENG=\"servingcell\""] {
            match self.command(command).await {
                Ok(reply) => reply.lines().for_each(|line| info!("SIGNAL {line}")),
                Err(error) => warn!("SIGNAL {command}: {error:?}"),
            }
        }
    }

    /// Dials PPP. Until [`leave_data_mode`](Self::leave_data_mode) the UART carries
    /// PPP frames.
    pub async fn enter_data_mode(&mut self) -> Result<&mut ModemUart, ModemError> {
        if let Some(apn) = config::APN {
            let mut command = String::<96>::new();
            write!(command, "AT+CGDCONT=1,\"IP\",\"{apn}\"").expect("a short APN");
            self.command(&command).await?;
        }
        self.connect("ATD*99#").await?;
        Ok(self.at.io())
    }

    /// Ends PPP.
    pub async fn leave_data_mode(&mut self) -> Result<(), ModemError> {
        self.escape().await?;
        // Answers `OK` or `NO CARRIER`. Both mean that the call is over.
        let _ = self.command("ATH").await;
        self.drain().await;
        self.command("AT").await?;
        Ok(())
    }

    /// From data back to commands. The escape needs a silent second on both sides.
    async fn escape(&mut self) -> Result<(), ModemError> {
        const SILENCE: Duration = Duration::from_millis(1100);
        let uart = self.at.io();
        let sent = async {
            uart.flush().await?;
            Timer::after(SILENCE).await;
            uart.write_all(b"+++").await?;
            uart.flush().await
        };
        sent.await.map_err(|error| ModemError::At(error.into()))?;
        Timer::after(SILENCE).await;
        self.drain().await;
        Ok(())
    }

    /// Gets the module's own TCP/IP stack on line.
    pub async fn start_stack(&mut self) -> Result<(), ModemError> {
        if let Some(apn) = config::APN {
            let mut command = String::<96>::new();
            write!(command, "AT+QICSGP=1,1,\"{apn}\"").expect("a short APN");
            self.command(&command).await?;
        }
        // It refuses this when the context is up already, so what counts is the state.
        let _ = with_timeout(ACTIVATE_TIMEOUT, self.at.command("AT+QIACT=1")).await;
        let state = self.command("AT+QIACT?").await?;
        if !state.contains("+QIACT: 1,1") {
            return Err(ModemError::NotAttached);
        }
        // SSL context 1: any version and cipher suite, without a certificate check.
        for command in [
            "AT+QSSLCFG=\"sslversion\",1,4",
            "AT+QSSLCFG=\"ciphersuite\",1,0xFFFF",
            "AT+QSSLCFG=\"seclevel\",1,0",
            "AT+QHTTPCFG=\"sslctxid\",1",
        ] {
            self.command(command).await?;
        }
        Ok(())
    }

    /// Takes the module's own stack off line, so PPP can use the context.
    pub async fn stop_stack(&mut self) -> Result<(), ModemError> {
        with_timeout(DEACTIVATE_TIMEOUT, self.at.command("AT+QIDEACT=1"))
            .await
            .map_err(|_| ModemError::Timeout)?
            .map_err(ModemError::At)?;
        Ok(())
    }

    /// Opens a TCP or TLS connection of the module's own stack. The UART then carries
    /// its bytes, until [`close_socket`](Self::close_socket).
    pub async fn open_socket(
        &mut self,
        server: &str,
        port: u16,
        tls: bool,
    ) -> Result<&mut ModemUart, ModemError> {
        let mut command = String::<160>::new();
        let _ = if tls {
            write!(command, "AT+QSSLOPEN=1,1,0,\"{server}\",{port},2")
        } else {
            write!(command, "AT+QIOPEN=1,0,\"TCP\",\"{server}\",{port},0,2")
        };
        self.connect(&command).await?;
        Ok(self.at.io())
    }

    async fn connect(&mut self, command: &str) -> Result<(), ModemError> {
        with_timeout(SOCKET_TIMEOUT, self.at.connect(command))
            .await
            .map_err(|_| ModemError::Timeout)?
            .map_err(ModemError::At)
    }

    pub async fn close_socket(&mut self, tls: bool) -> Result<(), ModemError> {
        self.escape().await?;
        let command = if tls {
            "AT+QSSLCLOSE=0"
        } else {
            "AT+QICLOSE=0"
        };
        with_timeout(SOCKET_TIMEOUT, self.at.command(command))
            .await
            .map_err(|_| ModemError::Timeout)?
            .map_err(ModemError::At)?;
        Ok(())
    }

    /// Ends the input of a message of `len` bytes. An EC21 drops bytes of a message above
    /// its maximum of 1500, and then takes each command after it as the rest of the message.
    pub async fn fill_message(&mut self, len: usize) {
        const BLANK_LINES: [u8; 256] = [b'\r'; 256];
        for _ in 0..len.div_ceil(BLANK_LINES.len()) {
            let _ = self.at.io().write_all(&BLANK_LINES).await;
        }
        Timer::after_secs(1).await;
        self.drain().await;
    }

    pub fn at(&mut self) -> &mut At<ModemUart> {
        &mut self.at
    }

    pub async fn log_facts(&mut self) {
        for command in FACTS {
            match self.command(command).await {
                Ok(reply) => {
                    info!("FACT {command}");
                    reply.lines().for_each(|line| info!("    {line}"));
                }
                Err(error) => warn!("FACT {command}: {error:?}"),
            }
        }
    }

    /// Shuts the module down, which protects its flash. Afterwards the supply can go.
    pub async fn shut_down(&mut self) {
        let down = async {
            self.at.command("AT+QPOWD=1").await?;
            self.at.wait_line("POWERED DOWN").await
        };
        if !matches!(with_timeout(POWER_DOWN_TIMEOUT, down).await, Ok(Ok(_))) {
            warn!("no POWERED DOWN from the modem");
        }
        Timer::after_secs(3).await;
    }
}
