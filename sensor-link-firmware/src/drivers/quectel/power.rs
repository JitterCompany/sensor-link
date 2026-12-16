//! How a host powers its Quectel module: the pins and their sequence.
//!
//! What the module is comes from [`super::Module`], detected at runtime. See ADR-0002.

use embedded_hal::digital::{InputPin, OutputPin, StatefulOutputPin};

use super::{module::MAX_BAUDRATE, Module, DEFAULT_BAUDRATE};
use crate::monotonic_time::{delay_ms, now, MonotonicInstant};

/// The board side of the driver: power control, and which modules the host can have.
pub trait ModemPower {
    /// The modules this host accepts. The driver rejects any other.
    fn accepted(&self) -> &'static [Module];

    /// The fastest baud rate the driver may switch this host to.
    fn max_baudrate(&self) -> u32 {
        MAX_BAUDRATE
    }

    /// Best-effort check whether the modem is already powered.
    fn is_powered(&mut self) -> bool;

    /// Power-on pin sequence including settling delays.
    /// The driver resumes the UART and awaits the RDY URC afterwards.
    async fn power_on(&mut self);

    /// Power-off pin sequence; called after AT+QPOWD completed and the
    /// UART is suspended.
    fn power_off(&mut self);
}

/// The old name of [`ModemPower`]
pub use ModemPower as ModemVariant;

/// The SL modem slot spec's minimum time with `VCC_3V3` off. A card can keep its
/// module running from its own bulk capacitors for about 1 s.
const SLOT_MIN_OFF_MS: u64 = 2_000;
/// Minimum time with a soldered EG915's supply off. Powered on again at once, it
/// did not answer on a test board; after 2 s it did.
const DISCRETE_MIN_OFF_MS: u64 = 2_000;

/// Keeps a module supply off for a minimum time between power cycles.
struct MinOffTime {
    min_ms: u64,
    /// When the supply last went off. `None`: not since boot.
    off_since: Option<MonotonicInstant>,
}

impl MinOffTime {
    const fn new(min_ms: u64) -> Self {
        Self {
            min_ms,
            off_since: None,
        }
    }

    fn switched_off(&mut self) {
        self.off_since = Some(now());
    }

    /// Wait out the minimum off time. Before the first power-on the supply has
    /// been off since the MCU started, so the time since boot counts.
    async fn wait(&self) {
        let off_ms = match &self.off_since {
            Some(since) => now().micros_since(since) / 1000,
            None => now().micros_since_init() / 1000,
        };
        if off_ms < self.min_ms {
            delay_ms((self.min_ms - off_ms) as u32).await;
        }
    }
}

/// A host with an SL modem slot (mPCIe) at `VIO` 3.3 V: runs profile A and B cards,
/// so any module, see [`Module::ANY`].
///
/// Implements the core of the slot spec: `~PERST` is released together with
/// `VCC_3V3` and never pulsed, and `VCC_3V3` stays off for at least 2 s. The card
/// makes its own PWRKEY press. On an EC2x card `~PERST` is the module reset; on the
/// EG915N card a `~PERST` pulse turns a running module off.
///
/// `perst`: high = `~PERST` released (module runs).
pub struct SlModemSlot<EP: StatefulOutputPin, RP: OutputPin> {
    enable: EP,
    perst: RP,
    off_time: MinOffTime,
}

impl<EP: StatefulOutputPin, RP: OutputPin> SlModemSlot<EP, RP> {
    pub fn new(enable: EP, perst: RP) -> Self {
        Self {
            enable,
            perst,
            off_time: MinOffTime::new(SLOT_MIN_OFF_MS),
        }
    }
}

impl<EP: StatefulOutputPin, RP: OutputPin> ModemPower for SlModemSlot<EP, RP> {
    fn accepted(&self) -> &'static [Module] {
        Module::ANY
    }

    fn is_powered(&mut self) -> bool {
        self.enable.is_set_high().unwrap_or(false)
    }

    async fn power_on(&mut self) {
        self.off_time.wait().await;
        self.enable.set_high().ok();
        self.perst.set_high().ok();

        // The modem must be powered before TX goes high.
        delay_ms(2).await;
    }

    fn power_off(&mut self) {
        self.enable.set_low().ok();
        self.perst.set_low().ok();
        self.off_time.switched_off();
    }
}

/// The old name of [`SlModemSlot`]
#[deprecated(note = "renamed to SlModemSlot")]
pub type MiniPcie<EP, RP> = SlModemSlot<EP, RP>;

/// An EG915 soldered on the board, with discrete PWRKEY/RESET/STATUS control.
///
/// Behaves as the old `Eg915`: accepts any EG915 model and stays at 115200, with
/// nothing stored in the module. Older firmware then still finds the module.
///
/// `pwrkey` and `reset` are expected to assert (pull the modem pin low)
/// when the MCU pin is driven high, e.g. via an NPN to ground.
pub struct DiscreteEg915<EP: StatefulOutputPin, PK: OutputPin, RP: OutputPin, SP: InputPin> {
    enable: EP,
    pwrkey: PK,
    reset: RP,
    status: SP,
    off_time: MinOffTime,
}

impl<EP: StatefulOutputPin, PK: OutputPin, RP: OutputPin, SP: InputPin>
    DiscreteEg915<EP, PK, RP, SP>
{
    pub fn new(enable: EP, pwrkey: PK, reset: RP, status: SP) -> Self {
        Self {
            enable,
            pwrkey,
            reset,
            status,
            off_time: MinOffTime::new(DISCRETE_MIN_OFF_MS),
        }
    }
}

impl<EP: StatefulOutputPin, PK: OutputPin, RP: OutputPin, SP: InputPin> ModemPower
    for DiscreteEg915<EP, PK, RP, SP>
{
    fn accepted(&self) -> &'static [Module] {
        &[Module::Eg915n, Module::Eg915]
    }

    fn max_baudrate(&self) -> u32 {
        DEFAULT_BAUDRATE
    }

    fn is_powered(&mut self) -> bool {
        self.enable.is_set_high().unwrap_or(false)
    }

    async fn power_on(&mut self) {
        self.off_time.wait().await;

        // Both released before the supply comes up
        self.reset.set_low().ok();
        self.pwrkey.set_low().ok();

        self.enable.set_high().ok();
        // VBAT must be stable >= 30 ms before asserting PWRKEY.
        // The rail stabilizes ~2 ms after enable (measured).
        delay_ms(32).await;

        // PWRKEY low (asserted) >= 500 ms turns the module on
        self.pwrkey.set_high().ok();
        delay_ms(600).await;
        self.pwrkey.set_low().ok();

        // Logged only. The driver polls AT instead. Whether STATUS reads high or
        // low while the module is on depends on the board's level shifter.
        log::debug!(target: "quectel", "STATUS pin high: {:?}", self.status.is_high());
    }

    fn power_off(&mut self) {
        self.pwrkey.set_low().ok();
        self.enable.set_low().ok();
        self.reset.set_low().ok();
        self.off_time.switched_off();
    }
}

/// The old name of [`DiscreteEg915`]
#[deprecated(note = "renamed to DiscreteEg915")]
pub type Eg915<EP, PK, RP, SP> = DiscreteEg915<EP, PK, RP, SP>;
