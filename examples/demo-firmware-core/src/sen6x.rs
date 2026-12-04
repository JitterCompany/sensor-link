//! Driver for the Sensirion SEN6x environmental sensor nodes (SEN62, SEN63C,
//! SEN65, SEN66, SEN68, SEN69C) over I2C.
//!
//! Covers what continuous measuring needs: identify the variant, start, stop
//! and read the measured values. Reference: SEN6x datasheet, version 1.0,
//! October 2026, section 4.

use embedded_hal_async::i2c::I2c;
use heapless::String;
use sensor_link_firmware::monotonic_time::delay_ms;

/// Fixed 7-bit address of every SEN6x
pub const ADDRESS: u8 = 0x6B;

/// Highest SCL clock the sensor supports
pub const MAX_SCL_HZ: u32 = 100_000;

/// Time from power-on until the sensor answers on I2C
pub const STARTUP_MS: u32 = 100;

/// Wait after Stop Measurement before a new Start Measurement
pub const STOP_TIME_MS: u32 = 1400;

/// Interval at which the sensor produces new values
pub const SAMPLE_INTERVAL_MS: u32 = 1000;

mod cmd {
    pub const START_MEASUREMENT: u16 = 0x0021;
    pub const STOP_MEASUREMENT: u16 = 0x0104;
    pub const GET_PRODUCT_NAME: u16 = 0xD014;
}

/// Execution time of every read command this driver uses
const READ_EXECUTION_MS: u32 = 20;
const START_EXECUTION_MS: u32 = 50;

/// Data words come with a CRC each: 2 data bytes + 1 CRC byte
const WORD_LEN: usize = 3;

/// The longest response this driver reads: the 32-char product name
const MAX_RESPONSE_LEN: usize = 16 * WORD_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error<E> {
    I2c(E),
    /// A data word failed its CRC
    Crc,
    /// The product name is not a SEN6x variant this driver knows
    UnknownProduct,
}

impl<E> From<E> for Error<E> {
    fn from(err: E) -> Self {
        Self::I2c(err)
    }
}

/// What the sensor measures
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quantity {
    /// Mass concentration PM1.0, µg/m³
    Pm1,
    /// Mass concentration PM2.5, µg/m³
    Pm2_5,
    /// Mass concentration PM4.0, µg/m³
    Pm4,
    /// Mass concentration PM10, µg/m³
    Pm10,
    /// Relative humidity, %
    Humidity,
    /// Temperature, °C
    Temperature,
    /// VOC index, 1 to 500
    VocIndex,
    /// NOx index, 1 to 500
    NoxIndex,
    /// Formaldehyde, ppb
    Hcho,
    /// CO2, ppm
    Co2,
}

impl Quantity {
    /// Every quantity, in declaration order: `ALL[q as usize] == q`
    pub const ALL: [Self; 10] = [
        Self::Pm1,
        Self::Pm2_5,
        Self::Pm4,
        Self::Pm10,
        Self::Humidity,
        Self::Temperature,
        Self::VocIndex,
        Self::NoxIndex,
        Self::Hcho,
        Self::Co2,
    ];
}

/// The number of [`Quantity`] variants, and the most data words a response has
pub const N_QUANTITIES: usize = Quantity::ALL.len();

/// How a quantity is encoded in a data word
#[derive(Debug, Clone, Copy)]
enum Encoding {
    /// uint16, unknown = 0xFFFF
    Unsigned { scale: f32 },
    /// int16, unknown = 0x7FFF
    Signed { scale: f32 },
    /// A VOC or NOx index: int16 scaled by 10, unknown = 0x7FFF. The index
    /// range is 1 to 500, and the sensor reports 0 while the gas algorithm
    /// warms up after a start, so 0 is unknown too.
    Index,
}

impl Encoding {
    fn decode(self, word: u16) -> Option<f32> {
        match self {
            Encoding::Unsigned { scale } => (word != u16::MAX).then(|| f32::from(word) / scale),
            Encoding::Signed { scale } => {
                let value = word as i16;
                (value != i16::MAX).then(|| f32::from(value) / scale)
            }
            Encoding::Index => match word as i16 {
                0 | i16::MAX => None,
                value => Some(f32::from(value) / 10.0),
            },
        }
    }
}

type Field = (Quantity, Encoding);

