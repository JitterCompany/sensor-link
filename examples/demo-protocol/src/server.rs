use sensor_link_protocol::samples::{
    q15xl::{
        Q15_BYTES_PER_SAMPLE, Q15_OVERHEAD_PER_CHANNEL, Q15_OVERHEAD_PER_PACKET,
        UNIFORM_HEADER_OVERHEAD,
    },
    NChannelSamples,
};

pub use sensor_link_protocol::server::{
    parse_device_info_v3, parse_event, parse_online, parse_uniform_samples_allow_nan, Error,
};

use crate::{data::std::Data, DemoChannel as Ch, NUM_CH_DEMO};

/// Channels in the data of firmware from before the air quality channels: the
/// first four of [`Ch::ALL`]
pub const LEGACY_NUM_CH: usize = 4;

/// Parse data from [TopicFromDevice::Data](crate::TopicFromDevice::Data)
///
/// Also accepts the [`LEGACY_NUM_CH`] layout, so devices on older firmware,
/// and the data they queued before an update, keep working. Their air quality
/// channels come out as NaN.
pub fn parse_data(bytes: &[u8]) -> Result<Data, Error> {
    let ch: Vec<Vec<f32>>;
    let (t, fs) = if channel_count(bytes) == Some(LEGACY_NUM_CH) {
        let samples: NChannelSamples<LEGACY_NUM_CH> = parse_uniform_samples_allow_nan(bytes)?;
        let n = samples.t.len();
        ch = Ch::ALL
            .iter()
            .map(|c| {
                samples
                    .ch
                    .get(c.index())
                    .cloned()
                    .unwrap_or_else(|| vec![f32::NAN; n])
            })
            .collect();
        (samples.t, samples.fs)
    } else {
        // The parser ignores bytes past the channels it expects, so the
        // legacy layout is only taken on an exact length match, above
        let samples: NChannelSamples<NUM_CH_DEMO> = parse_uniform_samples_allow_nan(bytes)?;
        ch = samples.ch.to_vec();
        (samples.t, samples.fs)
    };
    let ch = |c: Ch| ch[c.index()].clone();
    Ok(Data {
        t,
        fs,
        board_temperature: ch(Ch::BoardTemperature),
        vbus: ch(Ch::Vbus),
        ibus: ch(Ch::Ibus),
        vsys: ch(Ch::Vsys),
        pm1: ch(Ch::Pm1),
        pm2_5: ch(Ch::Pm2_5),
        pm4: ch(Ch::Pm4),
        pm10: ch(Ch::Pm10),
        humidity: ch(Ch::Humidity),
        ambient_temperature: ch(Ch::AmbientTemperature),
        voc_index: ch(Ch::VocIndex),
        nox_index: ch(Ch::NoxIndex),
        co2: ch(Ch::Co2),
        hcho: ch(Ch::Hcho),
    })
}

/// The number of channels a uniform-samples payload holds, from its length.
/// `None` without samples, or when the length fits no whole number of channels.
fn channel_count(bytes: &[u8]) -> Option<usize> {
    let packet = bytes.get(UNIFORM_HEADER_OVERHEAD..)?;
    let n_samples = usize::from(u16::from_le_bytes(packet.get(..2)?.try_into().ok()?));
    let per_channel = Q15_OVERHEAD_PER_CHANNEL + Q15_BYTES_PER_SAMPLE * n_samples;
    let channels = packet.len().checked_sub(Q15_OVERHEAD_PER_PACKET)?;
    (n_samples > 0 && channels % per_channel == 0).then_some(channels / per_channel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sensor_link_protocol::samples::{
        q15xl::{Uniform, Q15XL},
        UniformSamples,
    };

    fn payload<const N: usize>(n_samples: usize) -> Vec<u8> {
        let mut samples = UniformSamples::<N, 8> {
            t: 1_000_000,
            fs: 1.0,
            ch: core::array::from_fn(|_| heapless::Vec::new()),
        };
        for (c, ch) in samples.ch.iter_mut().enumerate() {
            for i in 0..n_samples {
                ch.push(c as f32 + i as f32 * 0.25).unwrap();
            }
        }
        let mut buf = [0u8; 1024];
        let len = Uniform::<Q15XL<N, 8>>::from_uniform(&samples)
            .as_topic_data(&mut buf)
            .unwrap()
            .len();
        buf[..len].to_vec()
    }

    #[test]
    fn channel_count_follows_the_payload_length() {
        assert_eq!(channel_count(&payload::<LEGACY_NUM_CH>(3)), Some(4));
        assert_eq!(channel_count(&payload::<NUM_CH_DEMO>(3)), Some(14));
        assert_eq!(channel_count(&payload::<NUM_CH_DEMO>(0)), None);
    }

    #[test]
    fn legacy_data_gets_nan_air_quality_channels() {
        let data = parse_data(&payload::<LEGACY_NUM_CH>(3)).unwrap();
        assert_eq!(data.t.len(), 3);
        assert!((data.vsys[2] - 3.5).abs() < 0.01);
        assert_eq!(data.co2.len(), 3);
        assert!(data.co2.iter().all(|v| v.is_nan()));
    }

    #[test]
    fn current_data_keeps_every_channel() {
        let data = parse_data(&payload::<NUM_CH_DEMO>(2)).unwrap();
        assert!((data.hcho[1] - 13.25).abs() < 0.01);
        assert!((data.board_temperature[0] - 0.0).abs() < 0.01);
    }
}
