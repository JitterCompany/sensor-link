//! The optional SEN6x air quality sensor on the SL23 connector.
//!
//! Whether a module is fitted shows from the I2C pull-ups, which SL23 puts on
//! the module, or with the MCU's own pull-ups on, from the sensor answering.
//! Without a sensor the channels report nothing. With them the sensor
//! is identified, started and read, and a sensor that stops answering is
//! probed again.

use demo_firmware_core::{
    demo_protocol::DemoChannel,
    log,
    monotonic_time::{self, delay_ms, Timeout},
    sen6x::{self, Quantity, Sen6x, Variant},
    traits::Suspend as _,
};

use crate::measurement::Reading;

/// The SEN6x channels and the quantity behind each
pub const CHANNELS: [(DemoChannel, Quantity); 10] = [
    (DemoChannel::Pm1, Quantity::Pm1),
    (DemoChannel::Pm2_5, Quantity::Pm2_5),
    (DemoChannel::Pm4, Quantity::Pm4),
    (DemoChannel::Pm10, Quantity::Pm10),
    (DemoChannel::Humidity, Quantity::Humidity),
    (DemoChannel::AmbientTemperature, Quantity::Temperature),
    (DemoChannel::VocIndex, Quantity::VocIndex),
    (DemoChannel::NoxIndex, Quantity::NoxIndex),
    (DemoChannel::Co2, Quantity::Co2),
    (DemoChannel::Hcho, Quantity::Hcho),
];

/// Wait before probing a sensor again after it failed
const RETRY_MS: u32 = 10_000;

enum State {
    /// No pull-ups seen on the last check. The bus is suspended.
    Absent,
    /// Stopped to restart the measurement, which waits until `restart` expires
    Restarting {
        variant: Variant,
        restart: Timeout,
    },
    Measuring(Variant),
    /// Probing or reading failed. The bus is suspended until `retry` expires.
    /// `variant` is `None` when the failure came before identifying it.
    Failed {
        variant: Option<Variant>,
        retry: Timeout,
    },
}

/// Failed for what `variant` measures, Missing for the rest. Every channel
/// fails when the variant is not known.
fn failed(variant: Option<Variant>) -> [Reading; CHANNELS.len()] {
    CHANNELS.map(|(_, q)| match variant {
        Some(v) if !v.measures(q) => Reading::Missing,
        _ => Reading::Failed,
    })
}

pub struct AirQuality {
    sensor: Sen6x<hardware::I2C>,
    state: State,
}

type Error = sen6x::Error<hardware::i2c::Error>;

impl AirQuality {
    /// `i2c` suspended, as the board hands it over
    pub fn new(i2c: hardware::I2C) -> Self {
        Self {
            sensor: Sen6x::new(i2c),
            state: State::Absent,
        }
    }

    /// One reading per channel, in [`CHANNELS`] order. Call it about once per
    /// [`sen6x::SAMPLE_INTERVAL_MS`].
    pub async fn read(&mut self) -> [Reading; CHANNELS.len()] {
        match &mut self.state {
            State::Absent => {
                if hardware::SL23_I2C_HOST_PULLUPS || self.sensor.i2c().lines_pulled_up() {
                    self.probe().await;
                }
                CHANNELS.map(|_| Reading::Missing)
            }
            State::Restarting { variant, restart } => {
                if restart.is_expired() {
                    let variant = *variant;
                    match self.sensor.start_measurement().await {
                        Ok(()) => self.state = State::Measuring(variant),
                        Err(err) => self.fail("start", Some(variant), err),
                    }
                }
                CHANNELS.map(|_| Reading::Missing)
            }
            State::Measuring(variant) => {
                let variant = *variant;
                match self.sensor.read_measurement(variant).await {
                    Ok(m) => {
                        CHANNELS.map(|(_, q)| m.get(q).map_or(Reading::Missing, Reading::Value))
                    }
                    Err(err) => {
                        self.fail("read", Some(variant), err);
                        failed(Some(variant))
                    }
                }
            }
            State::Failed { variant, retry } => {
                let readings = failed(*variant);
                if retry.is_expired() {
                    self.state = State::Absent;
                }
                readings
            }
        }
    }

    /// Pull-ups just appeared: identify the sensor and start it
    async fn probe(&mut self) {
        // The pull-ups come up with the sensor's supply, before it answers
        delay_ms(sen6x::STARTUP_MS).await;
        self.sensor.i2c().resume();

        let variant = match self.sensor.variant().await {
            Ok(variant) => variant,
            // With host pull-ups, nothing answering is how an absent sensor shows
            Err(sen6x::Error::I2c(hardware::i2c::Error::Nack))
                if hardware::SL23_I2C_HOST_PULLUPS =>
            {
                self.sensor.i2c().suspend();
                return;
            }
            Err(err) => return self.fail("identify", None, err),
        };
        log::info!(target: "air", "Found {}", variant.product_name());

        // Refused while it is still measuring, e.g. after a read failed
        if self.sensor.start_measurement().await.is_ok() {
            self.state = State::Measuring(variant);
            return;
        }
        match self.sensor.stop_measurement().await {
            Ok(()) => {
                let mut restart = monotonic_time::timeout();
                restart.set_ms(sen6x::STOP_TIME_MS);
                self.state = State::Restarting { variant, restart };
            }
            Err(err) => self.fail("stop", Some(variant), err),
        }
    }

    fn fail(&mut self, step: &str, variant: Option<Variant>, err: Error) {
        log::warn!(target: "air", "SEN6x {step} failed: {err:?}");
        self.sensor.i2c().suspend();
        let mut retry = monotonic_time::timeout();
        retry.set_ms(RETRY_MS);
        self.state = State::Failed { variant, retry };
    }
}