const PM_RH_T: [Field; 6] = [
    (Quantity::Pm1, Encoding::Unsigned { scale: 10.0 }),
    (Quantity::Pm2_5, Encoding::Unsigned { scale: 10.0 }),
    (Quantity::Pm4, Encoding::Unsigned { scale: 10.0 }),
    (Quantity::Pm10, Encoding::Unsigned { scale: 10.0 }),
    (Quantity::Humidity, Encoding::Signed { scale: 100.0 }),
    (Quantity::Temperature, Encoding::Signed { scale: 200.0 }),
];
const VOC: Field = (Quantity::VocIndex, Encoding::Index);
const NOX: Field = (Quantity::NoxIndex, Encoding::Index);
const HCHO: Field = (Quantity::Hcho, Encoding::Unsigned { scale: 10.0 });
/// SEN66 reports CO2 unsigned, SEN63C and SEN69C signed
const CO2_UNSIGNED: Field = (Quantity::Co2, Encoding::Unsigned { scale: 1.0 });
const CO2_SIGNED: Field = (Quantity::Co2, Encoding::Signed { scale: 1.0 });

/// [`PM_RH_T`] followed by `extra`, which every variant's layout is
const fn after_pm_rh_t<const N: usize>(extra: &[Field]) -> [Field; N] {
    assert!(N == PM_RH_T.len() + extra.len());
    let mut out = [PM_RH_T[0]; N];
    let mut i = 0;
    while i < N {
        out[i] = if i < PM_RH_T.len() {
            PM_RH_T[i]
        } else {
            extra[i - PM_RH_T.len()]
        };
        i += 1;
    }
    out
}

const SEN62_FIELDS: [Field; 6] = PM_RH_T;
const SEN63C_FIELDS: [Field; 7] = after_pm_rh_t(&[CO2_SIGNED]);
const SEN65_FIELDS: [Field; 8] = after_pm_rh_t(&[VOC, NOX]);
const SEN66_FIELDS: [Field; 9] = after_pm_rh_t(&[VOC, NOX, CO2_UNSIGNED]);
const SEN68_FIELDS: [Field; 9] = after_pm_rh_t(&[VOC, NOX, HCHO]);
const SEN69C_FIELDS: [Field; 10] = after_pm_rh_t(&[VOC, NOX, HCHO, CO2_SIGNED]);

/// The SEN6x variants. They share the protocol and differ in what they
/// measure, so each has its own Read Measured Values command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    Sen62,
    Sen63c,
    Sen65,
    Sen66,
    Sen68,
    Sen69c,
}

impl Variant {
    pub const ALL: [Self; 6] = [
        Self::Sen62,
        Self::Sen63c,
        Self::Sen65,
        Self::Sen66,
        Self::Sen68,
        Self::Sen69c,
    ];

    /// The name the sensor reports with Get Product Name
    pub const fn product_name(self) -> &'static str {
        match self {
            Self::Sen62 => "SEN62",
            Self::Sen63c => "SEN63C",
            Self::Sen65 => "SEN65",
            Self::Sen66 => "SEN66",
            Self::Sen68 => "SEN68",
            Self::Sen69c => "SEN69C",
        }
    }

    /// Case-insensitive, as the datasheet does not fix the case
    pub fn from_product_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|v| v.product_name().eq_ignore_ascii_case(name.trim()))
    }

    const fn read_values_cmd(self) -> u16 {
        match self {
            Self::Sen62 => 0x04A3,
            Self::Sen63c => 0x0471,
            Self::Sen65 => 0x0446,
            Self::Sen66 => 0x0300,
            Self::Sen68 => 0x0467,
            Self::Sen69c => 0x04B5,
        }
    }

    const fn fields(self) -> &'static [Field] {
        match self {
            Self::Sen62 => &SEN62_FIELDS,
            Self::Sen63c => &SEN63C_FIELDS,
            Self::Sen65 => &SEN65_FIELDS,
            Self::Sen66 => &SEN66_FIELDS,
            Self::Sen68 => &SEN68_FIELDS,
            Self::Sen69c => &SEN69C_FIELDS,
        }
    }

    /// Whether this variant measures `quantity`
    pub fn measures(self, quantity: Quantity) -> bool {
        self.fields().iter().any(|(q, _)| *q == quantity)
    }
}

