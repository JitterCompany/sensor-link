use sensor_link_protocol::samples::UniformSamples;
use serde::{Deserialize, Serialize};
use strum::EnumIter;

pub use sensor_link_protocol::types::*;

/// Channel layout of the demo data stream (`f/<client-id>/data`): the index of
/// each channel in the serialized samples.
#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemoChannel {
    /// Board temperature, °C
    BoardTemperature,
    /// Charger input bus voltage, V
    Vbus,
    /// Charger input bus current, A
    Ibus,
    /// System rail voltage, V
    Vsys,
    // From here on: an optional SEN6x air quality sensor on the SL23
    // connector. Each variant measures a subset of these channels.
    /// Mass concentration PM1.0, µg/m³
    Pm1,
    /// Mass concentration PM2.5, µg/m³
    Pm2_5,
    /// Mass concentration PM4.0, µg/m³
    Pm4,
    /// Mass concentration PM10, µg/m³
    Pm10,
    /// Ambient relative humidity, %
    Humidity,
    /// Ambient temperature, °C
    AmbientTemperature,
    /// VOC index, 1 to 500
    VocIndex,
    /// NOx index, 1 to 500
    NoxIndex,
    /// CO2, ppm
    Co2,
    /// Formaldehyde, ppb
    Hcho,
}

impl DemoChannel {
    /// All channels in stream order
    pub const ALL: [Self; 14] = [
        Self::BoardTemperature,
        Self::Vbus,
        Self::Ibus,
        Self::Vsys,
        Self::Pm1,
        Self::Pm2_5,
        Self::Pm4,
        Self::Pm10,
        Self::Humidity,
        Self::AmbientTemperature,
        Self::VocIndex,
        Self::NoxIndex,
        Self::Co2,
        Self::Hcho,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    /// The sensor behind this channel
    pub const fn sensor(self) -> SensorType {
        match self {
            Self::BoardTemperature => SensorType::BoardTemperature,
            Self::Vbus | Self::Ibus | Self::Vsys => SensorType::Charger,
            Self::Pm1
            | Self::Pm2_5
            | Self::Pm4
            | Self::Pm10
            | Self::Humidity
            | Self::AmbientTemperature
            | Self::VocIndex
            | Self::NoxIndex
            | Self::Co2
            | Self::Hcho => SensorType::Sen6x,
        }
    }
}

pub const NUM_CH_DEMO: usize = DemoChannel::ALL.len();
pub type DemoData<const M: usize> = UniformSamples<NUM_CH_DEMO, M>;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, EnumIter, Eq, Hash)]
pub enum DeviceType {
    #[default]
    Demo,
}

/// Sensors behind the demo channels
#[non_exhaustive]
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq)]
pub enum SensorType {
    /// Analog temperature sensor on the board
    BoardTemperature,
    /// ADC of the battery charger
    Charger,
    /// Sensirion SEN6x air quality sensor on the SL23 connector
    Sen6x,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_indices_follow_stream_order() {
        for (i, ch) in DemoChannel::ALL.iter().enumerate() {
            assert_eq!(ch.index(), i);
        }
    }
}
