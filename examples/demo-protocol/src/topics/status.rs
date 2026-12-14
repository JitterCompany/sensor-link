//! Information about the device that changes regularly.
//!

use core::fmt;

use serde::{
    de::{self, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};

use crate::{types::SensorType, NUM_CH_DEMO};

pub use sensor_link_protocol::Status;

/// Error states for sensor channels
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq)]
pub enum ChannelError {
    /// Sensor was expected but not found
    NoSensor,

    /// Measured value is out of range (clipping)
    OutOfRange,

    /// Faulty or unsupported hardware detected.
    Faulty,
}

/// Status of sensor channels
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq)]
pub enum ChannelStatus {
    Nothing,
    Ok(SensorType),
    Error(ChannelError),
}

/// Status for demo devices
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "lowercase")]
pub struct DeviceStatus {
    #[serde(default)]
    pub settings_hash: u64,
    pub status: Status,
    pub signal_strength: i32, // TODO: making this optional might be better
    pub temperature: f32,

    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        rename = "ch_stat",
        deserialize_with = "channel_status_or_fewer"
    )]
    pub channel_status: Option<[ChannelStatus; NUM_CH_DEMO]>,
}

/// Accepts fewer than [`NUM_CH_DEMO`] channel statuses and pads the rest with
/// `Nothing`: firmware from before the air quality channels sends four.
fn channel_status_or_fewer<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<[ChannelStatus; NUM_CH_DEMO]>, D::Error> {
    struct AtMost;

    impl<'de> Visitor<'de> for AtMost {
        type Value = [ChannelStatus; NUM_CH_DEMO];

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            write!(f, "at most {NUM_CH_DEMO} channel statuses")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = [ChannelStatus::Nothing; NUM_CH_DEMO];
            let mut n = 0;
            while let Some(status) = seq.next_element()? {
                let slot = out
                    .get_mut(n)
                    .ok_or_else(|| de::Error::invalid_length(n + 1, &self))?;
                *slot = status;
                n += 1;
            }
            Ok(out)
        }
    }

    deserializer.deserialize_seq(AtMost).map(Some)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn legacy_status_with_four_channels_is_padded() {
        let json = r#"{"settings_hash":1,"status":"active","signal_strength":42,"temperature":22.5,"ch_stat":[{"Ok":"BoardTemperature"},{"Ok":"Charger"},{"Ok":"Charger"},{"Ok":"Charger"}]}"#;
        let (status, _): (DeviceStatus, _) = serde_json_core::from_str(json).unwrap();
        let ch = status.channel_status.unwrap();
        assert_eq!(ch[3], ChannelStatus::Ok(SensorType::Charger));
        assert!(ch[4..].iter().all(|c| *c == ChannelStatus::Nothing));
    }

    #[test]
    fn current_status_roundtrips_and_too_many_channels_fail() {
        let status = DeviceStatus {
            channel_status: Some([ChannelStatus::Ok(SensorType::Sen6x); NUM_CH_DEMO]),
            ..Default::default()
        };
        let json: heapless::String<1024> = serde_json_core::to_string(&status).unwrap();
        let (back, _): (DeviceStatus, _) = serde_json_core::from_str(&json).unwrap();
        assert_eq!(back.channel_status, status.channel_status);

        let too_many = json.replace(r#"]}"#, r#","Nothing"]}"#);
        assert!(serde_json_core::from_str::<DeviceStatus>(&too_many).is_err());

        let none: heapless::String<1024> =
            serde_json_core::to_string(&DeviceStatus::default()).unwrap();
        let (back, _): (DeviceStatus, _) = serde_json_core::from_str(&none).unwrap();
        assert_eq!(back.channel_status, None);
    }

    #[test]
    fn serialize_empty_status() {
        let status = DeviceStatus::default();
        let serialized: heapless::String<1024> = serde_json_core::to_string(&status).unwrap();
        assert_eq!(
            serialized,
            r#"{"settings_hash":0,"status":"unknown","signal_strength":0,"temperature":0.0}"#
        );
    }
}