/// One set of measured values. A quantity is `None` when the variant does not
/// measure it, or when the sensor does not know it yet (after power-on or a
/// measurement start, see the datasheet per quantity).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Measurement {
    values: [Option<f32>; N_QUANTITIES],
}

impl Measurement {
    pub fn get(&self, quantity: Quantity) -> Option<f32> {
        self.values[quantity as usize]
    }

    fn decode(variant: Variant, words: &[u16]) -> Self {
        let mut values = [None; N_QUANTITIES];
        for ((quantity, encoding), word) in variant.fields().iter().zip(words) {
            values[*quantity as usize] = encoding.decode(*word);
        }
        Self { values }
    }
}

/// CRC-8 of a data word: polynomial 0x31, init 0xFF, no reflection, no final XOR
pub fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0xFF, |crc, byte| {
        (0..8).fold(crc ^ byte, |crc, _| {
            if crc & 0x80 != 0 {
                (crc << 1) ^ 0x31
            } else {
                crc << 1
            }
        })
    })
}

/// Check the CRC of every word in `response` and return the data bytes, in place
fn strip_crc(response: &mut [u8]) -> Result<&[u8], ()> {
    let n_words = response.len() / WORD_LEN;
    for i in 0..n_words {
        let word = &response[i * WORD_LEN..(i + 1) * WORD_LEN];
        if crc8(&word[..2]) != word[2] {
            return Err(());
        }
        response.copy_within(i * WORD_LEN..i * WORD_LEN + 2, i * 2);
    }
    Ok(&response[..n_words * 2])
}

pub struct Sen6x<I> {
    i2c: I,
}

impl<I: I2c> Sen6x<I> {
    pub fn new(i2c: I) -> Self {
        Self { i2c }
    }

    /// The bus, for whatever the host does between transfers
    pub fn i2c(&mut self) -> &mut I {
        &mut self.i2c
    }

    pub fn into_inner(self) -> I {
        self.i2c
    }

    async fn send(&mut self, cmd: u16) -> Result<(), Error<I::Error>> {
        Ok(self.i2c.write(ADDRESS, &cmd.to_be_bytes()).await?)
    }

    /// Send a read command and read `n_words` data words back
    async fn read<'b>(
        &mut self,
        cmd: u16,
        n_words: usize,
        buf: &'b mut [u8; MAX_RESPONSE_LEN],
    ) -> Result<&'b [u8], Error<I::Error>> {
        self.send(cmd).await?;
        // The sensor NACKs its address until it has executed the command
        delay_ms(READ_EXECUTION_MS).await;
        let response = &mut buf[..n_words * WORD_LEN];
        self.i2c.read(ADDRESS, response).await?;
        strip_crc(response).map_err(|()| Error::Crc)
    }

    pub async fn product_name(&mut self) -> Result<String<32>, Error<I::Error>> {
        let mut buf = [0; MAX_RESPONSE_LEN];
        let bytes = self.read(cmd::GET_PRODUCT_NAME, 16, &mut buf).await?;
        let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let mut name = String::new();
        for &b in &bytes[..len] {
            // Capacity is the 32 chars the response can hold
            let _ = name.push(char::from(b));
        }
        Ok(name)
    }

    /// Read the product name and map it to a [`Variant`]
    pub async fn variant(&mut self) -> Result<Variant, Error<I::Error>> {
        let name = self.product_name().await?;
        Variant::from_product_name(&name).ok_or_else(|| {
            log::warn!(target: "sen6x", "Unknown product {name:?}");
            Error::UnknownProduct
        })
    }

    /// Start continuous measurement. Only accepted while idle: the sensor
    /// NACKs it while it is measuring. First values come after about 1.1 s.
    pub async fn start_measurement(&mut self) -> Result<(), Error<I::Error>> {
        self.send(cmd::START_MEASUREMENT).await?;
        delay_ms(START_EXECUTION_MS).await;
        Ok(())
    }

    /// Stop measuring. Wait [`STOP_TIME_MS`] before starting again.
    pub async fn stop_measurement(&mut self) -> Result<(), Error<I::Error>> {
        self.send(cmd::STOP_MEASUREMENT).await
    }

    /// The latest values. Reading faster than [`SAMPLE_INTERVAL_MS`] returns
    /// the same values again.
    pub async fn read_measurement(
        &mut self,
        variant: Variant,
    ) -> Result<Measurement, Error<I::Error>> {
        let fields = variant.fields();
        let mut buf = [0; MAX_RESPONSE_LEN];
        let bytes = self
            .read(variant.read_values_cmd(), fields.len(), &mut buf)
            .await?;
        let mut words = [0u16; N_QUANTITIES];
        for (word, chunk) in words.iter_mut().zip(bytes.as_chunks::<2>().0) {
            *word = u16::from_be_bytes(*chunk);
        }
        Ok(Measurement::decode(variant, &words[..fields.len()]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_datasheet_example() {
        assert_eq!(crc8(&[0xBE, 0xEF]), 0x92);
    }

    #[test]
    fn strip_crc_rejects_a_bad_word() {
        let mut ok = [0xBE, 0xEF, 0x92, 0x00, 0x01, crc8(&[0x00, 0x01])];
        assert_eq!(strip_crc(&mut ok), Ok(&[0xBE, 0xEF, 0x00, 0x01][..]));

        let mut bad = [0xBE, 0xEF, 0x93];
        assert_eq!(strip_crc(&mut bad), Err(()));
    }

    #[test]
    fn sen69c_decodes_with_unknowns() {
        let words = [
            123,               // PM1.0 12.3
            250,               // PM2.5 25.0
            0xFFFF,            // PM4 unknown
            400,               // PM10 40.0
            4567,              // RH 45.67 %
            (-1000i16) as u16, // T -5.0 °C
            1000,              // VOC 100
            10,                // NOx 1
            0xFFFF,            // HCHO unknown
            0x7FFF,            // CO2 unknown, signed on the SEN69C
        ];
        let m = Measurement::decode(Variant::Sen69c, &words);
        assert_eq!(m.get(Quantity::Pm1), Some(12.3));
        assert_eq!(m.get(Quantity::Pm2_5), Some(25.0));
        assert_eq!(m.get(Quantity::Pm4), None);
        assert_eq!(m.get(Quantity::Pm10), Some(40.0));
        assert_eq!(m.get(Quantity::Humidity), Some(45.67));
        assert_eq!(m.get(Quantity::Temperature), Some(-5.0));
        assert_eq!(m.get(Quantity::VocIndex), Some(100.0));
        assert_eq!(m.get(Quantity::NoxIndex), Some(1.0));
        assert_eq!(m.get(Quantity::Hcho), None);
        assert_eq!(m.get(Quantity::Co2), None);
    }

    #[test]
    fn quantity_index_matches_all() {
        for (i, q) in Quantity::ALL.into_iter().enumerate() {
            assert_eq!(q as usize, i);
        }
        let longest = Variant::ALL.map(|v| v.fields().len()).into_iter().max();
        assert_eq!(longest, Some(N_QUANTITIES));
    }

    #[test]
    fn gas_index_zero_is_warm_up() {
        let mut words = [0u16; 8];
        words[6] = 0; // VOC: still warming up
        words[7] = 15; // NOx 1.5
        let m = Measurement::decode(Variant::Sen65, &words);
        assert_eq!(m.get(Quantity::VocIndex), None);
        assert_eq!(m.get(Quantity::NoxIndex), Some(1.5));
    }

    #[test]
    fn sen66_co2_is_unsigned() {
        let mut words = [0u16; 9];
        words[8] = 0x7FFF;
        let m = Measurement::decode(Variant::Sen66, &words);
        assert_eq!(m.get(Quantity::Co2), Some(32767.0));
        assert_eq!(m.get(Quantity::Hcho), None);

        words[8] = 0xFFFF;
        let m = Measurement::decode(Variant::Sen66, &words);
        assert_eq!(m.get(Quantity::Co2), None);
    }

    #[test]
    fn variant_fields_follow_the_datasheet() {
        let lens = Variant::ALL.map(|v| v.fields().len());
        assert_eq!(lens, [6, 7, 8, 9, 9, 10]);
        assert!(Variant::Sen63c.measures(Quantity::Co2));
        assert!(!Variant::Sen65.measures(Quantity::Co2));
        assert!(Variant::Sen68.measures(Quantity::Hcho));
    }

    #[test]
    fn product_name_matching() {
        assert_eq!(Variant::from_product_name("SEN69C"), Some(Variant::Sen69c));
        assert_eq!(Variant::from_product_name("sen66 "), Some(Variant::Sen66));
        assert_eq!(Variant::from_product_name("SEN55"), None);
    }
}
